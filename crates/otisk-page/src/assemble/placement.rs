//! Which page a box paints on.
//!
//! The flow lays a document out in one tall content strip and cuts it into
//! pages of one content box each. [`Paging`] answers where a strip
//! position lands. For a box in the flow that is the page its position
//! falls on, so a box over a page boundary shows a part on each page.
//!
//! An absolutely positioned box is out of flow (CSS 2.1 §9.3.1) and is
//! placed against its containing block (§10.1), so it belongs to the page
//! of that block even where it hangs over the page edge into the margin or
//! the bleed. [`ArtworkPages`] decides that page, once per outermost
//! absolute box, and [`Paging::whole_on`] carries the answer to every paint
//! site of the box and its subtree, to link targets, bookmarks and named
//! strings, and to the layout report.

use super::grid::BaselineGrid;
use super::*;
use crate::at_page::{resolve_named_page_marks_bleed, PageBase};
use crate::geometry::Bleed;
use otisk_style::computed::style::{ComputedStyle, SizeValue};
use std::rc::Rc;

/// How strip positions map onto pages for one box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paging {
    pub(crate) content_height: f32,
    pub(crate) margins: Margins,
    /// The page the box is kept whole on; `None` cuts it at page
    /// boundaries like any content in the flow.
    whole_on: Option<usize>,
    /// What starts below the page the box is kept on goes to the pages
    /// after it instead of off the sheet.
    runs_on: bool,
}

impl Paging {
    pub(crate) fn flow(content_height: f32, margins: Margins) -> Self {
        Self {
            content_height,
            margins,
            whole_on: None,
            runs_on: false,
        }
    }

    /// The same strip for a box kept whole on `page`, or cut like the flow
    /// when there is no such page.
    pub(crate) fn whole_on(self, page: Option<usize>) -> Self {
        Self {
            whole_on: page,
            ..self
        }
    }

    pub(crate) fn is_whole(&self) -> bool {
        self.whole_on.is_some()
    }

    /// The page `strip_y` paints on and its y there, the top margin
    /// included. On the page a box is kept whole on, the y may be negative
    /// or past the page height.
    pub(crate) fn locate(&self, strip_y: f32) -> (usize, f32) {
        match self.whole_on {
            Some(page) if !self.runs_on || strip_y < (page as f32 + 1.0) * self.content_height => (
                page,
                strip_y - page as f32 * self.content_height + self.margins.top,
            ),
            _ => locate(strip_y, self.content_height, self.margins),
        }
    }

    /// Whether a box over `[top, top + h]` has to be cut at a page
    /// boundary.
    pub(crate) fn cuts(&self, top: f32, h: f32) -> bool {
        !self.is_whole() && rect_spans_pages(top, h, self.content_height)
    }
}

/// How far the text lines of one box move down so that the end of a page
/// cuts none of them: such a line starts the next page, and the lines below
/// it in the box move by the same distance.
#[derive(Clone, Debug, Default)]
pub(crate) struct LineMoves {
    /// How far the box itself moves, and its lines with it.
    base: f32,
    /// `(strip y, distance)`, both ascending: a line at or below `y` moves
    /// by `distance`.
    steps: Vec<(f32, f32)>,
}

impl LineMoves {
    /// A box and its first line start at the same y up to rounding.
    const SAME_Y: f32 = 1e-2;

    /// `lines` are `(strip top, height)` before any move; `next_start`
    /// answers where a line that would be cut at its place starts instead.
    fn new(base: f32, lines: &[(f32, f32)], next_start: impl Fn(f32, f32) -> Option<f32>) -> Self {
        let mut lines: Vec<(f32, f32)> = lines
            .iter()
            .copied()
            .filter(|(top, h)| top.is_finite() && *h > 0.0)
            .collect();
        lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut moved = base;
        let mut steps = Vec::new();
        for (top, h) in lines {
            let at = top + moved;
            if let Some(start) = next_start(at, h) {
                moved += start - at;
                steps.push((top, moved));
            }
        }
        Self { base, steps }
    }

    /// How far a line at strip position `y` moves.
    pub(crate) fn at(&self, y: f32) -> f32 {
        self.last_before(y + Self::SAME_Y)
    }

