//! GH #174: the measurements behind the layout report.
//!
//! A [`LayoutProbe`] rides along the page flow
//! ([`crate::assemble::layout_document_probed`]) and records, for the boxes
//! a caller asked about and their descendants, the geometry the flow
//! actually used: each box's border box in the flowed content strip, and
//! each line it set. Nothing is recomputed: the probe is written from the
//! same values the paint path pushes fragments with, at the same sites, so
//! the report and the PDF cannot disagree about where a box went.
//!
//! [`LayoutProbe::resolve`] then turns the strip-space record into page
//! space for a finished [`Document`]: it slices boxes across the pages they
//! span, applies the per-page shift `apply_per_page_geometry` gave each
//! page, and derives overflow and clipping. The engine reports facts; it
//! does not judge them (no limits, no grids).
//!
//! Recording is opt-in: the ordinary render passes no probe, and every
//! probe site is behind an `Option`, so a render without a report is
//! unchanged.

use crate::assemble::grid::BaselineGrid;
use crate::document::Document;
use otisk_box_tree::tree::{Box, BoxArena, BoxId, TableKind};
use otisk_geom::Margins;
use std::collections::{BTreeMap, BTreeSet};

/// A rectangle in points: `x`/`y` are the top-left corner in page space
/// (origin at the page's top-left, y down, as in CSS).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct LayoutRect {
    /// Left edge, points from the page's left edge.
    pub x: f32,
    /// Top edge, points from the page's top edge.
    pub y: f32,
    /// Width in points.
    pub width: f32,
    /// Height in points.
    pub height: f32,
}

impl LayoutRect {
    /// A rectangle from its top-left corner and size.
    #[must_use]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The part of an element's box on one page.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct BoxFragment {
    /// 0-based index of the page, into the report's page list.
    pub page: usize,
    /// The border box's part on this page.
    pub border_box: LayoutRect,
    /// The content box's part on this page, or `None` when the content
    /// box does not reach this page (a fragment of padding or border
    /// only).
    pub content_box: Option<LayoutRect>,
}

/// One line the element set.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LineBox {
    /// 0-based index of the page the line is on.
    pub page: usize,
    /// The line box: from the line's start to the right edge of the
    /// content box (or column) it was set in, and from the line's top to
    /// the next line's top.
    pub rect: LayoutRect,
    /// The y of the line's alphabetic baseline on the page.
    pub baseline: f32,
}

/// How far an element's content reaches past its content box, in points.
/// `0.0` on a side means the content fits on that side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Overflow {
    /// Past the content box's bottom edge.
    pub bottom: f32,
    /// Past the content box's right edge.
    pub right: f32,
}

/// Why a measurement is incomplete or unsupported.
///
/// [`LayoutReason::code`] is the stable spelling the JSON report uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LayoutReason {
    /// The element is inside a multi-column container. Its lines are
    /// routed into columns and reported, but its box rectangles are the
    /// single-column layout's, not the balanced columns'.
    InMulticol,
    /// The element or an ancestor has a `transform`. Rectangles are the
    /// untransformed layout boxes; the engine does not estimate the
    /// transformed ones.
    Transformed,
    /// The element is in a vertical writing mode, whose subtree is
    /// painted rotated. Rectangles are the unrotated layout boxes.
    VerticalWriting,
    /// The element is a table, a table part or inside a table. Table
    /// content is painted by a separate pass the report does not measure
    /// yet: a table's own box is reported, what is inside it is not.
    InTable,
    /// The element is inline-level (`<span>`, an inline-block). Its text
    /// is set in the lines of its block container; report that
    /// container's id instead.
    InlineLevel,
    /// The element is moved out of the body flow (a footnote, a running
    /// element, an endnote).
    MovedOutOfFlow,
    /// Some of the element lies past the document's page limit and was
    /// dropped.
    PageLimit,
    /// The engine set no box for the element (`display: contents`, an
    /// image that failed to load).
    NoBox,
}

