//! Translation from [`BoxArena`] to a `taffy::TaffyTree`.
//!
//! One taffy node per `Box::Block`. `Box::Inline` / `Box::Text` get no
//! taffy node — their height is handled by the inline measurer when
//! their parent block is asked to measure (see
//! [`super::block::InlineMeasurer`]).
//!
//! ## Style mapping
//!
//! For each block we derive a `taffy::Style` from the box's
//! [`ComputedStyle`]. We map every block to **flex column** rather than
//! `Display::Block` so the [`super::margin_collapse`] post-pass owns
//! CSS 2.1 §8.3.1 collapse (Flexbox §4.3: "margin properties on flex
//! items don't collapse"). The `style_to_taffy` helper inside this
//! module documents the rationale in detail.
//!
//! | CSS / `ComputedStyle`           | taffy::Style                                |
//! |---------------------------------|---------------------------------------------|
//! | `display: block`                | `display: Flex, flex_direction: Column`     |
//! | `display: inline-block`         | same (Phase 1 collapses both to block)      |
//! | `padding-*` (pt / `%`)          | `padding: Rect<LengthPercentage>` (Issue 357: percents forwarded as `percent(p/100)`) |
//! | `margin-*` (pt / `%`)           | `margin: Rect<LengthPercentageAuto>` (Issue 357: percents forwarded as `percent(p/100)`) |
//! | `width: Length(pt)`             | `size.width: Dimension::Length(pt)`         |
//! | `width: Auto`                   | `size.width: Dimension::Auto`               |
//! | `width: Percent(p)`             | `size.width: Dimension::Percent(p/100)`     |
//! | `height: Length(pt)`            | `size.height: Dimension::Length(pt)`        |
//! | `height: Auto`                  | `size.height: Dimension::Auto`              |
//! | `height: Percent(p)`, definite CB | `size.height: Dimension::Length(cb·p/100)` (GH #16) |
//! | `height: Percent(p)`, indefinite CB | `size.height: Dimension::Auto` (CSS 2.1 §10.5) |
//! | `height: Percent(p)`, abs-positioned | `size.height: Dimension::Percent(p/100)` (taffy resolves vs the CB node) |
//! | `border-*-width` (pt)           | `border: Rect<LengthPercentage>`            |
//!
//! Percentage **widths** are forwarded to taffy as `Dimension::Percent`
//! (Issue 285). The spike doc (`docs/spikes/06-layout.md` §"Percentage
//! height vs indefinite parent") identified taffy's percentage behaviour
//! as lossy for *height* (indefinite-parent collapses to 0 silently),
//! so percent heights are never forwarded blindly: the bridge resolves
//! them **engine-side at build time** against a definite containing-
//! block height threaded down the recursion (GH issue #16 /
//! [`size_value_to_dim_height`]), computes them to `auto` when the CB
//! is indefinite, and forwards `percent()` only for absolutely
//! positioned boxes (whose taffy parent IS their containing block after
//! the Issue 353 re-parenting, and whose CB size is always definite by
//! the time taffy lays out abs children). Widths, however, are
//! resolved by taffy alone: it knows each box's containing block when it
//! lays the box out (the parent's content box, a flex container, a grid
//! area, or the padding box of an absolute box's containing block), so
//! siblings, flex-shrink and the box's own contents all see the same
//! used width. A `calc(p% + offset)` width, which taffy's tree cannot
//! evaluate, is replaced by its exact length in a second compute (see
//! [`resolve_calc_widths`]).

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;
use taffy::prelude::*;

use crate::block::ChildClass;
use crate::px_to_pt;
use otisk_box_tree::tree::{Box, BoxArena, BoxId, SvgViewport, TableKind};
use otisk_style::computed::style::{ComputedStyle, Display as EngineDisplay, FlexBasis, SizeValue};
use otisk_style::css::property::{
    AlignItemsValue, AspectRatioValue, FlexDirectionValue, FlexWrapValue, GridAutoFlowValue,
    GridLineValue, GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    JustifyContentValue, JustifyItemsValue, PositionValue,
};

/// Construct the one and only kind of taffy tree this bridge is allowed
/// to build: one with **whole-number rounding disabled**.
///
/// ## Why rounding is wrong for a point-unit device
///
/// `TaffyTree::new()` leaves taffy's `use_rounding` flag on. That flag
/// exists for *screen* layout: taffy's unit is then a CSS pixel, and
/// rounding every box edge to a whole number is what makes adjacent
/// boxes tile without a hairline seam on a physical pixel grid.
/// Crucially, taffy rounds *absolute edges* (`round(x + w) - round(x)`),
/// not sizes — so a box's snapped **size depends on its position**.
///
/// This engine's unit is not a pixel. One taffy unit here is **1 pt =
/// 1/72 in = 0.353 mm** on paper, and the output device is a PDF
/// imaging model with no pixel grid at all. Rounding therefore buys us
/// nothing and costs a third of a millimetre of quantisation on every
/// box edge in the document. Two measured symptoms, both of which the
/// disabled flag fixes:
///
/// * **`border-radius: 50%` turns a circle into an ellipse.** A 5 mm
///   circle is 14.1732 pt square. Measured: one such circle emitted
///   `14 × 14 pt` at `left: 5mm`, another `14 × 15 pt` at `left: 50%` —
///   each axis snapped against its own edge fraction, so the two
///   disagreed by a full point, ~7% distortion, plainly visible in
///   print. The Bézier emitter is innocent (κ = 0.5523 exactly); it
///   faithfully draws the ellipse the layout handed it. With rounding
///   off both emit `14.173229 × 14.173229 pt`.
/// * **A spurious blank page.** `body { height: 80mm }` on an 80 mm page
///   is 226.7717 pt, which rounds *up* to 227 pt, exceeds the page box,
///   and overflows into a second page carrying nothing but crop marks.
///   Minimal repro: `@page{size:100mm 80mm;margin:0} body{margin:0}
///   .b{height:80mm;background:#ccc}` → 2 pages before, 1 after;
///   `79.9mm` → 1 page and `80.1mm` → 2 pages either way. (The
///   background matters: an unpainted box emits no fragment, so the
///   spurious page is empty and the assembler drops it. Every document
///   that actually hit this — `examples/visacka` — had a painted
///   full-bleed box.)
///
/// Sub-point fractions are exactly what a print engine must preserve:
/// at 2400 dpi one point is 33 device dots, so snapping to a whole
/// point throws away up to 33 dots of the imagesetter's own
/// resolution — a quantisation 33× coarser than the device it feeds.
///
/// Every taffy tree in this bridge goes through this constructor so a
/// fourth one cannot be added with rounding silently back on.
fn new_point_unit_tree() -> TaffyTree<()> {
    let mut tree: TaffyTree<()> = TaffyTree::new();
    // Point units, not pixels — see this function's docs. Never remove.
    tree.disable_rounding();
    tree
}

/// Issue 366 — the replaced element's (`<img>` / `<svg>`) containing-
/// block height context, threaded down [`build_node`] so the
/// normal-flow image path can resolve a percentage `height` itself
/// (taffy stretches an auto width to the parent's content width, which
/// loses the aspect ratio, and an indefinite-parent percent height
/// collapses to 0 — the image vanishes).
///
/// * `Block(Some(h))` — the immediate containing block has a *definite*
///   content height `h` (pt). A percentage `height` resolves against it
///   here; with an auto `width` the inline axis follows the intrinsic
///   aspect ratio (CSS 2.1 §10.5).
/// * `Block(None)` — the containing block height is *indefinite*. CSS
///   2.1 §10.5 makes a percentage `height` compute to `auto`, so the
///   image falls back to its intrinsic size instead of collapsing to 0.
///   This mirrors [`size_value_to_dim_height`] for non-replaced blocks,
///   so the image's percent height is definite exactly when a sibling
///   block's would be.
/// * `Item` — the image is a flex or grid item. Its percentage height
///   is forwarded to taffy as `percent()`: the flex and grid algorithms
///   know the item's containing block (the container's content box, or
///   the grid area, which only exists once tracks are sized) and treat
///   a percentage against an indefinite one as `auto`. That `auto` does
///   not collapse here because [`apply_flex_replaced_overlay`] registers
///   the item with [`measure_flex_replaced`]. Resolving engine-side
///   instead would lose the grid area, and would freeze an indefinite
///   percentage to the intrinsic length, which the overlay cannot
///   re-flex.
#[derive(Clone, Copy)]
enum ReplacedCb {
    Block(Option<f32>),
    Item,
}

/// GH issue #101: percentage-height bookkeeping threaded through one
/// taffy-tree build.
///
/// Two gaps let a `height: 100%` replaced element ignore a definite
/// parent height:
///
/// * An inline-flow `<svg>` / `<img>` is sized by the inline pipeline,
///   which only knew the line-box width. [`Self::ifc_bases`] records,
///   for every inline formatting context root that holds such an
///   element, the root's definite content height (or `None`); the
///   layout driver hands it to the measurer before taffy runs.
/// * A flex item's height can be definite only *after* flexing (CSS
///   Flexbox 1 §9.8: the post-flexing main size of an item in a
///   definite-main-size container, and the stretched cross size in a
///   single-line definite-cross-size container), a value the bridge
///   cannot know at build time. The build flags such items in
///   [`Self::post_flex_definite`]; the driver lays out once, reads their
///   used content heights into [`Self::flexed`] and rebuilds, so the
///   item's children see the height as a definite containing block.
///
/// Items are only flagged when their subtree holds a percentage height
/// that could consume the value, so documents without one build once,
/// exactly as before.
#[derive(Debug, Default)]
pub(crate) struct PercentHeightCtx {
    /// Input: definite content heights (pt) of flex items measured by a
    /// previous pass.
    pub flexed: BTreeMap<BoxId, f32>,
    /// Input: the same items' border-box heights from that pass. The
    /// rebuild pins each item to it so the larger content its children
    /// now resolve to cannot flex the item to a new size (§9.8: the
    /// post-flex size is the definite size).
    pub flexed_outer: BTreeMap<BoxId, f32>,
    /// Output: flex items whose height is definite after flexing and
    /// whose subtree resolves a percentage height against it.
    pub post_flex_definite: BTreeSet<BoxId>,
    /// Output: inline formatting context roots holding an atomic
    /// replaced element with a percentage height, mapped to the root's
    /// definite content height.
    pub ifc_bases: BTreeMap<BoxId, Option<f32>>,
    /// Memo for [`Self::subtree_has_percent_height`].
    memo: FxHashMap<BoxId, bool>,
}

impl PercentHeightCtx {
    /// Seed a rebuild with the flexed heights of a previous pass.
    pub(crate) fn with_flexed(
        flexed: BTreeMap<BoxId, f32>,
        flexed_outer: BTreeMap<BoxId, f32>,
    ) -> Self {
        Self {
            flexed,
            flexed_outer,
            ..Self::default()
        }
    }

    /// `true` when some descendant of `id` (not `id` itself) declares a
    /// percentage height that a definite height on `id` could resolve:
    /// a CSS `height: N%` / `calc(N% + …)`, or an `<svg height="N%">`
    /// presentation attribute.
    ///
    /// The walk only descends through boxes that hand `id`'s height on
    /// to their own children: inline boxes (a replaced element on a line
    /// resolves against the inline formatting context root), anonymous
    /// blocks (CSS 2.1 §9.2.1.1), and, when `id` is a flex container,
    /// the items whose height becomes definite from it after flexing
    /// (CSS Flexbox 1 §9.8). Below any other box (one with its own or an
    /// `auto` height, an inline-block, a table, an out-of-flow box) a
    /// percentage resolves against that box, never against `id`. An
    /// absolutely positioned block's own percentage does not count
    /// either: taffy resolves it against the laid-out containing block.
    fn subtree_has_percent_height(&mut self, arena: &BoxArena, id: BoxId) -> bool {
        if let Some(&hit) = self.memo.get(&id) {
            return hit;
        }
        let flex_container = match arena.get(id) {
            Box::Flex { style, .. }
                if !matches!(
                    style.display,
                    EngineDisplay::Grid | EngineDisplay::InlineGrid
                ) =>
            {
                Some(style)
            }
            _ => None,
        };
        let hit = arena.get(id).children().iter().any(|&c| {
            let child = arena.get(c);
            let style = child.style();
            let out_of_flow = matches!(
                style.position,
                PositionValue::Absolute | PositionValue::Fixed
            );
            if own_percent_height(child) {
                return !(out_of_flow && matches!(child, Box::Block { .. } | Box::Flex { .. }));
            }
            let passes_height_on = match child {
                Box::Inline { .. } => true,
                Box::Block { dom_node: None, .. } => matches!(style.height, SizeValue::Auto),
                _ => false,
            } || flex_container.is_some_and(|container| {
                !out_of_flow && flex_item_height_definite_after_flex(container, Some(0.0), style)
            });
            passes_height_on && self.subtree_has_percent_height(arena, c)
        });
        self.memo.insert(id, hit);
        hit
    }

    /// `true` when the inline content of `id` holds an atomic replaced
    /// element (`<img>` or inline-flow `<svg>`) with a percentage height.
    /// Inline-block interiors are their own containing block and are
    /// not searched.
    fn ifc_has_percent_height_replaced(arena: &BoxArena, id: BoxId) -> bool {
        arena
            .get(id)
            .children()
            .iter()
            .any(|&c| match arena.get(c) {
                b @ (Box::Image { .. } | Box::Svg { .. }) => own_percent_height(b),
                Box::Inline { .. } => Self::ifc_has_percent_height_replaced(arena, c),
                _ => false,
            })
    }
}

/// GH issue #101: `true` when `b` itself declares a percentage height.
fn own_percent_height(b: &Box) -> bool {
    let css = matches!(
        b.style().height,
        SizeValue::Percent(_) | SizeValue::Calc { .. }
    );
    let attr = matches!(b, Box::Svg { viewport, style, .. }
        if viewport.height_percent.is_some()
            && viewport.height.is_none()
            && matches!(style.height, SizeValue::Auto));
    css || attr
}

/// GH issue #101: CSS Flexbox 1 §9.8: does flex item `item` of the
/// flex container `container` (whose content height is
/// `container_height`) get a definite height from the flex algorithm?
///
/// * Column direction: the height is the main size, definite after
///   flexing when the container's main size is definite.
/// * Row direction: the height is the cross size, definite when the
///   item is stretched (`align-self` resolving to `stretch`, `height:
///   auto`) in a single-line container with a definite cross size.
///   An `auto` margin on either cross-axis side suppresses the stretch
///   (§8.1, §9.4 step 11), so such an item is content-sized.
///
/// An item whose height is already definite from its own style needs no
/// post-flex value and returns `false`.
fn flex_item_height_definite_after_flex(
    container: &ComputedStyle,
    container_height: Option<f32>,
    item: &ComputedStyle,
) -> bool {
    if container_height.is_none() || matches!(item.height, SizeValue::Length(_)) {
        return false;
    }
    match container.flex.direction {
        FlexDirectionValue::Column | FlexDirectionValue::ColumnReverse => true,
        FlexDirectionValue::Row | FlexDirectionValue::RowReverse => {
            let align = match item.flex_item.align_self {
                AlignItemsValue::Auto => container.flex.align_items,
                a => a,
            };
            matches!(align, AlignItemsValue::Stretch)
                && matches!(item.height, SizeValue::Auto)
                && !item.margin_top_auto
                && !item.margin_bottom_auto
                && matches!(container.flex.wrap, FlexWrapValue::Nowrap)
        }
    }
}

