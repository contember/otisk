//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 53 — walk one [`otisk_layout::inline::LineFragment`]'s
/// glyphs and emit a [`Fragment::Link`] for every contiguous run of
/// glyphs that share a `link_box`. `page_x_origin` is the X of the
/// line's left edge in page coordinates; `page_line_top` is the
/// page-local Y of the line's top (engine y-down).
///
/// The rectangle's height is derived from the glyphs' largest
/// `font_size_pt` (the run inside an `<a>` is typically all one
/// size; the `max` is defensive against mixed-size content inside
/// an anchor). PDF readers happily accept any positive height; the
/// emitted value is close to `line-height: normal` for typical body
/// text.
///
/// Glyphs with `link_box == None` produce no fragment. The
/// short-circuit at the call site already skips this helper when
/// the document has no `<a href>` at all; the inner loop is the
/// per-line gate.
pub(crate) fn emit_link_fragments_for_line(
    line: &otisk_layout::inline::LineFragment,
    page_x_origin: f32,
    page_line_top: f32,
    link_targets: &BTreeMap<BoxId, LinkTarget>,
    push: &mut dyn FnMut(Fragment),
) {
    // The PDF readers' rectangle expects (x, y, w, h) in page
    // coordinates. We compute the rect by sweeping the glyph stream
    // for consecutive same-anchor runs and emitting once per run.
    let mut active: Option<(BoxId, f32, f32, f32)> = None; // (box, x0, x1, max_font_pt)
    let flush = |active: Option<(BoxId, f32, f32, f32)>, push: &mut dyn FnMut(Fragment)| {
        if let Some((box_id, x0, x1, max_font)) = active {
            if let Some(target) = link_targets.get(&box_id) {
                // CSS line height = font-size * 1.2 (engine default
                // `line-height: normal` per Issue 167 — see
                // [`otisk_layout::inline::line_height_for`]; before
                // Issue 167 this was 1.25). The link rect spans
                // roughly the whole line height so the click target
                // matches what users see for an underlined inline
                // anchor.
                let h = max_font * 1.2;
                let w = (x1 - x0).max(0.0);
                if w > 0.0 && h > 0.0 {
                    push(Fragment::Link(LinkFragment {
                        x: x0,
                        y: page_line_top,
                        w,
                        h,
                        target: target.clone(),
                    }));
                }
            }
        }
    };
    for g in &line.glyphs {
        let abs_x = page_x_origin + g.x;
        match g.link_box {
            None => {
                flush(active.take(), push);
            }
            Some(box_id) => match &mut active {
                Some((cur, _x0, x1, max_font)) if *cur == box_id => {
                    *x1 = (*x1).max(abs_x + g.advance);
                    if g.font_size_pt > *max_font {
                        *max_font = g.font_size_pt;
                    }
                }
                _ => {
                    flush(active.take(), push);
                    active = Some((box_id, abs_x, abs_x + g.advance, g.font_size_pt));
                }
            },
        }
    }
    flush(active.take(), push);
}

/// Issue 294 — find the line index at which an inline-bearing block must
/// split so its head stays above a footnote-reservation band.
///
/// `block_top` is the block's top y in the content strip; `usable_bottom`
/// is the page's reserved-band-aware bottom (`page_top + content_height -
/// reserved[page]`). Returns `(k, split_y_top_local)` where `k` is the
/// index of the first line whose BOTTOM edge would extend past
/// `usable_bottom` (so lines `0..k` stay on this page and lines `k..` move
/// to the next), and `split_y_top_local` is that line's block-local
/// `y_top`. Returns `None` when every line fits above the band (no split
/// needed) or when the layout has no lines.
///
/// A line's bottom is its successor's `y_top` (or `total_height_pt` for
/// the last line) — the same per-line height accounting the float-narrow
/// and call-line code uses. `k == 0` means not even the first line fits;
/// the caller then falls back to the whole-block bounce (the first line
/// can't share the page with the band, so the block belongs on the next
/// page wholesale).
pub(crate) fn line_split_index(
    inline: &otisk_layout::inline::InlineLayout,
    block_top: f32,
    usable_bottom: f32,
) -> Option<(usize, f32)> {
    let lines = &inline.line_fragments;
    if lines.is_empty() {
        return None;
    }
    for (i, line) in lines.iter().enumerate() {
        let line_bot_local = lines
            .get(i + 1)
            .map(|n| n.y_top)
            .unwrap_or(inline.total_height_pt);
        let line_bot_strip = block_top + line_bot_local;
        if line_bot_strip > usable_bottom + 1e-3 {
            return Some((i, line.y_top));
        }
    }
    None
}

