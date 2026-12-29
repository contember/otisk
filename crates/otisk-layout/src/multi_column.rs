//! Issue 37 — basic multi-column layout (`column-count`, `column-gap`,
//! `break-before: column`).
//!
//! This module is a **post-pass** over the standard block + inline
//! layout. The page assembler (`crate::page::assemble`) calls it once
//! after the single-column flow has been resolved; for every block with
//! `column-count > 1` it returns a [`ColumnLayout`] that tells the
//! emit walker how to re-route each line of every inline-bearing
//! descendant into the right column.
//!
//! ## Algorithm (Servo's basic multi-column)
//!
//! 1. **Single-column flow.** The existing block + inline pipeline lays
//!    out every paragraph as one tall single-column strip; the
//!    [`crate::LayoutTree`] records the container's `Rect`, and
//!    the [`crate::EngineInlineMeasurer`] cache holds the
//!    page-width-shaped `LineFragment`s per inline-bearing descendant.
//!    This module then re-runs the measurer at the per-column width
//!    so the line breaks land inside a single column — the standard
//!    page-width layout is too wide.
//!
//! 2. **Collect lines.** Walk every inline-bearing descendant of the
//!    multi-column container in document order. For each line of the
//!    *column-width-shaped* [`InlineLayout`] emit a `CollectedLine`
//!    (a private record carrying the originating `(BoxId, line_index)`
//!    and the line height). A child block's `break-before: column`
//!    declaration marks the first line of that block as a "forced
//!    column break"; the splitter treats it as an unconditional
//!    advance to the next column even if the current one still has
//!    room.
//!
//! 3. **Compute column height.** When the container has a DEFINITE
//!    (authored, non-`auto`) `height`, the column band height is the
//!    authored CONTENT-box height (Issue 383): `column-fill: balance`
//!    (the initial value) balances content within that height, capping
//!    each column at the authored height; `column-fill: auto` fills
//!    each column sequentially to the authored height before advancing.
//!    Content exceeding `column-count × height` overflows the last
//!    column past the authored bottom (the splitter does not open a
//!    fresh vertical band for it) and an overflow diagnostic is
//!    emitted; `overflow: hidden` clips the overflow via the Issue 196
//!    envelope. When the container's `height` is `auto`, the "first
//!    balanced" pass divides the total content height by `column-count`,
//!    rounded up to the next line so a partial line never gets orphaned
//!    into a column of its own — that auto path is unchanged (and
//!    byte-identical) by Issue 383.
//!
//! 4. **Distribute lines.** Walk the collected lines and accumulate
//!    them into a column. When the running height exceeds the column
//!    height (or a forced break fires) close the column and advance.
//!    Overflowing the `column-count`th column re-opens a new "page" —
//!    we represent that as a fresh batch of N columns. The page
//!    assembler's existing `flow_offset_y` plumbing then cascades
//!    those overflow batches onto subsequent PDF pages (Issue 35's
//!    line-by-line break path).
//!
//! 5. **Emit overrides.** For every `(BoxId, line_index)` pair the
//!    splitter records a [`LinePlacement`] containing the new
//!    column-x-offset (relative to the container's left edge) and the
//!    new y-offset *within the multi-column "virtual page"*. The page
//!    assembler reads these overrides during the emit walk and applies
//!    them to each `LineFragment` before computing the page boundary.
//!
//! ## Determinism
//!
//! No `HashMap` in the hot path. The collect walk consumes
//! [`otisk_box_tree::BoxArena`] children in their stored `Vec` order;
//! the line index per inline block follows the
//! [`crate::InlineLayout::line_fragments`] order; columns are
//! laid out in ascending index. Byte-equal input ⇒ byte-equal placement
//! map ⇒ byte-equal `Vec<Page>` output.

use std::collections::BTreeMap;

use crate::block::LayoutTree;
use crate::inline::{EngineInlineMeasurer, InlineLayout};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_style::computed::style::SizeValue;
use otisk_style::css::property::{
    BreakValue, ColumnCountValue, ColumnFillValue, ColumnSpanValue, FloatValue, PositionValue,
};
use otisk_style::ComputedStyle;

/// Issue 315 / Issue 356 — the keep-with-next predicate shared by the
/// PAGE pagination loop (`otisk-page`'s assembler, Issue 315) and the
/// COLUMN splitter ([`orphan_widow_forced_breaks`], Issue 356), so the
/// two fragmentation frames cannot diverge.
///
/// `prev` keeps with `next` when `prev` declares `break-after: avoid`
/// (the UA default for `h1`–`h6`, CSS Fragmentation 3 §5.1) OR `next`
/// declares `break-before: avoid` — a fragmentation break between the
/// two boxes must be avoided.
#[must_use]
pub fn keep_with_next_between(prev: &ComputedStyle, next: &ComputedStyle) -> bool {
    prev.break_after == BreakValue::Avoid || next.break_before == BreakValue::Avoid
}

/// Issue 195 part C — one segment of column flow between spanners.
/// The trailing `spanner` is `None` for the final segment (no
/// post-spanner content); otherwise points to the spanner that
/// closes the segment.
struct Segment<'a> {
    lines: Vec<&'a CollectedLine>,
    spanner: Option<SegSpanner>,
}

#[derive(Clone, Copy)]
struct SegSpanner {
    box_id: BoxId,
    height: f32,
    margin_top: f32,
    margin_bottom: f32,
}

/// Issue 195 part C — partition `items` into segments separated by
/// spanners. Adjacent spanners produce empty-line segments between
/// them; trailing lines without a closing spanner produce a final
/// segment with `spanner = None`.
fn segment_items_by_spanners(items: &[CollectedItem]) -> Vec<Segment<'_>> {
    let mut segments: Vec<Segment<'_>> = Vec::new();
    let mut current_lines: Vec<&CollectedLine> = Vec::new();
    for item in items {
        match item {
            CollectedItem::Line(l) => current_lines.push(l),
            CollectedItem::Spanner {
                box_id,
                height,
                margin_top,
                margin_bottom,
            } => {
                segments.push(Segment {
                    lines: std::mem::take(&mut current_lines),
                    spanner: Some(SegSpanner {
                        box_id: *box_id,
                        height: *height,
                        margin_top: *margin_top,
                        margin_bottom: *margin_bottom,
                    }),
                });
            }
        }
    }
    // Final segment (may be empty if items ended with a spanner).
    segments.push(Segment {
        lines: current_lines,
        spanner: None,
    });
    segments
}

/// Issue 356 — head of the keep-with-next chain that ends just before
/// position `j` in `lines`.
///
/// Walks backwards from `j`: while the line immediately before the
/// current head is keep-marked ([`CollectedLine::keep_with_next`] —
/// only ever set on a block's LAST line), the WHOLE block owning that
/// line joins the chain (a heading moves as a unit, like the
/// page-level bounce moves the heading's whole box). Chained keeps
/// (`h3` followed by `h4` followed by body) extend the walk across
/// multiple blocks. Returns `j` itself when `lines[j - 1]` is not
/// keep-marked (no chain).
fn keep_chain_head(lines: &[&CollectedLine], j: usize) -> usize {
    let mut h = j;
    while h > 0 && lines[h - 1].keep_with_next {
        let block = lines[h - 1].block_id;
        while h > 0 && lines[h - 1].block_id == block {
            h -= 1;
        }
    }
    h
}

/// Issue 356 — given a tentative forced-break target `target` (the
/// first line the splitter wants to move into the next column), hop
/// the target back over any keep-with-next chain that ends just
/// before it, so a heading kept with the moving block travels along
/// instead of stranding at the column bottom. The hop only applies
/// when the chain head sits strictly below the current column's first
/// line (`col_start` — a chain already at a column top can't move,
/// mirroring the page-level "already at a fresh page top" guard) and
/// the chain itself fits a column (`seg_col_h` — a chain TALLER than
/// a column can never keep with anything; forcing it would just
/// strand it one column over, so it breaks anyway: the anti-stall
/// guard mirroring `issue_315_heading_taller_than_page_does_not_loop`).
fn hop_over_keep_chain(
    lines: &[&CollectedLine],
    target: usize,
    col_start: usize,
    seg_col_h: f32,
) -> usize {
    if target == 0 || !lines[target - 1].keep_with_next {
        return target;
    }
    let head = keep_chain_head(lines, target);
    let chain_h: f32 = lines[head..target].iter().map(|l| l.height).sum();
    if head > col_start && chain_h <= seg_col_h + 1e-3 {
        head
    } else {
        target
    }
}