/// Issue 353 — `true` when `style` makes its box a **containing block
/// for absolutely positioned descendants** (CSS 2.1 §10.1: any
/// `position` other than `static`; `relative`, `absolute` and `fixed`
/// all qualify). `running()` elements are excluded — they are removed
/// from body flow and re-painted in margin boxes, so they never act as
/// a positioned ancestor in the body taffy tree.
///
/// Out of scope (documented per the Issue 353 spec): `transform`,
/// `filter` and `will-change` also create containing blocks for abs
/// descendants per CSS Transforms 1 §6 / Filter Effects 1 §12, but
/// none of these affect *layout* in the engine today (`transform` is
/// paint-time only), so they are deliberately not CB triggers here.
pub(crate) fn establishes_abs_containing_block(style: &ComputedStyle) -> bool {
    matches!(
        style.position,
        PositionValue::Relative | PositionValue::Absolute | PositionValue::Fixed
    )
}

/// Issue 353 — `true` when the box `id` is an absolutely positioned,
/// block-shaped box whose containing block is its **nearest positioned
/// ancestor** (or the ICB) rather than its direct box-tree parent, i.e.
/// the taffy bridge re-parents its taffy node up the tree when the
/// direct parent is not itself positioned.
///
/// The predicate is deliberately narrow:
///
/// * **`position: absolute` only.** `fixed` keeps its existing
///   direct-parent attachment — the engine collapses `fixed` to
///   taffy `Absolute` with page-relative semantics "as-is" (out of
///   scope per the Issue 353 spec; per CSS its CB is the viewport,
///   not the nearest positioned ancestor, so hoisting it to one would
///   be a new wrong answer).
/// * **Both axes inset-constrained.** An axis with `auto` on both of
///   its insets falls back to the *static position* (CSS 2.1 §10.3.7
///   rule 1 / §10.6.4 rule 1) — the hypothetical in-flow position the
///   box would have had in its ORIGINAL parent. taffy derives the
///   static position from the taffy parent, so re-parenting such a box
///   would corrupt that fallback. Inset-less-axis abs boxes therefore
///   stay attached to their direct parent (the spec-sanctioned
///   approximation; Issues 248/272 pin this placement).
/// * **Not anchored to its host block.** Boxes the Issue 352 pre-pass
///   hoisted out of a *positioned inline* keep the host block as the
///   closest available stand-in for the inline's line-box CB — see
///   [`BoxArena::abs_anchored_to_host_block`].
/// * **Block-shaped kinds that carry `position` + `inset_*` into their
///   taffy style** — `Box::Block` / `Box::Flex` / `Box::Image` /
///   non-inline `Box::Svg`. `Box::Table` wrappers emit a plain sized
///   leaf without position plumbing (pre-existing), so an abs `<table>`
///   is not re-parented either.
pub(crate) fn abs_seeks_positioned_ancestor(arena: &BoxArena, id: BoxId) -> bool {
    let b = arena.get(id);
    let block_shaped = match b {
        Box::Block { .. } | Box::Flex { .. } | Box::Image { .. } => true,
        // Mirror the bridge's block-shaped gate: an inline-flow `<svg>`
        // never gets its own taffy node (Issue 265).
        Box::Svg { style, .. } => {
            !matches!(style.display, otisk_style::computed::style::Display::Inline)
        }
        _ => false,
    };
    if !block_shaped {
        return false;
    }
    let s = b.style();
    if !matches!(s.position, PositionValue::Absolute) {
        return false;
    }
    let h_constrained =
        !matches!(s.inset_left, SizeValue::Auto) || !matches!(s.inset_right, SizeValue::Auto);
    let v_constrained =
        !matches!(s.inset_top, SizeValue::Auto) || !matches!(s.inset_bottom, SizeValue::Auto);
    if !h_constrained || !v_constrained {
        return false;
    }
    !arena.abs_anchored_to_host_block.contains(&id)
}

/// Issue 490 — the box a `position: absolute` box `id` was laid out
/// against: its nearest positioned ancestor when
/// [`abs_seeks_positioned_ancestor`] re-parented it, otherwise its
/// direct box-tree parent (the static-position fallback, positioned-
/// inline hosts, and kinds the bridge does not re-parent). `None` for a
/// box that is not `position: absolute`.
///
/// A re-parented box with no positioned ancestor (ICB-anchored, adopted
/// by the taffy root or a cell root) answers its direct parent too:
/// pagination keeps it with the flow position it already had rather
/// than re-anchoring it to the first page, which in paged media is
/// what the ICB is.
///
/// Page assembly uses this so an out-of-flow subtree moves with the box
/// its coordinates are relative to, and never takes part in the
/// in-flow page-break bookkeeping.
#[must_use]
pub fn abs_layout_anchor(arena: &BoxArena, id: BoxId) -> Option<BoxId> {
    if !matches!(arena.get(id).style().position, PositionValue::Absolute) {
        return None;
    }
    let parent = arena.parent(id)?;
    if !abs_seeks_positioned_ancestor(arena, id) {
        return Some(parent);
    }
    let mut cur = Some(parent);
    while let Some(c) = cur {
        if establishes_abs_containing_block(arena.get(c).style()) {
            return Some(c);
        }
        cur = arena.parent(c);
    }
    Some(parent)
}

/// Result of the bridge — owns the taffy tree plus the mappings layout
/// needs to recover [`BoxId`]s from `taffy::NodeId`s and to know which
/// blocks need the inline measurer.
pub(crate) struct TaffyMapping {
    /// The populated taffy tree, ready for `compute_layout_with_measure`.
    pub tree: TaffyTree<()>,
    /// The root taffy node — corresponds to `arena.root`.
    pub root: NodeId,
    /// Reverse lookup: taffy node → original box. `FxHashMap` (taffy's
    /// `NodeId` is not `Ord`, and FxHash is faster than SipHash for these
    /// small integer keys); determinism of the final `LayoutTree` comes
    /// from the `BTreeMap<BoxId, Rect>` it eventually feeds into, not from
    /// this intermediate lookup, so the hasher choice is output-neutral.
    pub node_to_box: FxHashMap<NodeId, BoxId>,
    /// The subset of block boxes whose original children were all
    /// inline / text. Those are the blocks that delegate height to the
    /// inline measurer.
    pub leaf_inline_boxes: BTreeSet<BoxId>,
    /// Issue 365 — replaced flex items (`<img>` / inline-flow `<svg>`
    /// that are direct children of a flex container) keyed by their
    /// taffy node, valued by intrinsic `(width_pt, height_pt)`. The
    /// `compute_layout_with_measure` closure consults this map to size
    /// the replaced leaf while preserving its aspect ratio under
    /// flex-shrink / `align-self: stretch` — taffy's native leaf path
    /// drops the aspect ratio for content-sized cross axes (it measures
    /// in `SizingMode::ContentSize`, which discards `aspect_ratio`). Only
    /// flex children are entered here; block-context images keep their
    /// definite-length leaf and never reach the measure path, so their
    /// emit stays byte-identical (Issue 365 gate).
    pub flex_replaced_leaves: FxHashMap<NodeId, (f32, f32)>,
}

/// Walk the arena from the root and emit a taffy tree.
///
/// `content_width_pt` is forwarded to the root style as a definite width
/// so taffy's flex / block algorithm has a concrete number to anchor
/// percentage / margin-auto resolution against.
///
/// `table_sizes` carries pre-computed `(width, height)` for every
/// `Box::Table { kind: Wrapper }`. Issue 39 (basic table layout) runs
/// a pre-pass over the table wrappers and feeds the resolved size in;
/// the bridge emits a taffy leaf node with that explicit size so the
/// surrounding block flow advances past the table. Tables without an
/// entry in the map (e.g. degenerate `<table>` with no rows) collapse
/// to a zero-sized leaf and contribute no vertical space.
pub(crate) fn build_taffy_tree(
    arena: &BoxArena,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    ph: &mut PercentHeightCtx,
) -> TaffyMapping {
    // Rounding stays off: one unit is 1 pt, not one screen pixel.
    // See `new_point_unit_tree`.
    let mut tree: TaffyTree<()> = new_point_unit_tree();
    let mut node_to_box: FxHashMap<NodeId, BoxId> = FxHashMap::default();
    let mut leaf_inline_boxes: BTreeSet<BoxId> = BTreeSet::new();
    let mut flex_replaced_leaves: FxHashMap<NodeId, (f32, f32)> = FxHashMap::default();
    let mut pending_abs: Vec<NodeId> = Vec::new();

    let root = build_node(
        arena,
        arena.root,
        content_width_pt,
        true,
        // Root is the initial containing block — its width is pinned
        // to `content_width_pt`, never shrink-to-fit (Issue 260 fall-
        // back only fires for non-root absolute / fixed parents).
        false,
        // Issue 366 — the ICB height is indefinite (pages flow), so a
        // top-level replaced element with `height: %` resolves against
        // `Block(None)` → intrinsic size, never a 0 collapse.
        ReplacedCb::Block(None),
        // GH issue #16 — same reasoning for non-replaced children: the
        // ICB provides no definite height, so top-level percent heights
        // keep the `auto` computation.
        None,
        table_sizes,
        &mut tree,
        &mut node_to_box,
        &mut leaf_inline_boxes,
        &mut flex_replaced_leaves,
        &mut pending_abs,
        ph,
    );

    // Issue 353 — the root frame (`is_root = true`) adopts every
    // re-parented abs node that found no positioned ancestor (the root
    // IS the initial containing block), so nothing can be left over.
    debug_assert!(
        pending_abs.is_empty(),
        "taffy bridge: un-adopted re-parented abs nodes after root build"
    );

    TaffyMapping {
        tree,
        root,
        node_to_box,
        leaf_inline_boxes,
        flex_replaced_leaves,
    }
}

/// Build the taffy subtree rooted at `box_id`. Only the *root* call uses
/// `is_root = true` (which forces the explicit content_width onto the
/// node — every non-root block's width is taffy-resolved).
///
/// `parent_shrink_to_fit_width` — Issue 260 — true when the immediate
/// containing block has no definite inline-axis size (typically a
/// `position: absolute` parent with `width: auto` and at least one of
/// `left` / `right` set to `auto`). Only matters for `Box::Image` and
/// `Box::Svg` leaves, which adjust their percentage-width resolution
/// to fall back on the intrinsic pixel width.
///
/// `pending_abs` — Issue 353 — the re-parenting channel for absolutely
/// positioned descendants seeking their nearest positioned ancestor
/// (CSS 2.1 §10.1). A non-positioned parent pushes the taffy node of
/// each [`abs_seeks_positioned_ancestor`] child here instead of into
/// its own taffy children; the first positioned ancestor frame up the
/// recursion (or the `is_root` ICB frame) drains the entries it saw
/// accumulate across its subtree and adopts them via `add_child`.
/// Taffy then resolves the box's `inset_*` / auto margins / inset
/// percentages against the correct containing block automatically.
/// Paint order is unaffected: fragments emit in box-tree document
/// order (`otisk-page::assemble::collect_all_in_doc_order`), not taffy
/// order.
/// `parent_cb_height` — GH issue #16 — the direct parent's definite
/// *content* height in points, or `None` when indefinite (see
/// [`definite_content_height`]). Non-replaced percent heights resolve
/// against it at build time via [`size_value_to_dim_height`]; replaced
/// elements keep the Issue 366 [`ReplacedCb`] channel (now fed from the
/// same chained computation).
#[allow(clippy::too_many_arguments)]
fn build_node(
    arena: &BoxArena,
    box_id: BoxId,
    content_width_pt: f32,
    is_root: bool,
    parent_shrink_to_fit_width: bool,
    replaced_cb: ReplacedCb,
    parent_cb_height: Option<f32>,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    tree: &mut TaffyTree<()>,
    node_to_box: &mut FxHashMap<NodeId, BoxId>,
    leaf_inline_boxes: &mut BTreeSet<BoxId>,
    flex_replaced_leaves: &mut FxHashMap<NodeId, (f32, f32)>,
    pending_abs: &mut Vec<NodeId>,
    ph: &mut PercentHeightCtx,
) -> NodeId {
    match arena.get(box_id) {
        Box::Block {
            children, style, ..
        } => build_block_node(
            arena,
            box_id,
            children,
            style,
            content_width_pt,
            is_root,
            parent_cb_height,
            table_sizes,
            tree,
            node_to_box,
            leaf_inline_boxes,
            flex_replaced_leaves,
            pending_abs,
            ph,
        ),
        Box::Flex {
            children, style, ..
        } => build_flex_node(
            arena,
            box_id,
            children,
            style,
            content_width_pt,
            is_root,
            parent_cb_height,
            table_sizes,
            tree,
            node_to_box,
            leaf_inline_boxes,
            flex_replaced_leaves,
            pending_abs,
            ph,
        ),
        // Issue 39: a `Box::Table { kind: Wrapper }` reached here is
        // a top-level (or nested-in-block) table. Emit a leaf node
        // with the explicit dimensions from the pre-pass. Other
        // table kinds (`Row`, `Cell`, `RowGroup`, …) are NOT direct
        // children of taffy — they're descendants of the wrapper
        // whose positions Issue 39's [`crate::table`] module
        // resolves separately.
        Box::Table {
            kind: TableKind::Wrapper,
            ..
        } => build_table_wrapper_node(arena, box_id, table_sizes, tree, node_to_box),
        // Issue 42: `Box::Image` — replaced element with intrinsic
        // pixel dimensions. Resolve CSS `width` / `height` (Length
        // overrides intrinsic, `auto` falls back to the intrinsic
        // pixel count interpreted as points at 72 DPI per the issue
        // brief), and emit a fixed-size taffy leaf so the
        // surrounding block flow advances past the image.
        Box::Image {
            style,
            intrinsic_w,
            intrinsic_h,
            ..
        } => build_image_node(
            box_id,
            style,
            *intrinsic_w,
            *intrinsic_h,
            parent_shrink_to_fit_width,
            replaced_cb,
            None,
            tree,
            node_to_box,
        ),
        // Issue 256: `Box::Svg` — inline `<svg>` element. Treated as a
        // replaced element with intrinsic dims from the SvgViewport
        // (attribute-driven width/height + viewBox, falling back to
        // CSS 2.1 §10.3.2 default 300×150). The same taffy leaf shape
        // as `Box::Image` so the surrounding flow advances past it.
        Box::Svg {
            style, viewport, ..
        } => {
            let (iw, ih) = viewport.intrinsic_size();
            let intrinsic_w = iw.ceil().max(1.0) as u32;
            let intrinsic_h = ih.ceil().max(1.0) as u32;
            build_image_node(
                box_id,
                style,
                intrinsic_w,
                intrinsic_h,
                parent_shrink_to_fit_width,
                replaced_cb,
                // GH issue #32 — the `<svg>` element's own width /
                // height presentation attributes, as CSS sizing values
                // taffy can resolve. `<img>` passes `None` (a raster
                // image has a real intrinsic size; its `width` / `height`
                // attributes are already folded into the cascade).
                Some(svg_attr_size_values(viewport, style)),
                tree,
                node_to_box,
            )
        }
        // Defensive — `Box::Inline` / `Box::Text` / other table-part
        // kinds never reach this path (the walk skips them). Emit an
        // empty leaf to keep types tidy.
        _ => tree
            .new_leaf(Style::default())
            .expect("taffy: new_leaf for non-block (unreachable)"),
    }
}

