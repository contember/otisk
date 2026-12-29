//! Block layout entry points + the public types.
//!
//! See the module-level docs for the architecture. This file:
//!
//! * defines [`Rect`] and [`LayoutTree`];
//! * defines the [`InlineMeasurer`] trait, implemented for real text by
//!   [`crate::inline::EngineInlineMeasurer`] (and a
//!   [`NoopInlineMeasurer`] that returns 0 height, for tests);
//! * exposes [`layout`] (no-op inline measurer) and
//!   [`layout_with_inline_measure`] (takes the measurer);
//! * drives the three-stage pipeline inside `layout_with_inline_measure`:
//!     1. build a taffy tree out of the block boxes (see [`super::taffy_bridge`]);
//!     2. compute layout (taffy 0.10's `compute_layout_with_measure` with a
//!        measure closure that consults the [`InlineMeasurer`] for any block
//!        whose children are all Inline / Text);
//!     3. apply the post-passes: margin collapse
//!        ([`super::margin_collapse`]), `margin: auto` and inline-level
//!        replaced alignment.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use taffy::prelude::*;

use crate::auto_margin::resolve_auto_margins;
use crate::margin_collapse::collapse_margins;
use crate::taffy_bridge::{
    build_cell_subtree_taffy_tree, build_subtree_taffy_tree, build_taffy_tree,
    measure_flex_replaced, resolve_calc_widths, PercentHeightCtx, TaffyMapping,
};
use crate::text_align_replaced::align_inline_replaced;
use otisk_box_tree::tree::{Box, BoxArena, BoxId};

/// Empty table-sizes map used by the no-pre-pass overloads
/// ([`layout`], [`layout_with_inline_measure`]). Issue 39's table
/// pre-pass goes through [`layout_with_table_sizes`] which threads a
/// real map.
fn empty_table_sizes() -> BTreeMap<BoxId, (f32, f32)> {
    BTreeMap::new()
}

/// A laid-out box rectangle in **page-relative** coordinates, in
/// points. Origin is top-left of the content area; `+y` goes down (the
/// same orientation taffy reports and the PDF emit pass will flip
/// downstream).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Distance from the page content origin to the box's border-box
    /// left edge, in points.
    pub x: f32,
    /// Distance from the page content origin to the box's border-box
    /// top edge, in points.
    pub y: f32,
    /// Border-box width in points.
    pub w: f32,
    /// Border-box height in points.
    pub h: f32,
}

impl Rect {
    /// `true` if `self` fully contains `other` (closed-interval — touching
    /// edges count as inside). Used by tests.
    #[must_use]
    pub fn contains(&self, other: Rect) -> bool {
        let eps = 1e-3;
        other.x + eps >= self.x
            && other.y + eps >= self.y
            && other.x + other.w <= self.x + self.w + eps
            && other.y + other.h <= self.y + self.h + eps
    }
}

/// Issue 357 — the **used** (taffy-resolved) margin and padding of one
/// box whose computed style carries a percent margin/padding sidecar
/// ([`otisk_style::computed::style::PercentEdges`]). Harvested from
/// taffy's per-node `Layout` (taffy resolves every percent side —
/// vertical included — against the parent's content **width**, exactly
/// CSS 2.1 §8.3/§8.4) so the engine-side post-passes and the emit
/// surface agree bit-for-bit with the rects taffy produced.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UsedEdges {
    /// Used `margin-*` in points (`auto` sides resolved to `0`, the
    /// same convention the computed style uses).
    pub margin: otisk_style::computed::style::Edges,
    /// Used `padding-*` in points.
    pub padding: otisk_style::computed::style::Edges,
}

/// The deterministic output of one layout pass.
///
/// `boxes` is a [`BTreeMap`] (not [`std::collections::HashMap`]) so
/// iteration order is byte-stable across runs — the spec §4.4 / Phase 0
/// determinism requirement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutTree {
    /// One [`Rect`] per laid-out block-level [`BoxId`]. Inline / text
    /// boxes contribute height to their containing block via the
    /// [`InlineMeasurer`] but do not get their own entry.
    pub boxes: BTreeMap<BoxId, Rect>,
    /// Issue 357 — used margin/padding per box, present **only** for
    /// boxes whose style declares a percent margin/padding side, and
    /// for flex items with an `auto` margin (the map stays empty for
    /// every other document, keeping the WASM-parity baseline
    /// byte-identical). Consumers read through
    /// [`Self::used_margin`] / [`Self::used_padding`], which fall back
    /// to the computed style's plain-pt edges.
    pub used_edges: BTreeMap<BoxId, UsedEdges>,
}

impl LayoutTree {
    /// Render the layout to a stable line-oriented string for the
    /// determinism test and ad-hoc debugging.
    ///
    /// Format: one `BoxId N: x=.. y=.. w=.. h=..` line per box, sorted by
    /// `BoxId` (the `BTreeMap` already iterates in that order).
    #[must_use]
    pub fn format(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (id, r) in &self.boxes {
            let _ = writeln!(
                out,
                "BoxId({}): x={:.4} y={:.4} w={:.4} h={:.4}",
                id.0, r.x, r.y, r.w, r.h
            );
        }
        out
    }

    /// Issue 357 — the box's **used** `margin-*` in points. Falls back
    /// to the computed style's plain-pt edges when the box has no
    /// percent sidecar entry (the universal pre-357 case), so callers
    /// can route every margin read through this helper without
    /// affecting percent-free documents.
    #[must_use]
    pub fn used_margin(
        &self,
        id: BoxId,
        style: &otisk_style::computed::style::ComputedStyle,
    ) -> otisk_style::computed::style::Edges {
        match self.used_edges.get(&id) {
            Some(u) => u.margin,
            None => style.margin,
        }
    }

    /// Issue 357 — the box's **used** `padding-*` in points. See
    /// [`Self::used_margin`].
    #[must_use]
    pub fn used_padding(
        &self,
        id: BoxId,
        style: &otisk_style::computed::style::ComputedStyle,
    ) -> otisk_style::computed::style::Edges {
        match self.used_edges.get(&id) {
            Some(u) => u.padding,
            None => style.padding,
        }
    }
}

/// Supplies the inline-content sizes of a block whose children are all
/// inline-level (`Box::Inline` / `Box::Text` and atomic inlines).
///
/// The question it answers: "given this `BoxId` and an available content
/// width in points, how tall does its inline content need to be?".
/// [`crate::inline::EngineInlineMeasurer`] answers it by shaping
/// (rustybuzz) and line-breaking (Knuth–Plass) the box's text;
/// [`NoopInlineMeasurer`] returns `0.0`.
pub trait InlineMeasurer {
    /// Return the height in points required to lay out the inline content
    /// of `block` at `available_width_pt`. Implementations are pure
    /// (idempotent); taffy may call this multiple times per box.
    fn measure_inline_height(&mut self, block: BoxId, available_width_pt: f32) -> f32;

    /// GH issue #101: tell the measurer the definite content height
    /// (points) of the inline formatting context root `block`, or `None`
    /// when it is indefinite. An atomic inline `<svg>` / `<img>` with a
    /// percentage `height` resolves against it (CSS 2.1 §10.5). The
    /// layout driver calls this before taffy measures `block`, and again
    /// with the post-flexing size when CSS Flexbox 1 §9.8 makes a flex
    /// item's height definite only after the flex algorithm ran.
    ///
    /// The default is a no-op: measurers that do not size replaced
    /// elements (the test stubs) keep their behaviour.
    fn set_percent_height_basis(&mut self, _block: BoxId, _basis_pt: Option<f32>) {}