/// Issue 305 — CSS Fragmentation 3 §6.3/§6.4 at COLUMN breaks.
///
/// Simulate packing `lines` into columns of height `seg_col_h` (the same
/// fill rule the real loop uses) and return, for each position `j` in
/// `lines`, `true` when the splitter must force a column break *before*
/// `lines[j]` to satisfy the owning block's `orphans` / `widows`.
///
/// A break that splits a block between `lines[j-1]` and `lines[j]` (same
/// `block_id`) is legal only when ≥`orphans` lines of the block precede
/// it in the current column AND ≥`widows` lines follow it (and the block
/// has ≥`orphans + widows` lines total — otherwise it can't be split at
/// all). When the natural overflow break violates either bound we instead
/// move the block's head (every line it placed in the current column)
/// forward by forcing the break before that head line, so the whole
/// (still-splittable) block resumes in the next column with its lines
/// kept together up to the legal split.
///
/// The returned vector is `false` everywhere for the common case (no
/// block straddles a column boundary, or every straddle already honours
/// both minimums), so the real loop is unchanged — column balancing
/// already rounds column height up to a whole line, so single-line
/// orphans are rare and this pass is a no-op for them.
fn orphan_widow_forced_breaks(lines: &[&CollectedLine], seg_col_h: f32, n: u32) -> Vec<bool> {
    let mut forced = vec![false; lines.len()];
    if lines.is_empty() {
        return forced;
    }
    // Issue 316 — per-block total line height, so the `break-inside:
    // avoid` keep-together below can tell whether a straddling block
    // FITS within a single column (force its head into the next column,
    // keeping it whole) or is TALLER than a column (cannot be kept
    // whole — leave the natural split as a last resort, top-aligned by
    // the column packer). Keyed by `block_id`; built once.
    let block_total_h: std::collections::BTreeMap<BoxId, f32> = {
        let mut m: std::collections::BTreeMap<BoxId, f32> = std::collections::BTreeMap::new();
        for l in lines {
            *m.entry(l.block_id).or_insert(0.0) += l.height;
        }
        m
    };
    // Two passes: the forced break we insert can itself create a new
    // straddle one column over, so iterate to a fixed point (bounded by
    // the line count — each pass only ever ADDS forced breaks).
    loop {
        let mut col_idx: u32 = 0;
        let mut col_y: f32 = 0.0;
        // First position (index into `lines`) of the run of the current
        // block that lives in the current column, and its block id.
        let mut cur_block: Option<BoxId> = None;
        let mut block_run_start: usize = 0;
        // Issue 356 — index of the FIRST line in the current column,
        // so the keep-with-next hop can tell whether a keep chain is
        // already at a column top (immovable) or has content above it
        // in the column (movable).
        let mut col_start: usize = 0;
        let mut changed = false;
        let mut j = 0usize;
        while j < lines.len() {
            let line = lines[j];
            if cur_block != Some(line.block_id) {
                cur_block = Some(line.block_id);
                block_run_start = j;
            }
            let forced_here = forced[j] && (col_idx > 0 || col_y > 0.0);
            if forced_here {
                col_idx = (col_idx + 1) % n.max(1);
                col_y = 0.0;
                block_run_start = j;
                col_start = j;
            }
            if col_y + line.height > seg_col_h + 1e-3 && col_y > 0.0 {
                // Natural overflow break BEFORE `j`. If it splits the
                // current block mid-paragraph, check orphans/widows.
                let splits_block = j > block_run_start;
                if splits_block {
                    let before = j - block_run_start; // lines kept in this col
                    let after = line.block_line_count.saturating_sub(line.line_index);
                    let orphans = line.orphans.max(1) as usize;
                    let widows = line.widows.max(1) as usize;
                    let total = line.block_line_count;
                    // Issue 316 — `break-inside: avoid`. A block so marked
                    // that fits within a single column must not be split
                    // across a column boundary: force the break before its
                    // head so the WHOLE block moves to the next column. A
                    // block TALLER than a column cannot be kept whole, so
                    // we leave the natural split as a last resort (the
                    // packer already starts it top-aligned in the next
                    // column). The head-forcing is idempotent — once the
                    // head sits at a column top the block no longer
                    // straddles, so no further break is forced (the
                    // fixed-point loop terminates).
                    let avoid_fits = line.break_inside_avoid
                        && block_total_h
                            .get(&line.block_id)
                            .map(|&h| h <= seg_col_h + 1e-3)
                            .unwrap_or(false);
                    let legal = total >= orphans + widows && before >= orphans && after >= widows;
                    if avoid_fits || (!legal && total >= orphans + widows) {
                        // `avoid_fits`: keep the whole block together in
                        // the next column. `!legal`: move the block's
                        // head (from `block_run_start`) into the next
                        // column so it splits legally there. Either way
                        // the break is forced before the head line —
                        // Issue 356: hopped back over a keep-with-next
                        // chain (a heading kept with this block) so the
                        // heading travels along instead of stranding.
                        let target =
                            hop_over_keep_chain(lines, block_run_start, col_start, seg_col_h);
                        if !forced[target] {
                            forced[target] = true;
                            changed = true;
                        }
                    }
                    // total < orphans+widows: block can't be split at
                    // all; the natural break already moves its tail —
                    // forcing the head forward (above path) keeps it
                    // whole when total >= o+w; for tiny blocks we leave
                    // the natural break (best effort, no infinite move).
                } else if j > 0 && lines[j - 1].keep_with_next {
                    // Issue 356 — keep-with-next at a COLUMN break (CSS
                    // Fragmentation 3 §5.1, the column-frame mirror of
                    // the Issue 315 page bounce). The natural break
                    // falls exactly between two blocks and the line
                    // above it is the last line of a keep-marked block
                    // (UA `h1`–`h6 { break-after: avoid }` or an author
                    // `break-before: avoid` on the follower): the
                    // heading would strand at the column bottom while
                    // its body starts atop the next column. Force the
                    // break before the keep chain's head instead so
                    // heading + first body line travel together. The
                    // hop's guards keep this idempotent and stall-free:
                    // a chain already at its column top (head ==
                    // col_start) or taller than a column is left where
                    // it is and splits naturally (last resort).
                    let head = hop_over_keep_chain(lines, j, col_start, seg_col_h);
                    if head < j && !forced[head] {
                        forced[head] = true;
                        changed = true;
                    }
                }
                col_idx = (col_idx + 1) % n.max(1);
                col_y = 0.0;
                if !forced_here {
                    block_run_start = j;
                }
                col_start = j;
            }
            col_y += line.height;
            j += 1;
        }
        if !changed {
            break;
        }
    }
    forced
}

/// One inline-bearing descendant's line plus the metadata the splitter
/// needs to route it into a column.
#[derive(Clone, Copy, Debug)]
struct CollectedLine {
    /// Box-id of the inline block the line lives in. The emit walker
    /// keys per-block — every line of the same paragraph carries the
    /// same `block_id`.
    block_id: BoxId,
    /// Zero-based index within
    /// [`crate::InlineLayout::line_fragments`].
    line_index: usize,
    /// Top y of the line *within the inline block* (i.e. before any
    /// column re-routing). The splitter only consults the line height
    /// (`y_bottom - y_top`) for fit calculations; the placement vector
    /// re-derives a new column-relative top.
    height: f32,
    /// `true` if the line is the first line of a block whose
    /// `break-before` is `Column`. Forces the splitter to close the
    /// current column before placing this line.
    force_column_break: bool,
    /// Issue 305 — total number of lines in this block's column-width
    /// inline layout. Combined with `line_index`, the splitter knows
    /// how many lines of the block precede / follow a candidate column
    /// break and can enforce `orphans` / `widows`.
    block_line_count: usize,
    /// Issue 305 — cascaded `orphans` (≥1) for this block.
    orphans: u8,
    /// Issue 305 — cascaded `widows` (≥1) for this block.
    widows: u8,
    /// Issue 316 — `true` when the owning block declares
    /// `break-inside: avoid` (CSS Fragmentation 3 §5.2, parsed to
    /// [`BreakValue::Avoid`]). Same value on every line of the block.
    /// The splitter must not split such a block across a column
    /// boundary unless it is taller than a single column (last resort).
    break_inside_avoid: bool,
    /// Issue 356 — `true` when this is the LAST line of its block and
    /// a column break between it and the following line must be
    /// avoided ([`keep_with_next_between`]: the block declares
    /// `break-after: avoid` — the UA heading default — or the next
    /// block declares `break-before: avoid`). Set by
    /// [`mark_keep_with_next`] after collection; always `false` on
    /// non-final lines and when the following item is a spanner or an
    /// explicit `break-before: column` line (a forced break overrides
    /// an avoid, CSS Fragmentation 3 §5.1).
    keep_with_next: bool,
}