impl LayoutReason {
    /// The stable code the JSON report writes for this reason.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::InMulticol => "IN_MULTICOL",
            Self::Transformed => "TRANSFORMED",
            Self::VerticalWriting => "VERTICAL_WRITING",
            Self::InTable => "IN_TABLE",
            Self::InlineLevel => "INLINE_LEVEL",
            Self::MovedOutOfFlow => "MOVED_OUT_OF_FLOW",
            Self::PageLimit => "PAGE_LIMIT",
            Self::NoBox => "NO_BOX",
        }
    }
}

/// What the probe measured for one requested box, in page space. The
/// engine's report (`otisk::LayoutReport`) is the contract; this is its
/// plumbing.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct MeasuredBox {
    /// Why some facts are missing; empty when the measurement is complete.
    pub reasons: Vec<LayoutReason>,
    /// The nearest requested ancestor, if any.
    pub parent: Option<BoxId>,
    /// One per page the box spans, in page order.
    pub fragments: Vec<BoxFragment>,
    /// Every line set inside the box (its own and its descendants'), in
    /// document order.
    pub lines: Vec<LineBox>,
    /// How far the content reaches past the content box.
    pub overflow: Overflow,
    /// Some content is not visible: cut by an `overflow: hidden` box (the
    /// element itself or an ancestor), past the page edge, or on no page at
    /// all (past the end of the document).
    pub clipped: bool,
    /// The engine shortened the text. otisk does not shorten text today
    /// (`text-overflow` and `line-clamp` are not applied), so this is
    /// always `false`; the field is there so the schema need not change
    /// when it does.
    pub truncated: bool,
}

/// A rectangle in the flowed content strip: `x0`/`x1` in page x (the left
/// margin already added), `top`/`bottom` in strip y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StripRect {
    pub(crate) x0: f32,
    pub(crate) x1: f32,
    pub(crate) top: f32,
    pub(crate) bottom: f32,
}

impl StripRect {
    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            x1: self.x1.min(other.x1),
            top: self.top.max(other.top),
            bottom: self.bottom.min(other.bottom),
        }
    }

    /// Whether `inner` reaches past this rectangle on any side.
    fn is_exceeded_by(self, inner: Self) -> bool {
        const EPS: f32 = 0.01;
        inner.x0 < self.x0 - EPS
            || inner.x1 > self.x1 + EPS
            || inner.top < self.top - EPS
            || inner.bottom > self.bottom + EPS
    }
}

/// A box as the page flow placed it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProbedBox {
    /// Border box in the flowed strip.
    pub(crate) border: StripRect,
    /// Border + padding on each side: `(top, right, bottom, left)`.
    pub(crate) insets: (f32, f32, f32, f32),
    /// The page an out-of-flow subtree is pinned to (Issue 490), if any.
    pub(crate) owned_page: Option<usize>,
    pub(crate) transformed: bool,
    pub(crate) in_multicol: bool,
    pub(crate) vertical: bool,
    /// The intersection of every ancestor `overflow: hidden` clip.
    pub(crate) ancestor_clip: Option<StripRect>,
    /// The box's own `overflow: hidden` clip, set when it has one.
    pub(crate) own_clip: Option<StripRect>,
    /// The box starts at or below an ancestor clip's bottom and paints
    /// nothing.
    pub(crate) culled: bool,
}

/// A line as the page flow placed it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProbedLine {
    /// Page and page-local top `locate` gave the line (before the
    /// per-page shift).
    pub(crate) page: usize,
    pub(crate) page_top: f32,
    /// The line box in the flowed strip; `x1` is the content (or column)
    /// right edge.
    pub(crate) rect: StripRect,
    /// Baseline below the line's top.
    pub(crate) baseline: f32,
    /// Page x of the rightmost ink on the line (glyph advance or atomic
    /// inline's outer edge).
    pub(crate) ink_right: f32,
    /// The line was culled by an `overflow: hidden` clip and not painted.
    pub(crate) culled: bool,
    /// Recording order. The page flow walks boxes in document order and a
    /// box's lines in line order, so this is document order (BoxIds are
    /// not).
    pub(crate) seq: u32,
}