    /// Whether the time the layout pass may take is used up. The layout
    /// driver then stops solving and returns a meaningless tree, which the
    /// caller must discard. The default never runs out.
    fn out_of_time(&self) -> bool {
        false
    }

    /// Issue 272 — return the intrinsic max-content width in points for
    /// the inline content of `block`. Equivalent to laying out the
    /// content with unbounded width and measuring the longest line's
    /// rightmost glyph extent. CSS Sizing 3 §5.1 calls this the
    /// `max-content` inline size.
    ///
    /// Used by the taffy bridge measure closure to implement CSS 2.1
    /// §10.3.7 shrink-to-fit width for `position: absolute` elements
    /// whose `width: auto` and only one of `left` / `right` is
    /// specified. Without this, taffy 0.10 has no native shrink-to-fit
    /// for absolute children and stretches the box to the full
    /// available width — see `.plans/pdfx4-engine/issues/272-…`.
    ///
    /// The default impl returns `0.0` (used by [`NoopInlineMeasurer`] and
    /// the test stubs); only the absolute shrink-to-fit code path
    /// consults this value.
    /// [`crate::inline::EngineInlineMeasurer`] overrides it to
    /// return the real shaped-text extent so production rendering
    /// places the element's right / bottom edge correctly.
    fn measure_inline_max_content_width(&mut self, _block: BoxId) -> f32 {
        0.0
    }

    /// Issue 361 (task 4) — return the intrinsic **min-content** width in
    /// points for the inline content of `block`: the widest single
    /// unbreakable unit (longest word, or longest syllable + hyphen when
    /// hyphenation applies). CSS Sizing 3 §5.1's "min-content inline
    /// size".
    ///
    /// Used by the taffy bridge measure closure to answer
    /// `AvailableSpace::MinContent` queries. taffy issues those when
    /// resolving a flex item's **automatic minimum size** (CSS Flexbox 1
    /// §4.5 `min-width: auto`); pre-361 the closure returned `0.0`, so
    /// `flex-shrink` could compress a text item below its longest word
    /// and the line-breaker then overflowed every line. Issue 391's
    /// §10.3.9 shrink-to-fit needs the same measurement (`min(max(
    /// preferred minimum, available), preferred)`) — keep this helper as
    /// the shared min-content source.
    ///
    /// The default impl returns `0.0` (used by [`NoopInlineMeasurer`] and
    /// the test stubs). [`crate::inline::EngineInlineMeasurer`] overrides
    /// it with the real shaped measurement.
    fn measure_inline_min_content_width(&mut self, _block: BoxId) -> f32 {
        0.0
    }
}

/// Issue 272 — detect the CSS 2.1 §10.3.7 shrink-to-fit corner case
/// for `position: absolute` (and `fixed`, which we collapse to
/// `Absolute` in the bridge) elements on the horizontal axis.
///
/// Returns `true` when the element is positioned out of flow with
/// `width: auto` and exactly one of `inset.left` / `inset.right` is
/// `auto` (i.e. the author specified one anchor edge but not a width).
/// Per spec the used width is the shrink-to-fit content width and the
/// resolution equation chooses the unset edge:
///
/// * `left: auto, right: L` → width = shrink-to-fit; x = parent.w − L − width
/// * `left: L, right: auto` → width = shrink-to-fit; x = L
///
/// taffy 0.10's flexbox-absolute algorithm has no native shrink-to-fit
/// for this case (it only computes width from BOTH insets when both are
/// definite — see `compute/flexbox.rs::perform_absolute_layout_on_absolute_children`).
/// The taffy bridge measure closure consults this helper to swap in
/// an intrinsic max-content width via
/// [`InlineMeasurer::measure_inline_max_content_width`] when it fires.
fn is_shrink_to_fit_absolute_horizontal(style: &Style) -> bool {
    style.position == Position::Absolute
        && style.size.width.is_auto()
        && (style.inset.left.is_auto() ^ style.inset.right.is_auto())
}

/// The Phase 1 default — every inline measurement returns `0.0`.
///
/// Issue 17 swaps this for a real shaping + line-breaking pass. Using the
/// no-op keeps every Phase 1 layout test purely about block-level metrics
/// (positions, margins, percentages); the inline pixels arrive separately.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopInlineMeasurer;

impl InlineMeasurer for NoopInlineMeasurer {
    fn measure_inline_height(&mut self, _block: BoxId, _available_width_pt: f32) -> f32 {
        0.0
    }
}

/// Lay out the block tree with no inline content (every block whose
/// children are inline / text gets `height = 0` for that content).
///
/// Convenience wrapper around [`layout_with_inline_measure`] using
/// [`NoopInlineMeasurer`]. Useful for the box-tree-level layout tests
/// in this issue; the production pipeline (Issue 22) will always plug
/// Issue 17's measurer in.
#[must_use]
pub fn layout(arena: &BoxArena, content_width_pt: f32) -> LayoutTree {
    let mut measurer = NoopInlineMeasurer;
    layout_with_inline_measure(arena, content_width_pt, &mut measurer)
}

/// Lay out the block tree with a caller-supplied inline measurer.
///
/// Three stages, in order:
///
/// 1. **Build.** Walk the [`BoxArena`] and emit one taffy node per
///    `Box::Block`. `Display::Inline` / `Display::InlineBlock` /
///    `Box::Text` nodes do **not** get taffy nodes — their height is
///    folded into the nearest ancestor block via the inline measurer.
/// 2. **Compute.** Call `taffy::compute_layout_with_measure` at
///    `(Definite(content_width_pt), MaxContent)`. The measure closure
///    asks `inline_measurer` whenever taffy encounters a "leaf" block —
///    i.e. one with no taffy children — and the original box had
///    inline / text children.
///    Percentage widths are resolved by taffy itself, against each
///    box's containing block; a `calc(p% + offset)` width gets one
///    more compute once that containing block is known (see
///    `taffy_bridge::resolve_calc_widths`).
/// 3. **Post-pass.** Walk the resolved tree and apply the fix-up taffy
///    does not do natively (see [`super::margin_collapse`]): adjacent
///    block margins (sibling/sibling, parent/first-child,
///    parent/last-child) collapse per CSS 2.1 §8.3.1. `taffy` is asked
///    to emit flex column (no collapse); we collapse ourselves here.
#[must_use]
pub fn layout_with_inline_measure(
    arena: &BoxArena,
    content_width_pt: f32,
    inline_measurer: &mut dyn InlineMeasurer,
) -> LayoutTree {
    layout_with_table_sizes(
        arena,
        content_width_pt,
        &empty_table_sizes(),
        inline_measurer,
    )
}