/// Issue 191 — items collected from a multi-column container in
/// document order. Lines pack into columns; spanners break the
/// column batch and place at full container width.
#[derive(Clone, Copy, Debug)]
enum CollectedItem {
    Line(CollectedLine),
    Spanner {
        box_id: BoxId,
        /// Spanner's border-box height from its taffy rect (excludes
        /// margin — margins are tracked separately so the spanner's
        /// paint y stays inside the visible box).
        height: f32,
        /// Spanner's `margin-top` — vertical space between the
        /// preceding batch's bottom edge and the spanner's paint
        /// rectangle.
        margin_top: f32,
        /// Spanner's `margin-bottom` — vertical space between the
        /// spanner's paint bottom and the following batch's top edge.
        margin_bottom: f32,
    },
}

/// Issue 191 — placement of a `column-span: all` spanner inside a
/// multi-column container.
///
/// The splitter records one `SpannerPlacement` per spanner descendant.
/// The page assembler reads this list to relocate the spanner's
/// in-flow paint position to a band between the column batches it
/// separates. `y_in_container` is the spanner's top edge measured
/// from the container's content-box top (the same frame that
/// `LinePlacement::y_in_column + batch_idx * column_height` lives
/// in). `outer_width` is the container's full content-box width;
/// `outer_height` is the spanner's taffy-computed height — preserved
/// verbatim so visible widths/heights of the spanner's own content
/// match the un-narrowed in-flow layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpannerPlacement {
    /// `BoxId` of the spanner element (typically a `Box::Image` or a
    /// `Box::Block` with `column-span: all`).
    pub box_id: BoxId,
    /// Top edge of the spanner, in points, measured from the
    /// multi-column container's content-box top.
    pub y_in_container: f32,
    /// Full container content-box width. The spanner paints across
    /// this width regardless of its own declared `width` (CSS Multi-
    /// column 1 §6 — the spanner's containing block becomes the multi-
    /// column container, not a single column).
    pub outer_width: f32,
    /// Spanner's outer height. Taken from the box's taffy rect so the
    /// in-flow size survives verbatim.
    pub outer_height: f32,
}

/// Per-line placement override. The page assembler reads one of these
/// for every line of every inline-bearing descendant of a multi-column
/// container and rewrites the line's effective `(x_offset, y_offset)`
/// to the column-local pair.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinePlacement {
    /// Column index (0-based) the line lives in *within the
    /// multi-column container*. Combined with the container's content-
    /// box left and the per-column width / gap, this yields the line's
    /// final page-x.
    pub column_index: u32,
    /// "Batch" index (0-based). Each batch is one set of `column-count`
    /// columns; batch 0 occupies the container's first column-height
    /// vertical band, batch 1 the next, and so on. The page assembler
    /// cascades batches to additional pages via Issue 35's
    /// line-by-line break path.
    pub batch_index: u32,
    /// Top y of the line within its column, in points. Always
    /// non-negative; `0.0` for the topmost line of a column.
    pub y_in_column: f32,
    /// X offset from the container's content-box left edge, in points.
    /// Equals `column_index * (column_width + column_gap)`; recorded
    /// here so the page assembler doesn't have to re-derive it.
    pub x_offset: f32,
    /// Column width in points. The same value for every line in a
    /// given container; recorded here so the assembler can clip /
    /// position without re-reading the container's style.
    pub column_width: f32,
    /// Issue 195 — cumulative spanner-band offset above this line's
    /// batch. Equals the sum of `outer_height` over every
    /// [`SpannerPlacement`] whose document-order index precedes this
    /// line's batch (i.e. spanners encountered earlier in the
    /// splitter walk). The assembler reads this as the additional
    /// vertical shift when computing y in container content-box frame:
    /// `y = batch_index * column_height + pre_spanner_offset +
    /// y_in_column`. Default `0.0` keeps the no-spanner path
    /// byte-identical.
    pub pre_spanner_offset: f32,
}

/// Resolved multi-column geometry plus per-line overrides for one
/// container.
#[derive(Clone, Debug)]
pub struct ColumnLayout {
    /// `BoxId` of the multi-column container.
    pub container: BoxId,
    /// Number of columns (`column-count`); always ≥ 2.
    pub column_count: u32,
    /// Per-column width in points.
    pub column_width: f32,
    /// Gap between adjacent columns in points.
    pub column_gap: f32,
    /// Resolved column height — every column in the first batch is
    /// laid out at this height; overflow cascades to subsequent
    /// batches. Always positive.
    pub column_height: f32,
    /// Total height the multi-column block now occupies, in points.
    /// This is the container's content-box height *after* re-routing
    /// lines into columns — equals `batches * column_height` for any
    /// content that fits, and is what the assembler uses to advance
    /// subsequent siblings past the container.
    pub resolved_height: f32,
    /// Per-line placement map: `(block_id, line_index) → LinePlacement`.
    /// `BTreeMap` for byte-stable iteration; the emit walker consumes
    /// it via direct lookup.
    pub placements: BTreeMap<(BoxId, usize), LinePlacement>,
    /// Column-width-shaped inline layouts for every inline-bearing
    /// descendant. The page assembler reads these instead of the
    /// page-width-shaped layouts from
    /// [`crate::EngineInlineMeasurer::cached`] when emitting
    /// glyphs for the multi-column path. `BTreeMap` for byte-stable
    /// iteration; keyed by descendant `BoxId`.
    pub inline_overrides: BTreeMap<BoxId, InlineOverride>,
    /// Issue 191 — `column-span: all` descendant placements. Each
    /// entry's `y_in_container` is the spanner's top edge in the
    /// container's content-box frame; the page assembler relocates
    /// the spanner's paint position from its taffy in-flow rect to
    /// this position. Empty for containers without spanner
    /// descendants — the WASM-parity baseline keys off the empty
    /// default so existing fixtures stay byte-identical.
    pub spanners: Vec<SpannerPlacement>,
    /// Issue 383 — `true` when the container has a definite (authored)
    /// `height` and its column content exceeded `column_count ×`
    /// authored-content-height, so the splitter stacked the overflow in
    /// the last column past the authored bottom (rather than cascading
    /// to a new vertical band). The page assembler surfaces this as an
    /// overflow diagnostic. Always `false` for `height: auto`
    /// containers, so the auto-height path stays byte-identical.
    pub overflow_past_height: bool,
}

/// Per-block inline layout override for the multi-column path.
///
/// When the assembler emits glyphs for an inline-bearing descendant of
/// a multi-column container, it consults [`ColumnLayout::inline_overrides`]
/// to pick up the **column-width-shaped** `InlineLayout` instead of the
/// page-width one cached by the standard inline measurer. The override
/// is the source of truth for line count, glyph offsets, and the
/// per-line `LinePlacement` keys; the page-width layout is only used by
/// blocks that aren't multi-column descendants.
pub type InlineOverride = InlineLayout;