/// GH issue #32 — project an `<svg>` element's `width` / `height`
/// **presentation attributes** onto the CSS sizing values taffy
/// consumes, so the non-inline (`display: block | inline-block | …`)
/// half of the box tree sizes a `viewBox`-only or percentage-sized SVG
/// the way CSS says it should.
///
/// This path cannot resolve the containing block itself — taffy owns it
/// — so instead of computing a used size (what
/// `crate::svg_size::inline_svg_used_size_px` does for the inline half,
/// where the line-box width *is* the containing block) it hands taffy a
/// `Dimension` and lets taffy resolve it:
///
/// * an absolute attribute (`width="120"`) → a `Length` in points;
/// * a percentage attribute (`width="100%"`) → a `Percent`, which taffy
///   resolves against the containing block;
/// * an **absent** attribute on an SVG that has a `viewBox` and no
///   other declared axis → `Percent(100)`, i.e. CSS 2.1 §10.3.2's last
///   clause: an intrinsic ratio with no intrinsic size fills the
///   containing block on the inline axis. The block axis stays `Auto`
///   so the `aspect_ratio` hint derives it from the ratio;
/// * anything else → `Auto`, which keeps every pre-#32 fallback (a
///   declared axis deriving the other through the ratio, and the
///   300 × 150 default object size for an SVG with neither).
///
/// The inline-axis fill is gated on the block axis being auto too —
/// in the attribute *and* in the cascade — because a declared height
/// plus a ratio already pins the width (`height × ratio`, the Issue 366
/// branch in [`image_size_dimensions`]); filling the containing block
/// there would stretch the SVG out of its own aspect ratio.
fn svg_attr_size_values(viewport: &SvgViewport, style: &ComputedStyle) -> (SizeValue, SizeValue) {
    let has_ratio = viewport
        .view_box
        .is_some_and(|(_, _, vbw, vbh)| vbw > 0.0 && vbh > 0.0);
    let axis = |abs: Option<f32>, percent: Option<f32>| match (abs, percent) {
        (Some(px), _) => SizeValue::Length(px_to_pt(px)),
        (None, Some(p)) => SizeValue::Percent(p),
        (None, None) => SizeValue::Auto,
    };
    let attr_w = axis(viewport.width, viewport.width_percent);
    let attr_h = axis(viewport.height, viewport.height_percent);
    let both_axes_undeclared = matches!(attr_w, SizeValue::Auto)
        && matches!(attr_h, SizeValue::Auto)
        && matches!(style.height, SizeValue::Auto);
    let attr_w = if both_axes_undeclared && has_ratio {
        SizeValue::Percent(100.0)
    } else {
        attr_w
    };
    (attr_w, attr_h)
}

/// Emit the taffy leaf for a `Box::Image` (Issue 42).
///
/// `parent_shrink_to_fit_width` — Issue 260 — flags that the image's
/// containing block has no definite inline-axis size (typically a
/// `position: absolute` parent with `width: auto`). When set, the
/// percentage-width branch in [`image_size_dimensions`] falls back to
/// the image's intrinsic width so the image does not collapse to zero.
#[allow(clippy::too_many_arguments)]
fn build_image_node(
    box_id: BoxId,
    style: &ComputedStyle,
    intrinsic_w: u32,
    intrinsic_h: u32,
    parent_shrink_to_fit_width: bool,
    replaced_cb: ReplacedCb,
    attr_size: Option<(SizeValue, SizeValue)>,
    tree: &mut TaffyTree<()>,
    node_to_box: &mut FxHashMap<NodeId, BoxId>,
) -> NodeId {
    // Issue 179 — when the author sets a percentage `width` or `height`
    // on the `<img>`, pass it through to taffy as `Dimension::percent(…)`
    // so taffy resolves the percentage against the containing block's
    // resolved size at layout time. `length(w)` (the prior path) ignored
    // the percentage and the resolver collapsed it back to the intrinsic
    // pixel count — every `img { width: 100% }` rule rendered at
    // intrinsic size.
    let (w_dim, h_dim, aspect_ratio) = image_size_dimensions(
        style,
        intrinsic_w,
        intrinsic_h,
        parent_shrink_to_fit_width,
        replaced_cb,
        attr_size,
    );
    let taffy_style = Style {
        // Block-level box for the surrounding flow.
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        // CSS 2.1 §10.2 — `width` / `height` set the *content* box by
        // default. Taffy 0.10's `Style::default()` is `BorderBox`; we
        // override on every node so the engine matches the CSS spec.
        box_sizing: engine_box_sizing(style),
        size: Size {
            width: w_dim,
            height: h_dim,
        },
        // Issue 195 — when one axis is `auto` and the other is a
        // percentage / length, taffy's `aspect_ratio` resolves the
        // missing axis at layout time. Without this, an
        // `img { width: 100%; height: auto }` rule received
        // `width: percent(1.0)` and `height: length(intrinsic_h_px)` —
        // taffy resolved width to 482pt but left height at the raw
        // pixel count (1432pt). Setting aspect_ratio = w/h lets
        // taffy compute the auto axis correctly.
        aspect_ratio,
        margin: margin_to_rect_lpa(style),
        // Issue 269 — mirror the `position` + `inset_*` plumbing that
        // `style_to_taffy` applies for regular `Box::Block`. Issue 248
        // shipped that wiring for the general block path but
        // `build_image_node` (the dedicated `Box::Image` / `Box::Svg`
        // replaced-element path that pre-dates it) did not pick it up,
        // so `<img position:absolute; right/bottom>` was laid out in
        // normal flow and the catalogue backcover QR rendered at the
        // top-left corner. `Box::Svg` (Issue 256) reuses this builder
        // so the same fix covers both replaced-element kinds.
        position: position_value_to_taffy(&style.position),
        inset: inset_to_taffy(style),
        ..Default::default()
    };
    let node = tree
        .new_leaf(taffy_style)
        .expect("taffy: new_leaf for image");
    node_to_box.insert(node, box_id);
    node
}

/// Issue 366 / GH issue #16 — the definite *content* height (pt) a box
/// provides as containing block for its children's percentage heights,
/// or `None` when its height is indefinite.
///
/// `own_cb_height` is the definite content height of THIS box's own
/// containing block (threaded down [`build_node`]), so definiteness
/// chains: `400pt → 50% → 50%` resolves every link. The arms:
///
/// * `Length(h)` — definite (the Issue 366 rule, unchanged).
/// * `Percent` / `Calc` — definite when `own_cb_height` is, resolved
///   against it (GH #16). Absolutely positioned boxes are excluded:
///   their percentage base is the *positioned ancestor* (CSS 2.1
///   §10.1), which is not the threaded direct-parent value, so a wrong
///   base would silently propagate — they stay indefinite for their
///   children (conservative, matches pre-fix behaviour).
/// * `Auto` — indefinite. An abs parent whose used height derives from
///   `top`+`bottom` insets also lands here (engine-side inset
///   arithmetic that must exactly mirror taffy's is a documented
///   follow-up).
///
/// The returned value is the *content* box height: under `box-sizing:
/// border-box` the declared height includes vertical padding + border,
/// which CSS 2.1 §10.5 excludes from the percentage base, so they are
/// subtracted here.
fn definite_content_height(style: &ComputedStyle, own_cb_height: Option<f32>) -> Option<f32> {
    let is_abs = matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    );
    let css_h = match style.height {
        SizeValue::Length(h) => h,
        SizeValue::Percent(p) if !is_abs => own_cb_height? * (p / 100.0),
        SizeValue::Calc {
            percent,
            length: off,
        } if !is_abs => own_cb_height? * (percent / 100.0) + off,
        _ => return None,
    };
    let content = match style.box_sizing {
        otisk_style::css::property::BoxSizingValue::ContentBox => css_h,
        otisk_style::css::property::BoxSizingValue::BorderBox => {
            css_h
                - style.padding.top
                - style.padding.bottom
                - style.border.top.width
                - style.border.bottom.width
        }
    };
    Some(content.max(0.0))
}

/// Issue 260 — true when the image's containing block is shrink-to-fit
/// on the inline axis and therefore cannot supply a definite width for
/// percentage resolution. CSS 2.1 §10.3.7 puts a `position: absolute |
/// fixed` element with `width: auto` into the shrink-to-fit class
/// (`min(max-content, max(min-content, available_width))`). If the
/// engine forwards `width: N%` on the child `<img>` to taffy in this
/// case, taffy resolves the percentage against the unresolved parent
/// and the image collapses to zero — see the catalogue cover-page
/// regression filed under Issue 260.
///
/// The check is intentionally narrow: only the `absolute` / `fixed`
/// + `width: auto` corner. Definite-width absolute parents (explicit
///   `width: 200pt`, or `left + right` resolvable to a definite size —
///   the latter is currently routed through taffy's own inset
///   resolution) preserve their pre-fix percentage path.
fn parent_is_shrink_to_fit_width(parent: &ComputedStyle) -> bool {
    let positioned = matches!(
        parent.position,
        PositionValue::Absolute | PositionValue::Fixed
    );
    if !positioned {
        return false;
    }
    if !matches!(parent.width, SizeValue::Auto) {
        return false;
    }
    // A definite size from `left + right` (both Length / Percent
    // resolvable) makes the parent width definite per CSS Positioned
    // Layout 3 §3 and the percentage path stays correct. Treat the
    // parent as shrink-to-fit only when at least one of `left` / `right`
    // is `Auto`.
    let left_auto = matches!(parent.inset_left, SizeValue::Auto);
    let right_auto = matches!(parent.inset_right, SizeValue::Auto);
    left_auto || right_auto
}

/// Issue 179 — per-axis sizing dimensions for `Box::Image`. Honours
/// `Length` (fixed pt) and `Percent` (resolved by taffy against the
/// containing block); `Auto` falls back to the intrinsic pixel size
/// scaled to points at the CSS-spec 96 DPI (`1 CSS px = 1/96 in =
/// 0.75 pt`) via [`crate::px_to_pt`]. The pre-fix
/// simplification (`1 px = 1 pt`) produced images 4/3× larger than
/// every other CSS-compliant engine — see Issue 225.
///
/// Issue 260 — when `parent_shrink_to_fit_width` is `true`, the
/// containing block has no definite inline-axis size for percentage
/// resolution. Forwarding `width: N%` to taffy in that case resolves
/// the percentage against zero and the image collapses (regression on
/// the Prince catalogue cover). CSS Sizing 3 §5.2 ¶3 says the
/// percentage does not contribute to the parent's intrinsic size in
/// this configuration; browsers (Chrome, Safari) + Prince + WeasyPrint
/// all resolve the child against the image's intrinsic pixel width
/// multiplied by the percentage. The fall-back below mirrors that
/// interpretation.
fn image_size_dimensions(
    style: &ComputedStyle,
    intrinsic_w_px: u32,
    intrinsic_h_px: u32,
    parent_shrink_to_fit_width: bool,
    replaced_cb: ReplacedCb,
    attr_size: Option<(SizeValue, SizeValue)>,
) -> (Dimension, Dimension, Option<f32>) {
    // GH issue #32 — a replaced element may declare its own size
    // through *presentation attributes* (`<svg width height>`), which
    // CSS Cascade 4 §6.4.4 ranks below every author rule. So an `auto`
    // CSS property falls back to the attribute-declared value, and a
    // non-`auto` one wins outright. `<img>` passes `None` and keeps the
    // pre-#32 shape byte-for-byte.
    let (style_width, style_height) = match attr_size {
        Some((attr_w, attr_h)) => (
            match style.width {
                SizeValue::Auto => attr_w,
                declared => declared,
            },
            match style.height {
                SizeValue::Auto => attr_h,
                declared => declared,
            },
        ),
        None => (style.width, style.height),
    };
    // Issue 195 — track whether either axis is `auto` so we can pass
    // the intrinsic aspect ratio to taffy for the missing-axis
    // resolution. Aspect ratio = intrinsic_w / intrinsic_h (unit-
    // independent, so the px→pt scaling below doesn't affect it).
    let w_is_auto = matches!(style_width, SizeValue::Auto);

    // Issue 366 — resolve the `height` axis in the normal-flow path
    // ourselves. Taffy cannot help here: a percentage height against an
    // indefinite containing block collapses silently to 0 (the image
    // vanishes), and with a definite parent + auto width taffy stretches
    // the block-level image to the parent's content width, losing the
    // aspect ratio. `effective_height_pt` is the used content height in
    // points when we can pin it to a definite length; `h_is_auto` tracks
    // whether the height behaves as `auto` (explicit `auto`, an
    // indefinite-parent percent that computes to `auto`, or the flex
    // path's auto axis). Flex and grid items (`ReplacedCb::Item`) leave
    // the percentage to taffy; see [`ReplacedCb`].
    let (h, h_is_auto, effective_height_pt): (Dimension, bool, Option<f32>) = match style_height {
        SizeValue::Length(p) => {
            let pt = p.max(0.0);
            (length(pt), false, Some(pt))
        }
        SizeValue::Percent(p) => match replaced_cb {
            // Definite containing-block height — resolve the percentage
            // to a length so the auto-width branch below can follow the
            // aspect ratio instead of letting taffy stretch the width.
            ReplacedCb::Block(Some(cb_h)) => {
                let pt = (cb_h * (p / 100.0)).max(0.0);
                (length(pt), false, Some(pt))
            }
            // Indefinite containing-block height — CSS 2.1 §10.5: the
            // percentage computes to `auto`. Behave exactly like an
            // explicit `height: auto` (the `SizeValue::Auto` arms below):
            // when the width is also auto, fall back to the intrinsic
            // height length (the leaf is a flex-column box, so a bare
            // `Dimension::auto()` would collapse to 0 — the original
            // bug); when the width is definite, hand taffy `auto` so the
            // aspect_ratio hint derives the height (Issue 195 path).
            ReplacedCb::Block(None) if w_is_auto => {
                (length(px_to_pt(intrinsic_h_px as f32)), true, None)
            }
            ReplacedCb::Block(None) => (Dimension::auto(), true, None),
            // Flex / grid item: taffy resolves it against the item's
            // containing block (see `ReplacedCb::Item`).
            ReplacedCb::Item => (Dimension::percent(p / 100.0), false, None),
        },
        // Issue 368 — calc(p% + offset) image height. Resolve against a
        // definite CB height when known (clamp >= 0); otherwise behave
        // like an indefinite percentage height (intrinsic fallback).
        SizeValue::Calc {
            percent,
            length: off,
        } => match replaced_cb {
            ReplacedCb::Block(Some(cb_h)) => {
                let pt = (cb_h * (percent / 100.0) + off).max(0.0);
                (length(pt), false, Some(pt))
            }
            ReplacedCb::Block(None) if w_is_auto => {
                (length(px_to_pt(intrinsic_h_px as f32)), true, None)
            }
            ReplacedCb::Block(None) => (Dimension::auto(), true, None),
            ReplacedCb::Item => (Dimension::percent(percent / 100.0), false, None),
        },
        SizeValue::Auto if !w_is_auto => (Dimension::auto(), true, None),
        SizeValue::Auto => (length(px_to_pt(intrinsic_h_px as f32)), true, None),
    };

    let has_ratio = intrinsic_w_px > 0 && intrinsic_h_px > 0;
    let intrinsic_ratio = if has_ratio {
        Some(intrinsic_w_px as f32 / intrinsic_h_px as f32)
    } else {
        None
    };

    let w = match style_width {
        SizeValue::Length(p) => length(p.max(0.0)),
        SizeValue::Percent(p) if parent_shrink_to_fit_width => {
            // Issue 260 — fall back to a definite length computed from
            // the intrinsic pixel width. The percentage still applies
            // (an `img { width: 50% }` rule wants half the intrinsic
            // width); the shrink-to-fit parent grows to that size and
            // the surrounding block flow advances correctly.
            length(px_to_pt(intrinsic_w_px as f32) * (p / 100.0).max(0.0))
        }
        SizeValue::Percent(p) => Dimension::percent(p / 100.0),
        // Issue 366 — auto width with a *definite, resolved* height
        // (explicit `Length` or a percentage resolved against a definite
        // containing block in the normal-flow path): pin the width to
        // `height × intrinsic_ratio` so the image keeps its aspect ratio
        // instead of stretching to the parent's content width. Without
        // this, taffy lays the block-level image out as a stretched
        // auto-width block and the aspect_ratio hint never overrides the
        // stretch.
        // Issue 368 — calc(p% + offset) image width. Forward the percent
        // part to taffy (the absolute offset is dropped on the replaced
        // path, which has no width post-pass); behaves like a plain
        // percent width.
        SizeValue::Calc { percent, .. } => Dimension::percent(percent / 100.0),
        SizeValue::Auto => match (effective_height_pt, intrinsic_ratio) {
            (Some(h_pt), Some(ratio)) if !h_is_auto => length(h_pt * ratio),
            // One axis auto, the other resolvable by taffy from the
            // aspect ratio (the Issue 195 path): hand taffy `auto`.
            _ if !h_is_auto => Dimension::auto(),
            _ => length(px_to_pt(intrinsic_w_px as f32)),
        },
    };

    // Issue 195 — request the aspect ratio whenever exactly one axis is
    // auto and we did NOT already pin the missing axis to a length above.
    // (When the width was pinned to `height × ratio`, both taffy axes are
    // definite, so the hint is unnecessary and `None` keeps the leaf
    // byte-identical for those documents.) For both-auto / both-explicit
    // the hint stays `None`, matching the pre-Issue-195 path.
    let width_pinned_to_ratio = matches!(style_width, SizeValue::Auto)
        && !h_is_auto
        && effective_height_pt.is_some()
        && intrinsic_ratio.is_some();
    let aspect_ratio = if !width_pinned_to_ratio && (w_is_auto != h_is_auto) {
        intrinsic_ratio
    } else {
        None
    };
    (w, h, aspect_ratio)
}