    /// How much further the end of `[top, top + h]` moves than its start.
    fn growth(&self, top: f32, h: f32) -> f32 {
        (self.last_before(top + h - Self::SAME_Y) - self.at(top)).max(0.0)
    }

    fn last_before(&self, y: f32) -> f32 {
        let count = self.steps.partition_point(|step| step.0 < y);
        count.checked_sub(1).map_or(self.base, |i| self.steps[i].1)
    }
}

/// What the moved lines of divided artwork do to one of its boxes.
#[derive(Clone, Debug, Default)]
pub(crate) struct BoxMove {
    /// How far the box goes down with the content above it.
    pub(crate) shift: f32,
    /// How much taller it gets to hold its own moved content.
    pub(crate) growth: f32,
    /// Where its lines go, `shift` included.
    pub(crate) lines: Rc<LineMoves>,
}

/// Where a box of an artwork was laid out, in the strip.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LaidOut {
    pub(crate) top: f32,
    pub(crate) h: f32,
    /// The bottom of its content box.
    pub(crate) content_bottom: f32,
}

/// One artwork as it was laid out, before any line moves.
pub(crate) struct ArtworkLayout<'a> {
    pub(crate) arena: &'a BoxArena,
    /// `None` for a box without a place of its own.
    pub(crate) place: &'a dyn Fn(BoxId) -> Option<LaidOut>,
    /// `(strip top, height)` of the box's own text lines.
    pub(crate) lines: &'a dyn Fn(BoxId) -> Vec<(f32, f32)>,
    /// Whether the box sets its content in columns.
    pub(crate) has_columns: &'a dyn Fn(BoxId) -> bool,
}

/// The moves of the given lines in a box that itself moves by the distance.
type CutLines<'a> = dyn Fn(f32, &[(f32, f32)]) -> LineMoves + 'a;

/// Follows the box tree of one divided artwork: a box goes down with what is
/// above it in its own flow, so what stands beside a moved line keeps its
/// place, and it grows only when its own content no longer fits.
struct MoveWalk<'a> {
    layout: &'a ArtworkLayout<'a>,
    cut: &'a CutLines<'a>,
    moves: BTreeMap<BoxId, BoxMove>,
    /// Absolute boxes found on the way and the shift of the flow at their
    /// place. They wait until their containing block is settled.
    absolute: Vec<(BoxId, f32)>,
}