/// The sidecar the page flow fills for a layout report.
///
/// Tools-only plumbing between the engine's pipeline and its page flow;
/// the report types ([`MeasuredBox`] and friends) are the contract.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct LayoutProbe {
    targets: BTreeSet<BoxId>,
    /// Targets and every box below them: the boxes whose geometry feeds a
    /// target's lines, overflow or clipping.
    watched: BTreeSet<BoxId>,
    content_height: f32,
    max_pages: usize,
    next_seq: u32,
    base_margins: Margins,
    pub(crate) boxes: BTreeMap<BoxId, ProbedBox>,
    pub(crate) lines: BTreeMap<BoxId, Vec<ProbedLine>>,
}

impl LayoutProbe {
    /// A probe for `targets` in `arena`. Ids outside the arena are
    /// ignored.
    #[doc(hidden)]
    #[must_use]
    pub fn new(arena: &BoxArena, targets: impl IntoIterator<Item = BoxId>) -> Self {
        let len = arena.boxes.len();
        let targets: BTreeSet<BoxId> = targets
            .into_iter()
            .filter(|id| (id.0 as usize) < len)
            .collect();
        let mut watched = BTreeSet::new();
        let mut stack: Vec<BoxId> = targets.iter().copied().collect();
        while let Some(id) = stack.pop() {
            if watched.insert(id) {
                stack.extend(arena.get(id).children().iter().copied());
            }
        }
        Self {
            targets,
            watched,
            ..Self::default()
        }
    }

    /// Called once by the page flow with the strip partition it uses.
    pub(crate) fn begin(&mut self, content_height: f32, base_margins: Margins, max_pages: usize) {
        self.content_height = content_height;
        self.max_pages = max_pages;
        self.base_margins = base_margins;
    }

    pub(crate) fn watches(&self, id: BoxId) -> bool {
        self.watched.contains(&id)
    }

    pub(crate) fn record_box(&mut self, id: BoxId, probed: ProbedBox) {
        if self.watches(id) {
            self.boxes.entry(id).or_insert(probed);
        }
    }

    pub(crate) fn set_own_clip(&mut self, id: BoxId, clip: StripRect) {
        if let Some(b) = self.boxes.get_mut(&id) {
            b.own_clip = Some(clip);
        }
    }

    pub(crate) fn record_line(&mut self, owner: BoxId, line: ProbedLine) {
        if self.watches(owner) {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.saturating_add(1);
            self.lines
                .entry(owner)
                .or_default()
                .push(ProbedLine { seq, ..line });
        }
    }

    /// Turn the strip-space record into page-space measurements for every
    /// target, against the finished `document` (after the per-page
    /// geometry pass). Targets the flow never placed are absent from the
    /// map; the caller reports them by their box kind.
    ///
    /// Every target lists every line inside it, so nested targets repeat
    /// lines; `max_lines` bounds the total, and `None` means the report
    /// would list more.
    #[doc(hidden)]
    #[must_use]
    pub fn resolve(
        &self,
        arena: &BoxArena,
        document: &Document,
        max_lines: usize,
    ) -> Option<BTreeMap<BoxId, MeasuredBox>> {
        let shifts = page_shifts(document, self.base_margins);
        let mut out = BTreeMap::new();
        let mut total_lines = 0usize;
        for &target in &self.targets {
            let Some(probed) = self.boxes.get(&target).copied() else {
                continue;
            };
            if self.in_table(arena, target) {
                continue;
            }
            let measured = self.measure(arena, document, &shifts, target, probed);
            total_lines = total_lines.saturating_add(measured.lines.len());
            if total_lines > max_lines {
                return None;
            }
            out.insert(target, measured);
        }
        Some(out)
    }