/// Issue 39 entry point — like [`layout_with_inline_measure`] but
/// accepts a pre-computed `table_sizes` map produced by the table
/// pre-pass ([`crate::table::compute_table_layouts`] derives
/// it). The map keys are `Box::Table { kind: Wrapper }` ids; values
/// are the `(width, height)` the wrapper should occupy in the
/// surrounding block flow. Wrappers not in the map collapse to
/// zero-sized leaves.
///
/// Callers that don't have tables (or do not need the integration —
/// the standard [`layout_with_inline_measure`] surface) get the same
/// result by passing an empty map.
#[must_use]
pub fn layout_with_table_sizes(
    arena: &BoxArena,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    inline_measurer: &mut dyn InlineMeasurer,
) -> LayoutTree {
    let TaffyMapping {
        tree,
        root,
        node_to_box,
        ..
    } = build_and_compute(arena, content_width_pt, inline_measurer, |ph| {
        build_taffy_tree(arena, content_width_pt, table_sizes, ph)
    });

    // Walk the resolved tree and harvest one Rect per block (plus the
    // Issue 357 used margin/padding for percent-sidecar boxes).
    let mut boxes: BTreeMap<BoxId, Rect> = BTreeMap::new();
    let mut used_edges: BTreeMap<BoxId, UsedEdges> = BTreeMap::new();
    collect_rects(
        arena,
        &tree,
        root,
        0.0,
        0.0,
        &node_to_box,
        &mut boxes,
        &mut used_edges,
    );

    let mut layout_tree = LayoutTree { boxes, used_edges };

    // Post-passes.
    //
    // **Margin collapse.** taffy 0.10's *block* algorithm collapses
    // adjacent block margins on its own, but `taffy_bridge` deliberately
    // emits `Display::Flex` (column) instead: flex items do not collapse,
    // giving us a clean additive stack that this post-pass then folds
    // per CSS 2.1 §8.3.1 (sibling, parent/first-child, parent/last-child).
    // See `super::margin_collapse` for the three documented cases.
    collapse_margins(arena, &mut layout_tree);
    // Issue 301: CSS 2.1 §10.3.3 horizontal `margin: auto` resolution.
    // Runs after margin collapse (it only touches the x axis, so the two
    // are order-independent on the y axis).
    resolve_auto_margins(arena, &mut layout_tree);
    // GH issue #31: CSS 2.1 §16.2 `text-align` over inline-level
    // replaced children (`<img>`, `inline-block` `<svg>`). They are
    // block-shaped taffy leaves per the Issue 42.1 deviation and so
    // never reach the inline pipeline's per-line re-alignment; this
    // pass slides them inside their containing block's content box.
    align_inline_replaced(arena, &mut layout_tree);

    layout_tree
}

/// GH issue #101: build the taffy tree with `build` and lay it out,
/// rebuilding while the flex algorithm revealed definite flex item
/// heights (CSS Flexbox 1 §9.8) that a percentage height in the item's
/// subtree resolves against.
///
/// The bridge only flags an item when such a percentage exists (see
/// [`PercentHeightCtx`]), so an ordinary document builds and lays out
/// exactly once. Each rebuild seeds the flexed heights measured so far;
/// the loop is bounded by the nesting depth of such items, capped for
/// safety.
///
/// After each compute, [`resolve_calc_widths`] replaces every
/// `calc(p% + offset)` width with its exact length and the tree is laid
/// out again, so the boxes' contents and siblings see the final width.
/// Only documents with such a width compute more than once here.
fn build_and_compute(
    arena: &BoxArena,
    content_width_pt: f32,
    inline_measurer: &mut dyn InlineMeasurer,
    build: impl Fn(&mut PercentHeightCtx) -> TaffyMapping,
) -> TaffyMapping {
    const MAX_REBUILDS: usize = 4;
    let mut ph = PercentHeightCtx::default();
    let mut mapping = build(&mut ph);
    for pass in 0..=MAX_REBUILDS {
        for (&block, &basis) in &ph.ifc_bases {
            inline_measurer.set_percent_height_basis(block, basis);
        }
        stop_when_out_of_time(|| {
            compute_with_inline_measure(&mut mapping, content_width_pt, inline_measurer);
        });
        // Bounded by the nesting depth of calc widths: each round fixes
        // the boxes whose containing block was already final.
        for _ in 0..MAX_REBUILDS {
            if !resolve_calc_widths(arena, &mut mapping) {
                break;
            }
            stop_when_out_of_time(|| {
                compute_with_inline_measure(&mut mapping, content_width_pt, inline_measurer);
            });
        }
        if pass == MAX_REBUILDS
            || inline_measurer.out_of_time()
            || ph
                .post_flex_definite
                .iter()
                .all(|id| ph.flexed.contains_key(id))
        {
            break;
        }
        let mut flexed = std::mem::take(&mut ph.flexed);
        let mut flexed_outer = std::mem::take(&mut ph.flexed_outer);
        for (&node, &box_id) in &mapping.node_to_box {
            if !ph.post_flex_definite.contains(&box_id) || flexed.contains_key(&box_id) {
                continue;
            }
            let Ok(l) = mapping.tree.layout(node) else {
                continue;
            };
            let content =
                l.size.height - l.padding.top - l.padding.bottom - l.border.top - l.border.bottom;
            flexed.insert(box_id, content.max(0.0));
            flexed_outer.insert(box_id, l.size.height);
        }
        ph = PercentHeightCtx::with_flexed(flexed, flexed_outer);
        mapping = build(&mut ph);
    }
    mapping
}

/// Run taffy over `mapping`, sizing inline-content leaves through
/// `inline_measurer` and replaced flex items through
/// [`measure_flex_replaced`].
fn compute_with_inline_measure(
    mapping: &mut TaffyMapping,
    content_width_pt: f32,
    inline_measurer: &mut dyn InlineMeasurer,
) {
    let TaffyMapping {
        tree,
        root,
        node_to_box,
        leaf_inline_boxes,
        flex_replaced_leaves,
    } = mapping;
    let root = *root;

    // Reverse map for the measure closure — given a taffy NodeId, what
    // BoxId did it come from? `node_to_box` is the authoritative mapping;
    // we just borrow it.
    let measure_lookup = &*node_to_box;
    let leaf_inline_set = &*leaf_inline_boxes;
    let flex_replaced = &*flex_replaced_leaves;

    tree.compute_layout_with_measure(
        root,
        Size {
            width: AvailableSpace::Definite(content_width_pt),
            height: AvailableSpace::MaxContent,
        },
        |known_dimensions, available_space, node_id, _ctx: Option<&mut ()>, style| {
            if inline_measurer.out_of_time() {
                leave_layout();
            }
            if let Size {
                width: Some(w),
                height: Some(h),
            } = known_dimensions
            {
                return Size {
                    width: w,
                    height: h,
                };
            }
            // Issue 365 — a replaced flex item (`<img>` / block `<svg>`)
            // sizes through the aspect-ratio-preserving measurer so
            // flex-shrink keeps the cross axis proportional and
            // `align-self: stretch` transfers the stretched cross back to
            // the main axis. Block-context images are never registered
            // here (their leaf carries definite lengths), so their emit
            // is byte-identical.
            if let Some(&(iw_pt, ih_pt)) = flex_replaced.get(&node_id) {
                return measure_flex_replaced(known_dimensions, iw_pt, ih_pt);
            }
            // Only blocks that originally had inline / text children
            // delegate to the measurer. Pure-block parents return 0 (their
            // height is the sum of their children's heights, which taffy
            // computes on its own).
            let Some(box_id) = measure_lookup.get(&node_id).copied() else {
                return Size::ZERO;
            };
            if !leaf_inline_set.contains(&box_id) {
                return Size::ZERO;
            }
            // Width / height selection:
            //
            // * **Known width.** taffy decided the size — pass it through
            //   and run the inline measurer to compute the resulting
            //   height for that exact width.
            // * **Issue 272 — shrink-to-fit absolute.** When the leaf is
            //   `position: absolute` with `width: auto` and only one of
            //   `inset.left` / `inset.right` is specified (CSS 2.1 §10.3.7
            //   shrink-to-fit), taffy 0.10 has no native shrink-to-fit
            //   for absolute children: it calls this measurer with
            //   `available_space.width = Definite(container_width)` and
            //   uses whatever we return as the box's used width. The
            //   default arm below would echo back the container width,
            //   stretching the element to fill the parent and anchoring
            //   it at the wrong corner. The branch here measures the
            //   intrinsic max-content width instead (via the new
            //   `measure_inline_max_content_width` trait method) so
            //   taffy then computes
            //     `x = parent.w − inset.right − intrinsic_width`
            //   per CSS Positioned Layout 3 §3.
            // * **Definite available_space.** taffy is laying out in a
            //   sized parent — use the parent's available width for the
            //   measure.
            // * **Indefinite (MaxContent).** taffy is querying the
            //   *intrinsic max-content* width of the content so it can
            //   size a flex item or a shrink-to-fit container. Issue
            //   280: we must return the real intrinsic max-content
            //   width (longest line's rightmost glyph extent) — CSS
            //   Sizing 3 §5.1's "max-content inline size" — otherwise
            //   a flex item whose `width: auto` and `flex-basis: auto`
            //   computes to 0 main-size, drops to 0 width, and the
            //   text inside is clipped to zero. The earlier Phase 2
            //   placeholder returned 0 to avoid the *full page width*
            //   (a previously-broken fallback) swamping flex distribu-
            //   tion; the proper fix is to return the real max-content
            //   here. Items with `flex: 1` / `flex-basis: 0` ignore
            //   this query (the explicit basis wins), so existing
            //   `flex-grow` parity is preserved.
            // * **Indefinite (MinContent).** Issue 361 (task 4) — return
            //   the real intrinsic *min-content* width (longest
            //   unbreakable unit). taffy asks this when resolving a flex
            //   item's automatic minimum size (CSS Flexbox 1 §4.5
            //   `min-width: auto`); the previous `0.0` placeholder let
            //   `flex-shrink` compress a text item below its longest
            //   word, overflowing every line. Issue 391's §10.3.9
            //   shrink-to-fit reuses the same measurer.
            //
            // Height is always taken from the inline measurer at the
            // resolved width. The cache shaves the repeat cost.
            let is_shrink_to_fit_absolute = is_shrink_to_fit_absolute_horizontal(style);
            let width = known_dimensions.width.unwrap_or_else(|| {
                if is_shrink_to_fit_absolute {
                    inline_measurer.measure_inline_max_content_width(box_id)
                } else {
                    match available_space.width {
                        AvailableSpace::Definite(w) => w,
                        AvailableSpace::MaxContent => {
                            inline_measurer.measure_inline_max_content_width(box_id)
                        }
                        AvailableSpace::MinContent => {
                            inline_measurer.measure_inline_min_content_width(box_id)
                        }
                    }
                }
            });
            let height = if width > 0.0 {
                inline_measurer.measure_inline_height(box_id, width)
            } else {
                0.0
            };
            Size { width, height }
        },
    )
    .expect("taffy: compute_layout");
}