impl MoveWalk<'_> {
    /// A box holds a child that ends within this distance of its content
    /// bottom; layout rounds.
    const HOLDS: f32 = 1.0;
    /// Less than this is rounding, not a move.
    const NOTHING: f32 = 5e-3;

    fn run(mut self, root: BoxId) -> BTreeMap<BoxId, BoxMove> {
        self.settle(root, 0.0);
        while let Some((id, flow_shift)) = self.absolute.pop() {
            let style = self.layout.arena.get(id).style();
            let from_top = !matches!(style.inset_top, SizeValue::Auto);
            let from_bottom = !matches!(style.inset_bottom, SizeValue::Auto);
            let (shift, growth) = self.containing_block(id);
            self.settle(
                id,
                match (from_top, from_bottom) {
                    (false, false) => flow_shift,
                    (false, true) => shift + growth,
                    (true, _) => shift,
                },
            );
            // Held by both edges, it stretches with its containing block.
            if from_top
                && from_bottom
                && matches!(style.height, SizeValue::Auto)
                && !is_replaced(self.layout.arena.get(id))
            {
                if let Some(own) = self.moves.get_mut(&id) {
                    own.growth = own.growth.max(growth);
                }
            }
        }
        self.moves
    }

    /// Shift and growth of the box an absolute box was placed against.
    fn containing_block(&self, id: BoxId) -> (f32, f32) {
        let arena = self.layout.arena;
        let mut block = otisk_layout::taffy_bridge::abs_layout_anchor(arena, id);
        while let Some(b) = block {
            if let Some(m) = self.moves.get(&b) {
                return (m.shift, m.growth);
            }
            block = arena.parent(b);
        }
        (0.0, 0.0)
    }

    /// Settle `id`, moved down by `shift`, and the flow inside it. Returns
    /// how far what stands below it moves.
    fn settle(&mut self, id: BoxId, shift: f32) -> f32 {
        let Some(laid) = (self.layout.place)(id) else {
            return shift;
        };
        let columns = (self.layout.has_columns)(id);
        let mut inside = Vec::new();
        self.collect_inside(id, &mut inside);
        let own_lines = if columns {
            let mut lines = Vec::new();
            self.collect_lines(id, &mut lines);
            lines
        } else {
            (self.layout.lines)(id)
        };
        let lines = Rc::new((self.cut)(shift, &own_lines));

        // The lowest edge of the content, before the moves and after them.
        let mut held = laid.content_bottom;
        let mut reach = f32::NEG_INFINITY;
        for (top, h) in &own_lines {
            held = held.max(top + h);
            reach = reach.max(top + h + lines.at(*top));
        }
        if columns {
            for (child, _) in inside {
                self.settle_in_columns(child, &lines);
            }
        } else {
            for (bottom, push) in self.settle_flow(id, inside, &lines) {
                if bottom <= laid.content_bottom + Self::HOLDS {
                    held = held.max(bottom);
                    reach = reach.max(bottom + push);
                }
            }
        }
        let need = Some(reach - shift - held)
            .filter(|need| *need > Self::NOTHING)
            .unwrap_or(0.0);
        // A box of a height the author gave keeps it, unless it would hide
        // content that it showed.
        let b = self.layout.arena.get(id);
        use otisk_style::css::property::{ClipPathValue, OverflowValue};
        let hides = matches!(b.style().overflow, OverflowValue::Hidden)
            || matches!(
                b.style().clip_path,
                ClipPathValue::BasicShape(_) | ClipPathValue::BasicShapeWithBox(..)
            );
        let would_hide = hides && held <= laid.top + laid.h + Self::HOLDS;
        let grows = !is_replaced(b) && (!has_given_height(b.style()) || would_hide);
        self.moves.insert(
            id,
            BoxMove {
                shift,
                growth: if grows { need } else { 0.0 },
                lines,
            },
        );
        shift + need
    }

    /// Settle the boxes inside `parent`, whose own lines move by `lines`.
    /// Returns, for each one in the flow, its bottom before the moves and
    /// how far what stands below it moves.
    fn settle_flow(
        &mut self,
        parent: BoxId,
        mut inside: Vec<(BoxId, LaidOut)>,
        lines: &LineMoves,
    ) -> Vec<(f32, f32)> {
        let arena = self.layout.arena;
        let block_flow = matches!(arena.get(parent), Box::Block { .. });
        inside.sort_by(|a, b| a.1.top.total_cmp(&b.1.top));
        // From which y down a box pushes the others: in block flow from its
        // top, since they come after it even where a negative margin pulls
        // them up; a float or a flex item only from its bottom, since others
        // may stand beside it.
        let mut pushing: Vec<(f32, usize)> = inside
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| !is_absolute(arena.get(*id).style()))
            .map(|(i, (id, laid))| {
                let beside = !block_flow
                    || !matches!(
                        arena.get(*id).style().float,
                        otisk_style::css::property::FloatValue::None_
                    );
                let from = if beside { laid.top + laid.h } else { laid.top };
                (from, i)
            })
            .collect();
        pushing.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut pushing = pushing.into_iter().peekable();
        let mut settled: Vec<Option<(f32, f32)>> = vec![None; inside.len()];
        let mut pushed = f32::NEG_INFINITY;
        for (i, (id, laid)) in inside.iter().enumerate() {
            while let Some((_, push)) = pushing
                .peek()
                .filter(|(from, _)| *from <= laid.top + LineMoves::SAME_Y)
                .and_then(|(_, j)| settled[*j])
            {
                pushed = pushed.max(push);
                pushing.next();
            }
            let shift = lines.at(laid.top).max(pushed);
            if is_absolute(arena.get(*id).style()) {
                self.absolute.push((*id, shift));
            } else {
                settled[i] = Some((laid.top + laid.h, self.settle(*id, shift)));
            }
        }
        settled.into_iter().flatten().collect()
    }

    /// In columns a box may have lines in several of them, so all lines of
    /// the container move as one list and its boxes follow by position.
    fn settle_in_columns(&mut self, id: BoxId, lines: &Rc<LineMoves>) {
        if let Some(laid) = (self.layout.place)(id) {
            let b = self.layout.arena.get(id);
            let grows = !is_replaced(b)
                && !has_given_height(b.style())
                && has_inline_children(self.layout.arena, id);
            self.moves.insert(
                id,
                BoxMove {
                    shift: lines.at(laid.top),
                    growth: if grows {
                        lines.growth(laid.top, laid.h)
                    } else {
                        0.0
                    },
                    lines: Rc::clone(lines),
                },
            );
        }
        let mut inside = Vec::new();
        self.collect_inside(id, &mut inside);
        for (child, _) in inside {
            self.settle_in_columns(child, lines);
        }
    }

    /// The nearest boxes inside `id` that have a place of their own. What is
    /// in an inline block moves with the line that holds it.
    fn collect_inside(&self, id: BoxId, out: &mut Vec<(BoxId, LaidOut)>) {
        for &child in self.layout.arena.get(id).children() {
            if matches!(self.layout.arena.get(child), Box::InlineBlock { .. }) {
                continue;
            }
            match (self.layout.place)(child) {
                Some(laid) => out.push((child, laid)),
                None => self.collect_inside(child, out),
            }
        }
    }

    fn collect_lines(&self, id: BoxId, out: &mut Vec<(f32, f32)>) {
        out.extend((self.layout.lines)(id));
        let mut inside = Vec::new();
        self.collect_inside(id, &mut inside);
        for (child, _) in inside {
            self.collect_lines(child, out);
        }
    }
}