    /// Why a box the flow never placed has no measurement, from its kind
    /// and its ancestors.
    #[doc(hidden)]
    #[must_use]
    pub fn unplaced_reason(&self, arena: &BoxArena, id: BoxId) -> LayoutReason {
        use otisk_style::css::property::{FloatValue, FlowIntoValue, PositionValue, RunningValue};
        let mut cursor = Some(id);
        while let Some(c) = cursor {
            let b = arena.get(c);
            let style = b.style();
            if style.float == FloatValue::Footnote
                || matches!(style.position, PositionValue::Running(_))
                || style.running != RunningValue::None_
                || style.flow_into != FlowIntoValue::None_
            {
                return LayoutReason::MovedOutOfFlow;
            }
            if matches!(b, Box::Table { kind, .. } if *kind != TableKind::Wrapper || c != id) {
                return LayoutReason::InTable;
            }
            cursor = arena.parent(c);
        }
        use otisk_style::computed::style::Display;
        match arena.get(id) {
            Box::Inline { .. } | Box::InlineBlock { .. } | Box::Text { .. } => {
                LayoutReason::InlineLevel
            }
            // An inline image or SVG is placed in its line, not as a box.
            b @ (Box::Image { .. } | Box::Svg { .. })
                if matches!(b.style().display, Display::Inline | Display::InlineBlock) =>
            {
                LayoutReason::InlineLevel
            }
            _ => LayoutReason::NoBox,
        }
    }