/// Issue 365 — intrinsic content size, in points, of a replaced element
/// that can become a flex item (`<img>` or a block-shaped `<svg>`).
/// Returns `None` for non-replaced boxes or degenerate (zero-area)
/// intrinsics. The pt conversion mirrors [`build_image_node`] exactly so
/// the flex base size and the block path agree on the natural size: the
/// CSS-spec 96 DPI scale (`px_to_pt`), and the same `ceil().max(1.0)`
/// rounding the `Box::Svg` arm of [`build_node`] applies to viewport
/// dimensions.
fn flex_replaced_intrinsic(box_: &Box) -> Option<(f32, f32)> {
    match box_ {
        Box::Image {
            intrinsic_w,
            intrinsic_h,
            ..
        } => {
            if *intrinsic_w == 0 || *intrinsic_h == 0 {
                return None;
            }
            Some((px_to_pt(*intrinsic_w as f32), px_to_pt(*intrinsic_h as f32)))
        }
        Box::Svg { viewport, .. } => {
            // GH issue #32 note — the flex base size is by definition the
            // item's *intrinsic* contribution (CSS Flexbox 1 §9.2), so
            // this stays on `intrinsic_size`. A `viewBox`-only `<svg>`
            // flex item therefore still starts from the 300 px default
            // object width and is then flexed by the algorithm; the
            // aspect-ratio overlay below keeps its shape.
            let (iw, ih) = viewport.intrinsic_size();
            if iw <= 0.0 || ih <= 0.0 {
                return None;
            }
            let iw_px = iw.ceil().max(1.0);
            let ih_px = ih.ceil().max(1.0);
            Some((px_to_pt(iw_px), px_to_pt(ih_px)))
        }
        _ => None,
    }
}

/// Issue 365 — re-encode a replaced element's taffy item style so the
/// flex algorithm keeps its intrinsic aspect ratio under shrink / grow /
/// `align-self: stretch`.
///
/// The block path ([`build_image_node`]) hands taffy a *definite length*
/// on every `auto` axis (the intrinsic pixel count → pt). That is correct
/// for block flow but wrong inside a flex container: the flex algorithm
/// shrinks the main-axis length and leaves the cross-axis length stale,
/// so `object-fit: fill` distorts the bitmap and `align-self: stretch`
/// never stretches a replaced item (its cross is already definite).
///
/// The fix matches browser behaviour (verified against Chrome in the
/// Issue 365 probe):
/// * set `aspect_ratio = intrinsic_w / intrinsic_h` whenever the image
///   has an intrinsic ratio;
/// * replace each `auto` CSS axis with `Dimension::auto` so taffy's
///   measure path (not a frozen length) drives it;
/// * when the CSS `flex-basis` is `auto` and the main axis is `auto`,
///   pin the flex base size to the intrinsic main length so taffy does
///   not fall back to a zero max-content base for the measured leaf.
///
/// taffy 0.10 measures content-sized cross axes in
/// `SizingMode::ContentSize`, which discards `aspect_ratio` — so the
/// aspect ratio is preserved through the measure closure
/// ([`measure_flex_replaced`]) rather than taffy's native leaf path.
fn apply_flex_replaced_overlay(
    item: &mut Style,
    img_style: &ComputedStyle,
    iw_pt: f32,
    ih_pt: f32,
    direction: FlexDirectionValue,
) {
    item.aspect_ratio = Some(iw_pt / ih_pt);

    let w_is_auto = matches!(img_style.width, SizeValue::Auto);
    let h_is_auto = matches!(img_style.height, SizeValue::Auto);
    if w_is_auto {
        item.size.width = Dimension::auto();
    }
    if h_is_auto {
        item.size.height = Dimension::auto();
    }

    let is_row = matches!(
        direction,
        FlexDirectionValue::Row | FlexDirectionValue::RowReverse
    );
    let main_is_auto = if is_row { w_is_auto } else { h_is_auto };
    if matches!(img_style.flex_item.basis, FlexBasis::Auto) && main_is_auto {
        item.flex_basis = Dimension::length(if is_row { iw_pt } else { ih_pt });
    }

    // Issue 365 — the block path ([`build_image_node`]) never lowered
    // `min-*` / `max-*` onto the leaf, so a flex `<img min-width: 0>`
    // could not opt out of the automatic minimum size. Apply the clamps
    // here (same lowering as `style_to_taffy`): with `min-width: auto`
    // (the default) taffy derives the automatic minimum from the
    // measurer's intrinsic content size — a bare replaced flex item does
    // NOT shrink below its natural width, matching Chrome — while an
    // explicit `min-width: 0` releases it to flex-shrink to the AR-
    // correct geometry. Percentage heights are forwarded like the
    // item's own height (see `ReplacedCb::Item`): taffy resolves them
    // against the container, and ignores them when it is indefinite.
    item.min_size = Size {
        width: size_value_to_dim(img_style.min_width),
        height: size_value_to_dim(img_style.min_height),
    };
    item.max_size = Size {
        width: size_value_to_dim(img_style.max_width),
        height: size_value_to_dim(img_style.max_height),
    };
}

/// Issue 365 — measure a replaced flex item (registered in
/// [`TaffyMapping::flex_replaced_leaves`]) while preserving its intrinsic
/// aspect ratio. taffy calls this from the `compute_layout_with_measure`
/// closure once it has resolved the flex main size (or stretched the
/// cross size); the (`Some`, `Some`) case is short-circuited by the
/// closure before it gets here.
///
/// * one axis known → derive the other from the ratio (shrink keeps the
///   cross proportional; `align-self: stretch` transfers the stretched
///   cross back to the main axis — the 300×300 probe case);
/// * neither axis known → return the natural content size (the
///   max-content / min-content query that seeds the flex base and the
///   automatic minimum size).
pub(crate) fn measure_flex_replaced(known: Size<Option<f32>>, iw_pt: f32, ih_pt: f32) -> Size<f32> {
    let ar = iw_pt / ih_pt;
    match (known.width, known.height) {
        (Some(w), Some(h)) => Size {
            width: w,
            height: h,
        },
        (Some(w), None) => Size {
            width: w,
            height: w / ar,
        },
        (None, Some(h)) => Size {
            width: h * ar,
            height: h,
        },
        (None, None) => Size {
            width: iw_pt,
            height: ih_pt,
        },
    }
}

/// Emit a taffy leaf node for a `Box::Table { kind: Wrapper }` using
/// the dimensions in `table_sizes`. A wrapper without an entry in the
/// map (e.g. a degenerate `<table>` with no rows) collapses to a
/// zero-sized leaf — the surrounding block flow just skips past it.
fn build_table_wrapper_node(
    arena: &BoxArena,
    box_id: BoxId,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    tree: &mut TaffyTree<()>,
    node_to_box: &mut FxHashMap<NodeId, BoxId>,
) -> NodeId {
    let (w, h) = table_sizes.get(&box_id).copied().unwrap_or((0.0, 0.0));
    let style = arena.get(box_id).style();
    let taffy_style = Style {
        // Table wrappers are block-level for the purposes of the
        // surrounding flow (CSS 2.1 §17.4 — the wrapper has block-
        // level outside on `display: table`; `inline-table` has
        // inline-level outside, which Phase 2 still routes through
        // the same node because the assembler does not surface the
        // distinction yet — Phase 3 work).
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        // CSS 2.1 §10.2 — content-box default. (The table pre-pass
        // already resolved the wrapper's outer size including border
        // / padding, but we keep the bridge consistent so the leaf
        // node doesn't double-count anything if padding/border are
        // ever attached here later.)
        box_sizing: engine_box_sizing(style),
        size: Size {
            width: length(w),
            height: length(h),
        },
        margin: margin_to_rect_lpa(style),
        ..Default::default()
    };
    let node = tree
        .new_leaf(taffy_style)
        .expect("taffy: new_leaf for table");
    node_to_box.insert(node, box_id);
    node
}

/// Build a taffy node for a `Box::Block`. Children that are blocks get
/// their own taffy node; inline / text children make this block a
/// "leaf inline" — its height comes from the measure closure.
#[allow(clippy::too_many_arguments)]
fn build_block_node(
    arena: &BoxArena,
    box_id: BoxId,
    children: &[BoxId],
    style: &ComputedStyle,
    content_width_pt: f32,
    is_root: bool,
    parent_cb_height: Option<f32>,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    tree: &mut TaffyTree<()>,
    node_to_box: &mut FxHashMap<NodeId, BoxId>,
    leaf_inline_boxes: &mut BTreeSet<BoxId>,
    flex_replaced_leaves: &mut FxHashMap<NodeId, (f32, f32)>,
    pending_abs: &mut Vec<NodeId>,
    ph: &mut PercentHeightCtx,
) -> NodeId {
    let class = classify_block_children_with_tables(arena, box_id);

    // Issue 353 — does this block act as the containing block for abs
    // descendants? The ICB frame (`is_root`) always does; otherwise
    // CSS 2.1 §10.1 requires `position != static`. A CB frame keeps
    // its abs-with-insets children as direct taffy children (the
    // pre-353 byte-identical shape) AND adopts every re-parented abs
    // node its non-positioned descendants pushed onto `pending_abs`.
    let is_abs_cb = is_root || establishes_abs_containing_block(style);
    let reparent_mark = pending_abs.len();

    // Recurse: build a taffy node per *block-shaped* child (Block,
    // Flex, or Table wrapper). Inline / Text children are skipped —
    // they don't get their own taffy node; their height comes from
    // the parent block's measure callback.
    let mut taffy_children: Vec<NodeId> = Vec::new();
    // Issue 260 — child image / SVG percentage-width resolution depends
    // on whether THIS block (the parent) is shrink-to-fit on the inline
    // axis. Compute once here and forward to every recursive call;
    // non-replaced-element children ignore the flag.
    let block_is_shrink_to_fit_width = parent_is_shrink_to_fit_width(style);
    // Issue 366 / GH issue #16 — a child's percentage `height` resolves
    // against THIS block's definite content height (or computes to
    // `auto` when indefinite). Compute once and forward: replaced
    // children read it through the `ReplacedCb` channel, non-replaced
    // children through `parent_cb_height` → `size_value_to_dim_height`.
    // The ICB root has an indefinite height (pages flow), so its
    // children resolve against `None` — a top-level `height: 50%` keeps
    // the pre-fix `auto` behaviour rather than collapsing. Definiteness
    // chains: this block's own `Percent` height counts as definite when
    // `parent_cb_height` is (see `definite_content_height`).
    // An anonymous block (the wrapper around an inline run among block
    // siblings) is skipped: CSS 2.1 §9.2.1.1 resolves percentages that
    // would refer to it against the nearest non-anonymous ancestor, so
    // it hands its own containing block height straight through. The
    // box tree also builds element-less blocks for pseudo-elements,
    // which carry the author's style; requiring an `auto` height keeps
    // one that declares a height of its own a containing block.
    // GH issue #101: a flex item whose height only became definite in
    // the flex algorithm (CSS Flexbox 1 §9.8) carries it in `ph.flexed`
    // on the rebuild pass.
    let anonymous = matches!(arena.get(box_id), Box::Block { dom_node: None, .. })
        && matches!(style.height, SizeValue::Auto);
    let own_cb_height = if anonymous {
        parent_cb_height
    } else {
        definite_content_height(style, parent_cb_height)
    };
    let child_cb_height = own_cb_height.or_else(|| ph.flexed.get(&box_id).copied());
    let child_replaced_cb = ReplacedCb::Block(child_cb_height);
    if matches!(class, ChildClass::Blocks) {
        for child_id in children {
            // Issue 256 + Issue 265 — `Box::Svg` is block-shaped for
            // the taffy bridge ONLY when its computed `display` is NOT
            // `inline`. An inline-flow `<svg>` flows through the
            // inline pipeline (collected as an atomic-inline segment;
            // its `Fragment::Image` rides on the `LineFragment`'s
            // `atomic_svg_placements`) and must NOT acquire a separate
            // taffy node here, otherwise the surrounding block flow
            // would advance past it and the line emit would emit it
            // twice (once via the line-fragment placement, once via
            // the `Fragment::Image` from the dedicated `Box::Svg`
            // arm).
            let svg_is_block_shaped = matches!(arena.get(*child_id), Box::Svg { style, .. }
                if !matches!(
                    style.display,
                    otisk_style::computed::style::Display::Inline
                )
            );
            let is_block_shaped = matches!(
                arena.get(*child_id),
                Box::Block { .. }
                    | Box::Flex { .. }
                    // Issue 42 — `Box::Image` is block-shaped (see
                    // DEVIATIONS.md); recurse so the image gets its
                    // own taffy node with explicit pixel-to-point
                    // dimensions.
                    | Box::Image { .. }
                    | Box::Table {
                        kind: TableKind::Wrapper,
                        ..
                    }
            ) || svg_is_block_shaped;
            if is_block_shaped {
                let node = build_node(
                    arena,
                    *child_id,
                    content_width_pt,
                    false,
                    block_is_shrink_to_fit_width,
                    child_replaced_cb,
                    child_cb_height,
                    table_sizes,
                    tree,
                    node_to_box,
                    leaf_inline_boxes,
                    flex_replaced_leaves,
                    pending_abs,
                    ph,
                );
                // Issue 353 — an abs child with both axes inset-
                // constrained anchors to the nearest positioned
                // ancestor, NOT to this block when this block is
                // static (CSS 2.1 §10.1). Send its node up the
                // recursion instead of attaching it here. A positioned
                // (or ICB) parent keeps its abs children directly —
                // the pre-353 byte-identical shape.
                if !is_abs_cb && abs_seeks_positioned_ancestor(arena, *child_id) {
                    pending_abs.push(node);
                } else {
                    taffy_children.push(node);
                }
            }
        }
    } else if matches!(class, ChildClass::InlineOnly) {
        // Mark for the measure closure to call the inline measurer.
        leaf_inline_boxes.insert(box_id);
        // GH issue #101: this block is the containing block of its
        // inline-flow replaced elements; record its definite height as
        // their percentage-height basis.
        if PercentHeightCtx::ifc_has_percent_height_replaced(arena, box_id) {
            ph.ifc_bases.insert(box_id, child_cb_height);
        }
    }

    let taffy_style = style_to_taffy(style, content_width_pt, is_root, parent_cb_height);

    let node = if taffy_children.is_empty() {
        tree.new_leaf(taffy_style).expect("taffy: new_leaf")
    } else {
        tree.new_with_children(taffy_style, &taffy_children)
            .expect("taffy: new_with_children")
    };

    // Issue 353 — adopt every re-parented abs node that accumulated
    // across this subtree's walk (entries pushed after `reparent_mark`)
    // when this block is a containing block for abs descendants.
    // Adopted nodes are appended after the in-flow children; taffy
    // lays `Position::Absolute` children out of flow, so child order
    // carries no layout meaning for them, and paint order stays
    // box-tree document order. A leaf-inline CB can never adopt: its
    // subtree walk is skipped entirely (inline descendants own their
    // abs boxes via the Issue 352 pipeline), so the drained range is
    // empty by construction and the measure-closure leaf contract is
    // preserved.
    if is_abs_cb {
        for abs_node in pending_abs.drain(reparent_mark..) {
            tree.add_child(node, abs_node)
                .expect("taffy: add_child for re-parented abs node");
        }
    }

    node_to_box.insert(node, box_id);
    node
}