fn is_absolute(style: &ComputedStyle) -> bool {
    matches!(
        style.position,
        otisk_style::css::property::PositionValue::Absolute
            | otisk_style::css::property::PositionValue::Fixed
    )
}

fn is_replaced(b: &Box) -> bool {
    matches!(b, Box::Image { .. } | Box::Svg { .. })
}

/// Whether the height of a box comes from its style and not from what is in
/// it.
fn has_given_height(style: &ComputedStyle) -> bool {
    let set = |value: &SizeValue| !matches!(value, SizeValue::Auto);
    set(&style.height)
        || set(&style.max_height)
        || !matches!(
            style.aspect_ratio,
            otisk_style::css::property::AspectRatioValue::Auto
        )
        || (is_absolute(style) && set(&style.inset_top) && set(&style.inset_bottom))
}

/// A border box in the strip: `x` in page space (the left margin
/// included), `top` in strip y.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StripBox {
    pub(crate) x: f32,
    pub(crate) top: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

/// Decides the page of absolutely positioned boxes.
pub(crate) struct ArtworkPages<'a> {
    pub(crate) out_of_flow: &'a OutOfFlow,
    pub(crate) flow: Paging,
    pub(crate) page_rules: &'a [otisk_style::css::ParsedPageRule],
    pub(crate) page_names: &'a BTreeMap<usize, Option<String>>,
    pub(crate) base: PageBase,
    pub(crate) spread_grid: Option<BaselineGrid>,
}