/// Compute multi-column placements for every multi-column container in
/// `arena`. Returns one [`ColumnLayout`] per `container.column_count >
/// 1` block; non-multi-column blocks produce no entry (their lines
/// flow through the assembler unchanged).
///
/// `arena` and `tree` describe the post-single-column-layout world;
/// `measurer` is consulted to **re-measure** the inline content of
/// every multi-column descendant at the (narrower) column width. The
/// memoisation cache inside [`EngineInlineMeasurer`] keeps the
/// re-measure cheap on repeat lookups.
#[must_use]
pub fn compute_column_layouts(
    arena: &BoxArena,
    tree: &LayoutTree,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> Vec<ColumnLayout> {
    let mut out: Vec<ColumnLayout> = Vec::new();
    walk(arena, arena.root, tree, measurer, &mut out);
    out
}

fn walk(
    arena: &BoxArena,
    id: BoxId,
    tree: &LayoutTree,
    measurer: &mut EngineInlineMeasurer<'_>,
    out: &mut Vec<ColumnLayout>,
) {
    if let Some(layout) = try_layout_container(arena, id, tree, measurer) {
        out.push(layout);
        // Nested multi-column inside a multi-column container is out
        // of scope for Phase 2 — the outer layout already routed every
        // descendant line. Phase 3 will revisit. We deliberately do
        // **not** recurse into the container's children once it has
        // been resolved.
        return;
    }
    if let Box::Block { children, .. } | Box::Inline { children, .. } | Box::Flex { children, .. } =
        arena.get(id)
    {
        for &c in children {
            walk(arena, c, tree, measurer, out);
        }
    }
}

/// Try to resolve `id` as a multi-column container; returns `None` if
/// the box is not a multi-column block.
fn try_layout_container(
    arena: &BoxArena,
    id: BoxId,
    tree: &LayoutTree,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> Option<ColumnLayout> {
    let style = arena.get(id).style();
    let n = match style.column_count {
        ColumnCountValue::Count(n) if n >= 2 => n,
        _ => return None,
    };
    let rect = *tree.boxes.get(&id)?;
    let block_width = rect.w;
    let gap = style.column_gap.max(0.0);
    // CSS Multi-column 1 §3.5: total column width = block_width - (N-1)*gap.
    // Each column is `(block_width - (N-1) * gap) / N`. A negative
    // width (gap > block_width / (N-1)) is invalid; clamp to zero.
    let col_w = if n >= 2 {
        let combined_gap = gap * (n as f32 - 1.0);
        ((block_width - combined_gap) / n as f32).max(0.0)
    } else {
        block_width
    };

    // Re-shape every inline-bearing descendant of the container at the
    // column width. The standard inline measurer already shaped lines
    // at the page content width; for multi-column we need the narrower
    // layout so each line actually fits a single column. The measurer
    // is memoised by `(BoxId, width.to_bits())` — the column-width
    // pass adds a new cache entry without disturbing the page-width
    // one (the latter is what taffy used to size the container).
    let mut inline_overrides: BTreeMap<BoxId, InlineOverride> = BTreeMap::new();
    collect_inline_overrides(arena, id, col_w, true, measurer, &mut inline_overrides);

    // Issue 383 — definite-height column band. When the container's
    // `height` is authored (non-`auto`), the column height is the
    // authored CONTENT-box height (CSS Multi-column 1 §3.2/§7), not the
    // balanced content height. The taffy `rect.h` is the resolved
    // border box for the authored height (the `apply_balanced_container_
    // heights` pass leaves authored-height rects verbatim), so fold the
    // used padding + border back out to reach the content box. `None`
    // for `height: auto` — the AUTO path stays byte-identical.
    let definite_col_h: Option<f32> = if matches!(style.height, SizeValue::Auto) {
        None
    } else {
        let pad = tree.used_padding(id, style);
        let content_h =
            rect.h - pad.top - pad.bottom - style.border.top.width - style.border.bottom.width;
        Some(content_h.max(0.0))
    };

    // Collect every inline-bearing descendant's line in document
    // order, plus any `column-span: all` spanners (Issue 191).
    let mut items: Vec<CollectedItem> = Vec::new();
    collect_lines(arena, id, &inline_overrides, tree, true, &mut items);
    // Issue 356 — mark keep-with-next (heading) lines so the splitter
    // can avoid stranding them at column bottoms.
    mark_keep_with_next(arena, &mut items);
    if items.is_empty() {
        // Empty container — return a degenerate layout with zero
        // height so the assembler still records the container.
        return Some(ColumnLayout {
            container: id,
            column_count: n,
            column_width: col_w,
            column_gap: gap,
            column_height: 0.0,
            resolved_height: 0.0,
            placements: BTreeMap::new(),
            inline_overrides,
            spanners: Vec::new(),
            overflow_past_height: false,
        });
    }

    // Issue 195 part C — segment-based balanced distribution.
    //
    // The items list partitions into segments separated by spanners:
    //   [Lines...] Spanner [Lines...] Spanner [Lines...]
    //
    // Each segment's lines distribute across N columns using a
    // segment-LOCAL balanced column_height (the segment's total line
    // height ÷ N, rounded up to the next line). That gives the
    // spec's "spanner forms a fresh stacking context above the
    // multi-column's normal columns" — partial fills above a spanner
    // end at the same column height instead of leaving columns 1..N
    // empty when col 0 hasn't reached the global column_height yet.
    //
    // The global `column_height` is the MAX across segments, used by
    // the assembler as the per-batch step size. Within a segment,
    // `pre_spanner_offset` carries the difference between the
    // segment's batch top and `batch_idx * column_height` so the
    // assembler's `batch_idx * column_height + pre_spanner_offset +
    // y_in_column` math lands on the correct container-relative y.
    let segments = segment_items_by_spanners(&items);

    // Issue 383 — `column-fill: auto` fills each column sequentially to
    // the band height before advancing; `balance` (initial) balances
    // content equally across columns. Only consulted for the definite-
    // height path below; the auto-height path ignores it entirely so
    // every pre-existing fixture stays byte-identical.
    let fill_auto = matches!(style.column_fill, ColumnFillValue::Auto);

    // Compute per-segment balanced column heights. Empty segments
    // (no lines, just a trailing spanner) contribute zero to the
    // per-batch step — they don't reserve a column-height band.
    //
    // Issue 383 — when the container has a DEFINITE height the column
    // band height is the authored content-box height instead of the
    // balanced content height: `column-fill: auto` fills each column to
    // that height sequentially; `balance` balances but never makes a
    // column taller than the authored box, so it caps the balanced
    // height at `definite_col_h`. Content exceeding `N × definite_col_h`
    // overflows the last column (handled in the distribution loop, which
    // does not open a fresh batch on the definite-height path).
    let mut segment_col_heights: Vec<f32> = Vec::with_capacity(segments.len());
    for seg in &segments {
        if seg.lines.is_empty() {
            segment_col_heights.push(0.0);
            continue;
        }
        let total: f32 = seg.lines.iter().map(|l| l.height).sum();
        let target = (total / n as f32).max(0.0);
        let max_line = seg.lines.iter().map(|l| l.height).fold(0.0_f32, f32::max);
        let lines_per_col = ((target / max_line.max(1e-3)).ceil()).max(1.0);
        let balanced = (lines_per_col * max_line).max(target).max(0.0);
        let h = match definite_col_h {
            Some(dh) if fill_auto => dh,
            Some(dh) => balanced.min(dh).max(0.0),
            None => balanced,
        };
        segment_col_heights.push(h);
    }
    let column_height = segment_col_heights
        .iter()
        .copied()
        .fold(0.0_f32, f32::max)
        .max(1.0);

    let mut placements: BTreeMap<(BoxId, usize), LinePlacement> = BTreeMap::new();
    let mut spanners: Vec<SpannerPlacement> = Vec::new();
    let mut batch_idx: u32 = 0;
    let mut max_batches_seen: u32 = 1;
    // Running y-offset of the current batch's top edge in container
    // content-box space. Starts at 0; each spanner increments by
    // `segment_col_h + spanner.outer_height`.
    let mut batch_top_y: f32 = 0.0;
    // Issue 383 — set when the definite-height path stacked content past
    // the bottom of the last column (content exceeded `N × authored
    // height`). Surfaces an overflow diagnostic; never set on the
    // auto-height path.
    let mut overflow_past_height = false;

    for (seg_idx, seg) in segments.iter().enumerate() {
        let seg_col_h = segment_col_heights[seg_idx];
        let mut col_idx: u32 = 0;
        let mut col_y: f32 = 0.0;
        let seg_has_lines = !seg.lines.is_empty();
        // Issue 359 — painted fill of the CURRENT batch (max bottom
        // across its columns) and whether the segment overflowed into
        // additional batches. A page-spanning segment's LAST batch is
        // typically only partially filled; billing it a full
        // `seg_col_h` pushed the container's resolved bottom (and the
        // following sibling) up to a whole column-height past the last
        // painted line.
        let mut batch_fill: f32 = 0.0;
        let mut seg_overflowed = false;
        // Issue 305 — orphans/widows-forced column breaks for this segment.
        let ow_forced = orphan_widow_forced_breaks(&seg.lines, seg_col_h, n);
        for (li, line) in seg.lines.iter().enumerate() {
            let needs_break =
                (line.force_column_break || ow_forced[li]) && (col_idx > 0 || col_y > 0.0);
            if needs_break {
                if definite_col_h.is_some() && col_idx + 1 >= n {
                    // Issue 383 — definite height: the last column is
                    // full but there are no more columns. A forced
                    // break can't open a fresh band (the author's box
                    // is fixed); the content overflows the last column.
                    overflow_past_height = true;
                } else {
                    col_idx += 1;
                    col_y = 0.0;
                    if col_idx >= n {
                        col_idx = 0;
                        batch_idx += 1;
                        batch_top_y += column_height;
                        batch_fill = 0.0;
                        seg_overflowed = true;
                    }
                }
            }
            while col_y + line.height > seg_col_h + 1e-3 && col_y > 0.0 {
                if definite_col_h.is_some() && col_idx + 1 >= n {
                    // Issue 383 — definite height, last column full:
                    // keep stacking this (and every following) line in
                    // the last column past the authored bottom rather
                    // than cascading to a new vertical band / page. With
                    // `overflow: visible` this paints past the box edge
                    // (CSS Multi-column 1 §7 — spec-correct; the
                    // following sibling already sits at the authored
                    // height, so flow is not corrupted); with `overflow:
                    // hidden` the assembler's Issue 196 envelope clips
                    // it. Either way we emit a diagnostic.
                    overflow_past_height = true;
                    break;
                }
                col_idx += 1;
                col_y = 0.0;
                if col_idx >= n {
                    col_idx = 0;
                    batch_idx += 1;
                    batch_top_y += column_height;
                    batch_fill = 0.0;
                    seg_overflowed = true;
                }
            }
            let x_offset = (col_idx as f32) * (col_w + gap);
            let line_pre_off = batch_top_y - (batch_idx as f32) * column_height;
            placements.insert(
                (line.block_id, line.line_index),
                LinePlacement {
                    column_index: col_idx,
                    batch_index: batch_idx,
                    y_in_column: col_y,
                    x_offset,
                    column_width: col_w,
                    pre_spanner_offset: line_pre_off,
                },
            );
            col_y += line.height;
            batch_fill = batch_fill.max(col_y);
            max_batches_seen = max_batches_seen.max(batch_idx + 1);
        }

        // After the segment's lines (if any), the segment occupies
        // `seg_col_h` of vertical space. Empty segments contribute
        // nothing — `seg_col_h` is 0 for them.
        //
        // Issue 359 — when the segment OVERFLOWED into extra batches,
        // its last batch is only partially filled: bill the actual
        // painted fill (the deepest column's bottom) instead of a full
        // `seg_col_h`, so the container's resolved bottom hugs the
        // last painted line. Non-overflowing segments (every one-batch
        // container — the common case) keep `seg_col_h` verbatim and
        // stay byte-identical.
        let seg_extent = if seg_overflowed {
            batch_fill
        } else {
            seg_col_h
        };
        let seg_bottom_y = batch_top_y + seg_extent;

        if let Some(sp) = seg.spanner {
            // Issue 248 — reserve `margin-top` above the spanner's
            // paint rect and `margin-bottom` below it. Pre-fix,
            // `y_in_container` sat flush at `seg_bottom_y` and
            // `batch_top_y` advanced by `sp.height` only — both
            // margins were swallowed, so the next batch overlapped
            // the spanner when the author declared any vertical
            // margin (e.g. usenix `section.lead { margin: 2em 0 }`).
            spanners.push(SpannerPlacement {
                box_id: sp.box_id,
                y_in_container: seg_bottom_y + sp.margin_top,
                outer_width: block_width,
                outer_height: sp.height,
            });
            // Advance to the next batch ONLY if the just-ended
            // segment had lines (filled at least part of a column).
            // Empty-line segments don't consume a batch slot — the
            // spanner just bumps `batch_top_y` by its height and
            // the next segment continues from the spanner's bottom
            // edge in the same batch index.
            if seg_has_lines {
                batch_idx += 1;
            }
            batch_top_y = seg_bottom_y + sp.margin_top + sp.height + sp.margin_bottom;
            max_batches_seen = max_batches_seen.max(batch_idx + 1);
        } else {
            batch_top_y = seg_bottom_y;
        }
    }

    let resolved_height = batch_top_y;

    Some(ColumnLayout {
        container: id,
        column_count: n,
        column_width: col_w,
        column_gap: gap,
        column_height,
        resolved_height,
        placements,
        inline_overrides,
        spanners,
        overflow_past_height,
    })
}

/// Issue 153 — re-run the column splitter against an updated set of
/// `inline_overrides`. After the per-line K-P re-shape (driven by the
/// page assembler when an in-column float intrudes into one of the
/// container's columns), the affected descendant's line count and
/// per-line heights may have shifted; the column placements computed
/// during the original [`compute_column_layouts`] pass become stale.
/// This helper rebuilds `placements` + `resolved_height` from the new
/// `inline_overrides` map while keeping column geometry
/// (`column_width`, `column_gap`, `column_height`, `container`,
/// `column_count`) intact.
///
/// Determinism: the same `(arena, container_id, inline_overrides)`
/// triple produces the same line order and placement map; the splitter
/// reads children in arena order and `BTreeMap` iteration is
/// deterministic.
pub fn redistribute_lines(arena: &BoxArena, tree: &LayoutTree, layout: &mut ColumnLayout) {
    let mut items: Vec<CollectedItem> = Vec::new();
    collect_lines(
        arena,
        layout.container,
        &layout.inline_overrides,
        tree,
        true,
        &mut items,
    );
    // Issue 356 — same keep-with-next marking as the primary pass in
    // `try_layout_container`, so a float-driven redistribution keeps
    // headings with their bodies too.
    mark_keep_with_next(arena, &mut items);

    layout.placements.clear();
    layout.spanners.clear();
    if items.is_empty() {
        layout.resolved_height = 0.0;
        return;
    }
    let n = layout.column_count.max(1);
    let col_w = layout.column_width.max(0.0);
    let gap = layout.column_gap.max(0.0);
    let block_width = tree
        .boxes
        .get(&layout.container)
        .map(|r| r.w)
        .unwrap_or(col_w * n as f32 + gap * (n.saturating_sub(1) as f32));

    // Issue 383 — mirror the primary pass's definite-height handling so
    // a float-driven redistribution of an authored-height container
    // keeps the same authored column band (rather than reverting to the
    // balanced height). `None` for `height: auto` — byte-identical.
    let style = arena.get(layout.container).style();
    let definite_col_h: Option<f32> = if matches!(style.height, SizeValue::Auto) {
        None
    } else {
        tree.boxes.get(&layout.container).map(|r| {
            let pad = tree.used_padding(layout.container, style);
            (r.h - pad.top - pad.bottom - style.border.top.width - style.border.bottom.width)
                .max(0.0)
        })
    };
    let fill_auto = matches!(style.column_fill, ColumnFillValue::Auto);

    // Issue 195 part C — segment-based balanced distribution; mirror
    // `try_layout_container`'s logic.
    let segments = segment_items_by_spanners(&items);
    let mut segment_col_heights: Vec<f32> = Vec::with_capacity(segments.len());
    for seg in &segments {
        if seg.lines.is_empty() {
            segment_col_heights.push(0.0);
            continue;
        }
        let total: f32 = seg.lines.iter().map(|l| l.height).sum();
        let target = (total / n as f32).max(0.0);
        let max_line = seg.lines.iter().map(|l| l.height).fold(0.0_f32, f32::max);
        let lines_per_col = ((target / max_line.max(1e-3)).ceil()).max(1.0);
        let balanced = (lines_per_col * max_line).max(target).max(0.0);
        let h = match definite_col_h {
            Some(dh) if fill_auto => dh,
            Some(dh) => balanced.min(dh).max(0.0),
            None => balanced,
        };
        segment_col_heights.push(h);
    }
    let column_height = segment_col_heights
        .iter()
        .copied()
        .fold(0.0_f32, f32::max)
        .max(1.0);

    let mut batch_idx: u32 = 0;
    let mut max_batches_seen: u32 = 1;
    let mut batch_top_y: f32 = 0.0;
    let mut overflow_past_height = false;

    for (seg_idx, seg) in segments.iter().enumerate() {
        let seg_col_h = segment_col_heights[seg_idx];
        let mut col_idx: u32 = 0;
        let mut col_y: f32 = 0.0;
        let seg_has_lines = !seg.lines.is_empty();
        // Issue 359 — mirror the primary pass's partial-last-batch
        // tracking (see `try_layout_container`).
        let mut batch_fill: f32 = 0.0;
        let mut seg_overflowed = false;
        // Issue 305 — orphans/widows-forced column breaks for this segment.
        let ow_forced = orphan_widow_forced_breaks(&seg.lines, seg_col_h, n);
        for (li, line) in seg.lines.iter().enumerate() {
            let needs_break =
                (line.force_column_break || ow_forced[li]) && (col_idx > 0 || col_y > 0.0);
            if needs_break {
                if definite_col_h.is_some() && col_idx + 1 >= n {
                    overflow_past_height = true;
                } else {
                    col_idx += 1;
                    col_y = 0.0;
                    if col_idx >= n {
                        col_idx = 0;
                        batch_idx += 1;
                        batch_top_y += column_height;
                        batch_fill = 0.0;
                        seg_overflowed = true;
                    }
                }
            }
            while col_y + line.height > seg_col_h + 1e-3 && col_y > 0.0 {
                if definite_col_h.is_some() && col_idx + 1 >= n {
                    overflow_past_height = true;
                    break;
                }
                col_idx += 1;
                col_y = 0.0;
                if col_idx >= n {
                    col_idx = 0;
                    batch_idx += 1;
                    batch_top_y += column_height;
                    batch_fill = 0.0;
                    seg_overflowed = true;
                }
            }
            let x_offset = (col_idx as f32) * (col_w + gap);
            let pre_off = batch_top_y - (batch_idx as f32) * column_height;
            layout.placements.insert(
                (line.block_id, line.line_index),
                LinePlacement {
                    column_index: col_idx,
                    batch_index: batch_idx,
                    y_in_column: col_y,
                    x_offset,
                    column_width: col_w,
                    pre_spanner_offset: pre_off,
                },
            );
            col_y += line.height;
            batch_fill = batch_fill.max(col_y);
            max_batches_seen = max_batches_seen.max(batch_idx + 1);
        }
        // Issue 359 — partial last batch bills its painted fill (see
        // the primary pass).
        let seg_extent = if seg_overflowed {
            batch_fill
        } else {
            seg_col_h
        };
        let seg_bottom_y = batch_top_y + seg_extent;
        if let Some(sp) = seg.spanner {
            // Issue 248 — same margin-aware placement as the primary
            // emit at the top of `try_layout_container`.
            layout.spanners.push(SpannerPlacement {
                box_id: sp.box_id,
                y_in_container: seg_bottom_y + sp.margin_top,
                outer_width: block_width,
                outer_height: sp.height,
            });
            if seg_has_lines {
                batch_idx += 1;
            }
            batch_top_y = seg_bottom_y + sp.margin_top + sp.height + sp.margin_bottom;
            max_batches_seen = max_batches_seen.max(batch_idx + 1);
        } else {
            batch_top_y = seg_bottom_y;
        }
    }

    layout.column_height = column_height;
    layout.resolved_height = batch_top_y;
    layout.overflow_past_height = overflow_past_height;
}

/// Issue 359 — feed the balanced (column-compacted) container height
/// back into the block-flow strip.
///
/// The taffy pass laid out every multi-column container as one tall
/// SINGLE-COLUMN strip (its `rect.h` is the un-compacted page-width
/// stack of its children), while the splitter's [`ColumnLayout::
/// resolved_height`] is the height the columns actually PAINT
/// (`batches × column_height` plus spanner bands). Every sibling
/// after a page-spanning container therefore inherited a flow
/// position derived from the N×-too-tall strip — the audit probe's
/// three fully blank pages between the container's last painted
/// column and the `after` sibling.
///
/// This post-pass pins each container's `rect.h` to the balanced
/// height computed by the SAME splitter run the paint pass consumes
/// (no approximation — `layouts` is the output of
/// [`compute_column_layouts`], orphan/widow/keep forced breaks and
/// `column-span` bands included) and re-stacks the flow below it:
/// every in-flow sibling AFTER the container (transitively, up the
/// ancestor chain) shifts by `delta = balanced − taffy_h`, and every
/// `height: auto` ancestor grows/shrinks by the same delta — exactly
/// the additive flex-column model the taffy bridge guarantees, so the
/// result is what taffy itself would have produced had the container
/// been a pre-sized leaf (the `table_sizes` pattern), without
/// re-running taffy or perturbing any box at or above the container
/// (bytes before/inside the container are untouched).
///
/// A container is skipped (taffy height kept verbatim) when:
///   * its CSS `height` is authored (non-`auto`) — the author's box
///     wins and overflow columns overflow it (CSS Multi-column 1 §7);
///   * its subtree carries in-flow block-level content the column
///     model does not re-route (a non-spanner `Box::Image` / `Box::
///     Svg` / table wrapper / inline-block, or a block with an
///     authored height): those paint at their taffy strip positions,
///     so the strip height must keep reserving their space;
///   * the delta is within f32 noise (`≤ 1e-3` pt) — every
///     no-multicol document and every container whose balanced height
///     happens to match taffy's stays byte-identical.
///
/// Determinism: `layouts` is in document order, the walks consume
/// arena `Vec`s in stored order, and the shift is a single `f32` add
/// per affected rect — byte-equal input ⇒ byte-equal `LayoutTree`.
pub fn apply_balanced_container_heights(
    arena: &BoxArena,
    tree: &mut LayoutTree,
    layouts: &[ColumnLayout],
) {
    if layouts.is_empty() {
        return;
    }
    for cl in layouts {
        let style = arena.get(cl.container).style();
        if !matches!(style.height, SizeValue::Auto) {
            continue;
        }
        if has_unmodelled_block_descendants(arena, cl.container) {
            continue;
        }
        let Some(rect) = tree.boxes.get(&cl.container).copied() else {
            continue;
        };
        // `resolved_height` is the container's CONTENT-box extent; the
        // strip rect is the border box, so fold the used padding +
        // border back in (Issue 357 percent padding reads through the
        // taffy-resolved values).
        let pad = tree.used_padding(cl.container, style);
        let pin = cl.resolved_height
            + pad.top
            + pad.bottom
            + style.border.top.width
            + style.border.bottom.width;
        let delta = pin - rect.h;
        if delta.abs() <= 1e-3 {
            continue;
        }
        if let Some(r) = tree.boxes.get_mut(&cl.container) {
            r.h = pin;
        }
        // Climb the ancestor chain: shift every later in-flow sibling
        // subtree by `delta` and grow each auto-height ancestor by the
        // same amount. An authored-height ancestor absorbs the change
        // (its own box doesn't resize, so nothing outside it moves).
        let mut child = cl.container;
        while let Some(parent) = arena.parent(child) {
            if let Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } = arena.get(parent)
            {
                let mut after = false;
                for &c in children {
                    if c == child {
                        after = true;
                        continue;
                    }
                    if !after {
                        continue;
                    }
                    // Out-of-flow siblings keep their anchored
                    // positions (CSS 2.1 §9.6 — abs boxes don't move
                    // with normal-flow re-stacking).
                    let cs = arena.get(c).style();
                    if matches!(cs.position, PositionValue::Absolute | PositionValue::Fixed) {
                        continue;
                    }
                    shift_subtree_y(arena, tree, c, delta);
                }
            }
            let parent_style = arena.get(parent).style();
            let parent_auto = matches!(parent_style.height, SizeValue::Auto);
            if parent_auto {
                if let Some(r) = tree.boxes.get_mut(&parent) {
                    r.h += delta;
                }
            } else {
                break;
            }
            if parent == arena.root {
                break;
            }
            child = parent;
        }
    }
}

/// Issue 359 — `true` when the container's subtree carries in-flow
/// block-level content the column model does NOT re-route, i.e.
/// content that paints at its taffy strip position rather than via a
/// [`LinePlacement`] / [`SpannerPlacement`]:
///
///   * a non-spanner replaced element (`Box::Image` / `Box::Svg`),
///     table wrapper or inline-block reached as a block-level
///     descendant;
///   * a `Box::Block` with an authored (non-`auto`) height — its strip
///     extent exceeds its collected line extent.
///
/// Out-of-flow subtrees are exempt: `column-span: all` spanners ARE
/// modelled (they ride [`ColumnLayout::spanners`]), float subtrees
/// paint rigidly at the float-placement delta, and abs/fixed boxes are
/// anchored out of flow.
fn has_unmodelled_block_descendants(arena: &BoxArena, container: BoxId) -> bool {
    fn walk(arena: &BoxArena, id: BoxId, is_root: bool) -> bool {
        if !is_root {
            let style = arena.get(id).style();
            if matches!(
                style.position,
                PositionValue::Absolute | PositionValue::Fixed
            ) {
                return false;
            }
            if !matches!(style.float, FloatValue::None_) {
                return false;
            }
            if matches!(style.column_span, ColumnSpanValue::All) {
                return false;
            }
            match arena.get(id) {
                Box::Image { .. }
                | Box::Svg { .. }
                | Box::Table { .. }
                | Box::InlineBlock { .. } => return true,
                Box::Block { .. } if !matches!(style.height, SizeValue::Auto) => return true,
                _ => {}
            }
        }
        if let Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::Flex { children, .. } = arena.get(id)
        {
            for &c in children {
                if walk(arena, c, false) {
                    return true;
                }
            }
        }
        false
    }
    walk(arena, container, true)
}

/// Issue 359 — shift `id`'s whole laid-out subtree down (or up) by
/// `delta` points. Boxes without a strip rect (inline / text leaves)
/// are skipped; their geometry rides the nearest block ancestor.
fn shift_subtree_y(arena: &BoxArena, tree: &mut LayoutTree, id: BoxId, delta: f32) {
    if let Some(r) = tree.boxes.get_mut(&id) {
        r.y += delta;
    }
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::InlineBlock { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            shift_subtree_y(arena, tree, c, delta);
        }
    }
}