/// GH #191: how far a line box may run past the bottom of the content
/// area and still count as fitting. A line's bottom is one block offset
/// plus a block-local position, so it carries far less f32 error than a
/// block bottom (which `STRADDLE_EPS_PT` tolerates up to 0.5 pt after many
/// accumulated offsets); this only absorbs the noise of a page filled
/// exactly.
pub(crate) const LINE_FIT_EPS_PT: f32 = 0.01;

/// GH #191: the block-local bottom of line `i`: its successor's `y_top`,
/// or the block's content height for the last line, never above its own
/// top. Callers keep `i < inline.line_fragments.len()`.
pub(crate) fn line_box_bottom(inline: &otisk_layout::inline::InlineLayout, i: usize) -> f32 {
    let lines = &inline.line_fragments;
    let top = lines[i].y_top;
    let next_top = lines
        .get(i + 1)
        .map_or(inline.total_height_pt, |next| next.y_top);
    top + (next_top - top).max(0.0)
}

/// Where the page flow split an inline-bearing block's lines across page
/// breaks (Issue 294, Issue 305, Issue 313, GH #191).
///
/// Each entry is `(split_y_top_local, shift)`: lines whose block-local
/// `y_top` is at or after `split_y_top_local` move down by `shift`, the
/// running total of every split up to and including that one. Entries are
/// in line order, so a paragraph that runs over several pages carries one
/// entry per break it was moved at.
#[derive(Clone, Debug, Default)]
pub(crate) struct LineSplits(Vec<(f32, f32)>);

impl LineSplits {
    /// One split: lines from `split_y_top_local` on move down by `delta`.
    pub(crate) fn single(split_y_top_local: f32, delta: f32) -> Self {
        Self(vec![(split_y_top_local, delta)])
    }

    /// Add a split below the previous ones; `delta` is this split's own
    /// move, on top of the moves before it.
    pub(crate) fn push(&mut self, split_y_top_local: f32, delta: f32) {
        let shift = self.total() + delta;
        self.0.push((split_y_top_local, shift));
    }

    /// How far a line at block-local `y_top` moves.
    pub(crate) fn shift_at(&self, y_top: f32) -> f32 {
        self.0
            .iter()
            .rev()
            .find(|&&(split, _)| y_top >= split - 1e-3)
            .map_or(0.0, |&(_, shift)| shift)
    }