impl ArtworkPages<'_> {
    /// Rounding allowance for artwork that ends exactly at the bleed edge.
    const TOUCHES: f32 = 1e-3;
    /// How far a line may reach over an edge by rounding alone.
    const LINE_OVER: f32 = 0.05;

    /// The page the artwork `id` is in is kept whole on, from the places the
    /// flow gave the artwork and its containing block. `None` for a box in
    /// the flow and for divided artwork.
    pub(crate) fn page_in_flow(
        &self,
        id: BoxId,
        tree: &otisk_layout::block::LayoutTree,
        block_offsets: &BTreeMap<BoxId, f32>,
        box_growth: &BTreeMap<BoxId, f32>,
    ) -> Option<usize> {
        let anchor = self.out_of_flow.anchor(id)?;
        let container = tree.boxes.get(&anchor)?;
        let offset = block_offsets.get(&anchor).copied().unwrap_or(0.0);
        let growth = box_growth.get(&anchor).copied().unwrap_or(0.0);
        let (top, h) = (container.y + offset, container.h + growth);
        let Some(art) = tree.boxes.get(&self.out_of_flow.root(id)?) else {
            // In a table cell, whose layout is not part of `tree`.
            return single_page_of(top, h, self.flow.content_height);
        };
        self.page_of(
            (top, h),
            StripBox {
                x: art.x + self.flow.margins.left,
                top: art.y + offset,
                w: art.w,
                h: art.h,
            },
        )
    }

    /// How the boxes of the artwork `root` move so that the end of a page
    /// cuts none of its text lines. Empty for artwork that stays on its page
    /// to the last line. The flow around the artwork is not touched.
    pub(crate) fn moves(
        &self,
        paging: Paging,
        root: BoxId,
        layout: &ArtworkLayout<'_>,
    ) -> BTreeMap<BoxId, BoxMove> {
        if (paging.is_whole() && !paging.runs_on) || paging.content_height <= 0.0 {
            return BTreeMap::new();
        }
        MoveWalk {
            layout,
            cut: &|base, lines| {
                LineMoves::new(base, lines, |top, h| self.next_start(paging, top, h))
            },
            moves: BTreeMap::new(),
            absolute: Vec::new(),
        }
        .run(root)
    }

    /// Where a line at `[top, top + h]` starts instead when the end of its
    /// sheet would cut it: at the top of the next page. A line that runs
    /// into the page margin shows whole there and stays, and so does one
    /// taller than a page.
    fn next_start(&self, paging: Paging, top: f32, h: f32) -> Option<f32> {
        let content_height = paging.content_height;
        let page = (page_index_for(top, content_height) as usize).max(paging.whole_on.unwrap_or(0));
        let boundary = (page as f32 + 1.0) * content_height;
        if h > content_height || top + h <= boundary + Self::LINE_OVER {
            return None;
        }
        // A line that starts at the boundary up to rounding belongs to the
        // next page.
        if boundary - top > Self::LINE_OVER {
            let sheet = self.sheet(page);
            if self.y_on(page, &sheet, top) + h <= sheet.size.height() + Self::LINE_OVER {
                return None;
            }
        }
        Some(boundary + PAGE_BOUNDARY_OVERSHOOT)
    }

    /// Decide for `art` whose containing block is a table cell or lies in
    /// one. As [`Self::page_of`], but artwork that ends below its page and
    /// the bleed there keeps its content readable: what starts below the
    /// page goes to the pages after it.
    pub(crate) fn paging_in_cell(&self, container: (f32, f32), art: StripBox) -> Paging {
        let page = self.page_of(container, art);
        Paging {
            runs_on: page.is_some_and(|page| self.ends_below(page, art)),
            ..self.flow.whole_on(page)
        }
    }

    /// The page `art` is kept whole on, given the strip extent
    /// `(top, height)` of its containing block. `None` when it is cut at
    /// page boundaries like the content around it; it then opens every page
    /// it reaches.
    ///
    /// A containing block on one page takes the artwork with it, whatever
    /// its size. In one that runs over several pages, the artwork stays
    /// whole on the page of its top edge when it fits that page with its
    /// bleed.
    pub(crate) fn page_of(&self, container: (f32, f32), art: StripBox) -> Option<usize> {
        let (container_top, container_h) = container;
        single_page_of(container_top, container_h, self.flow.content_height).or_else(|| {
            let page = self.page_of_top_edge(container, art)?;
            self.fits(page, art).then_some(page)
        })
    }

    /// The page the top edge of `art` falls on, the edge moved into the
    /// containing block when it lies outside.
    fn page_of_top_edge(&self, (top, h): (f32, f32), art: StripBox) -> Option<usize> {
        let paints = [art.x, art.top, art.w, art.h].iter().all(|v| v.is_finite())
            && art.w > 0.0
            && art.h > 0.0;
        if !paints || !top.is_finite() || !h.is_finite() || self.flow.content_height <= 0.0 {
            return None;
        }
        let bottom = top + h.max(0.0);
        let page = if art.top >= bottom {
            // The bottom edge of a block that ends at a page boundary is
            // on the page above it.
            page_index_for_bottom(bottom, self.flow.content_height)
        } else {
            page_index_for(art.top.max(top), self.flow.content_height)
        };
        Some(page as usize)
    }

    /// Whether `art` lies within `page` grown by that page's own bleed.
    fn fits(&self, page: usize, art: StripBox) -> bool {
        let sheet = self.sheet(page);
        let bleed = sheet.bleed;
        let has_bleed = [bleed.top, bleed.right, bleed.bottom, bleed.left]
            .iter()
            .any(|side| *side > 0.0);
        let x = art.x + sheet.shift.0;
        let y = self.y_on(page, &sheet, art.top);
        let touches = Self::touches(art);
        has_bleed
            && x >= -bleed.left - touches
            && y >= -bleed.top - touches
            && x + art.w <= sheet.size.width() + bleed.right + touches
            && !self.ends_below(page, art)
    }

    /// Whether `art` reaches past the bottom of `page` and its bleed.
    fn ends_below(&self, page: usize, art: StripBox) -> bool {
        let sheet = self.sheet(page);
        // A break puts a block this far below the page top.
        let allowed = Self::touches(art) + PAGE_BOUNDARY_OVERSHOOT;
        self.y_on(page, &sheet, art.top) + art.h
            > sheet.size.height() + sheet.bleed.bottom + allowed
    }

    fn sheet(&self, page: usize) -> Sheet {
        let page_number = u32::try_from(page).unwrap_or(u32::MAX).saturating_add(1);
        let name = self.page_names.get(&page).and_then(Option::as_deref);
        let (_, bleed) = resolve_named_page_marks_bleed(page_number, name, self.page_rules);
        let (size, margins) = self.base.resolve(page_number, name, self.page_rules);
        Sheet {
            size,
            bleed,
            shift: self.base.content_shift(margins, self.spread_grid),
        }
    }

    /// The y of strip position `top` on `page`, from the top of the trimmed
    /// page.
    fn y_on(&self, page: usize, sheet: &Sheet, top: f32) -> f32 {
        self.flow.whole_on(Some(page)).locate(top).1 + sheet.shift.1
    }

    /// Far down a long strip an f32 is coarser than [`Self::TOUCHES`].
    fn touches(art: StripBox) -> f32 {
        Self::TOUCHES.max(4.0 * f32::EPSILON * (art.top + art.h).abs())
    }
}