/// The payload [`leave_layout`] unwinds with.
struct OutOfTime;

/// Leave a running taffy solve from inside its measure callback.
///
/// taffy has no way to cancel a solve, and one can take exponentially long:
/// nested grids are measured several times per level. Unwinding is the only
/// way out. It bypasses the panic hook, so nothing is printed. Where panics
/// abort (`panic = "abort"`, wasm) this does nothing and the solve goes on.
fn leave_layout() {
    if cfg!(panic = "unwind") {
        std::panic::resume_unwind(std::boxed::Box::new(OutOfTime));
    }
}

/// Run `solve`, returning early when [`leave_layout`] is called inside it.
/// Any other panic passes through.
fn stop_when_out_of_time(solve: impl FnOnce()) {
    // Unwind safety: what `solve` leaves half done is the taffy tree and the
    // measurer's caches, and the caller discards both after a timeout.
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(solve)) {
        if !payload.is::<OutOfTime>() {
            std::panic::resume_unwind(payload);
        }
    }
}

/// Issue 259 — block-formatting-context sub-layout for a single
/// table cell whose children contain at least one block-shaped box.
///
/// Returns a [`LayoutTree`] keyed by descendant `BoxId` whose
/// coordinates are **relative to the cell's content-box top-left**
/// (i.e. NOT page-relative; the assembler adds the cell's outer
/// position before emitting fragments). The synthetic root taffy node
/// is mapped to `cell_id`, so the cell's entry in the returned tree
/// carries the rolled-up content height the table-height pass uses.
///
/// `content_width_pt` is the cell's content-box width (= `cell.w −
/// padding_lr − border_lr`). The synthetic root has zero padding /
/// border / margin so descendants' `x` coordinates sit at the
/// content-box edge.
///
/// The full block layout pipeline runs: taffy compute → margin
/// collapse. CSS 2.1 §17.5.1 explicitly says BFCs
/// established by cells DO collapse adjacent block-child margins per
/// §8.3.1 — the standard `collapse_margins` post-pass handles it.
///
/// Cells whose children are inline-only (or empty) MUST NOT route
/// through this entry point — the caller (`layout::table::try_layout_table`)
/// gates on `arena.block_bearing_cells.contains(cell_id)`.
#[must_use]
pub fn layout_cell_subtree(
    arena: &BoxArena,
    cell_id: BoxId,
    content_width_pt: f32,
    inline_measurer: &mut dyn InlineMeasurer,
) -> LayoutTree {
    layout_cell_subtree_with_table_sizes(
        arena,
        cell_id,
        content_width_pt,
        &empty_table_sizes(),
        inline_measurer,
    )
}

/// Issue 259 — block sub-layout entry point that also threads a
/// `table_sizes` map for nested `<table>` wrappers inside the cell.
/// Nested tables inside a block-bearing cell are sized by the
/// outer-pass [`crate::table::compute_table_layouts`] call;
/// pass that pass's table-sizes map through so nested wrappers
/// resolve to their pre-computed `(width, height)`.
///
/// Issue 350 — `try_layout_table`'s block-bearing-cell path is the
/// live call site: it lays out every nested wrapper inside the cell
/// FIRST (depth-first, re-entering the pre-pass walk), then calls
/// here with the accumulated sizes. Passing an empty map collapses
/// every nested wrapper to a zero leaf — the pre-350 "nested tables
/// render NOTHING" bug — so only nested-table-free sub-layouts (the
/// Issue 287 margin-box path, unit tests) may do that.
#[must_use]
pub fn layout_cell_subtree_with_table_sizes(
    arena: &BoxArena,
    cell_id: BoxId,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    inline_measurer: &mut dyn InlineMeasurer,
) -> LayoutTree {
    // Issue 287 — the generic "fresh block-formatting-context sub-
    // layout at a constrained content_width" machinery now lives in
    // [`layout_subtree_at`]; the cell-subtree entry point adds the
    // Issue 278 float-reclaim post-pass on top.
    let mut layout_tree = layout_subtree_at(
        arena,
        cell_id,
        content_width_pt,
        table_sizes,
        SubtreeRootShape::Cell,
        inline_measurer,
    );
    // Issue 278 — float reclaim inside the cell's BFC. Taffy lays out
    // `float: left | right` block children as ordinary flex-column
    // siblings, which stacks them vertically and inflates the cell's
    // content height. CSS 2.1 §9.5 places opposite-side floats on the
    // same line box; CSS 2.1 §9.5.2 lets `clear: *` advance past prior
    // float bottoms. The main BFC handles this at page-assemble time
    // via `compute_float_placements` + the `pending_float_anchor`
    // reclaim in `layout_document_with_links`, but the cell sub-layout
    // doesn't reach that path — see Issue 278 spec for the catalogue
    // productdisplay symptom (engine cell ~43pt, Chrome ~28pt).
    //
    // This step is cell-specific: a body-flow BFC reclaim is owned by
    // the document-assemble pass, and a margin-box re-paint sub-layout
    // (Issue 287) deliberately does NOT run the float-reclaim — running
    // elements inside a margin box don't establish a top-level float
    // BFC in any extant fixture, so the cell-only restriction keeps
    // the post-pass surface narrow.
    apply_float_reclaim(arena, cell_id, &mut layout_tree);
    layout_tree
}