    /// How far the last line moves: the extra height the splits add to
    /// the block, and what every later block moves down by.
    pub(crate) fn total(&self) -> f32 {
        self.0.last().map_or(0.0, |&(_, shift)| shift)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Issue 305 — apply CSS Fragmentation 3 §6.3 (`orphans`) / §6.4
/// (`widows`) to a candidate line-split index.
///
/// `natural_k` is the index where the geometry alone would split an
/// inline-bearing block across a fragment boundary (lines `0..natural_k`
/// stay on the current fragment, lines `natural_k..n` move to the next).
/// `n` is the block's total line count, `orphans` / `widows` the
/// cascaded minimums (each already clamped to `>= 1` by the parser).
///
/// Returns:
/// - `Some(k)` — a *constrained* split index honouring both rules:
///   `k >= orphans` (≥`orphans` lines before the break) and
///   `n - k >= widows` (≥`widows` lines after it). `k` may be smaller
///   than `natural_k` (the widows clamp pulls the break earlier so
///   enough lines carry over).
/// - `None` — no split index satisfies both constraints on this
///   fragment, so the caller must push the WHOLE block to the next
///   fragment (it cannot legally be split here). This happens when the
///   block is too short to leave `orphans` lines and still carry
///   `widows` (`n < orphans + widows`), or when the geometry only
///   admits fewer than `orphans` lines before the break.
pub(crate) fn orphans_widows_split_index(
    natural_k: usize,
    n: usize,
    orphans: u8,
    widows: u8,
) -> Option<usize> {
    let orphans = orphans.max(1) as usize;
    let widows = widows.max(1) as usize;
    // A block with fewer than `orphans + widows` lines can never be
    // split so that both sides are satisfied — move it wholesale.
    if n < orphans + widows {
        return None;
    }
    // Widows: at least `widows` lines must follow the break, so the
    // break may sit no later than `n - widows`. Pull it earlier if the
    // geometry wanted to carry fewer than `widows` lines over.
    let k = natural_k.min(n - widows);
    // Orphans: at least `orphans` lines must precede the break. If the
    // geometry only fits fewer, the block can't be split here.
    if k < orphans {
        return None;
    }
    Some(k)
}

/// Issue 316 — CSS Fragmentation 3 §5.2 `break-inside: avoid` (and the
/// `avoid-page` / `avoid-column` synonyms, all parsed to
/// [`BreakValue::Avoid`] in `style.break_inside`).
///
/// A block marked `break-inside: avoid` must NOT be split across a
/// fragment (page or column) boundary. Given the block's `top` in the
/// flat content strip, its border-box height `block_h`, and the
/// fragment height `frag_h`, decide whether the block must be shifted so
/// it starts at the top of the NEXT fragment, and return the **delta**
/// to add to the flow offset (`Some(delta)`, always `> 0`) or `None`
/// (leave the block where it is).
///
/// Two cases trigger a bounce:
///   1. The block FITS within one fragment (`block_h <= frag_h`) but its
///      current position straddles a fragment boundary (its bottom lands
///      on a later fragment than its top). Move it whole to the next
///      fragment top so it stays together.
///   2. The block is TALLER than one fragment (`block_h > frag_h`) — it
///      cannot be kept whole, so it must split as a last resort, but the
///      split has to start top-aligned on a fresh fragment (CSS Frag 3
///      §5.2 — "if the block is larger than the fragmentation container,
///      it is broken … starting a new fragment"). When the block does
///      NOT already start at a fragment top, move it to the next
///      fragment top so its first line is flush with the fragment top;
///      then the normal line-by-line fallback splits it from there.
///
/// Both cases are gated on the block NOT already sitting at a fragment
/// top — a block flush with a fragment top is left alone, which makes
/// the bounce idempotent (a single application lands it at a fresh top
/// and re-entry is suppressed). This is the infinite-loop guard: a block
/// taller than a fragment is bounced AT MOST once (to the fresh top) and
/// then splits in place.
///
/// Returns `None` for every block whose `break_inside` is not `Avoid`,
/// for zero-height blocks, for a degenerate `frag_h <= 0`, and for a
/// block that already fits without straddling — so a document with no
/// `break-inside: avoid` block is unaffected.
pub(crate) fn avoid_block_bounce_delta(
    top: f32,
    block_h: f32,
    frag_h: f32,
    avoid: bool,
) -> Option<f32> {
    if !avoid || block_h <= 0.0 || frag_h <= 0.0 {
        return None;
    }
    let top_page = page_index_for(top, frag_h);
    let frag_top = top_page as f32 * frag_h;
    // Issue 419 — the tolerance must cover a block this very function
    // bounced on an earlier pass: it sits PAGE_BOUNDARY_OVERSHOOT past
    // the fragment top (± the f32 noise floor), and the pre-419 `1e-3`
    // failed to recognize it, re-bouncing a taller-than-fragment block
    // a FULL page further (a spurious blank page).
    let at_fresh_top = (top - frag_top).abs() < FRESH_TOP_EPSILON;
    if at_fresh_top {
        // Already flush with a fragment top — nothing to bounce (and
        // bouncing would loop). A taller-than-fragment block splits in
        // place from here; a fitting block doesn't straddle.
        return None;
    }
    // Issue 419 — both returns target the next fragment top exactly;
    // overshoot so the additive `flow_offset_y += delta` at the call
    // sites cannot land ULPs short of the boundary and re-straddle (see
    // PAGE_BOUNDARY_OVERSHOOT).
    if block_h <= frag_h {
        // Case 1: fits a fragment. Bounce only if it actually straddles.
        let bot_page = page_index_for_bottom(top + block_h, frag_h);
        if bot_page > top_page {
            return Some((top_page as f32 + 1.0) * frag_h - top + PAGE_BOUNDARY_OVERSHOOT);
        }
        None
    } else {
        // Case 2: taller than a fragment and not at a fresh top — move
        // to the next fragment top so the last-resort split starts
        // top-aligned. (If it were already at a fresh top we returned
        // above.)
        Some((top_page as f32 + 1.0) * frag_h - top + PAGE_BOUNDARY_OVERSHOOT)
    }
}

/// Issue 294 — the block-local `y_top` of the line a footnote call lands
/// on, within its parent block's inline layout. Used by
/// `assign_footnotes_to_pages` to route a footnote to the page its call
/// LINE ends up on when the parent paragraph splits across a
/// footnote-reservation boundary.
///
/// The call is a synthetic `::footnote-call` `Box::Text`. Its glyphs are
/// not box-tagged in the cached layout, so we locate the call line by
/// counting source codepoints: the number of (whitespace-collapsed)
/// codepoints of all `Box::Text` descendants of `parent_block` that
/// precede the call box in document order. Walking the cached layout's
/// lines and accumulating each line's non-space glyph count, the call's
/// first glyph sits on the first line whose cumulative count exceeds that
/// prefix length. This is exact for the single-face numeric-call content
/// these documents use; on an ambiguous match it returns the paragraph
/// top (`Some(0.0)` worst case via the caller's fallback), which the
/// non-overlap reservation invariant tolerates.
pub(crate) fn footnote_call_line_y_top(
    arena: &BoxArena,
    parent_block: BoxId,
    call_box: BoxId,
    inline: &otisk_layout::inline::InlineLayout,
) -> Option<f32> {
    // 1. Count visible codepoints preceding the call box, in doc order.
    fn count_prefix(
        arena: &BoxArena,
        id: BoxId,
        call_box: BoxId,
        acc: &mut usize,
        found: &mut bool,
    ) {
        if *found {
            return;
        }
        if id == call_box {
            *found = true;
            return;
        }
        match arena.get(id) {
            Box::Text { text, .. } => {
                // Approximate the shaper's whitespace collapse: runs of
                // ASCII whitespace count as one space; leading/trailing
                // do not matter to within a line.
                let mut prev_ws = false;
                for c in text.chars() {
                    let ws = c.is_whitespace();
                    if ws {
                        if !prev_ws {
                            *acc += 1;
                        }
                    } else {
                        *acc += 1;
                    }
                    prev_ws = ws;
                }
            }
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => {
                for &c in children {
                    count_prefix(arena, c, call_box, acc, found);
                    if *found {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
    let mut prefix = 0usize;
    let mut found = false;
    count_prefix(arena, parent_block, call_box, &mut prefix, &mut found);
    if !found {
        return None;
    }
    // 2. Walk the cached lines, accumulating non-space glyph counts.
    let mut cumulative = 0usize;
    for line in &inline.line_fragments {
        let visible = line
            .glyphs
            .iter()
            .filter(|g| {
                g.codepoint
                    .and_then(char::from_u32)
                    .map(|c| !c.is_whitespace())
                    .unwrap_or(true)
            })
            .count();
        // The call's first glyph sits on the first line whose cumulative
        // visible count reaches the prefix length.
        if cumulative + visible > prefix {
            return Some(line.y_top);
        }
        cumulative += visible;
    }
    // Past the last line — pin to the last line's top.
    inline.line_fragments.last().map(|l| l.y_top)
}

/// Overshoot (points) added whenever the page-break machinery bounces a
/// block — or shifts a line-split tail — onto the next page.
///
/// Those corrections target the page boundary exactly
/// (`flow_offset_y += page_bottom - top`). In `f32` that additive move
/// can land one or more ULP **short** of the boundary (≈2e-3 pt at a
/// 46-page document's deepest y), and [`locate`]'s
/// `(y / content_height).floor()` would then strand the block's first
/// line on the previous page — the exact straddle the bounce was
/// preventing. Overshooting the boundary by this sub-typographic
/// amount (0.01 pt ≈ 3.5 µm, invisible) makes the landing robustly land
/// on the intended page. Scoped to the bounce/shift sites so ordinary
/// content — and every byte-identical fixture — is untouched.
///
/// Issue 419 — applied uniformly at EVERY boundary-targeting move (it
/// originally covered only the two Issue-305 orphan/widow sites): the
/// implicit block-level break, the keep-with-next heading bounce, the
/// footnote-reservation split/bounce, both [`avoid_block_bounce_delta`]
/// returns (break-inside-avoid + flex-wrap rows), the orphan/widow
/// split/bounce, and the forced-break [`advance_to_next_page`]. The
/// matching fresh-top guards use [`FRESH_TOP_EPSILON`] so an overshot
/// block is recognized as flush and never re-bounced.
pub(crate) const PAGE_BOUNDARY_OVERSHOOT: f32 = 1e-2;

/// Issue 419 — tolerance for the "is this block flush with a fresh
/// page (fragment) top?" idempotency guards that suppress a second
/// bounce of an already-bounced block.
///
/// Must bracket BOTH error sources a correctly bounced block can carry:
/// the deliberate [`PAGE_BOUNDARY_OVERSHOOT`] (1e-2 pt past the
/// boundary) and the documented f32 additive-move noise floor (≈2e-3 pt
/// at deep document y). The pre-419 `1e-3` was below both, so a block
/// the overshoot had correctly pushed past the boundary was NOT
/// recognized as at-fresh-top and a later guard pass could bounce it a
/// full page further (a spurious blank page). `2 × overshoot` leaves
/// the same headroom above the overshoot that the overshoot leaves
/// above the noise floor, while staying sub-typographic (0.02 pt) so no
/// genuinely mid-page block is ever misread as flush.
pub(crate) const FRESH_TOP_EPSILON: f32 = 2.0 * PAGE_BOUNDARY_OVERSHOOT;

/// Page index for a *top* y in the content strip. Floor division —
/// `content_height * page_idx` is the top of page `page_idx`.
pub(crate) fn page_index_for(top_y: f32, content_height: f32) -> u32 {
    if content_height <= 0.0 || top_y < 0.0 {
        return 0;
    }
    (top_y / content_height).floor() as u32
}

/// Page index for a *bottom* y in the content strip. Subtract a tiny
/// epsilon so a bottom that lands exactly on a page boundary counts as
/// the previous page — a box of height `content_height` starting at
/// `y=0` should fit on page 0, not straddle page 0 and page 1.
pub(crate) fn page_index_for_bottom(bottom_y: f32, content_height: f32) -> u32 {
    if content_height <= 0.0 || bottom_y <= 0.0 {
        return 0;
    }
    let raw = (bottom_y - 1e-3) / content_height;
    raw.floor().max(0.0) as u32
}

/// Round `y` up to the next page boundary in the content strip — i.e.
/// the top of the page that follows the page `y` currently lives on.
///
/// Issue 419 — the result is overshot past the boundary by
/// [`PAGE_BOUNDARY_OVERSHOOT`]: the forced-break callers store
/// `advance_to_next_page(..) - rect.y` in `flow_offset_y` and the emit
/// re-derives `rect.y + flow_offset_y`, an additive round-trip that can
/// land ULPs short of the boundary at deep document y (see the
/// constant's rationale) and strand the box's first line on the
/// previous page.
pub(crate) fn advance_to_next_page(y: f32, content_height: f32) -> f32 {
    if content_height <= 0.0 {
        return y;
    }
    let page_idx = (y / content_height).floor();
    (page_idx + 1.0) * content_height + PAGE_BOUNDARY_OVERSHOOT
}

/// Issue 318 — the side of a bound page, CSS Paged Media 3 §3.2.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageSide {
    /// `recto` — the right-hand page of an open book (LTR binding).
    Recto,
    /// `verso` — the left-hand page of an open book (LTR binding).
    Verso,
}

/// **Issue 318 — the binding direction, pinned in exactly one place.**
///
/// This engine binds **left-to-right**. In an LTR book the first page of
/// the block is the right-hand page, so:
///
/// | 0-based page index | 1-based folio | side    | `@page` pseudo |
/// |--------------------|---------------|---------|----------------|
/// | 0                  | 1             | `recto` | `:right`       |
/// | 1                  | 2             | `verso` | `:left`        |
/// | 2                  | 3             | `recto` | `:right`       |
///
/// i.e. **recto ⇔ odd folio ⇔ even 0-based index**, matching
/// `PageSelector::Right` (which already resolves odd folios) exactly.
///
/// This is a *house convention*, not a spec constant — a right-to-left
/// book binds the other way round. Inverting it produces a document that
/// is wrong on every single chapter opening while looking perfectly fine
/// in a one-page preview, so it lives here alone: flipping the engine's
/// binding direction is a change to this function and nothing else.
pub(crate) fn page_is_recto(page_index_0_based: u32) -> bool {
    page_index_0_based.is_multiple_of(2)
}

impl PageSide {
    /// Does the 0-based `page_index` sit on this side?
    pub(crate) fn matches(self, page_index_0_based: u32) -> bool {
        match self {
            PageSide::Recto => page_is_recto(page_index_0_based),
            PageSide::Verso => !page_is_recto(page_index_0_based),
        }
    }
}

/// Issue 318 — the outcome of a forced `recto` / `verso` break.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SideBreak {
    /// 0-based index of the page the content must open on.
    pub(crate) target_page: u32,
    /// Strip y the content's top must move to — the target page's top,
    /// overshot by [`PAGE_BOUNDARY_OVERSHOOT`] exactly as
    /// [`advance_to_next_page`] does.
    pub(crate) target_y: f32,
    /// 0-based index of the page that becomes a **blank**, when the
    /// break had to skip one to reach the requested side. `None` when
    /// the next available page was already on the right side (the
    /// no-blank case — half of all chapter openings).
    pub(crate) blank_page: Option<u32>,
}

/// Issue 318 — resolve a forced break to the next page of `side`.
///
/// `y` is the strip position the break is taken at: a `break-before`
/// passes the box's top, a `break-after` passes the box's bottom.
/// `at_fragmentainer_top` says whether that position is already flush
/// with a page top (the caller's [`FRESH_TOP_EPSILON`] test) — i.e.
/// whether the page `y` sits on is still empty and therefore usable
/// without opening a new one. CSS Fragmentation 3 §3.1: a forced break
/// at a position that is already a fragmentainer-relative origin does
/// not create a new fragment.
///
/// Returns `None` when no movement is required — the content already
/// opens a page of the requested side.
///
/// The `y == 0` document start is *not* special-cased: `break-before:
/// verso` on the very first box legitimately produces a blank recto
/// page 1 with the content on the verso page 2, which is what a
/// half-title-then-verso-opening actually wants. `break-before: recto`
/// there is a no-op because page 1 is already a recto.
pub(crate) fn resolve_side_break(
    y: f32,
    content_height: f32,
    side: PageSide,
    at_fragmentainer_top: bool,
) -> Option<SideBreak> {
    if content_height <= 0.0 {
        return None;
    }
    let current = page_index_for(y.max(0.0), content_height);
    // The first page the content could legally open on: the current one
    // when nothing has been laid on it yet, otherwise the next.
    let first_available = if at_fragmentainer_top {
        current
    } else {
        current.saturating_add(1)
    };
    let target_page = if side.matches(first_available) {
        first_available
    } else {
        first_available.saturating_add(1)
    };
    if at_fragmentainer_top && target_page == current {
        // Already at the top of a page of the requested side.
        return None;
    }
    Some(SideBreak {
        target_page,
        target_y: target_page as f32 * content_height + PAGE_BOUNDARY_OVERSHOOT,
        blank_page: (target_page > first_available).then_some(first_available),
    })
}

/// The page a strip extent `[top, top + h]` lies on, when it
/// lies on exactly one. The bottom gets the Issue 350 half-point
/// tolerance, so a frame sized to the page whose summed height ends a
/// rounding error past the boundary still counts as one page.
pub(crate) fn single_page_of(top: f32, h: f32, content_height: f32) -> Option<usize> {
    if content_height <= 0.0 || !top.is_finite() || !h.is_finite() {
        return None;
    }
    let page = page_index_for(top, content_height);
    let page_bottom = (page as f32 + 1.0) * content_height;
    (top + h.max(0.0) <= page_bottom + 0.5).then_some(page as usize)
}

/// Locate `content_y` (a y-coordinate in the flat content strip)
/// against the page partition. Returns the (page index, page-relative
/// y) tuple: the y is in page-local coordinates (i.e. ready for
/// emission, with the top margin already added).
pub(crate) fn locate(content_y: f32, content_height: f32, margins: Margins) -> (usize, f32) {
    if content_height <= 0.0 {
        return (0, content_y + margins.top);
    }
    let page_idx = (content_y / content_height).floor().max(0.0) as usize;
    let local = content_y - page_idx as f32 * content_height;
    (page_idx, local + margins.top)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_490_single_page_of() {
        // A frame filling page 2 exactly, and one a rounding error over.
        assert_eq!(single_page_of(100.0, 100.0, 100.0), Some(1));
        assert_eq!(single_page_of(100.0, 100.3, 100.0), Some(1));
        // Mid-page, and at the top of the strip.
        assert_eq!(single_page_of(130.0, 20.0, 100.0), Some(1));
        assert_eq!(single_page_of(0.0, 0.0, 100.0), Some(0));
        // Spans a boundary.
        assert_eq!(single_page_of(90.0, 20.0, 100.0), None);
        assert_eq!(single_page_of(0.0, 250.0, 100.0), None);
        // Degenerate input never owns.
        assert_eq!(single_page_of(f32::NAN, 10.0, 100.0), None);
        assert_eq!(single_page_of(0.0, f32::INFINITY, 100.0), None);
        assert_eq!(single_page_of(0.0, 10.0, 0.0), None);
    }

    const CH: f32 = 100.0;

    /// **The binding direction, pinned as a table.** An LTR book opens
    /// on a recto, so recto is the odd folio / even 0-based index. If
    /// this table is ever inverted every chapter opening in every book
    /// the engine sets is wrong, and nothing in a one-page preview shows
    /// it.
    #[test]
    fn issue_318_recto_is_the_odd_folio_of_a_left_to_right_book() {
        for (idx0, folio, is_recto) in [
            (0u32, 1u32, true),
            (1, 2, false),
            (2, 3, true),
            (3, 4, false),
            (200, 201, true),
        ] {
            assert_eq!(idx0 + 1, folio);
            assert_eq!(page_is_recto(idx0), is_recto, "0-based page {idx0}");
            assert_eq!(
                page_is_recto(idx0),
                !folio.is_multiple_of(2),
                "recto must be the ODD folio"
            );
            assert!(PageSide::Recto.matches(idx0) == is_recto);
            assert!(PageSide::Verso.matches(idx0) != is_recto);
        }
    }

    /// Mid-page break, next page is the wrong side ⇒ one blank.
    #[test]
    fn issue_318_side_break_skips_a_page_and_names_the_blank() {
        // Cursor mid page 0 (a recto). `recto` must reach page 2,
        // leaving page 1 blank.
        let sb = resolve_side_break(50.0, CH, PageSide::Recto, false).expect("must break");
        assert_eq!(sb.target_page, 2);
        assert_eq!(sb.blank_page, Some(1));
        assert!((sb.target_y - (2.0 * CH + PAGE_BOUNDARY_OVERSHOOT)).abs() < 1e-4);

        // `verso` from the same cursor needs no blank — page 1 is one.
        let sb = resolve_side_break(50.0, CH, PageSide::Verso, false).expect("must break");
        assert_eq!(sb.target_page, 1);
        assert_eq!(sb.blank_page, None);
    }

    /// A cursor already flush with a page top uses that page when the
    /// side matches (CSS Fragmentation 3 §3.1 — a forced break at a
    /// fragmentainer origin creates no new fragment) and skips it,
    /// blank, when it does not.
    #[test]
    fn issue_318_side_break_at_a_fresh_page_top() {
        // Page 2 top, want recto: page 2 IS a recto ⇒ no break at all.
        assert_eq!(
            resolve_side_break(2.0 * CH, CH, PageSide::Recto, true),
            None
        );
        // Page 2 top, want verso: page 2 becomes the blank, content on 3.
        let sb = resolve_side_break(2.0 * CH, CH, PageSide::Verso, true).expect("must break");
        assert_eq!(sb.target_page, 3);
        assert_eq!(sb.blank_page, Some(2));
        // The document start is not special-cased: `verso` on the very
        // first box asks for a blank recto folio 1, and gets one.
        let sb = resolve_side_break(0.0, CH, PageSide::Verso, true).expect("must break");
        assert_eq!(sb.target_page, 1);
        assert_eq!(sb.blank_page, Some(0));
        // …while `recto` there is a no-op, because folio 1 already is.
        assert_eq!(resolve_side_break(0.0, CH, PageSide::Recto, true), None);
    }

    /// The overshoot an earlier bounce left must not be read as "the
    /// cursor is one page further on". A cursor at `page top +
    /// PAGE_BOUNDARY_OVERSHOOT` is on that page.
    #[test]
    fn issue_318_side_break_tolerates_the_boundary_overshoot() {
        let y = 3.0 * CH + PAGE_BOUNDARY_OVERSHOOT;
        assert_eq!(resolve_side_break(y, CH, PageSide::Verso, true), None);
        let sb = resolve_side_break(y, CH, PageSide::Recto, true).expect("must break");
        assert_eq!(sb.target_page, 4);
        assert_eq!(sb.blank_page, Some(3));
    }

    /// A degenerate zero-height page cannot be sided; the break is a
    /// no-op rather than a divide-by-zero or an infinite advance.
    #[test]
    fn issue_318_side_break_is_inert_without_a_content_height() {
        assert_eq!(resolve_side_break(10.0, 0.0, PageSide::Recto, false), None);
    }
}