/// Build a taffy node for a `Box::Flex` (Issue 36). Maps directly onto
/// taffy's flex layout. Children are ordered by CSS `order` (ascending,
/// stable for ties).
#[allow(clippy::too_many_arguments)]
fn build_flex_node(
    arena: &BoxArena,
    box_id: BoxId,
    children: &[BoxId],
    style: &ComputedStyle,
    content_width_pt: f32,
    is_root: bool,
    parent_cb_height: Option<f32>,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    tree: &mut TaffyTree<()>,
    node_to_box: &mut FxHashMap<NodeId, BoxId>,
    leaf_inline_boxes: &mut BTreeSet<BoxId>,
    flex_replaced_leaves: &mut FxHashMap<NodeId, (f32, f32)>,
    pending_abs: &mut Vec<NodeId>,
    ph: &mut PercentHeightCtx,
) -> NodeId {
    // CSS Flexbox 1 §6.5 `order`: items are visually reordered by their
    // `order` value (ascending). Ties preserve document order — Rust's
    // stable `sort_by_key` is the right tool here. taffy itself does
    // *not* implement `order`; we pre-sort the children at the bridge
    // level so taffy sees them in visual order.
    let mut sorted: Vec<BoxId> = children.to_vec();
    sorted.sort_by_key(|c| arena.get(*c).style().flex_item.order);

    // Issue 353 — same containing-block bookkeeping as the block path:
    // a static flex container is NOT the CB of its abs descendants
    // (CSS 2.1 §10.1 applies regardless of the parent's formatting
    // context), so its abs-with-insets children seek a positioned
    // ancestor too; a positioned flex container adopts.
    let is_abs_cb = is_root || establishes_abs_containing_block(style);
    let reparent_mark = pending_abs.len();

    let mut taffy_children: Vec<NodeId> = Vec::with_capacity(sorted.len());
    // Issue 260 — same shrink-to-fit detection as the block path. Flex
    // containers can also be `position: absolute` with `width: auto`,
    // and a `<img width: N%>` flex item inside one needs the same
    // intrinsic-fall-back.
    let flex_is_shrink_to_fit_width = parent_is_shrink_to_fit_width(style);
    // GH issue #101: this container's definite content height (its own
    // style, or a previous pass's post-flexing size when it is itself a
    // flex item), from which CSS Flexbox 1 §9.8 makes its items' heights
    // definite. Grid containers share the carrier but not the rule.
    let own_height = if matches!(
        style.display,
        EngineDisplay::Grid | EngineDisplay::InlineGrid
    ) {
        None
    } else {
        definite_content_height(style, parent_cb_height).or_else(|| ph.flexed.get(&box_id).copied())
    };
    for child_id in sorted {
        let child_style = arena.get(child_id).style();
        let out_of_flow = matches!(
            child_style.position,
            PositionValue::Absolute | PositionValue::Fixed
        );
        if !out_of_flow
            && flex_item_height_definite_after_flex(style, own_height, child_style)
            && ph.subtree_has_percent_height(arena, child_id)
        {
            ph.post_flex_definite.insert(child_id);
        }
        // Every direct child of a flex container is a block-shaped box
        // (either a real `Box::Block`, a nested `Box::Flex`, or the
        // anonymous block the box-tree builder synthesised for inline /
        // text runs — see `box_tree::build::wrap_flex_items`).
        let child_node = build_node(
            arena,
            child_id,
            content_width_pt,
            false,
            flex_is_shrink_to_fit_width,
            // A replaced flex or grid item lets taffy resolve its
            // percentage height (see `ReplacedCb::Item`).
            ReplacedCb::Item,
            // GH issue #16 — flex ITEMS deliberately keep the pre-fix
            // percent-height collapse (`None` → `auto`): percent heights
            // on flex items interact with cross-axis stretch and taffy's
            // own definite-cross resolution; wiring them is a documented
            // follow-up, and threading a definite CB here would change
            // their layout silently.
            None,
            table_sizes,
            tree,
            node_to_box,
            leaf_inline_boxes,
            flex_replaced_leaves,
            pending_abs,
            ph,
        );

        // Issue 353 — a re-parented abs child is no longer a flex item
        // of this container: skip the item overlay (its flex fields are
        // meaningless on an out-of-flow box whose static position is
        // unused — both axes are inset-constrained by the predicate)
        // and route the node up to the nearest positioned ancestor.
        if !is_abs_cb && abs_seeks_positioned_ancestor(arena, child_id) {
            pending_abs.push(child_node);
            continue;
        }

        // Overlay the child's flex-item style on the taffy node. The
        // generic block path (`style_to_taffy`) already wrote container-
        // shaped fields onto the child — padding, margin, border,
        // width/height. We *don't* clobber those; we only paint in the
        // four flex-item fields taffy uses: flex-grow, flex-shrink,
        // flex-basis, align-self.
        let child_box = arena.get(child_id);
        // Issue 438 — a grid container reuses the `Box::Flex` carrier, so
        // we branch here on the carrier's computed `display`: grid items
        // get the grid-placement / justify-self overlay, flex items keep
        // the flex grow/shrink/basis/align-self overlay.
        let is_grid = matches!(
            style.display,
            EngineDisplay::Grid | EngineDisplay::InlineGrid
        );
        let mut item_style = if is_grid {
            grid_item_overlay_for(child_box.style(), tree, child_node)
        } else {
            item_overlay_for(child_box.style(), tree, child_node)
        };
        // Issue 365 — a replaced flex item (`<img>` / non-inline `<svg>`)
        // needs the aspect-ratio-aware encoding so flex-shrink and
        // `align-self: stretch` keep the bitmap proportional instead of
        // distorting it (the block path hands taffy definite intrinsic
        // lengths on both axes, which the flex algorithm shrinks on the
        // main axis while the cross stays stale). Re-encode the auto axes
        // to `Dimension::auto` + a real `aspect_ratio`, and register the
        // node so the measure closure can supply the intrinsic content
        // size while preserving the ratio. Block-context images never
        // reach this branch, so their leaf stays byte-identical.
        if let Some((iw_pt, ih_pt)) = flex_replaced_intrinsic(child_box) {
            apply_flex_replaced_overlay(
                &mut item_style,
                child_box.style(),
                iw_pt,
                ih_pt,
                style.flex.direction,
            );
            flex_replaced_leaves.insert(child_node, (iw_pt, ih_pt));
        }
        // GH issue #101: on a rebuild, hold an item whose height became
        // definite in the previous pass at that height. Its children now
        // resolve percentages against it and grow its content, and
        // without the clamp the flex algorithm would size it again from
        // that content. Freezing it at its post-flex size leaves every
        // other item the free space it had before.
        if !is_grid {
            if let Some(&outer) = ph.flexed_outer.get(&child_id) {
                let h = match item_style.box_sizing {
                    BoxSizing::BorderBox => outer,
                    BoxSizing::ContentBox => ph.flexed.get(&child_id).copied().unwrap_or(outer),
                };
                item_style.min_size.height = Dimension::length(h);
                item_style.max_size.height = Dimension::length(h);
            }
        }
        tree.set_style(child_node, item_style)
            .expect("taffy: set_style on flex item");
        taffy_children.push(child_node);
    }

    let taffy_style = if matches!(
        style.display,
        EngineDisplay::Grid | EngineDisplay::InlineGrid
    ) {
        grid_container_style(style, content_width_pt, is_root, parent_cb_height)
    } else {
        flex_container_style(style, content_width_pt, is_root, parent_cb_height)
    };
    let node = tree
        .new_with_children(taffy_style, &taffy_children)
        .expect("taffy: new_with_children for flex/grid container");

    // Issue 353 — adopt re-parented abs nodes from this subtree when
    // this flex container is positioned (or the sub-layout root).
    if is_abs_cb {
        for abs_node in pending_abs.drain(reparent_mark..) {
            tree.add_child(node, abs_node)
                .expect("taffy: add_child for re-parented abs node (flex)");
        }
    }

    node_to_box.insert(node, box_id);
    node
}