    fn measure(
        &self,
        arena: &BoxArena,
        document: &Document,
        shifts: &[(f32, f32)],
        target: BoxId,
        probed: ProbedBox,
    ) -> MeasuredBox {
        let mut reasons = BTreeSet::new();
        let mut ancestor = arena.parent(target);
        let mut parent = None;
        while let Some(a) = ancestor {
            if parent.is_none() && self.targets.contains(&a) {
                parent = Some(a);
            }
            if !arena.get(a).style().transform.is_identity() {
                reasons.insert(LayoutReason::Transformed);
            }
            ancestor = arena.parent(a);
        }
        if probed.transformed {
            reasons.insert(LayoutReason::Transformed);
        }
        if probed.in_multicol {
            reasons.insert(LayoutReason::InMulticol);
        }
        if probed.vertical {
            reasons.insert(LayoutReason::VerticalWriting);
        }

        let page_count = document.pages.len();
        let (it, ir, ib, il) = probed.insets;
        let border = probed.border;
        let content = StripRect {
            x0: border.x0 + il,
            x1: (border.x1 - ir).max(border.x0 + il),
            top: border.top + it,
            bottom: (border.bottom - ib).max(border.top + it),
        };

        // Fragments: one per page the border box touches, or the one page
        // an out-of-flow subtree is pinned to.
        let mut fragments = Vec::new();
        // Whether something visible of the element lands past the page
        // limit, where the flow drops it: decided piece by piece, after
        // the clips above it, so content an `overflow: hidden` box hides
        // past the last page is never mistaken for a cut.
        let mut cut_at_limit = self.past_limit(border, probed.owned_page, probed.ancestor_clip);
        let (slices, past_last_page) = self.slices(border, probed.owned_page, page_count);
        for (page, slice) in slices {
            if page >= page_count {
                continue;
            }
            let (dx, dy) = shifts[page];
            let to_page = |r: StripRect| {
                let top = self.page_y(r.top, page) + dy;
                LayoutRect::new(r.x0 + dx, top, r.x1 - r.x0, r.bottom - r.top)
            };
            let content_slice = if probed.owned_page.is_some() {
                Some(content)
            } else {
                let c = content.intersect(StripRect {
                    x0: content.x0,
                    x1: content.x1,
                    top: slice.top,
                    bottom: slice.bottom,
                });
                // An empty content box belongs to the one page its top is
                // on; any other page gets none.
                let empty_here = content.bottom <= content.top
                    && content.top >= slice.top
                    && (content.top < slice.bottom || slice.bottom <= slice.top);
                (c.bottom > c.top || empty_here).then_some(StripRect {
                    bottom: c.bottom.max(c.top),
                    ..c
                })
            };
            fragments.push(BoxFragment {
                page,
                border_box: to_page(slice),
                content_box: content_slice.map(to_page),
            });
        }

        // Lines: every line set by the target or a box below it, in
        // document order. What a clip *inside* the target hides is not
        // the target's content as it shows, so each line and box counts
        // toward the target's overflow and clipping only as far as the
        // clips between it and the target let it through.
        let mut lines: Vec<(u32, LineBox)> = Vec::new();
        let mut extent: Option<StripRect> = None;
        let mut clipped = false;
        // The clip the target and its ancestors put on the target's
        // content.
        let outer_clip = intersect_opt(probed.ancestor_clip, probed.own_clip);
        let (subtree, below) = self.subtree(arena, target);
        reasons.extend(below);
        let mut count = |r: StripRect, inner: Option<StripRect>, owned_page: Option<usize>| {
            let shown = match inner {
                Some(c) => {
                    let v = r.intersect(c);
                    if v.bottom <= v.top || v.x1 < v.x0 {
                        return;
                    }
                    v
                }
                None => r,
            };
            extent = Some(match extent {
                None => shown,
                Some(e) => StripRect {
                    x0: e.x0.min(shown.x0),
                    x1: e.x1.max(shown.x1),
                    top: e.top.min(shown.top),
                    bottom: e.bottom.max(shown.bottom),
                },
            });
            if outer_clip.is_some_and(|c| c.is_exceeded_by(shown)) {
                clipped = true;
            }
            if self.past_limit(shown, owned_page, outer_clip) {
                cut_at_limit = true;
            }
            // The page edge cuts what reaches past the page box.
            if !clipped {
                let (slices, _) = self.slices(shown, owned_page, page_count);
                // A page past the document's last one was dropped, not
                // painted; it is reported as `PAGE_LIMIT`, not looked up.
                clipped = slices.into_iter().any(|(page, slice)| {
                    let (Some(&(dx, dy)), Some(p)) = (shifts.get(page), document.pages.get(page))
                    else {
                        return false;
                    };
                    let size = p.size;
                    let top = self.page_y(slice.top, page) + dy;
                    let bottom = self.page_y(slice.bottom, page) + dy;
                    slice.x0 + dx < -0.01
                        || slice.x1 + dx > size.width() + 0.01
                        || top < -0.01
                        || bottom > size.height() + 0.01
                });
            }
        };
        for &(owner, box_clip) in &subtree {
            let line_clip = if owner == target {
                None
            } else {
                intersect_opt(box_clip, self.boxes.get(&owner).and_then(|b| b.own_clip))
            };
            for line in self.lines.get(&owner).into_iter().flatten() {
                let ink = StripRect {
                    x1: line.ink_right.max(line.rect.x0),
                    ..line.rect
                };
                count(ink, line_clip, Some(line.page));
                if line.culled {
                    continue;
                }
                // A painted line always has its page unless the flow
                // dropped it at the limit, which `count` has seen.
                if line.page >= page_count {
                    continue;
                }
                let (dx, dy) = shifts[line.page];
                let top = line.page_top + dy;
                lines.push((
                    line.seq,
                    LineBox {
                        page: line.page,
                        rect: LayoutRect::new(
                            line.rect.x0 + dx,
                            top,
                            line.rect.x1 - line.rect.x0,
                            line.rect.bottom - line.rect.top,
                        ),
                        baseline: top + line.baseline,
                    },
                ));
            }
            if owner != target {
                if let Some(b) = self.boxes.get(&owner).filter(|b| !b.in_multicol) {
                    count(b.border, box_clip, b.owned_page);
                }
            }
        }
        // The target's own box is cut by its ancestors' clips only.
        if probed.culled
            || probed
                .ancestor_clip
                .is_some_and(|c| c.is_exceeded_by(border))
        {
            clipped = true;
        }
        // The page edge cuts too: a fragment reaching past its page box.
        for f in &fragments {
            if let Some(page) = document.pages.get(f.page) {
                let (w, h) = (page.size.width(), page.size.height());
                let r = f.border_box;
                if r.x < -0.01
                    || r.y < -0.01
                    || r.x + r.width > w + 0.01
                    || r.y + r.height > h + 0.01
                {
                    clipped = true;
                }
            }
        }

        let overflow = extent.map_or(Overflow::default(), |e| Overflow {
            bottom: (e.bottom - content.bottom).max(0.0),
            right: (e.x1 - content.x1).max(0.0),
        });
        // A box with no part on any page that starts at or past the limit
        // (an empty box after content that fills the last allowed page) was
        // cut there too, unless a clip hides it anyway: the extent test
        // above cannot see it, a zero-height box has no extent.
        let wholly_past_limit = fragments.is_empty()
            && probed.ancestor_clip.is_none_or(|c| border.top < c.bottom)
            && match probed.owned_page {
                Some(page) => page >= self.max_pages,
                None => {
                    self.content_height > 0.0
                        && border.top >= self.max_pages as f32 * self.content_height - 1e-3
                }
            };
        if cut_at_limit || wholly_past_limit {
            reasons.insert(LayoutReason::PageLimit);
        } else if past_last_page {
            // Part of the box lies on no page without anything visible
            // being cut at the limit (a box taller than anything the
            // document paints, or one a clip hides): not visible.
            clipped = true;
        }
        lines.sort_by_key(|(seq, _)| *seq);
        let lines = lines.into_iter().map(|(_, l)| l).collect();
        MeasuredBox {
            reasons: reasons.into_iter().collect(),
            parent,
            fragments,
            lines,
            overflow,
            clipped,
            truncated: false,
        }
    }