/// One page as the `@page` rules make it.
struct Sheet {
    size: PageSize,
    bleed: Bleed,
    /// How far the page moves its content: the difference of its own
    /// margins from the strip's.
    shift: (f32, f32),
}

/// Top and height of every line of `inline`, from the top of its content
/// box.
pub(crate) fn line_extents(
    inline: &otisk_layout::inline::InlineLayout,
) -> impl Iterator<Item = (f32, f32)> + '_ {
    let ends = inline
        .line_fragments
        .iter()
        .skip(1)
        .map(|next| next.y_top)
        .chain(std::iter::once(inline.total_height_pt));
    inline
        .line_fragments
        .iter()
        .zip(ends)
        .map(|(line, end)| (line.y_top, end - line.y_top))
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_geom::Orientation;
    use otisk_style::css::parse_stylesheet;

    const PAGE: (f32, f32) = (200.0, 100.0);

    /// Decide for a 200 × 100 pt page with the given `@page` rules.
    fn page_of(css: &str, margin: f32, container: (f32, f32), art: StripBox) -> Option<usize> {
        with_pages(css, margin, |pages| pages.page_of(container, art))
    }

    fn with_pages<T>(css: &str, margin: f32, check: impl FnOnce(&ArtworkPages<'_>) -> T) -> T {
        let sheet = parse_stylesheet(css);
        let margins = Margins::uniform(margin);
        let size = PageSize::custom(PAGE.0, PAGE.1);
        check(&ArtworkPages {
            out_of_flow: &OutOfFlow::default(),
            flow: Paging::flow(PAGE.1 - 2.0 * margin, margins),
            page_rules: &sheet.page_rules,
            page_names: &BTreeMap::new(),
            base: PageBase {
                orientation: Orientation::Portrait,
                ..PageBase::unpinned(size, margins)
            },
            spread_grid: None,
        })
    }

    fn art(x: f32, top: f32, w: f32, h: f32) -> StripBox {
        StripBox { x, top, w, h }
    }

    const BLEED: &str = "@page { bleed: 10pt }";
    const TALL: (f32, f32) = (0.0, 250.0);

    #[test]
    fn a_kept_box_is_never_cut_and_may_leave_the_page() {
        let flow = Paging::flow(100.0, Margins::uniform(5.0));
        assert_eq!(flow.locate(95.0), (0, 100.0));
        assert!(flow.cuts(95.0, 10.0));
        let kept = flow.whole_on(Some(1));
        assert_eq!(kept.locate(95.0), (1, 0.0));
        assert_eq!(kept.locate(230.0), (1, 135.0));
        assert!(!kept.cuts(95.0, 10.0));
        // No page to keep it on: the flow's own answer.
        assert_eq!(flow.whole_on(None).locate(95.0), (0, 100.0));
    }

    #[test]
    fn a_line_over_a_boundary_moves_with_everything_below_it() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.03;
        with_pages("", 0.0, |pages| {
            let flow = pages.flow;
            let moves_of = |paging: Paging, base: f32, lines: &[(f32, f32)]| {
                LineMoves::new(base, lines, |top, h| pages.next_start(paging, top, h))
            };
            // 30 pt lines from 10: the third one ends at 100, the seventh
            // would be cut at 200.
            let lines: Vec<(f32, f32)> = (0..7).map(|i| (10.0 + 30.0 * i as f32, 30.0)).collect();
            let moves = moves_of(flow, 0.0, &lines);
            assert_eq!(moves.at(40.0), 0.0);
            assert_eq!(moves.at(99.0), 0.0, "ends at the boundary: {moves:?}");
            assert_eq!(moves.at(130.0), 0.0);
            assert!(near(moves.at(190.0), 10.0), "{moves:?}");
            assert!(near(moves.growth(10.0, 210.0), 10.0));
            assert_eq!(moves.growth(10.0, 180.0), 0.0);

            // The box itself moved: its lines are cut from there.
            let moves = moves_of(flow, 5.0, &lines);
            assert_eq!(moves.at(10.0), 5.0);
            assert!(near(moves.at(70.0), 30.0), "{moves:?}");

            // Rounding leaves a line a hair above the boundary: it starts
            // the next page all the same. A line taller than a page stays.
            let moves = moves_of(flow, 0.0, &[(99.999, 20.0), (130.0, 101.0)]);
            assert!(moves.at(99.999) > 0.0 && moves.at(130.0) < 0.03);

            // In a cell only lines over the page's own bottom edge move.
            let in_cell = Paging {
                runs_on: true,
                ..flow.whole_on(Some(1))
            };
            let moves = moves_of(in_cell, 0.0, &[(95.0, 20.0), (190.0, 20.0)]);
            assert_eq!(moves.at(95.0), 0.0);
            assert!(near(moves.at(190.0), 10.0));
            assert_eq!(in_cell.locate(95.0), (1, -5.0));
            assert_eq!(in_cell.locate(210.0), (2, 10.0));
        });
    }

    #[test]
    fn a_line_that_shows_whole_in_the_page_margin_stays() {
        // 80 pt of content between margins of 10 pt.
        with_pages("", 10.0, |pages| {
            let next = |top: f32, h: f32| pages.next_start(pages.flow, top, h);
            assert_eq!(next(75.0, 15.0), None, "ends at the sheet's edge");
            assert!(next(75.0, 15.2).is_some_and(|y| (y - 80.0).abs() < 0.03));
            // It would be in the margin whole: a line of the next page.
            assert!(next(79.99, 5.0).is_some());
        });
    }

    #[test]
    fn a_container_on_one_page_takes_any_artwork_with_it() {
        for box_ in [
            art(-10.0, 90.0, 220.0, 120.0),
            art(0.0, 500.0, 10.0, 900.0),
            art(0.0, 90.0, 0.0, 0.0),
        ] {
            assert_eq!(page_of("", 0.0, (100.0, 100.4), box_), Some(1));
        }
    }

    #[test]
    fn a_container_over_pages_asks_the_bleed_of_the_top_edges_page() {
        // Touching all four edges, and a hair over each of them.
        assert_eq!(
            page_of(BLEED, 0.0, TALL, art(-10.0, 0.0, 220.0, 110.0)),
            Some(0)
        );
        assert_eq!(
            page_of(BLEED, 0.0, (100.0, 250.0), art(-10.0, 90.0, 220.0, 120.0)),
            Some(1)
        );
        for over in [
            art(-10.1, 0.0, 100.0, 50.0),
            art(0.0, 0.0, 210.1, 50.0),
            art(0.0, 0.0, 100.0, 110.1),
        ] {
            assert_eq!(page_of(BLEED, 0.0, TALL, over), None, "{over:?}");
        }
        assert_eq!(
            page_of(BLEED, 0.0, (100.0, 250.0), art(0.0, 89.9, 100.0, 50.0)),
            None
        );
        // Without bleed nothing is kept, not even a box that fits.
        assert_eq!(page_of("", 0.0, TALL, art(0.0, 10.0, 10.0, 10.0)), None);
        // One side with bleed is enough to have a bleed area.
        assert_eq!(
            page_of(
                "@page { bleed-bottom: 10pt }",
                0.0,
                TALL,
                art(0.0, 95.0, 10.0, 15.0)
            ),
            Some(0)
        );
    }

    #[test]
    fn a_top_edge_outside_the_container_counts_as_its_nearest_edge() {
        // Above: the container's top. Below: its bottom, which is on the
        // last page it covers even when it ends at the boundary.
        assert_eq!(
            page_of(BLEED, 0.0, (100.0, 150.0), art(0.0, 95.0, 10.0, 8.0)),
            Some(1)
        );
        assert_eq!(
            page_of(BLEED, 0.0, (0.0, 200.0), art(0.0, 201.0, 10.0, 8.0)),
            Some(1)
        );
    }

    #[test]
    fn margins_count_as_page_area() {
        // 80 pt of content per page: 82 is 2 pt into page 2.
        assert_eq!(
            page_of(BLEED, 10.0, TALL, art(10.0, 82.0, 20.0, 5.0)),
            Some(1)
        );
        // 78 pt down page 1, over the content bottom but inside the page.
        assert_eq!(
            page_of(BLEED, 10.0, TALL, art(10.0, 78.0, 20.0, 15.0)),
            Some(0)
        );
    }

    #[test]
    fn a_box_with_no_area_or_no_finite_place_is_not_kept() {
        for box_ in [
            art(0.0, 10.0, 0.0, 10.0),
            art(0.0, 10.0, 10.0, 0.0),
            art(f32::NAN, 10.0, 10.0, 10.0),
            art(0.0, f32::INFINITY, 10.0, 10.0),
            art(0.0, 10.0, f32::INFINITY, 10.0),
        ] {
            assert_eq!(page_of(BLEED, 0.0, TALL, box_), None, "{box_:?}");
        }
    }

    #[test]
    fn touching_still_fits_far_down_the_strip() {
        // Page 301 of a long document: the sums carry rounding there.
        let page = 300.0 * 93.3;
        let margins = Margins::uniform(0.0);
        let sheet = parse_stylesheet("@page { bleed: 11.34pt }");
        let pages = ArtworkPages {
            out_of_flow: &OutOfFlow::default(),
            flow: Paging::flow(93.3, margins),
            page_rules: &sheet.page_rules,
            page_names: &BTreeMap::new(),
            base: PageBase::unpinned(PageSize::custom(200.0, 93.3), margins),
            spread_grid: None,
        };
        let cover = art(-11.34, page + 0.1 - 11.34, 222.68, 93.3 + 22.68 - 0.1);
        assert_eq!(pages.page_of((page + 0.1, 300.0), cover), Some(300));
    }
}