/// Issue 287 — taffy-tree shape selector for [`layout_subtree_at`].
///
/// Two BFC sub-layout shapes ship in the engine today:
///
/// * **Cell** — the cell-subtree case from Issue 259. The taffy tree
///   synthesises a Flex/Column "cell content-box" root whose children
///   are the cell's children; the cell's own padding + border are
///   applied OUTSIDE the sub-layout by the table-layout pass. Used for
///   `<td>` blocks that contain a block child.
/// * **OwnDisplay** — the Issue 287 margin-box case. The taffy tree
///   roots at `root_id` itself via [`crate::taffy_bridge::build_subtree_taffy_tree`],
///   so the root's own `display` (e.g. `flex`) drives the layout. Used
///   for running elements re-painted in `@page` margin boxes — the
///   `<footer display:flex>` carrier needs its own flex semantics, not
///   a synthetic block container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtreeRootShape {
    /// Synthesise a flex/column root whose children are `root_id`'s
    /// children — the Issue 259 cell-subtree shape. The cell's own
    /// padding / border / margin are applied outside the sub-layout.
    Cell,
    /// Root the taffy tree at `root_id` itself — the Issue 287 margin-
    /// box shape. The root's own `display` / `padding` / `border` /
    /// `margin` are honoured natively by the sub-layout.
    OwnDisplay,
}

/// Issue 287 — generic "fresh block-formatting-context sub-layout at a
/// constrained content width" helper, factored out of
/// [`layout_cell_subtree_with_table_sizes`].
///
/// Runs the full block-layout pipeline (taffy build + compute_layout +
/// margin collapse) over the subtree rooted at
/// `root_id`, sized to `content_width_pt`. Returns a [`LayoutTree`]
/// keyed by descendant `BoxId` whose coordinates are **relative to the
/// (synthetic or honoured) root's top-left** (NOT page-relative; the
/// caller adds the slot's outer origin before emitting fragments).
///
/// The shape of the taffy tree is selected via `shape`:
///
/// * [`SubtreeRootShape::Cell`] — for the Issue 259 cell-subtree path
///   (`layout_cell_subtree_with_table_sizes`). The taffy tree gets a
///   synthetic Flex/Column root whose children are `root_id`'s
///   children; `root_id`'s own padding / border are applied outside
///   the sub-layout by the table-layout pass.
/// * [`SubtreeRootShape::OwnDisplay`] — for the Issue 287 margin-box
///   path (`crate::page::margin_box::emit_running_element_margin_box`).
///   The taffy tree roots at `root_id` itself, so the root's own
///   `display: flex` / `display: block` / `display: table` semantics
///   drive the layout. The running element's `<footer display:flex>`
///   carrier therefore lays out its children as flex items, NOT as
///   inline runs (the v1 MVP behaviour Issue 287 corrects).
///
/// `root_id` MUST point at a block-shaped variant the taffy bridge
/// can build (`Box::Block` / `Box::Flex` / `Box::Table { Cell }` for
/// the Cell shape; `Box::Block` / `Box::Flex` / `Box::Table { Wrapper }`
/// / `Box::Image` / `Box::Svg` for the OwnDisplay shape). The function
/// does not assert this — callers gate on the appropriate variant.
#[must_use]
pub fn layout_subtree_at(
    arena: &BoxArena,
    root_id: BoxId,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    shape: SubtreeRootShape,
    inline_measurer: &mut dyn InlineMeasurer,
) -> LayoutTree {
    // The measure closure is shared with the page path (Issue 365's
    // replaced flex items, Issue 272's shrink-to-fit absolute, Issues
    // 280 / 361's intrinsic widths all apply inside sub-layouts too).
    let TaffyMapping {
        tree,
        root,
        node_to_box,
        ..
    } = build_and_compute(arena, content_width_pt, inline_measurer, |ph| match shape {
        SubtreeRootShape::Cell => {
            build_cell_subtree_taffy_tree(arena, root_id, content_width_pt, table_sizes, ph)
        }
        SubtreeRootShape::OwnDisplay => {
            build_subtree_taffy_tree(arena, root_id, content_width_pt, table_sizes, ph)
        }
    });

    let mut boxes: BTreeMap<BoxId, Rect> = BTreeMap::new();
    let mut used_edges: BTreeMap<BoxId, UsedEdges> = BTreeMap::new();
    collect_rects(
        arena,
        &tree,
        root,
        0.0,
        0.0,
        &node_to_box,
        &mut boxes,
        &mut used_edges,
    );

    let mut layout_tree = LayoutTree { boxes, used_edges };
    // Reuse the post-passes: margin-collapse folds adjacent block-child
    // margins per CSS 2.1 §8.3.1 (§17.5.1 confirms cells, and by
    // extension every BFC, do NOT prevent the collapse).
    collapse_margins(arena, &mut layout_tree);
    // Issue 301 — §10.3.3 horizontal `margin: auto` inside the sub-tree
    // BFC (cell / margin-box re-paint). Resolves centring of definite-
    // width block children against the synthetic / honoured root's
    // content box.
    resolve_auto_margins(arena, &mut layout_tree);
    // GH issue #31 — §16.2 `text-align` over inline-level replaced
    // children, inside the sub-tree BFC as well (a centred `<img>` in a
    // `<td>` must centre exactly like one in the page flow).
    align_inline_replaced(arena, &mut layout_tree);
    layout_tree
}