/// Like [`classify_block_children`] but also counts `Box::Table {
/// kind: Wrapper }` children as block-level siblings — Issue 39's
/// layout pass treats every table wrapper as a block-level node in
/// the surrounding flow.
fn classify_block_children_with_tables(arena: &BoxArena, id: BoxId) -> ChildClass {
    let Box::Block { children, .. } = arena.get(id) else {
        return ChildClass::None;
    };
    if children.is_empty() {
        return ChildClass::Empty;
    }
    let has_block = children.iter().any(|c| {
        match arena.get(*c) {
            Box::Block { .. }
            | Box::Flex { .. }
            // Issue 42 — `Box::Image` is block-shaped for the
            // taffy bridge (the box-tree builder emits images
            // as block-level for layout).
            | Box::Image { .. }
            | Box::Table {
                kind: TableKind::Wrapper,
                ..
            } => true,
            // Issue 256 + Issue 265 — `Box::Svg` is block-shaped
            // ONLY when its computed `display` is NOT `inline`.
            // The Issue 256 MVP path (`display: inline-block` /
            // `display: block`) keeps the dedicated taffy leaf; an
            // inline-flow `<svg>` (the default for `<svg>` per CSS
            // initial values) is collected by the inline pipeline
            // as an atomic-inline segment (see
            // `crate::inline::collect_segments_with_links`)
            // and emits its `Fragment::Image` via the line-fragment's
            // `atomic_svg_placements` vec — no separate taffy node.
            Box::Svg { style, .. } => !matches!(
                style.display,
                otisk_style::computed::style::Display::Inline
            ),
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
        // Issue 265 — an inline-flow `<svg>` qualifies as inline for
        // parent classification. Without this arm a `<p>` containing
        // only `<svg display:inline ...></svg>` would classify to
        // `ChildClass::Empty` and the inline measurer would not fire,
        // dropping the SVG from output entirely.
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

/// Read the current taffy style of `child_node`, overlay the four
/// flex-item fields (`flex_grow`, `flex_shrink`, `flex_basis`,
/// `align_self`) from `style`, and return the merged value.
fn item_overlay_for(style: &ComputedStyle, tree: &TaffyTree<()>, child_node: NodeId) -> Style {
    let mut base = tree
        .style(child_node)
        .expect("taffy: style for flex item child")
        .clone();
    base.flex_grow = style.flex_item.grow;
    base.flex_shrink = style.flex_item.shrink;
    base.flex_basis = match style.flex_item.basis {
        FlexBasis::Auto => Dimension::auto(),
        FlexBasis::Length(pt) => Dimension::length(pt),
        FlexBasis::Percent(pct) => Dimension::percent(pct / 100.0),
    };
    base.align_self = match style.flex_item.align_self {
        AlignItemsValue::Auto => None,
        AlignItemsValue::FlexStart => Some(AlignItems::FlexStart),
        AlignItemsValue::FlexEnd => Some(AlignItems::FlexEnd),
        AlignItemsValue::Center => Some(AlignItems::Center),
        AlignItemsValue::Baseline => Some(AlignItems::Baseline),
        AlignItemsValue::Stretch => Some(AlignItems::Stretch),
    };
    // GH issue #99: `style_to_taffy` encodes every margin as a length
    // because block layout resolves auto margins itself (CSS 2.1
    // §10.3.3 in `auto_margin`, vertical auto computes to 0). A flex
    // item's auto margins instead absorb free space on both axes
    // (Flexbox §8.1), which taffy implements natively once it sees
    // `auto`.
    if style.margin_top_auto {
        base.margin.top = LengthPercentageAuto::auto();
    }
    if style.margin_right_auto {
        base.margin.right = LengthPercentageAuto::auto();
    }
    if style.margin_bottom_auto {
        base.margin.bottom = LengthPercentageAuto::auto();
    }
    if style.margin_left_auto {
        base.margin.left = LengthPercentageAuto::auto();
    }
    base
}

/// Build the taffy `Style` for a flex container (Issue 36). Maps the
/// container properties directly onto taffy's flex fields.
fn flex_container_style(
    style: &ComputedStyle,
    content_width_pt: f32,
    is_root: bool,
    cb_height: Option<f32>,
) -> Style {
    // When this flex container is the ROOT of a fresh sub-layout
    // (Issue 287 — `position: running()` re-paint at a margin-box
    // slot), constrain its width to `content_width_pt` so the flex
    // distribution algorithm sees a definite container width. Without
    // this, taffy's intrinsic-sizing fallback grew the container to
    // the items' max-content sum, ignoring `justify-content`'s edge
    // anchoring and collapsing the invoice's `space-between` columns
    // to a flush-packed pair. For non-root flex containers in body
    // flow, `style.width` (potentially `auto`) is the right call: the
    // surrounding block / flex pass already passes the correct
    // available width through `content_width_pt` for percentages and
    // the parent's algorithm handles the container's auto width.
    // GH issue #16 — the container's OWN percent height resolves like
    // any block's (its items keep the pre-fix collapse; see
    // `build_flex_node`).
    let is_abs = matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    );
    let size = if is_root {
        Size {
            width: length(content_width_pt),
            height: size_value_to_dim_height(style.height, cb_height, is_abs),
        }
    } else {
        Size {
            width: size_value_to_dim(style.width),
            height: size_value_to_dim_height(style.height, cb_height, is_abs),
        }
    };

    Style {
        display: Display::Flex,
        // CSS 2.1 §10.2 — `width` / `height` default to content-box.
        // Taffy 0.10's default is `BorderBox`; we override on every
        // emitted node.
        box_sizing: engine_box_sizing(style),
        flex_direction: match style.flex.direction {
            FlexDirectionValue::Row => FlexDirection::Row,
            FlexDirectionValue::RowReverse => FlexDirection::RowReverse,
            FlexDirectionValue::Column => FlexDirection::Column,
            FlexDirectionValue::ColumnReverse => FlexDirection::ColumnReverse,
        },
        flex_wrap: match style.flex.wrap {
            FlexWrapValue::Nowrap => FlexWrap::NoWrap,
            FlexWrapValue::Wrap => FlexWrap::Wrap,
            FlexWrapValue::WrapReverse => FlexWrap::WrapReverse,
        },
        justify_content: Some(map_justify(style.flex.justify_content)),
        align_items: Some(map_align_items(style.flex.align_items)),
        align_content: Some(map_justify(style.flex.align_content)),
        gap: Size {
            width: LengthPercentage::length(style.flex.column_gap),
            height: LengthPercentage::length(style.flex.row_gap),
        },
        size,
        padding: padding_to_rect_lp(style),
        margin: margin_to_rect_lpa(style),
        border: edges_to_rect_lp(
            style.border.top.width,
            style.border.right.width,
            style.border.bottom.width,
            style.border.left.width,
        ),
        // `min-*` / `max-*` clamp a flex container like any block. Without
        // them a `min-height` column (the "push the footer to the bottom"
        // page layout) collapsed to its content.
        min_size: min_size_of(style, cb_height, is_abs),
        max_size: max_size_of(style, cb_height, is_abs),
        // Issue 209 — `aspect-ratio` on a flex container behaves the
        // same as on a block: when one axis is explicit and the other
        // is `auto`, taffy resolves the missing axis from the ratio.
        aspect_ratio: resolve_aspect_ratio(style),
        // GH #98: CSS Positioned Layout 3 section 3: absolute
        // positioning applies whatever the inner display type is. Without
        // these two fields a `position: absolute; display: flex` box was
        // laid out as an in-flow item of its parent's flex column: insets
        // ignored, siblings stacked, and the explicit height shrunk.
        position: position_value_to_taffy(&style.position),
        inset: inset_to_taffy(style),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------
// Issue 438 — CSS Grid 2 via taffy's native grid algorithm.
//
// A grid container reuses the `Box::Flex` carrier (see
// `otisk_box_tree::grid`); this section owns the taffy-side mapping. The
// grid-* properties are parsed onto `ComputedStyle.grid` /
// `.grid_item` by `otisk-style`; the track lists arrive typed, with
// every length already in `pt` (`GridTemplateValue::Tracks`, GH #103).
//
// Reuses the shared flex bridge helpers for the box model
// (`box_sizing`, `size`, `padding`, `margin`, `border`, `position`,
// `inset`, `aspect_ratio`, gap) — only the grid-specific fields
// (`display: Grid`, the track templates, auto-flow, item placement,
// justify/align) differ.
// ---------------------------------------------------------------------

/// Build the taffy `Style` for a grid container (Issue 438). Mirrors
/// [`flex_container_style`] for the box-model fields; the flex-specific
/// fields are replaced with `display: Display::Grid`, the parsed track
/// templates, auto-flow, and the box-alignment defaults.
fn grid_container_style(
    style: &ComputedStyle,
    content_width_pt: f32,
    is_root: bool,
    cb_height: Option<f32>,
) -> Style {
    // Same root-width pinning rationale as `flex_container_style`: a
    // fresh sub-layout root (Issue 287) needs a definite container width
    // so the track-sizing algorithm has a concrete inline size for `fr`
    // / percentage resolution. Height mirrors the flex container's
    // GH-issue-#16 percent resolution.
    let is_abs = matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    );
    let size = if is_root {
        Size {
            width: length(content_width_pt),
            height: size_value_to_dim_height(style.height, cb_height, is_abs),
        }
    } else {
        Size {
            width: size_value_to_dim(style.width),
            height: size_value_to_dim_height(style.height, cb_height, is_abs),
        }
    };

    Style {
        display: Display::Grid,
        box_sizing: engine_box_sizing(style),
        // CSS Grid 2 §7.2 — the explicit track templates.
        grid_template_columns: map_track_list(&style.grid.template_columns),
        grid_template_rows: map_track_list(&style.grid.template_rows),
        // CSS Grid 2 §7.5 — implicit (auto) track sizing. `auto` is the
        // initial value; an empty vec lets taffy apply its `auto`
        // default per the spec.
        grid_auto_columns: map_auto_track_list(&style.grid.auto_columns),
        grid_auto_rows: map_auto_track_list(&style.grid.auto_rows),
        // CSS Grid 2 §7.7 — auto-placement flow.
        grid_auto_flow: map_grid_auto_flow(style.grid.auto_flow),
        // CSS Box Alignment 3 — the gap longhands share the
        // `flex.row_gap` / `flex.column_gap` carriers (Issue 242 routes
        // `gap` / `row-gap` / `column-gap` there for both formatting
        // contexts).
        gap: Size {
            width: LengthPercentage::length(style.flex.column_gap),
            height: LengthPercentage::length(style.flex.row_gap),
        },
        // CSS Box Alignment 3 — content distribution + item self-
        // alignment. `align-content` / `justify-content` distribute the
        // tracks; `align-items` / `justify-items` align items within
        // their grid area. `align-*` reuse the `flex.*` carriers (the
        // cascade writes `align-items` / `align-content` there); the
        // inline axis reads `grid.justify_items`.
        align_items: Some(map_align_items(style.flex.align_items)),
        justify_items: Some(map_justify_items(style.grid.justify_items)),
        align_content: Some(map_justify(style.flex.align_content)),
        justify_content: Some(map_justify(style.flex.justify_content)),
        size,
        padding: padding_to_rect_lp(style),
        margin: margin_to_rect_lpa(style),
        border: edges_to_rect_lp(
            style.border.top.width,
            style.border.right.width,
            style.border.bottom.width,
            style.border.left.width,
        ),
        min_size: min_size_of(style, cb_height, is_abs),
        max_size: max_size_of(style, cb_height, is_abs),
        aspect_ratio: resolve_aspect_ratio(style),
        position: position_value_to_taffy(&style.position),
        inset: inset_to_taffy(style),
        ..Default::default()
    }
}

/// Issue 438 — overlay a grid item's placement + self-alignment onto its
/// taffy node. Like [`item_overlay_for`] (flex), the generic block path
/// (`style_to_taffy`) already wrote the box-model fields (padding /
/// margin / border / width / height); we only paint the grid-item
/// fields taffy uses: `grid_row`, `grid_column`, `justify_self`,
/// `align_self`.
fn grid_item_overlay_for(style: &ComputedStyle, tree: &TaffyTree<()>, child_node: NodeId) -> Style {
    let mut base = tree
        .style(child_node)
        .expect("taffy: style for grid item child")
        .clone();
    base.grid_row = map_grid_line(&style.grid_item.row_start, &style.grid_item.row_end);
    base.grid_column = map_grid_line(&style.grid_item.column_start, &style.grid_item.column_end);
    // `justify-self` (inline axis). `auto` defers to the container's
    // `justify-items` (taffy treats `None` as "inherit from container").
    base.justify_self = match style.grid_item.justify_self {
        JustifyItemsValue::Auto => None,
        other => Some(map_justify_items(other)),
    };
    // `align-self` (block axis) reuses the flex-item `align_self` carrier
    // (the cascade writes `align-self` / the block half of `place-self`
    // there). `Auto` defers to the container's `align-items`.
    base.align_self = match style.flex_item.align_self {
        AlignItemsValue::Auto => None,
        AlignItemsValue::FlexStart => Some(AlignItems::Start),
        AlignItemsValue::FlexEnd => Some(AlignItems::End),
        AlignItemsValue::Center => Some(AlignItems::Center),
        AlignItemsValue::Baseline => Some(AlignItems::Baseline),
        AlignItemsValue::Stretch => Some(AlignItems::Stretch),
    };
    base
}

/// Issue 438 — map a pair of engine [`GridLineValue`]s (start / end) onto
/// taffy's `Line<GridPlacement>`. Named lines (`<custom-ident>`) are not
/// supported by taffy 0.10's public placement API and fall back to
/// `Auto` (deferred — recorded as a Discovery); numeric lines and spans
/// map directly.
fn map_grid_line(start: &GridLineValue, end: &GridLineValue) -> Line<GridPlacement> {
    Line {
        start: map_grid_placement(start),
        end: map_grid_placement(end),
    }
}

fn map_grid_placement(v: &GridLineValue) -> GridPlacement {
    match v {
        GridLineValue::Auto => GridPlacement::Auto,
        // taffy's `line(i)` clamps to its i16 line-coordinate space;
        // engine line indices are i32 but realistic grids never exceed
        // i16, so the saturating cast is loss-free in practice.
        GridLineValue::Line(n) => line((*n).clamp(i16::MIN as i32, i16::MAX as i32) as i16),
        // Named-line placement is out of scope (deferred → Discovery).
        GridLineValue::Name(_) => GridPlacement::Auto,
        GridLineValue::Span(n) => span((*n).min(u16::MAX as u32) as u16),
    }
}

/// Issue 438 — map the engine's `GridAutoFlowValue` onto taffy's
/// `GridAutoFlow`.
fn map_grid_auto_flow(v: GridAutoFlowValue) -> GridAutoFlow {
    match v {
        GridAutoFlowValue::Row => GridAutoFlow::Row,
        GridAutoFlowValue::Column => GridAutoFlow::Column,
        GridAutoFlowValue::RowDense => GridAutoFlow::RowDense,
        GridAutoFlowValue::ColumnDense => GridAutoFlow::ColumnDense,
    }
}

/// Issue 438 — map our `JustifyItemsValue` onto taffy's `AlignItems`
/// (taffy 0.10 reuses the `AlignItems` enum for the inline-axis
/// `justify-items` / `justify-self`). The inline-axis-specific `Left` /
/// `Right` keywords collapse to `Start` / `End` (the engine has no RTL
/// grids — out of scope); `auto` collapses to `Stretch` (the grid
/// initial used value under the v1 collapse of `legacy` / `normal`).
fn map_justify_items(v: JustifyItemsValue) -> AlignItems {
    match v {
        JustifyItemsValue::Start | JustifyItemsValue::Left => AlignItems::Start,
        JustifyItemsValue::End | JustifyItemsValue::Right => AlignItems::End,
        JustifyItemsValue::Center => AlignItems::Center,
        JustifyItemsValue::Baseline => AlignItems::Baseline,
        JustifyItemsValue::Stretch | JustifyItemsValue::Auto => AlignItems::Stretch,
    }
}

/// Issue 438: map a parsed `grid-template-columns` / `-rows` value onto
/// taffy's `Vec<GridTemplateComponent>`. `otisk-style` parses the track
/// list and resolves every length to `pt` at compute time (GH #103), so
/// this is a structural mapping. Anything that is not a parsed track
/// list (`none`, or the verbatim text the `grid` / `grid-template`
/// shorthands carry) yields no explicit tracks.
fn map_track_list(v: &GridTemplateValue) -> Vec<GridTemplateComponent<DefaultStr>> {
    let GridTemplateValue::Tracks(list) = v else {
        return Vec::new();
    };
    list.iter()
        .map(|c| match c {
            GridTrackListComponent::Single(size) => GridTemplateComponent::Single(track_size(size)),
            GridTrackListComponent::Repeat { count, tracks } => {
                GridTemplateComponent::Repeat(taffy::style::GridTemplateRepetition {
                    count: RepetitionCount::Count(*count),
                    tracks: tracks.iter().map(track_size).collect(),
                    line_names: Vec::new(),
                })
            }
        })
        .collect()
}

/// Issue 438: map `grid-auto-columns` / `grid-auto-rows` onto taffy's
/// `Vec<TrackSizingFunction>`. The auto-track list is a plain
/// `<track-size>+`. `repeat()` is not valid there (CSS Grid 2 §7.6), so
/// one is dropped, as the pre-GH #103 string parser dropped it.
fn map_auto_track_list(v: &GridTemplateValue) -> Vec<TrackSizingFunction> {
    let GridTemplateValue::Tracks(list) = v else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|c| match c {
            GridTrackListComponent::Single(size) => Some(track_size(size)),
            GridTrackListComponent::Repeat { .. } => None,
        })
        .collect()
}

/// taffy's default custom-ident string type for the `Style<S>` the
/// bridge uses (`Style` defaults `S = DefaultCheapStr`). Aliased so the
/// grid helpers can name the concrete type in their signatures.
type DefaultStr = <Style as taffy::style::CoreStyle>::CustomIdent;

/// Map one `<track-size>`. A bare breadth is `minmax(breadth, breadth)`
/// except `fr` (a flex breadth, `minmax(auto, Nfr)`) and the content
/// keywords, which taffy's constructors already encode correctly.
fn track_size(size: &GridTrackSize) -> TrackSizingFunction {
    match size {
        GridTrackSize::Breadth(b) => match b {
            GridTrackBreadth::Length(l) => TrackSizingFunction::from_length(l.value),
            GridTrackBreadth::Percent(p) => TrackSizingFunction::from_percent(p / 100.0),
            GridTrackBreadth::Fr(f) => TrackSizingFunction::from_fr(*f),
            GridTrackBreadth::Auto => TrackSizingFunction::AUTO,
            GridTrackBreadth::MinContent => TrackSizingFunction::MIN_CONTENT,
            GridTrackBreadth::MaxContent => TrackSizingFunction::MAX_CONTENT,
        },
        GridTrackSize::MinMax(min, max) => TrackSizingFunction {
            min: min_track(min),
            max: max_track(max),
        },
        GridTrackSize::FitContent(b) => TrackSizingFunction::fit_content(match b {
            GridTrackBreadth::Percent(p) => LengthPercentage::percent(p / 100.0),
            GridTrackBreadth::Length(l) => LengthPercentage::length(l.value),
            // The parser only stores a length or a percentage here.
            _ => LengthPercentage::length(0.0),
        }),
    }
}

/// A `minmax()` minimum (`<inflexible-breadth>`: the parser rejects `fr`).
fn min_track(b: &GridTrackBreadth) -> MinTrackSizingFunction {
    match b {
        GridTrackBreadth::Length(l) => MinTrackSizingFunction::from_length(l.value),
        GridTrackBreadth::Percent(p) => MinTrackSizingFunction::from_percent(p / 100.0),
        GridTrackBreadth::MinContent => MinTrackSizingFunction::MIN_CONTENT,
        GridTrackBreadth::MaxContent => MinTrackSizingFunction::MAX_CONTENT,
        GridTrackBreadth::Auto | GridTrackBreadth::Fr(_) => MinTrackSizingFunction::AUTO,
    }
}

/// A `minmax()` maximum (`<track-breadth>`, `fr` allowed).
fn max_track(b: &GridTrackBreadth) -> MaxTrackSizingFunction {
    match b {
        GridTrackBreadth::Length(l) => MaxTrackSizingFunction::from_length(l.value),
        GridTrackBreadth::Percent(p) => MaxTrackSizingFunction::from_percent(p / 100.0),
        GridTrackBreadth::Fr(f) => MaxTrackSizingFunction::from_fr(*f),
        GridTrackBreadth::Auto => MaxTrackSizingFunction::AUTO,
        GridTrackBreadth::MinContent => MaxTrackSizingFunction::MIN_CONTENT,
        GridTrackBreadth::MaxContent => MaxTrackSizingFunction::MAX_CONTENT,
    }
}

/// Map our `JustifyContentValue` onto taffy's `JustifyContent`. Same
/// helper used for `AlignContent` (the two share an enum in taffy 0.10).
fn map_justify(v: JustifyContentValue) -> JustifyContent {
    match v {
        JustifyContentValue::FlexStart => JustifyContent::FlexStart,
        JustifyContentValue::FlexEnd => JustifyContent::FlexEnd,
        JustifyContentValue::Center => JustifyContent::Center,
        JustifyContentValue::SpaceBetween => JustifyContent::SpaceBetween,
        JustifyContentValue::SpaceAround => JustifyContent::SpaceAround,
        JustifyContentValue::SpaceEvenly => JustifyContent::SpaceEvenly,
        JustifyContentValue::Stretch => JustifyContent::Stretch,
    }
}

/// Map our `AlignItemsValue` onto taffy's `AlignItems`. `Auto` is invalid
/// on `align-items` itself (the parser refuses it); the defensive arm
/// collapses it to the default (`Stretch`) so the resolver stays total.
fn map_align_items(v: AlignItemsValue) -> AlignItems {
    match v {
        AlignItemsValue::FlexStart => AlignItems::FlexStart,
        AlignItemsValue::FlexEnd => AlignItems::FlexEnd,
        AlignItemsValue::Center => AlignItems::Center,
        AlignItemsValue::Baseline => AlignItems::Baseline,
        AlignItemsValue::Stretch | AlignItemsValue::Auto => AlignItems::Stretch,
    }
}

/// Derive a `taffy::Style` from a [`ComputedStyle`].
///
/// `is_root` forces a definite `size.width = content_width_pt` so the
/// taffy block algorithm has a top-level number to resolve against. Non-
/// root blocks use the cascaded `width` (auto / length / percent — the
/// percent case is forwarded to taffy as `Dimension::Percent` so the
/// flex-item main-axis distribution sees a definite hypothetical size
/// per Issue 285; the post-pass still re-asserts the same width on the
/// resulting `Rect`).
fn style_to_taffy(
    style: &ComputedStyle,
    content_width_pt: f32,
    is_root: bool,
    cb_height: Option<f32>,
) -> Style {
    // GH issue #16 — percent heights resolve engine-side against the
    // direct parent's definite content height; absolutely positioned
    // boxes forward `percent()` to taffy instead (their base is the
    // positioned-ancestor CB the Issue 353 re-parenting attached them
    // to). See `size_value_to_dim_height`.
    let is_abs = matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    );
    let size = if is_root {
        Size {
            width: length(content_width_pt),
            height: auto(),
        }
    } else {
        Size {
            width: size_value_to_dim(style.width),
            height: size_value_to_dim_height(style.height, cb_height, is_abs),
        }
    };

    // We use `Display::Flex` with `flex_direction: Column` rather than
    // `Display::Block`. Two reasons:
    //
    // 1. **Margin collapse ownership.** taffy 0.10's block algorithm
    //    *does* collapse adjacent block margins (sibling and parent /
    //    first–last child) per CSS 2.1 §8.3.1. The Issue 16 brief —
    //    following the Phase 0 spike — assumed it did not, and required
    //    a custom post-pass. To keep that post-pass observable + testable
    //    we ask taffy NOT to collapse on our behalf. Flex column does no
    //    margin collapse (CSS Flexbox §4.3 "margin properties on flex
    //    items don't collapse"), which gives us a clean, additive stack
    //    of margins that [`super::margin_collapse`] then post-processes.
    //
    // 2. **Predictability for the post-passes.** Flex column always lays
    //    children out top-to-bottom with each child at
    //    `previous.bottom + previous.margin_bottom + this.margin_top`.
    //    The margin-collapse post-pass can rely on that
    //    invariant; the block algorithm reshuffled positions in ways
    //    that depended on `can_be_collapsed_through` heuristics we
    //    didn't want to keep in sync.
    Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        // CSS 2.1 §10.2 — `width` / `height` set the *content* box.
        // Taffy 0.10's `Style::default()` is `BoxSizing::BorderBox`,
        // which makes `width: 200pt; padding: 6pt` lay out as a
        // 200-pt-wide *outer* box instead of 212pt. Override so the
        // CSS defaults apply (Issue 170).
        box_sizing: engine_box_sizing(style),
        size,
        padding: padding_to_rect_lp(style),
        margin: margin_to_rect_lpa(style),
        border: edges_to_rect_lp(
            style.border.top.width,
            style.border.right.width,
            style.border.bottom.width,
            style.border.left.width,
        ),
        // Issue 183 — `position: absolute | fixed` removes the element
        // from in-flow stacking and positions it via `inset_*` against
        // the nearest positioned ancestor (or initial containing block
        // when none). `relative` stays in flow but the `inset_*` shift
        // applies. Taffy's native `Position::Absolute` + `inset` handle
        // both placements; `relative` collapses to `Relative` so the
        // inset still moves the box visually without changing parent
        // size — that's CSS Positioned Layout 3 §3.
        //
        // Issue 353 — taffy resolves `Position::Absolute` against its
        // **direct taffy parent**, so the "nearest positioned ancestor"
        // half of the rule is implemented structurally: the bridge
        // re-parents abs nodes whose box-tree parent is static up to
        // the nearest `position != static` ancestor (or the ICB root)
        // — see [`abs_seeks_positioned_ancestor`] and the `pending_abs`
        // channel in [`build_node`]. Boxes with a fully-`auto` inset
        // axis keep their direct parent so taffy's static-position
        // fallback still derives from the original flow position.
        position: position_value_to_taffy(&style.position),
        inset: inset_to_taffy(style),
        // Issue 184 — `min-*` / `max-*` sizing clamps pass through to
        // taffy's `min_size` / `max_size`. `Auto` on min collapses to
        // `0`; `Auto` on max collapses to `Dimension::auto()` which
        // taffy treats as `+infinity`. Width axes use the percent-
        // forwarding variant (Issue 285) so `min-width: 50%` /
        // `max-width: 80%` clamp at the resolved percentage rather
        // than the post-pass-only `Auto` fall-back. Height axes resolve
        // percents against the definite-CB context (GH issue #16);
        // indefinite CBs keep the pre-fix `auto` collapse.
        min_size: min_size_of(style, cb_height, is_abs),
        max_size: max_size_of(style, cb_height, is_abs),
        // Issue 209 — CSS Sizing 4 §5 `aspect-ratio`. When one axis is
        // explicit and the other is `auto`, taffy computes the missing
        // axis from the ratio (width / height). The `Auto` value
        // collapses to `None` so fixtures that don't declare the
        // property stay byte-identical with the WASM-parity baseline.
        aspect_ratio: resolve_aspect_ratio(style),
        // Default cross-axis alignment (`Stretch`) would force every
        // child to the full content width of the parent — which is
        // exactly what block-level boxes want by default (CSS 2.1 §10.3.3).
        // Leave the rest of the flex defaults alone.
        ..Default::default()
    }
}

/// Issue 183 — map the engine's [`PositionValue`] onto taffy's
/// [`taffy::Position`].
fn position_value_to_taffy(p: &otisk_style::css::property::PositionValue) -> Position {
    use otisk_style::css::property::PositionValue;
    match p {
        // `static` (in-flow) maps onto taffy's `Relative` with all-zero
        // insets; taffy's `Position::Relative` *is* the default when no
        // explicit positioning kicks in. The engine's `inset_*` default
        // `Auto` survives unchanged here so existing fixtures keep
        // byte-identical layout.
        PositionValue::Static | PositionValue::Relative | PositionValue::Running(_) => {
            Position::Relative
        }
        // `absolute` and `fixed` take the element out of flow. The
        // engine has no scrolling viewport distinct from the page box,
        // so `fixed` collapses to `Absolute` — Chrome's print mode does
        // the same.
        PositionValue::Absolute | PositionValue::Fixed => Position::Absolute,
    }
}

/// Issue 183: the four `inset-*` longhands as taffy's inset rect.
/// Shared by the block, replaced, flex and grid mappers so every box
/// kind honours `position` the same way (GH #98).
fn inset_to_taffy(style: &ComputedStyle) -> Rect<LengthPercentageAuto> {
    Rect {
        top: size_to_lpa(style.inset_top),
        right: size_to_lpa(style.inset_right),
        bottom: size_to_lpa(style.inset_bottom),
        left: size_to_lpa(style.inset_left),
    }
}

/// Issue 183 — convert [`SizeValue`] to taffy's
/// [`LengthPercentageAuto`] for inset values.
fn size_to_lpa(v: SizeValue) -> LengthPercentageAuto {
    match v {
        SizeValue::Auto => LengthPercentageAuto::auto(),
        SizeValue::Length(pt) => LengthPercentageAuto::length(pt),
        SizeValue::Percent(p) => LengthPercentageAuto::percent(p / 100.0),
        // Issue 368 — a calc() inset with a percent term. taffy has no
        // percent+offset primitive on this path; forward the percent
        // part so the inset tracks the containing block, and drop the
        // absolute offset (insets do not have an engine-side post-pass
        // like width does). A percent-free calc never reaches here.
        SizeValue::Calc { percent, .. } => LengthPercentageAuto::percent(percent / 100.0),
    }
}

/// Issue 189 — lower the engine's [`BoxSizingValue`] onto taffy's
/// [`taffy::BoxSizing`]. The default (`ContentBox`) keeps every
/// pre-Issue-189 fixture byte-identical with the WASM-parity
/// baseline (the helper returns the same constant `BoxSizing::-
/// ContentBox` for the default value).
fn engine_box_sizing(style: &ComputedStyle) -> BoxSizing {
    match style.box_sizing {
        otisk_style::css::property::BoxSizingValue::ContentBox => BoxSizing::ContentBox,
        otisk_style::css::property::BoxSizingValue::BorderBox => BoxSizing::BorderBox,
    }
}

/// Issue 209 — lower the engine's [`AspectRatioValue`] onto taffy's
/// `Option<f32>` aspect_ratio. `Auto` returns `None` so the existing
/// pre-Issue-209 fixtures stay byte-identical with the WASM-parity
/// baseline. `Ratio(r)` and `AutoRatio(r)` both return `Some(r)`: for
/// non-replaced elements the spec's `auto` keyword is a no-op (CSS
/// Sizing 4 §5), so the explicit ratio is the layout input. Replaced
/// elements (img) take a different code path in [`build_image_node`]
/// which uses the intrinsic ratio directly — that path doesn't read
/// `aspect_ratio` from this helper.
fn resolve_aspect_ratio(style: &ComputedStyle) -> Option<f32> {
    match style.aspect_ratio {
        AspectRatioValue::Auto => None,
        AspectRatioValue::Ratio(r) | AspectRatioValue::AutoRatio(r) => Some(r),
    }
}

/// Lower a [`SizeValue`] onto taffy, forwarding a percentage as
/// `Dimension::Percent` so taffy resolves it against the box's
/// containing block during layout.
///
/// Every width goes through here: taffy knows the containing block's
/// width at the point it lays the box out (the parent's content box in
/// flow, the flex container or grid area for an item, the padding box
/// of the containing block for an absolutely positioned box), and the
/// flex algorithm needs the declared main size to place siblings
/// (Issue 285). Block-flow heights route through
/// [`size_value_to_dim_height`] instead: taffy's flex-column stand-in
/// for block flow resolves a percentage against an indefinite parent
/// height to 0, where CSS 2.1 §10.5 makes it `auto`.
///
/// A `calc(p% + offset)` forwards its percent part; taffy's own calc
/// support needs a custom tree, so [`resolve_calc_widths`] replaces the
/// width with the exact length once the containing block is known. A
/// percent-free calc never reaches here (compute folds it to a length).
fn size_value_to_dim(v: SizeValue) -> Dimension {
    match v {
        SizeValue::Auto => Dimension::auto(),
        SizeValue::Length(pt) => Dimension::length(pt),
        SizeValue::Percent(p) => Dimension::percent((p / 100.0).max(0.0)),
        SizeValue::Calc { percent, .. } => Dimension::percent((percent / 100.0).max(0.0)),
    }
}

/// Replace every `calc(p% + offset)` in a laid-out block's `width`,
/// `min-width` or `max-width` with the length it resolves to, and report
/// whether any taffy style changed (the caller then computes again).
///
/// [`size_value_to_dim`] forwards only the percent part, because
/// `TaffyTree` evaluates a calc value to 0. After a compute the
/// containing block's width is known from the taffy parent's layout:
/// its content box for a box in flow or a flex item, its padding box
/// for an absolutely positioned box (taffy re-parents those onto their
/// containing block, see Issue 353). The length is a CSS-level width,
/// so taffy applies the box's `box-sizing` to it as for an authored
/// length, and clamps it to `min-*` / `max-*` itself. A grid item's
/// containing block is its grid area instead (see [`grid_area_width`]).
pub(crate) fn resolve_calc_widths(arena: &BoxArena, mapping: &mut TaffyMapping) -> bool {
    let mut changed = false;
    for (&node, &box_id) in &mapping.node_to_box {
        let style = match arena.get(box_id) {
            Box::Block { style, .. } | Box::Flex { style, .. } => style,
            _ => continue,
        };
        let has_calc = |v: SizeValue| matches!(v, SizeValue::Calc { .. });
        if node == mapping.root
            || !(has_calc(style.width) || has_calc(style.min_width) || has_calc(style.max_width))
        {
            continue;
        }
        let Some(parent) = mapping.tree.parent(node) else {
            continue;
        };
        let (Ok(parent_style), Ok(parent_layout), Ok(item)) = (
            mapping.tree.style(parent),
            mapping.tree.layout(parent),
            mapping.tree.style(node),
        ) else {
            continue;
        };
        let cb = if parent_style.display == Display::Grid && item.position != Position::Absolute {
            match grid_area_width(&mapping.tree, parent, node) {
                Some(w) => w,
                None => continue,
            }
        } else {
            let padding_box =
                parent_layout.size.width - parent_layout.border.left - parent_layout.border.right;
            if item.position == Position::Absolute {
                padding_box
            } else {
                padding_box - parent_layout.padding.left - parent_layout.padding.right
            }
        };
        let resolve = |v: SizeValue, dim: Dimension| match v {
            SizeValue::Calc { percent, length } => {
                Dimension::length((cb * percent / 100.0 + length).max(0.0))
            }
            _ => dim,
        };
        let mut next = item.clone();
        next.size.width = resolve(style.width, next.size.width);
        next.min_size.width = resolve(style.min_width, next.min_size.width);
        next.max_size.width = resolve(style.max_width, next.max_size.width);
        if next != *item {
            mapping
                .tree
                .set_style(node, next)
                .expect("taffy: set_style for a resolved calc width");
            changed = true;
        }
    }
    changed
}

/// Width of the grid area `item` occupies in the laid-out `grid`
/// container: the column tracks it spans plus the gaps between them
/// (CSS Grid 1 §9.1: a grid item's containing block is its grid area).
/// taffy lists its placed items in source order among the in-flow
/// children, which is how `item` is found. `None` when the container has
/// no grid information yet.
fn grid_area_width(tree: &TaffyTree<()>, grid: NodeId, item: NodeId) -> Option<f32> {
    let taffy::DetailedLayoutInfo::Grid(info) = tree.detailed_layout_info(grid) else {
        return None;
    };
    let index = tree
        .children(grid)
        .ok()?
        .into_iter()
        .filter(|&c| {
            tree.style(c)
                .is_ok_and(|s| s.display != Display::None && s.position != Position::Absolute)
        })
        .position(|c| c == item)?;
    let placed = info.items.get(index)?;
    // 1-based grid lines to 0-based track indices; `gutters[i]` is the
    // gap before track `i`.
    let first = usize::from(placed.column_start).checked_sub(1)?;
    let end = usize::from(placed.column_end).checked_sub(1)?;
    let tracks: f32 = info.columns.sizes.get(first..end)?.iter().sum();
    let gaps: f32 = info
        .columns
        .gutters
        .get(first + 1..end)
        .map_or(0.0, |g| g.iter().sum());
    Some(tracks + gaps)
}

/// Issue 184 — `min-*` sizing clamps for a block, flex or grid container.
/// `Auto` stays `Dimension::auto()`: taffy's automatic minimum size, which
/// is 0 for a block and the min-content size for a flex or grid item. Widths forward percentages (Issue 285); heights
/// resolve them against the definite containing block (GH issue #16), and
/// an indefinite one keeps the `auto` collapse.
fn min_size_of(style: &ComputedStyle, cb_height: Option<f32>, is_abs: bool) -> Size<Dimension> {
    Size {
        width: size_value_to_dim(style.min_width),
        height: size_value_to_dim_height(style.min_height, cb_height, is_abs),
    }
}

/// `max-*` counterpart of [`min_size_of`]. `Auto` (`none`) stays
/// `Dimension::auto()`, which taffy treats as no limit.
fn max_size_of(style: &ComputedStyle, cb_height: Option<f32>, is_abs: bool) -> Size<Dimension> {
    Size {
        width: size_value_to_dim(style.max_width),
        height: size_value_to_dim_height(style.max_height, cb_height, is_abs),
    }
}

/// GH issue #16 — block-flow height counterpart of [`size_value_to_dim`]:
/// resolves percentage (and calc-percent) heights engine-side instead
/// of forwarding them.
///
/// * In-flow boxes resolve engine-side against `cb_content_height` (the
///   direct parent's definite content height, threaded down
///   [`build_node`]): `Some(cb)` ⇒ a definite `length()` — resolving at
///   build time (rather than forwarding `percent()`) sidesteps taffy's
///   indefinite-parent percent-height collapse-to-0 (spike doc
///   §"Percentage height vs indefinite parent") and keeps `Calc` exact.
///   `None` ⇒ `auto()` (CSS 2.1 §10.5: a percentage height against an
///   indefinite containing block computes to `auto`).
/// * Absolutely positioned boxes (`is_abs`) forward
///   `Dimension::percent` instead: their percentage base is the
///   positioned-ancestor CB — per CSS always definite once layout
///   finishes — and taffy resolves abs-child percentages against the
///   final size of the taffy parent, which the Issue 353 re-parenting
///   makes the correct node. (A calc offset is dropped on this path,
///   mirroring [`size_to_lpa`]'s inset treatment.)
///
/// The resolved value is a CSS-level height; taffy's per-node
/// `box_sizing` applies padding/border exactly as it would for an
/// authored `Length`.
fn size_value_to_dim_height(
    v: SizeValue,
    cb_content_height: Option<f32>,
    is_abs: bool,
) -> Dimension {
    match v {
        SizeValue::Auto => Dimension::auto(),
        SizeValue::Length(pt) => Dimension::length(pt),
        SizeValue::Percent(p) => {
            if is_abs {
                Dimension::percent((p / 100.0).max(0.0))
            } else {
                match cb_content_height {
                    Some(cb) => Dimension::length((cb * (p / 100.0)).max(0.0)),
                    None => Dimension::auto(),
                }
            }
        }
        SizeValue::Calc {
            percent,
            length: off,
        } => {
            if is_abs {
                Dimension::percent((percent / 100.0).max(0.0))
            } else {
                match cb_content_height {
                    Some(cb) => Dimension::length((cb * (percent / 100.0) + off).max(0.0)),
                    None => Dimension::auto(),
                }
            }
        }
    }
}

fn edges_to_rect_lp(top: f32, right: f32, bottom: f32, left: f32) -> Rect<LengthPercentage> {
    Rect {
        top: LengthPercentage::length(top),
        right: LengthPercentage::length(right),
        bottom: LengthPercentage::length(bottom),
        left: LengthPercentage::length(left),
    }
}

/// Issue 357 — lower the computed `padding-*` (length `Edges` + percent
/// sidecar) onto taffy's `Rect<LengthPercentage>`. Percent sides go
/// through as `LengthPercentage::percent(p / 100)`; taffy resolves them
/// against the parent's content width — including the vertical sides —
/// exactly as CSS 2.1 §8.4 specifies. Sidecar-free styles produce the
/// same `length(..)` rect as the pre-357 path (byte-identical output
/// for documents without percent padding).
fn padding_to_rect_lp(style: &ComputedStyle) -> Rect<LengthPercentage> {
    let side = |len: f32, pct: Option<f32>| match pct {
        Some(p) => LengthPercentage::percent(p / 100.0),
        None => LengthPercentage::length(len),
    };
    Rect {
        top: side(style.padding.top, style.padding_percent.top),
        right: side(style.padding.right, style.padding_percent.right),
        bottom: side(style.padding.bottom, style.padding_percent.bottom),
        left: side(style.padding.left, style.padding_percent.left),
    }
}

/// Issue 357 — `margin-*` variant of [`padding_to_rect_lp`]. Percent
/// margins (vertical included) resolve against the containing block's
/// width per CSS 2.1 §8.3; taffy's flexbox algorithm resolves all four
/// sides against `node_inner_size.width`, which matches.
fn margin_to_rect_lpa(style: &ComputedStyle) -> Rect<LengthPercentageAuto> {
    let side = |len: f32, pct: Option<f32>| match pct {
        Some(p) => LengthPercentageAuto::percent(p / 100.0),
        None => LengthPercentageAuto::length(len),
    };
    Rect {
        top: side(style.margin.top, style.margin_percent.top),
        right: side(style.margin.right, style.margin_percent.right),
        bottom: side(style.margin.bottom, style.margin_percent.bottom),
        left: side(style.margin.left, style.margin_percent.left),
    }
}

/// Issue 287 — build a taffy tree rooted at a single `BoxId`, treating
/// the box as the root of a fresh layout sub-tree at the given
/// `content_width_pt`. Unlike [`build_cell_subtree_taffy_tree`] (which
/// synthesises a Flex/Column root for the cell's CHILDREN), this helper
/// runs the root box THROUGH [`build_node`] so the root's own display
/// mode is honoured. A `Box::Flex` root therefore gets the flex
/// container's flex-direction / justify-content / align-items applied
/// natively; a `Box::Block` root behaves as a normal block container.
///
/// The taffy node mapped to `root_id` IS the root of the produced
/// taffy tree, so the resulting `LayoutTree.boxes` entry for `root_id`
/// reports the root's outer-box dimensions (including its own padding,
/// border, and margin per the root's own computed style).
///
/// Used by the Issue 287 margin-box re-paint pipeline
/// (`crate::page::margin_box::emit_running_element_margin_box`) to
/// re-lay a registered running element constrained to the margin-box
/// geometry without losing the element's `display: flex` carrier
/// semantics. Cell sub-layouts continue to use the cell-specific
/// builder above so the cell's outer padding + border remain owned by
/// the table-layout pass.
pub(crate) fn build_subtree_taffy_tree(
    arena: &BoxArena,
    root_id: BoxId,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    ph: &mut PercentHeightCtx,
) -> TaffyMapping {
    // Rounding stays off: one unit is 1 pt, not one screen pixel.
    // See `new_point_unit_tree`.
    let mut tree: TaffyTree<()> = new_point_unit_tree();
    let mut node_to_box: FxHashMap<NodeId, BoxId> = FxHashMap::default();
    let mut leaf_inline_boxes: BTreeSet<BoxId> = BTreeSet::new();
    let mut flex_replaced_leaves: FxHashMap<NodeId, (f32, f32)> = FxHashMap::default();
    let mut pending_abs: Vec<NodeId> = Vec::new();

    let root = build_node(
        arena,
        root_id,
        content_width_pt,
        true,
        false,
        // The sub-layout root's height is indefinite (see the next
        // argument), so a replaced root with a percentage height
        // computes it to `auto`, exactly as at the top of the page.
        ReplacedCb::Block(None),
        // GH issue #16 — sub-layout roots have indefinite height today;
        // percent heights inside keep the pre-fix collapse.
        None,
        table_sizes,
        &mut tree,
        &mut node_to_box,
        &mut leaf_inline_boxes,
        &mut flex_replaced_leaves,
        &mut pending_abs,
        ph,
    );

    // Issue 353 — the `is_root` frame adopts every re-parented abs
    // node with no positioned ancestor inside this sub-layout (the
    // sub-layout root stands in for the ICB here).
    debug_assert!(
        pending_abs.is_empty(),
        "taffy bridge: un-adopted re-parented abs nodes after subtree build"
    );

    TaffyMapping {
        tree,
        root,
        node_to_box,
        leaf_inline_boxes,
        flex_replaced_leaves,
    }
}

/// Issue 259 — build a taffy tree for a single table-cell's children,
/// treating the cell's content-box as a synthetic block-level root of
/// width `content_width_pt`. Used by `layout::block::layout_cell_subtree`
/// to give a block-bearing cell a real block-formatting-context
/// sub-layout (CSS 2.1 §17.5.1 "table cells establish BFCs").
///
/// The synthetic root has zero padding / border / margin (the cell's own
/// padding + border are applied by the table-layout pass at the outer
/// cell box; the children flow inside the content-box) and definite
/// width = `content_width_pt`. Block-shaped children get their own
/// taffy node via the existing [`build_node`] dispatch; inline / text
/// children are collected into a single anonymous-leaf node whose
/// height is supplied by the inline measurer keyed on the original
/// `cell_id`.
///
/// The synthetic root taffy node is mapped to `cell_id` so the
/// resulting `LayoutTree` has an entry for the cell itself reporting
/// the rolled-up height the table-height pass needs.
pub(crate) fn build_cell_subtree_taffy_tree(
    arena: &BoxArena,
    cell_id: BoxId,
    content_width_pt: f32,
    table_sizes: &BTreeMap<BoxId, (f32, f32)>,
    ph: &mut PercentHeightCtx,
) -> TaffyMapping {
    // Rounding stays off: one unit is 1 pt, not one screen pixel.
    // See `new_point_unit_tree`.
    let mut tree: TaffyTree<()> = new_point_unit_tree();
    let mut node_to_box: FxHashMap<NodeId, BoxId> = FxHashMap::default();
    let mut leaf_inline_boxes: BTreeSet<BoxId> = BTreeSet::new();
    let mut flex_replaced_leaves: FxHashMap<NodeId, (f32, f32)> = FxHashMap::default();
    // Issue 353 — abs descendants of non-positioned blocks inside the
    // cell re-parent up; the synthetic cell root stands in for the ICB
    // of this sub-layout (the Issue 272 "abs anchors to the cell
    // content box" approximation, now extended through static
    // intermediates). Direct abs children of the cell stay direct
    // children of the synthetic root — byte-identical to pre-353.
    let mut pending_abs: Vec<NodeId> = Vec::new();

    let children: &[BoxId] = match arena.get(cell_id) {
        Box::Table { children, .. } => children,
        // Defensive — `cell_id` must point at a `Box::Table { kind:
        // Cell }`; the caller never invokes this on a non-cell.
        _ => &[],
    };

    // Build one taffy child per block-shaped (or inline-only run)
    // child. We mirror `build_block_node`'s logic but without an
    // arena-resident block parent: the synthetic root takes the place
    // of the parent block.
    let mut taffy_children: Vec<NodeId> = Vec::new();
    let mut has_inline_run = false;
    for child_id in children {
        match arena.get(*child_id) {
            Box::Block { .. }
            | Box::Flex { .. }
            | Box::Image { .. }
            | Box::Svg { .. }
            | Box::Table {
                kind: TableKind::Wrapper,
                ..
            } => {
                let node = build_node(
                    arena,
                    *child_id,
                    content_width_pt,
                    false,
                    false,
                    // The cell's content height is indefinite here (see
                    // the next argument), so a replaced child's
                    // percentage height computes to `auto`.
                    ReplacedCb::Block(None),
                    // GH issue #16 — cell content heights are indefinite
                    // at this stage (the table-height pass rolls them up
                    // afterwards); keep the pre-fix collapse.
                    None,
                    table_sizes,
                    &mut tree,
                    &mut node_to_box,
                    &mut leaf_inline_boxes,
                    &mut flex_replaced_leaves,
                    &mut pending_abs,
                    ph,
                );
                taffy_children.push(node);
            }
            // Inline / Text children inside a block-bearing cell are
            // shaped by the inline measurer at the cell's content
            // width — the existing `measure_inline_height_for(cell_id,
            // content_w)` path produces a single `InlineLayout` for
            // the whole cell. We model that here as a leaf taffy node
            // tagged with `cell_id` whose height is supplied by the
            // inline measurer at the synthetic root's content width.
            //
            // Multiple inline siblings collapse into ONE inline run —
            // the inline pipeline already treats consecutive Inline /
            // Text siblings as one flow.
            Box::Inline { .. } | Box::Text { .. } => {
                has_inline_run = true;
            }
            // `Box::InlineBlock` is rare inside a cell + the inline
            // measurer treats it as an atomic inline (no special
            // handling needed here — it folds into the inline-run
            // case).
            Box::InlineBlock { .. } => {
                has_inline_run = true;
            }
            // Anonymous table parts (Row / RowGroup / Cell / etc.)
            // inside a cell are malformed; tolerate them as zero-sized.
            Box::Table { .. } => {}
        }
    }

    // If the cell carries inline-only siblings (alongside block
    // children), emit ONE leaf taffy node for them, keyed by `cell_id`,
    // and ask the measurer to size it. The leaf is appended AFTER all
    // block siblings: the synthetic-`\n` separator pass is gated off
    // for block-bearing cells so the ordering would otherwise rely on
    // box-tree traversal order, but the visual fix-up the inline
    // measurer applies is identical for the leaf-at-tail case.
    //
    // The vast majority of block-bearing cells in real-world Prince
    // fixtures have NO sibling inline-only run alongside their block
    // children (every `<div>` / `<a display:block>` sibling makes the
    // cell purely block-shaped). Keep the leaf path defensively for
    // mixed-mode cells.
    if has_inline_run {
        // Build a leaf taffy node sized by the inline measurer.
        // `leaf_inline_boxes` carries the BoxId the measure closure
        // consults; using `cell_id` reuses the existing
        // `measure_inline_height_for(cell_id, content_w)` cache.
        let inline_leaf_style = Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            box_sizing: BoxSizing::ContentBox,
            size: Size {
                width: length(content_width_pt),
                height: auto(),
            },
            ..Default::default()
        };
        let leaf_node = tree
            .new_leaf(inline_leaf_style)
            .expect("taffy: new_leaf for cell inline run");
        // Issue 430 — `leaf_node` is a freshly allocated taffy node, so
        // it can never collide with a key `build_node` already
        // inserted (the anon-wrapping pass keeps every box on its own
        // node). If taffy ever recycled an id here the insert would
        // silently overwrite a block child's mapping — fail loudly.
        let prev = node_to_box.insert(leaf_node, cell_id);
        debug_assert!(
            prev.is_none(),
            "taffy cell sub-layout: inline-run leaf node already mapped to {prev:?}"
        );
        leaf_inline_boxes.insert(cell_id);
        taffy_children.push(leaf_node);
    }

    // Issue 353 — adopt re-parented abs nodes that found no positioned
    // ancestor within the cell: the synthetic root (the cell's content
    // box) is this sub-layout's ICB stand-in. Appended after every
    // in-flow child; taffy lays them out of flow so order carries no
    // layout meaning, and paint order stays box-tree document order.
    taffy_children.append(&mut pending_abs);

    // Synthetic root style — definite width, no padding / border /
    // margin (those belong to the cell's outer box, painted by the
    // table-layout pass).
    let root_style = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        box_sizing: BoxSizing::ContentBox,
        size: Size {
            width: length(content_width_pt),
            height: auto(),
        },
        ..Default::default()
    };
    let root = if taffy_children.is_empty() {
        tree.new_leaf(root_style)
            .expect("taffy: new_leaf for empty cell subtree root")
    } else {
        tree.new_with_children(root_style, &taffy_children)
            .expect("taffy: new_with_children for cell subtree root")
    };
    // Map the synthetic root back to the cell so the caller can read
    // off the rolled-up height via the standard `LayoutTree.boxes` map.
    // The synthetic root is NOT marked leaf-inline (taffy resolves its
    // height from the sum of its taffy children).
    //
    // Issue 430 — `root` is freshly allocated, distinct from the
    // inline-run leaf above even though both map to `cell_id`; the
    // value duplication is intentional, key collision is not.
    let prev = node_to_box.insert(root, cell_id);
    debug_assert!(
        prev.is_none(),
        "taffy cell sub-layout: synthetic root node already mapped to {prev:?}"
    );

    TaffyMapping {
        tree,
        root,
        node_to_box,
        leaf_inline_boxes,
        flex_replaced_leaves,
    }
}