/// Walk the multi-column container's descendants and, for each
/// inline-bearing block, populate `out` with an [`InlineLayout`]
/// re-shaped at the column width. The measurer's cache keeps this
/// cheap on repeat calls.
fn collect_inline_overrides(
    arena: &BoxArena,
    id: BoxId,
    column_width: f32,
    is_root: bool,
    measurer: &mut EngineInlineMeasurer<'_>,
    out: &mut BTreeMap<BoxId, InlineOverride>,
) {
    // Issue 191 — `column-span: all` descendants don't shape against
    // the column width; they paint at the container's full content
    // width, so the standard inline measurer's page-width cache is
    // the right entry to use at emit time. Skip the subtree.
    if !is_root && matches!(arena.get(id).style().column_span, ColumnSpanValue::All) {
        return;
    }

    // The container itself only carries inline lines if its children
    // are all inline / text (the inline-only case). The standard block
    // walker uses `classify_block_children`; here we replicate the
    // simpler `has any text/inline child` test because the multi-
    // column container may hold block children that themselves carry
    // inline content.
    if has_inline_text_children(arena, id) {
        // Force the measurer to (cache-)compute the layout at the
        // column width. The standard measurer caches by `(BoxId,
        // width.to_bits())` so re-shaping at a new width does not
        // disturb the page-width entry.
        let _ = measurer.measure_inline_height_for(id, column_width);
        if let Some(layout) = measurer.cached(id, column_width) {
            out.insert(id, layout.clone());
        }
    }
    // Recurse, suppressing the container's own emission when we're at
    // the root — `is_root` is only meaningful in that we still
    // recurse, but the root has been handled above.
    let _ = is_root;
    if let Box::Block { children, .. } | Box::Inline { children, .. } | Box::Flex { children, .. } =
        arena.get(id)
    {
        for &c in children {
            collect_inline_overrides(arena, c, column_width, false, measurer, out);
        }
    }
}