    /// The target and every box below it, without the inside of tables
    /// (painted by a pass the probe does not see), each with the clip the
    /// boxes strictly between it and the target put on it: the
    /// intersection of their own `overflow: hidden` clips, carried down
    /// the walk so each box costs O(1). Plus the reasons what is below the
    /// target makes its measurement partial: a table, a multi-column
    /// container, a transform or a vertical writing mode, each of which
    /// paints differently from the layout boxes the probe sees.
    fn subtree(
        &self,
        arena: &BoxArena,
        target: BoxId,
    ) -> (Vec<(BoxId, Option<StripRect>)>, BTreeSet<LayoutReason>) {
        use otisk_style::css::property::WritingModeValue;
        let mut out = Vec::new();
        let mut reasons = BTreeSet::new();
        let mut stack: Vec<(BoxId, Option<StripRect>)> = vec![(target, None)];
        while let Some((id, clip)) = stack.pop() {
            out.push((id, clip));
            if self.boxes.get(&id).is_some_and(|b| b.in_multicol) {
                reasons.insert(LayoutReason::InMulticol);
            }
            let b = arena.get(id);
            if id != target {
                if !b.style().transform.is_identity() {
                    reasons.insert(LayoutReason::Transformed);
                }
                if b.style().writing_mode != WritingModeValue::HorizontalTb {
                    reasons.insert(LayoutReason::VerticalWriting);
                }
            }
            if matches!(b, Box::Table { .. }) {
                reasons.insert(LayoutReason::InTable);
                continue;
            }
            // The target's own clip is not "between"; a descendant's is.
            let child_clip = if id == target {
                None
            } else {
                intersect_opt(clip, self.boxes.get(&id).and_then(|b| b.own_clip))
            };
            stack.extend(b.children().iter().map(|&c| (c, child_clip)));
        }
        (out, reasons)
    }