/// Issue 278 — float reclaim post-pass for the BFC inside a `<td>`
/// (Issue 259). Walks every block in the cell's sub-layout
/// (`layout_tree`) bottom-up; for every block whose direct arena
/// children include at least one `float: left` / `float: right`
/// element, repositions floats per CSS 2.1 §9.5 and reclaims the
/// vertical space they would otherwise stack into.
///
/// The reclaim is local to each block: floats inside block P are
/// repositioned within P's CONTENT box (x against P's content left /
/// right edges, y from P's content top — i.e. inside P's border +
/// padding insets, Issue 335); the cell's outer position is untouched
/// (the table-layout pass owns it). After reclaim, P's height may
/// shrink — the change propagates to P's ancestors by re-sliding the
/// remaining children of each ancestor and recomputing the ancestor's
/// height.
///
/// Floats themselves are leaf for this pass: their own subtree
/// (typically inline-only content) is not re-laid-out. Inline-only
/// blocks are left alone — they carry no float / clear semantics on
/// their own children.
fn apply_float_reclaim(arena: &BoxArena, cell_id: BoxId, layout_tree: &mut LayoutTree) {
    use otisk_style::css::property::{ClearValue, FloatValue};

    // Collect direct block children of `block_id` from the arena. These
    // are the boxes whose positions we may reorder. Floats / clears
    // operate at this level.
    fn direct_block_children(arena: &BoxArena, block_id: BoxId) -> Vec<BoxId> {
        match arena.get(block_id) {
            Box::Block { children, .. } | Box::Table { children, .. } => children
                .iter()
                .copied()
                .filter(|c| {
                    matches!(
                        arena.get(*c),
                        Box::Block { .. }
                            | Box::Flex { .. }
                            | Box::Image { .. }
                            | Box::Svg { .. }
                            | Box::Table {
                                kind: otisk_box_tree::tree::TableKind::Wrapper,
                                ..
                            }
                    )
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    // DFS post-order so child blocks reclaim BEFORE their parent, then
    // the parent's height reflects the shrunk child.
    //
    // `is_subtree_root` is `true` only for `cell_id` itself: the cell's
    // sub-layout roots at a SYNTHETIC zero-padding/zero-border node (the
    // cell's own padding + border are applied OUTSIDE the sub-layout by
    // the table-layout pass — see `build_cell_subtree_taffy_tree`), so
    // the root's rect IS its content box and its style insets must not
    // be applied a second time here.
    fn walk(arena: &BoxArena, id: BoxId, is_subtree_root: bool, layout_tree: &mut LayoutTree) {
        let children = direct_block_children(arena, id);
        for c in &children {
            walk(arena, *c, false, layout_tree);
        }
        // First, reflow non-float blocks against their children's
        // (possibly shrunk) heights. This keeps siblings packed even
        // when a descendant lost vertical space to the float reclaim.
        reflow_against_child_heights(arena, id, is_subtree_root, &children, layout_tree);
        // Then apply float reclaim if this block has float children.
        reclaim_block(arena, id, is_subtree_root, &children, layout_tree);
    }

    /// Issue 335 — the parent's border + padding insets as
    /// `(left, top, right, bottom)`. The reclaim repositions children
    /// relative to the parent's BORDER-box rect (the only rect the
    /// sub-layout carries), so flow origins / float anchors must be
    /// offset to the CONTENT box and the recomputed auto height must be
    /// border-box (content extent + vertical insets). The synthetic
    /// sub-tree root reports zero on all four sides (see [`walk`]).
    fn parent_insets(
        arena: &BoxArena,
        layout_tree: &LayoutTree,
        id: BoxId,
        is_subtree_root: bool,
    ) -> (f32, f32, f32, f32) {
        if is_subtree_root {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let s = arena.get(id).style();
        // Issue 357 — percent padding reads through the used
        // (taffy-resolved) values.
        let padding = layout_tree.used_padding(id, s);
        (
            s.border.left.width + padding.left,
            s.border.top.width + padding.top,
            s.border.right.width + padding.right,
            s.border.bottom.width + padding.bottom,
        )
    }

    /// Re-pack a parent block's in-flow children when one of them lost
    /// height in a prior float-reclaim pass. Floats stay put — they're
    /// repositioned by [`reclaim_block`]. Each non-float child gets
    /// shifted so its new dy matches the prior sibling's new bottom
    /// (or 0 if it's the first non-float). Parent height = max over the
    /// new in-flow bottom and the same-side float bottoms.
    fn reflow_against_child_heights(
        arena: &BoxArena,
        block_id: BoxId,
        is_subtree_root: bool,
        children: &[BoxId],
        layout_tree: &mut LayoutTree,
    ) {
        use otisk_style::css::property::FloatValue;
        if children.is_empty() {
            return;
        }
        // Bail-out if this block itself has any float child — the
        // reclaim pass owns the full re-pack including reflow.
        if children.iter().any(|c| {
            matches!(
                arena.get(*c).style().float,
                FloatValue::Left | FloatValue::Right
            )
        }) {
            return;
        }
        let Some(parent_rect) = layout_tree.boxes.get(&block_id).copied() else {
            return;
        };
        let p_y = parent_rect.y;
        let p_h_old = parent_rect.h;
        // Compute the in-flow children's current (relative) tops and
        // adjacent gaps so the slide preserves any margin-derived
        // spacing taffy already applied between siblings.
        let mut gap_then_top: Vec<(f32, f32)> = Vec::with_capacity(children.len());
        let mut prev_bot: f32 = 0.0;
        for &cid in children {
            // Issue 353 — a re-parented abs child is positioned against
            // an ancestor containing block, not this flow: it neither
            // anchors the next gap nor gets re-packed below. (Abs boxes
            // that keep their direct parent — e.g. an inset-less axis —
            // retain the pre-353 re-pack approximation.)
            if crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, cid) {
                gap_then_top.push((0.0, 0.0));
                continue;
            }
            let Some(rect) = layout_tree.boxes.get(&cid).copied() else {
                gap_then_top.push((0.0, 0.0));
                continue;
            };
            let dy = rect.y - p_y;
            let gap = (dy - prev_bot).max(0.0);
            gap_then_top.push((gap, dy));
            prev_bot = dy + rect.h;
        }
        // Re-pack: place each child at flow_dy = prev_bot + gap, then
        // advance prev_bot. Shift if dy changed.
        let mut flow_dy: f32 = 0.0;
        // Issue 353 — whether any child actually participates in this
        // flow re-pack. A parent whose only block children are
        // re-parented abs boxes has nothing to reflow: `flow_dy` stays
        // 0 and the unconditional "shrinkage always propagates" height
        // update below would collapse the parent to its bottom inset.
        let mut saw_in_flow = false;
        for (idx, &cid) in children.iter().enumerate() {
            if crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, cid) {
                // Issue 353 — out of this flow; see the snapshot loop.
                continue;
            }
            let Some(rect) = layout_tree.boxes.get(&cid).copied() else {
                continue;
            };
            saw_in_flow = true;
            let (gap, _) = gap_then_top[idx];
            let new_dy = flow_dy + gap;
            let old_dy = rect.y - p_y;
            if (new_dy - old_dy).abs() > 1e-6 {
                shift_subtree(arena, cid, 0.0, new_dy - old_dy, layout_tree);
            }
            flow_dy = new_dy + rect.h;
        }
        if !saw_in_flow {
            return;
        }
        // Update parent's height when it changed.
        //
        // Issue 335 — the height is BORDER-box: `flow_dy` is the last
        // in-flow child's bottom relative to the parent's border-box
        // top (the first child's gap snapshot above absorbed the
        // parent's top inset), so only the BOTTOM border + padding
        // inset is re-added here. Zero-inset parents (and the
        // synthetic sub-tree root) reproduce the pre-335 value
        // exactly.
        //
        // Shrinkage always propagates (the pre-335 disposition: the
        // float reclaim packed a descendant tighter). GROWTH is
        // admitted only for `height: auto` parents (Issue 335): the
        // margin-collapse pre-pass (Issue 333) shrinks a float-bearing
        // descendant to its in-flow extent BEFORE the cell reclaim
        // re-grows it from §9.5.2 clearance / band placement / the
        // border-box insets — an auto-height ancestor must re-enclose
        // the corrected child (CSS 2.1 §10.6.3) or the cell's row
        // height under-reports and the painted child clips. The growth
        // is intrinsically bounded by the children's border-box extent
        // (`flow_dy` derives from the actual child rects).
        let (_, _, _, inset_bottom) = parent_insets(arena, layout_tree, block_id, is_subtree_root);
        let new_h = flow_dy + inset_bottom;
        let height_is_auto = is_subtree_root
            || matches!(
                arena.get(block_id).style().height,
                otisk_style::computed::style::SizeValue::Auto
            );
        let admit = new_h < p_h_old || height_is_auto;
        if (new_h - p_h_old).abs() > 1e-6 && admit {
            if let Some(rect) = layout_tree.boxes.get_mut(&block_id) {
                rect.h = new_h;
            }
        }
    }

    fn reclaim_block(
        arena: &BoxArena,
        block_id: BoxId,
        is_subtree_root: bool,
        children: &[BoxId],
        layout_tree: &mut LayoutTree,
    ) {
        if children.is_empty() {
            return;
        }
        // Snapshot the parent's current rect (we read its top/left and
        // may rewrite its height).
        let Some(parent_rect) = layout_tree.boxes.get(&block_id).copied() else {
            return;
        };
        // Check whether any child is a float — fast bail-out preserves
        // byte-identical behaviour for cells that don't use floats.
        let any_float = children.iter().any(|c| {
            matches!(
                arena.get(*c).style().float,
                FloatValue::Left | FloatValue::Right
            )
        });
        if !any_float {
            return;
        }
        // Container-local positions: every child's current rect.y
        // minus parent_rect.y gives its dy. Same for dx.
        let p_y = parent_rect.y;
        let p_x = parent_rect.x;
        let p_w = parent_rect.w;
        // Issue 335 — `parent_rect` is the parent's BORDER box. The
        // flow cursor / float bands below run in CONTENT-box-relative
        // coordinates, so every emitted (dx, dy) adds the left/top
        // inset back and the float anchoring span is the content
        // width, not the border-box width. The synthetic sub-tree
        // root's insets are zero (its rect IS the cell content box).
        let (inset_left, inset_top, inset_right, inset_bottom) =
            parent_insets(arena, layout_tree, block_id, is_subtree_root);
        let content_w = (p_w - inset_left - inset_right).max(0.0);

        // Single sweep producing the new (dx, dy) per child relative to
        // parent. The cursor (`flow_dy`) and the float bands run in
        // CONTENT-box-relative coordinates; the parent's left/top inset
        // is added when the final (dx, dy) is emitted (Issue 335).
        //
        // Issue 334 — SAME-side float positioning routes through the
        // shared band-placement core (`crate::float_band`, CSS 2.1
        // §9.5.1): a same-side float that fits beside the previous one
        // shares its band instead of unconditionally stacking below
        // it. Cross-side interaction is intentionally NOT band-checked
        // here (each side only sees its own bands): taffy stretches an
        // auto-width cell float to the full cell width, so a rule-3
        // fit check across sides would spuriously stack the canonical
        // `.name` (left) / `.price` (right) catalogue pair that must
        // share a line (the Chrome-pinned Issue 278 cell shape). Issue
        // 335 shipped the parent border/padding insets; Issue 349
        // shipped the preferred-width primitives a shrink-to-fit
        // cell-float sizing pass can consume
        // (`crate::table::float_block_pref_width` for block/table
        // content + the measurer's `max_content_width_for` for inline
        // content — the page assembler's float pre-measure now uses
        // both). The remaining precondition — actually re-sizing the
        // taffy-stretched auto-width cell float to that preferred
        // width before band placement — stays open (see the STATUS.md
        // Discoveries note filed by Issue 335), so the cross-side
        // check stays deferred.
        let mut flow_dy: f32 = 0.0;
        let mut left_bot: f32 = 0.0;
        let mut right_bot: f32 = 0.0;
        let mut bands: Vec<crate::float_band::FloatBand> = Vec::new();
        // Track each child's new (dx, dy) so we can apply the delta to
        // every descendant rect (the float's content rides with it).
        let mut deltas: Vec<(BoxId, f32, f32)> = Vec::with_capacity(children.len());
        for &cid in children {
            // Issue 353 — a re-parented abs child is positioned against
            // an ancestor containing block: it does not participate in
            // this flow/float re-pack and must not advance the cursor.
            if crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, cid) {
                continue;
            }
            let Some(rect) = layout_tree.boxes.get(&cid).copied() else {
                continue;
            };
            let old_dx = rect.x - p_x;
            let old_dy = rect.y - p_y;
            let style = arena.get(cid).style();
            let (new_dx, new_dy) = match style.float {
                side @ (FloatValue::Left | FloatValue::Right) => {
                    let is_left = matches!(side, FloatValue::Left);
                    // Issue 357 — percent float margins read through
                    // the used (taffy-resolved) values.
                    let margin = layout_tree.used_margin(cid, style);
                    let pending = crate::float_band::PendingFloat {
                        is_left,
                        width: rect.w,
                        height: rect.h,
                        margin_left: margin.left.max(0.0),
                        margin_right: margin.right.max(0.0),
                        clear_left: matches!(style.clear, ClearValue::Left | ClearValue::Both),
                        clear_right: matches!(style.clear, ClearValue::Right | ClearValue::Both),
                    };
                    // Same-side bands only — see the cross-side note
                    // above.
                    let side_bands: Vec<crate::float_band::FloatBand> = bands
                        .iter()
                        .copied()
                        .filter(|b| b.is_left == is_left)
                        .collect();
                    // Issue 335 — anchor the band span at the CONTENT
                    // box (width `content_w`), then translate the
                    // resolved content-relative position by the
                    // parent's left/top inset.
                    let bp = crate::float_band::place_float(
                        &pending,
                        flow_dy,
                        0.0,
                        content_w,
                        &side_bands,
                    );
                    bands.push(crate::float_band::band_for_placement(&pending, bp));
                    if is_left {
                        left_bot = left_bot.max(bp.y + rect.h);
                    } else {
                        right_bot = right_bot.max(bp.y + rect.h);
                    }
                    (inset_left + bp.x.max(0.0), inset_top + bp.y)
                }
                _ => {
                    // CSS 2.1 §9.5.2 clearance: advance past relevant
                    // float bottoms.
                    let clear_y = match style.clear {
                        ClearValue::Both => left_bot.max(right_bot),
                        ClearValue::Left => left_bot,
                        ClearValue::Right => right_bot,
                        _ => 0.0,
                    };
                    let y = flow_dy.max(clear_y);
                    // Issue 335 — `x` keeps taffy's horizontal position
                    // (taffy already offsets in-flow children by the
                    // parent's left inset); only the vertical cursor is
                    // rebuilt here, so the emitted dy re-adds the top
                    // inset the content-relative cursor dropped.
                    let x = old_dx;
                    flow_dy = y + rect.h;
                    (x, inset_top + y)
                }
            };
            deltas.push((cid, new_dx - old_dx, new_dy - old_dy));
        }

        // Apply deltas: shift each child's whole sub-tree (the child
        // plus every descendant rect in `layout_tree.boxes`) by
        // (delta_x, delta_y). For non-zero deltas we walk that child's
        // arena sub-tree to find every rect under it.
        for (cid, ddx, ddy) in deltas {
            if ddx.abs() < 1e-6 && ddy.abs() < 1e-6 {
                continue;
            }
            shift_subtree(arena, cid, ddx, ddy, layout_tree);
        }

        // Recompute the parent's height from the reclaimed children.
        // Per CSS 2.1 §10.6.7, a block formatting context's height
        // includes floats (the BFC "encloses" its floats). Use the
        // larger of the in-flow flow_dy and the per-side float
        // bottoms — that's the CONTENT extent; the stored rect is the
        // BORDER box, so the parent's vertical insets are re-added
        // (Issue 335 — the pre-fix value stripped border + padding,
        // shrinking a padded parent to its bare content height).
        let new_h = flow_dy.max(left_bot).max(right_bot) + inset_top + inset_bottom;
        if (new_h - parent_rect.h).abs() > 1e-6 {
            if let Some(rect) = layout_tree.boxes.get_mut(&block_id) {
                rect.h = new_h;
            }
        }
    }

    // Apply a (dx, dy) delta to a box and every descendant whose rect
    // is in `layout_tree`. The arena walk follows the structural
    // children list; rects only exist for boxes that have entries.
    //
    // Issue 353 — a re-parented abs descendant (CB = nearest positioned
    // ancestor, `taffy_bridge::abs_seeks_positioned_ancestor`) only
    // rides along when its containing block is itself inside the
    // shifted subtree; otherwise its rect is anchored above the shift
    // root (a positioned ancestor or the cell's synthetic ICB root)
    // and must not move. Mirrors `margin_collapse::shift_subtree_y`.
    fn shift_subtree(
        arena: &BoxArena,
        root: BoxId,
        ddx: f32,
        ddy: f32,
        layout_tree: &mut LayoutTree,
    ) {
        let mut stack: Vec<(BoxId, bool)> = vec![(root, false)];
        while let Some((id, cb_on_path)) = stack.pop() {
            if let Some(rect) = layout_tree.boxes.get_mut(&id) {
                rect.x += ddx;
                rect.y += ddy;
            }
            let cb_on_path = cb_on_path
                || crate::taffy_bridge::establishes_abs_containing_block(arena.get(id).style());
            match arena.get(id) {
                Box::Block { children, .. }
                | Box::Inline { children, .. }
                | Box::InlineBlock { children, .. }
                | Box::Flex { children, .. }
                | Box::Table { children, .. } => {
                    for c in children {
                        if !cb_on_path
                            && crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, *c)
                        {
                            continue;
                        }
                        stack.push((*c, cb_on_path));
                    }
                }
                _ => {}
            }
        }
    }

    walk(arena, cell_id, true, layout_tree);
}

/// Recursive walk: convert taffy's per-node *relative* layouts into
/// absolute page-relative rects. taffy reports `location` relative to the
/// parent's content origin; we accumulate the offset.
///
/// Issue 357 — boxes whose style declares a percent margin/padding side
/// additionally get a [`UsedEdges`] entry harvested from taffy's
/// resolved `Layout` (taffy resolves every percent side against the
/// parent's content width per CSS 2.1 §8.3/§8.4), so the engine-side
/// post-passes and the emit surface can read the used values instead of
/// the computed style's `0.0` placeholder. `used_edges` stays empty for
/// percent-free documents.
#[allow(clippy::too_many_arguments)] // recursive harvest walk — the two
                                     // output maps + the (x, y) accumulator are inherent to the recursion.
fn collect_rects(
    arena: &BoxArena,
    tree: &TaffyTree<()>,
    node: NodeId,
    parent_x: f32,
    parent_y: f32,
    node_to_box: &FxHashMap<NodeId, BoxId>,
    out: &mut BTreeMap<BoxId, Rect>,
    used_edges: &mut BTreeMap<BoxId, UsedEdges>,
) {
    let layout = tree.layout(node).expect("taffy: layout for node");
    let x = parent_x + layout.location.x;
    let y = parent_y + layout.location.y;
    if let Some(box_id) = node_to_box.get(&node).copied() {
        out.insert(
            box_id,
            Rect {
                x,
                y,
                w: layout.size.width,
                h: layout.size.height,
            },
        );
        let style = arena.get(box_id).style();
        // A flex item's `auto` margins are resolved by taffy too, so
        // record the used values for them as well. Everywhere else an
        // `auto` margin reaches taffy as a length (block layout resolves
        // it in `auto_margin`), so the computed edges already are the
        // used ones.
        let auto_margin = style.margin_top_auto
            || style.margin_right_auto
            || style.margin_bottom_auto
            || style.margin_left_auto;
        let flex_item = || {
            arena.parent(box_id).is_some_and(|p| {
                matches!(arena.get(p), Box::Flex { style, .. }
                    if !matches!(style.display, otisk_style::Display::Grid | otisk_style::Display::InlineGrid))
            })
        };
        if style.margin_percent.any() || style.padding_percent.any() || (auto_margin && flex_item())
        {
            used_edges.insert(
                box_id,
                UsedEdges {
                    margin: otisk_style::computed::style::Edges {
                        top: layout.margin.top,
                        right: layout.margin.right,
                        bottom: layout.margin.bottom,
                        left: layout.margin.left,
                    },
                    padding: otisk_style::computed::style::Edges {
                        top: layout.padding.top,
                        right: layout.padding.right,
                        bottom: layout.padding.bottom,
                        left: layout.padding.left,
                    },
                },
            );
        }
    }
    // taffy stores children inside the tree; ask it for them rather than
    // building a side mapping.
    for child in tree.children(node).unwrap_or_default() {
        collect_rects(arena, tree, child, x, y, node_to_box, out, used_edges);
    }
}

/// `Box::Block`'s children list, deduplicated into the two cases the
/// layout pass cares about: nested blocks (each gets a taffy node) and
/// "this block has only inline / text content" (one inline measurer
/// call). Exported here so [`super::taffy_bridge`] and
/// [`super::margin_collapse`] can both classify without re-walking the
/// arena.
#[must_use]
pub fn classify_block_children(arena: &BoxArena, id: BoxId) -> ChildClass {
    let Box::Block { children, .. } = arena.get(id) else {
        return ChildClass::None;
    };
    if children.is_empty() {
        return ChildClass::Empty;
    }
    let has_block = children.iter().any(|c| {
        match arena.get(*c) {
            // Issue 42 — `Box::Image` is block-shaped for the layout
            // pass (CSS Images 3 §3.4 reduction documented in
            // DEVIATIONS.md). Tables (Issue 38/39) are also block-
            // shaped from the surrounding flow's point of view.
            Box::Block { .. }
            | Box::Flex { .. }
            | Box::Image { .. }
            | Box::Table {
                kind: otisk_box_tree::tree::TableKind::Wrapper,
                ..
            } => true,
            // Issue 265 — `Box::Svg` is block-shaped here only when its
            // computed `display` is NOT `inline`. The Issue 256 MVP
            // path (`display: inline-block | block`) keeps the
            // dedicated taffy leaf; an inline-flow `<svg>` is
            // collected by the inline pipeline as an atomic-inline
            // segment.
            Box::Svg { style, .. } => {
                !matches!(style.display, otisk_style::computed::style::Display::Inline)
            }
            _ => false,
        }
    });
    let has_inline_or_text = children.iter().any(|c| match arena.get(*c) {
        Box::Inline { .. } | Box::Text { .. } => true,
        // GH issue #47 — an atomic `Box::InlineBlock` is inline-level
        // content too (CSS 2.1 §9.2.4). Without this arm a block whose
        // only in-flow child is an inline-block classified as `Empty`,
        // the inline measurer never ran, and the whole inline-block —
        // interior text, replaced elements and all — was dropped from
        // the output with no diagnostic. `<div><span
        // style="display:inline-block">…</span></div>` is GH #47's own
        // repro shape.
        Box::InlineBlock { .. } => true,
        // Issue 265 — an inline-flow `<svg>` qualifies as
        // inline-or-text for parent-classification purposes (so a
        // `<p><svg display:inline ...></svg></p>` with no surrounding
        // text still routes through the inline measurer and gets
        // emitted via the line-fragment `atomic_svg_placements`).
        Box::Svg { style, .. } => {
            matches!(style.display, otisk_style::computed::style::Display::Inline)
        }
        _ => false,
    });
    match (has_block, has_inline_or_text) {
        (true, _) => ChildClass::Blocks,
        (false, true) => ChildClass::InlineOnly,
        (false, false) => ChildClass::Empty,
    }
}

/// Result of [`classify_block_children`]. The Phase 1 box-tree already
/// inserts anonymous-block wrappers around mixed runs (see
/// `otisk_box_tree::anon`), so a real-world `Box::Block` will be either
/// all-block or all-inline; the `Blocks` variant fires for both pure-block
/// and the "anonymous wrapper around inlines" case after `wrap_inline_runs`
/// has run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildClass {
    /// No children at all.
    Empty,
    /// At least one block child. (Mixed `block + inline` is impossible
    /// after `wrap_inline_runs`.)
    Blocks,
    /// Only inline / text children. The block's height is determined by
    /// the inline measurer.
    InlineOnly,
    /// Caller asked about a non-block box. Defensive fallthrough.
    None,
}