fn has_inline_text_children(arena: &BoxArena, id: BoxId) -> bool {
    let children = match arena.get(id) {
        Box::Block { children, .. } | Box::Inline { children, .. } | Box::Flex { children, .. } => {
            children
        }
        _ => return false,
    };
    if children.is_empty() {
        return false;
    }
    // Only blocks whose children are *all* inline / text get the
    // inline measurer's output (the standard `classify_block_children`
    // distinction). A block with mixed children would have its inline
    // runs already wrapped in anonymous blocks by `wrap_inline_runs`,
    // so checking the immediate children is sufficient.
    children
        .iter()
        .all(|c| matches!(arena.get(*c), Box::Inline { .. } | Box::Text { .. }))
}

/// Depth-first walk that pushes every inline-bearing block's lines into
/// `out` in document order. `is_root` flags the multi-column container
/// itself — we walk *into* its children regardless of their `display`,
/// because the inline lines of the container's descendants are what
/// the splitter is feeding columns. `force_column_break` is recorded
/// on the *first* line of any descendant block whose `break-before` is
/// `Column`.
///
/// `inline_overrides` carries the column-width-shaped
/// [`InlineLayout`]s — the splitter reads line counts and heights
/// from this map, not from the page-width-shaped measurer cache.
///
/// Issue 191 — when a descendant block (or replaced element) has
/// `column-span: all`, we DON'T recurse into its subtree for line
/// collection. Instead we emit a [`CollectedItem::Spanner`] entry
/// carrying the spanner's box id and taffy-computed height; the
/// distribution pass treats it as a forced batch break and the page
/// assembler relocates its paint position via [`ColumnLayout::-
/// spanners`].
fn collect_lines(
    arena: &BoxArena,
    id: BoxId,
    inline_overrides: &BTreeMap<BoxId, InlineOverride>,
    tree: &LayoutTree,
    is_root: bool,
    out: &mut Vec<CollectedItem>,
) {
    if !is_root && matches!(arena.get(id).style().column_span, ColumnSpanValue::All) {
        // Issue 191 — spanner: skip the subtree, record height
        // from the taffy rect (taffy laid the box out at its
        // natural in-flow size; we'll move it between batches at
        // emit time). Issue 248 — also capture `margin-top` /
        // `margin-bottom` so the placement pass can reserve the
        // vertical space the spanner's margins demand (the taffy
        // rect carries border-box height only).
        let height = tree.boxes.get(&id).map(|r| r.h).unwrap_or(0.0);
        let style = arena.get(id).style();
        // Issue 357 — percent spanner margins read through the used
        // (taffy-resolved) values.
        let margin = tree.used_margin(id, style);
        let margin_top = margin.top.max(0.0);
        let margin_bottom = margin.bottom.max(0.0);
        out.push(CollectedItem::Spanner {
            box_id: id,
            height,
            margin_top,
            margin_bottom,
        });
        return;
    }

    let force_column_break_next = if !is_root {
        matches!(arena.get(id).style().break_before, BreakValue::Column)
    } else {
        false
    };

    if let Some(inline) = inline_overrides.get(&id) {
        let style = arena.get(id).style();
        let orphans = style.orphans.max(1);
        let widows = style.widows.max(1);
        let break_inside_avoid = matches!(style.break_inside, BreakValue::Avoid);
        let block_line_count = inline.line_fragments.len();
        for (i, line) in inline.line_fragments.iter().enumerate() {
            // Line height: distance to the next line's top; for the
            // last line, fall back to the whole paragraph height minus
            // this line's top.
            let height = if i + 1 < inline.line_fragments.len() {
                inline.line_fragments[i + 1].y_top - line.y_top
            } else {
                inline.total_height_pt - line.y_top
            };
            out.push(CollectedItem::Line(CollectedLine {
                block_id: id,
                line_index: i,
                height: height.max(0.0),
                force_column_break: i == 0 && force_column_break_next,
                block_line_count,
                orphans,
                widows,
                break_inside_avoid,
                // Issue 356 — set by `mark_keep_with_next` once the
                // whole document-order item list exists (the flag
                // depends on the FOLLOWING block, which this walk
                // hasn't visited yet).
                keep_with_next: false,
            }));
        }
    }

    if let Box::Block { children, .. } | Box::Inline { children, .. } | Box::Flex { children, .. } =
        arena.get(id)
    {
        for &c in children {
            collect_lines(arena, c, inline_overrides, tree, false, out);
        }
    }
}