    /// Whether `id` is a table part or below a table wrapper, where the
    /// flow's box rectangles are not the painted ones. A table wrapper
    /// itself is not: its box is the table's.
    fn in_table(&self, arena: &BoxArena, id: BoxId) -> bool {
        if matches!(arena.get(id), Box::Table { kind, .. } if *kind != TableKind::Wrapper) {
            return true;
        }
        let mut cursor = arena.parent(id);
        while let Some(c) = cursor {
            if matches!(arena.get(c), Box::Table { .. }) {
                return true;
            }
            cursor = arena.parent(c);
        }
        false
    }

    /// Whether the part of `r` that `clip` lets through lands on a page at
    /// or past the page limit, where the flow drops what it paints.
    fn past_limit(&self, r: StripRect, owned_page: Option<usize>, clip: Option<StripRect>) -> bool {
        // What a clip hides is never painted, wherever it would land.
        let v = clip.map_or(r, |c| r.intersect(c));
        if v.bottom <= v.top || v.x1 < v.x0 {
            return false;
        }
        if let Some(page) = owned_page {
            return page >= self.max_pages;
        }
        let limit = self.max_pages as f32 * self.content_height;
        self.content_height > 0.0 && v.bottom > limit + 1e-3
    }

    /// `(page, slice)` for each page `r` touches, slice in strip space,
    /// stopping at the document's last page (`page_count`), and whether
    /// some of `r` lies past it. The bound matters: a box can report an
    /// absurd height (`height: 1e9pt`) and must not cost a slice per
    /// page it would have spanned.
    fn slices(
        &self,
        r: StripRect,
        owned_page: Option<usize>,
        page_count: usize,
    ) -> (Vec<(usize, StripRect)>, bool) {
        let ch = self.content_height;
        if let Some(page) = owned_page {
            return (vec![(page, r)], page >= page_count);
        }
        if ch <= 0.0 || !r.top.is_finite() || !r.bottom.is_finite() {
            return (vec![(0, r)], false);
        }
        let first = (r.top.max(0.0) / ch).floor() as usize;
        let last = if r.bottom <= r.top {
            first
        } else {
            (((r.bottom - 1e-3).max(0.0)) / ch)
                .floor()
                .max(first as f32) as usize
        };
        let Some(last_page) = page_count.checked_sub(1) else {
            return (Vec::new(), true);
        };
        if first > last_page {
            return (Vec::new(), true);
        }
        let past = last > last_page;
        let last_kept = last.min(last_page);
        // The first and last slices keep the box's own edges, so a box
        // reaching above the strip (a negative margin) or past a page
        // keeps its true extent there.
        let slices = (first..=last_kept)
            .map(|p| {
                let top = if p == first { r.top } else { p as f32 * ch };
                let bottom = if p == last {
                    r.bottom
                } else {
                    (p as f32 + 1.0) * ch
                }
                .max(top);
                (p, StripRect { top, bottom, ..r })
            })
            .collect();
        (slices, past)
    }

    /// Page-local y (before the per-page shift) of strip `y` on `page`,
    /// the same mapping as the flow's `locate`.
    fn page_y(&self, y: f32, page: usize) -> f32 {
        y - page as f32 * self.content_height + self.base_margins.top
    }
}

fn intersect_opt(a: Option<StripRect>, b: Option<StripRect>) -> Option<StripRect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.intersect(b)),
        (a, b) => a.or(b),
    }
}

/// The `(dx, dy)` the per-page geometry pass moved each page's content by:
/// the page's own margins against the margins the flow laid the strip out
/// with, with the vertical part kept in baseline register exactly as
/// `apply_per_page_geometry` keeps it (Issue 314).
fn page_shifts(document: &Document, base: Margins) -> Vec<(f32, f32)> {
    let grid = BaselineGrid::for_spread(document.baseline_grid_step_pt);
    document
        .pages
        .iter()
        .map(|page| {
            let dx = page.margins.left - base.left;
            let declared = page.margins.top - base.top;
            let dy = grid.map_or(declared, |g| g.register_shift(declared));
            (dx, dy)
        })
        .collect()
}