/// Issue 356 — post-pass over the collected document-order `items`:
/// set [`CollectedLine::keep_with_next`] on every line that is the
/// LAST line of its block when a column break between it and the
/// following block's first line must be avoided
/// ([`keep_with_next_between`] — the same predicate the Issue 315
/// page-level keep set uses, so the two frames can't diverge).
///
/// The flag is NOT set when the following item is a spanner (the
/// spanner closes the column batch regardless) or when the following
/// line carries an explicit `break-before: column` (a forced break
/// overrides an avoid, CSS Fragmentation 3 §5.1). Documents without
/// any `break-after/before: avoid` across a block boundary leave
/// every flag `false` — the splitter's behaviour (and every existing
/// fixture) is then byte-identical.
fn mark_keep_with_next(arena: &BoxArena, items: &mut [CollectedItem]) {
    for i in 0..items.len() {
        let Some(&CollectedItem::Line(next)) = items.get(i + 1) else {
            continue;
        };
        let CollectedItem::Line(cur) = &mut items[i] else {
            continue;
        };
        if cur.block_id == next.block_id || next.force_column_break {
            continue;
        }
        // `cur` is the last line of its block (lines of one block are
        // contiguous in document order).
        let cur_style = arena.get(cur.block_id).style();
        let next_style = arena.get(next.block_id).style();
        if keep_with_next_between(cur_style, next_style) {
            cur.keep_with_next = true;
        }
    }
}

#[cfg(test)]
mod issue_316_column_avoid_tests {
    use super::{orphan_widow_forced_breaks, CollectedLine};
    use otisk_box_tree::tree::BoxId;

    /// Build `count` identical lines of unit height for `block`, with a
    /// given `break-inside: avoid` flag and orphans/widows = 1 (so the
    /// orphans/widows pass never fires and we isolate the Issue 316
    /// keep-together path).
    fn block_lines(block: u32, count: usize, avoid: bool) -> Vec<CollectedLine> {
        (0..count)
            .map(|i| CollectedLine {
                block_id: BoxId(block),
                line_index: i,
                height: 10.0,
                force_column_break: false,
                block_line_count: count,
                orphans: 1,
                widows: 1,
                break_inside_avoid: avoid,
                keep_with_next: false,
            })
            .collect()
    }

    /// A `break-inside: avoid` block whose head lands partway down a
    /// column and whose tail would overflow is forced WHOLE into the
    /// next column. Column 0 carries 4 unit-lines of block 1 (filling to
    /// y=40 of a 50pt column); block 2 is a 3-line avoid block (height
    /// 30) that would naturally split (1 line in col 0, 2 in col 1). The
    /// keep-together pass forces a break before block 2's first line so
    /// all three lines move to column 1.
    #[test]
    fn avoid_block_fitting_a_column_is_kept_whole() {
        let mut lines = block_lines(1, 4, false);
        lines.extend(block_lines(2, 3, true));
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        // Column height 50pt: block 1 (40pt) + block 2's first line
        // (10pt) just fits col 0 at 50pt, the 2nd/3rd lines overflow.
        let forced = orphan_widow_forced_breaks(&refs, 50.0, 2);
        // The break is forced before block 2's head — index 4.
        assert!(
            forced[4],
            "break-inside:avoid block forced whole into next column (break before its head)"
        );
        // No spurious break inside block 1.
        assert!(forced[..4].iter().all(|&f| !f));
    }

    /// Control: the SAME geometry without `break-inside: avoid` (and
    /// orphans/widows = 1) forces NO break — the block splits naturally
    /// across the column boundary. This pins the byte-identical
    /// pre-Issue-316 behaviour.
    #[test]
    fn non_avoid_block_splits_across_columns() {
        let mut lines = block_lines(1, 4, false);
        lines.extend(block_lines(2, 3, false));
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 50.0, 2);
        assert!(
            forced.iter().all(|&f| !f),
            "without break-inside:avoid (orphans/widows=1) the block splits naturally"
        );
    }

    /// A `break-inside: avoid` block TALLER than a single column cannot
    /// be kept whole — it splits as a last resort. Block 2 is 8 unit-
    /// lines (80pt) in a 50pt column; forcing its head forward would
    /// just straddle again, so no keep-together break is forced (the
    /// fixed-point loop terminates — no infinite forcing).
    #[test]
    fn avoid_block_taller_than_column_splits_last_resort() {
        let lines = block_lines(2, 8, true);
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 50.0, 2);
        // First line at a column top — block taller than the column —
        // no head-forcing (would loop / pointless).
        assert!(
            forced.iter().all(|&f| !f),
            "avoid block taller than a column is not force-kept (splits last resort, no loop)"
        );
    }
}

#[cfg(test)]
mod issue_356_column_keep_with_next_tests {
    use super::{keep_with_next_between, orphan_widow_forced_breaks, CollectedLine};
    use otisk_box_tree::tree::BoxId;
    use otisk_style::css::property::BreakValue;
    use otisk_style::ComputedStyle;

    /// Build `count` unit-height (10pt) lines for `block`; `keep_last`
    /// marks the block's LAST line keep-with-next (the heading case —
    /// `break-after: avoid` on the block or `break-before: avoid` on
    /// the follower). Orphans/widows = 1 and no `break-inside: avoid`,
    /// so the Issue 305/316 paths stay quiet and the keep machinery is
    /// isolated.
    fn block_lines(block: u32, count: usize, keep_last: bool) -> Vec<CollectedLine> {
        (0..count)
            .map(|i| CollectedLine {
                block_id: BoxId(block),
                line_index: i,
                height: 10.0,
                force_column_break: false,
                block_line_count: count,
                orphans: 1,
                widows: 1,
                break_inside_avoid: false,
                keep_with_next: keep_last && i + 1 == count,
            })
            .collect()
    }

    /// Probe 3f (Prince 15.4 parity audit): 5 body lines + a 1-line
    /// keep-marked heading + 6 body lines in 2 columns of 60pt (6 unit
    /// lines each). The natural fill strands the heading as column 0's
    /// LAST line with its body atop column 1; the keep pass must force
    /// the break BEFORE the heading (index 5) so heading + first body
    /// line travel into column 1 together.
    #[test]
    fn probe_3f_heading_forced_atop_next_column() {
        let mut lines = block_lines(1, 5, false);
        lines.extend(block_lines(2, 1, true)); // heading
        lines.extend(block_lines(3, 6, false)); // body
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced[5],
            "keep-with-next heading at the column bottom is forced into the next column"
        );
        let others: Vec<usize> = forced
            .iter()
            .enumerate()
            .filter(|&(i, &f)| f && i != 5)
            .map(|(i, _)| i)
            .collect();
        assert!(others.is_empty(), "no other forced breaks: {others:?}");
    }

    /// Control: the SAME geometry without the keep mark forces NO
    /// break — the heading strands exactly as before Issue 356. This
    /// pins the byte-identical baseline for documents without
    /// keep-marked lines at column bottoms.
    #[test]
    fn probe_3f_without_keep_mark_is_unchanged() {
        let mut lines = block_lines(1, 5, false);
        lines.extend(block_lines(2, 1, false));
        lines.extend(block_lines(3, 6, false));
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced.iter().all(|&f| !f),
            "without keep marks the natural fill is untouched"
        );
    }

    /// Chained keeps: `h3` + `h4` + body. Both headings are 1-line
    /// keep-marked blocks; the natural break falls between the `h4`
    /// and the body, and the WHOLE chain (h3 at index 4, h4 at index
    /// 5) must hop into the next column — the forced break lands
    /// before the CHAIN HEAD (index 4), not just before the h4.
    #[test]
    fn chained_h3_h4_keep_moves_both_headings() {
        let mut lines = block_lines(1, 4, false);
        lines.extend(block_lines(2, 1, true)); // h3 — keeps with h4
        lines.extend(block_lines(3, 1, true)); // h4 — keeps with body
        lines.extend(block_lines(4, 6, false)); // body
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced[4],
            "the break is forced before the keep chain's head (the h3)"
        );
        let others: Vec<usize> = forced
            .iter()
            .enumerate()
            .filter(|&(i, &f)| f && i != 4)
            .map(|(i, _)| i)
            .collect();
        assert!(others.is_empty(), "no other forced breaks: {others:?}");
    }

    /// Anti-stall: a keep chain that already sits at its column TOP
    /// cannot move (mirror of the page-level "already at a fresh page
    /// top" guard in `issue_315_heading_taller_than_page_does_not_loop`).
    /// A 6-line keep-marked heading block exactly fills column 0
    /// (60pt); its body fills column 1. The keep violation at the
    /// column boundary is real, but the chain head == column start, so
    /// no break is forced — the pass terminates with the natural fill.
    #[test]
    fn keep_chain_at_column_top_is_not_bounced() {
        let mut lines = block_lines(1, 6, true); // heading fills col 0
        lines.extend(block_lines(2, 6, false)); // body fills col 1
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced.iter().all(|&f| !f),
            "a keep chain already at its column top stays put (no loop, no force)"
        );
    }

    /// Anti-stall: a keep-marked heading TALLER than a column splits
    /// across columns like any over-tall block (the keep boundary
    /// never becomes a column break — the heading's own natural split
    /// handles it) and the pass terminates without forcing anything.
    #[test]
    fn keep_heading_taller_than_column_splits_and_terminates() {
        let mut lines = block_lines(1, 8, true); // 80pt heading, 60pt column
        lines.extend(block_lines(2, 4, false));
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced.iter().all(|&f| !f),
            "an over-tall keep-marked heading splits naturally (no force, no loop)"
        );
    }

    /// Issue 305 interplay: when the orphans clamp forces the body's
    /// head into the next column, a keep-marked heading directly above
    /// it must travel along (the forced-break target hops back over
    /// the keep chain). Heading at index 4; body of 6 lines with
    /// `orphans: 2` — the natural fill leaves only ONE body line in
    /// column 0 (illegal), so pre-356 the body head alone was forced,
    /// stranding the heading.
    #[test]
    fn orphan_forced_break_carries_keep_heading_along() {
        let mut lines = block_lines(1, 4, false);
        lines.extend(block_lines(2, 1, true)); // heading
        let mut body = block_lines(3, 6, false);
        for l in &mut body {
            l.orphans = 2;
        }
        lines.extend(body);
        let refs: Vec<&CollectedLine> = lines.iter().collect();
        // 60pt columns: col 0 naturally takes 4 filler + heading + 1
        // body line — the body split (1 before / 5 after) violates
        // orphans=2, so the body head (index 5) is forced; the hop
        // moves the target back to the heading (index 4). Column 1
        // then carries heading + 5 body lines (a legal 5/1 split with
        // widows=1) and no break separates heading from body.
        let forced = orphan_widow_forced_breaks(&refs, 60.0, 2);
        assert!(
            forced[4],
            "orphan-driven forced break hops back over the keep-marked heading"
        );
        assert!(
            !forced[5],
            "the body head itself travels with the heading (no separate break)"
        );
    }

    /// The shared predicate matches the Issue 315 page-frame
    /// semantics: `break-after: avoid` on the previous block OR
    /// `break-before: avoid` on the next block.
    #[test]
    fn keep_predicate_matches_page_frame_semantics() {
        let neutral = ComputedStyle::default();
        assert!(!keep_with_next_between(&neutral, &neutral));
        let after_avoid = ComputedStyle {
            break_after: BreakValue::Avoid,
            ..Default::default()
        };
        assert!(keep_with_next_between(&after_avoid, &neutral));
        let before_avoid = ComputedStyle {
            break_before: BreakValue::Avoid,
            ..Default::default()
        };
        assert!(keep_with_next_between(&neutral, &before_avoid));
    }
}
