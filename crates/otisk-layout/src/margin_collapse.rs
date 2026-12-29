//! Margin-collapse post-pass per CSS 2.1 §8.3.1.
//!
//! CSS says adjacent vertical margins between block-level boxes in the
//! same block formatting context collapse into a single margin whose
//! value is the **maximum of the positive margins plus the minimum
//! (most-negative) of the negative margins**. The engine's
//! [`super::taffy_bridge`] deliberately emits `Display::Flex` (column)
//! for every block — flex items do not collapse margins per CSS
//! Flexbox 1 §4.3 — so taffy reports a clean **additive** stack (every
//! margin reserved as space). This post-pass folds that additive stack
//! into the CSS-correct collapsed layout.
//!
//! ## The model
//!
//! taffy's reported `Rect` is the **border box** (content + padding +
//! border); margins are reserved as the gaps *between* boxes and as the
//! offset from a container's content edge to its first child. We never
//! read taffy's gap directly — instead we **reposition each block
//! formatting context's in-flow block children from scratch** using the
//! collapsed margins, shifting each child's whole subtree by the delta
//! between its taffy y and its collapsed y.
//!
//! ## Collapsed-margin propagation (chaining) — Issue 293
//!
//! The pre-Issue-293 pass collapsed each level independently (sibling,
//! parent/first, parent/last) and so could not chain through nesting:
//! a `<p>`'s bottom margin trapped inside a `<section>` never reached
//! the gap to the *next* section, leaving nested-block documents ~20pt
//! looser than a browser. CSS 2.1 §8.3.1 says these margins are
//! **adjoining** and collapse together across the whole run.
//!
//! We model this with [`MarginSet`] (max-positive + min-negative) and
//! compute, bottom-up, each block's **effective outer top / bottom
//! margin** — the margin that "sticks out" of the block after its own
//! margins collapse *through* its first / last in-flow block children
//! (recursively). A `<section>` whose last child is a `<p margin-bottom>`
//! therefore exposes `max(section.mb, p.mb, …)` as its effective bottom
//! margin, which then participates in the sibling collapse with the next
//! block — exactly the `p → section → section → h2` chain in
//! `examples/paper`.
//!
//! Positioning is then a single top-down walk per BFC: place each child
//! at the running cursor; the gap before each non-first child is the
//! collapse of (previous child's effective bottom margin set ∪ this
//! child's effective top margin set). The first child's top margin is
//! **absorbed into the parent** when they collapse (so the child sits
//! flush against the parent's content top); the last child's bottom
//! margin is absorbed symmetrically and the parent's height shrinks to
//! drop the trapped trailing band.
//!
//! ## No-collapse exceptions (CSS 2.1 §8.3.1 + §9.4.1)
//!
//! Margins do NOT collapse across or with:
//!
//! * a **block-formatting-context root** — `overflow != visible`,
//!   floats, absolutely-positioned boxes, flex / grid items, table
//!   cells, inline-blocks. Such a box collapses margins *among its own
//!   children* (it establishes a fresh BFC) but its own margins never
//!   collapse with its parent or siblings outside;
//! * a **border or padding** on the separating edge (parent/first needs
//!   `border-top == 0 && padding-top == 0`; parent/last the symmetric
//!   bottom condition; an empty block self-collapses only with zero
//!   border + padding + height on both edges);
//! * the **root element** — the synthetic top-level root has zero
//!   margins by construction (`box_tree::build`), so its non-collapse is
//!   automatic.
//!
//! Out-of-flow children (floats, absolute / fixed) do not participate in
//! the in-flow margin collapse and are skipped by the `in_flow_block`
//! filter; their rects are carried along only when an *ancestor* subtree
//! shifts.
//!
//! ## Float-container auto height (Issue 333) — ordering
//!
//! taffy stacks `float: left | right` children as ordinary block
//! siblings, so a float-bearing container's additive height carries the
//! **sum** of the float heights. The assemble-time placement pass
//! (`otisk-page::assemble::compute_float_placements`) lifts the floats
//! out of that stack but runs AFTER this pass and never resizes the
//! container. The height correction therefore lives HERE, inside each
//! level's auto-height fix-up: the in-flow reposition loop already
//! ignores floats, and the fix-up re-extends a **BFC root** (and only a
//! BFC root — CSS 2.1 §10.6.7) to cover the lowest lifted float's
//! bottom margin edge via [`float_cover_bottom_rel`], which mirrors the
//! placement pass's lift in the container-local frame. Running the
//! correction inside this pass (depth-first, children before parents)
//! is what makes the collapse decisions self-consistent: a parent's
//! reposition loop and `is_self_collapsing` checks always see the
//! corrected child heights, so no second collapse pass is needed and
//! following siblings land directly below the corrected container.

use std::collections::{BTreeMap, BTreeSet};

use crate::bfc::establishes_bfc;
use crate::block::{LayoutTree, Rect};
use otisk_box_tree::tree::{Box, BoxArena, BoxId, TableKind};
use otisk_style::computed::style::{ComputedStyle, Edges};
use otisk_style::css::property::{FlexDirectionValue, FlexWrapValue, FloatValue, PositionValue};

/// A collapsing set of adjoining margins, tracked as the largest
/// positive and the most-negative (smallest) value seen. CSS 2.1
/// §8.3.1: the collapsed margin is `max(positives) + min(negatives)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MarginSet {
    /// Largest positive margin in the set (0 if none positive).
    max_pos: f32,
    /// Most-negative margin in the set (0 if none negative).
    min_neg: f32,
}

impl MarginSet {
    /// A set seeded with a single margin value.
    fn of(m: f32) -> Self {
        let mut s = Self::default();
        s.add(m);
        s
    }

    /// Fold another margin into the set.
    fn add(&mut self, m: f32) {
        if m >= 0.0 {
            self.max_pos = self.max_pos.max(m);
        } else {
            self.min_neg = self.min_neg.min(m);
        }
    }

    /// Fold another whole set into this one (union of adjoining margins).
    fn merge(&mut self, other: MarginSet) {
        self.max_pos = self.max_pos.max(other.max_pos);
        self.min_neg = self.min_neg.min(other.min_neg);
    }

    /// The single collapsed margin this set resolves to.
    fn value(self) -> f32 {
        self.max_pos + self.min_neg
    }
}

/// Run margin collapse over the whole tree from the root. The root's own
/// margins are zero by construction, so it never collapses outward; we
/// just lay out its in-flow block children (and recurse).
pub(crate) fn collapse_margins(arena: &BoxArena, tree: &mut LayoutTree) {
    let mut sized_by_container = BTreeSet::new();
    reflow_bfc(arena, arena.root, tree, &mut sized_by_container);
}

/// Reposition the in-flow block children of the block-formatting-context
/// rooted at `parent`, then recurse into every block descendant that
/// itself establishes / contains a BFC.
///
/// `parent` may be any block-shaped box (`Block` / `Flex` / table
/// `Wrapper` / cell). Flex containers do not collapse their *items*'
/// margins (CSS Flexbox 1 §4.3), but their block descendants still need
/// collapsing, so we recurse without repositioning at the flex level.
fn reflow_bfc(
    arena: &BoxArena,
    parent: BoxId,
    tree: &mut LayoutTree,
    sized_by_container: &mut BTreeSet<BoxId>,
) {
    let children: &Vec<BoxId> = match arena.get(parent) {
        Box::Block { children, .. } | Box::Flex { children, .. } | Box::Table { children, .. } => {
            children
        }
        _ => return,
    };

    // Recurse into every block-shaped child first so deeper BFCs are
    // already collapsed before we measure this level's effective margins.
    // The pass is bottom-up and a box only changes its own subtree, so on
    // entry this container's subtree still holds taffy's geometry. Decide
    // now which of its flex items the container sized.
    if matches!(arena.get(parent), Box::Flex { .. }) {
        mark_items_sized_by_flex_container(arena, tree, parent, children, sized_by_container);
    }
    for c in children.clone() {
        reflow_bfc(arena, c, tree, sized_by_container);
    }

    // Flex containers establish a flex formatting context: their direct
    // items don't margin-collapse. We've recursed into descendants above;
    // nothing to reposition at this level.
    if matches!(arena.get(parent), Box::Flex { .. }) {
        return;
    }

    let children: Vec<BoxId> = children.clone();
    let in_flow: Vec<BoxId> = children
        .iter()
        .copied()
        .filter(|c| in_flow_block(arena, *c))
        .collect();
    // Issue 333 — a container whose direct children include lifted
    // floats needs the auto-height fix-up below even when it has no
    // in-flow block children at all (the "float-only wrapper" — taffy
    // sized it to the SUM of the stacked float heights). Containers
    // with direct inline / text / replaced content are left alone: the
    // taffy measure already folded the inline extent into the rect and
    // the mixed inline+float case (the floated `::first-letter` drop
    // cap) is owned by the assemble-time exclusion-zone pipeline.
    let float_children = direct_float_block_children(arena, &children);
    let parent_has_inline_content = children.iter().any(|c| {
        matches!(
            arena.get(*c),
            Box::Inline { .. } | Box::Text { .. } | Box::Image { .. } | Box::Svg { .. }
        )
    });
    let fix_float_height = !float_children.is_empty() && !parent_has_inline_content;
    if in_flow.is_empty() && !fix_float_height {
        return;
    }

    let parent_style = arena.get(parent).style().clone();
    let parent_rect = match tree.boxes.get(&parent) {
        Some(r) => *r,
        None => return,
    };
    // Issue 357 — percent padding resolves against the parent's own
    // containing block at layout time; read the used values so the
    // content-box geometry below matches the rects taffy produced.
    let parent_padding = tree.used_padding(parent, &parent_style);

    // Content-box top of the parent, relative to the parent's border-box
    // top: border-top + padding-top.
    let content_top_offset = parent_style.border.top.width + parent_padding.top;
    let parent_content_top = parent_rect.y + content_top_offset;

    // Whether the parent's own top / bottom margin collapses through to
    // its first / last child (CSS 2.1 §8.3.1: no separating border or
    // padding on that edge). The root and BFC roots still lay out their
    // children with collapse *between* the children; the only difference
    // is that the first child's top margin is NOT absorbed into the
    // parent's outer margin — instead it opens a real gap below the
    // parent's content top.
    // The root box and BFC roots do not absorb the first child's top
    // margin into their own outer margin — for them the child's top
    // margin opens a real gap below the content top. (The root itself
    // has zero margins by construction, so this only matters for BFC
    // roots like `overflow: hidden` wrappers.)
    let parent_is_bfc_root = parent == arena.root || establishes_bfc(arena, parent);
    let collapse_first =
        can_collapse_with_first(&parent_style, &parent_padding) && !parent_is_bfc_root;

    // --- Top-down reposition --------------------------------------------
    //
    // `prev_bottom` is the relative y (from parent content top) of the
    // last *non-self-collapsing* child's border-box bottom — the anchor
    // the next gap is measured from. `carry` is the running set of
    // adjoining margins below that anchor: the previous child's effective
    // bottom margin, plus the full margins of any self-collapsing blocks
    // that followed it (a self-collapsing block's top + bottom are
    // adjoining to both its neighbours per CSS 2.1 §8.3.1, so they keep
    // merging into one collapse run that spans the empty blocks).
    let mut prev_bottom: f32 = 0.0;
    let mut carry: MarginSet = MarginSet::default();
    let mut seen_non_collapsing = false;
    // Bottom border-edge of the last in-flow child (used for the parent
    // height fix-up).
    let mut last_child_bottom_rel: f32 = 0.0;

    for &cid in &in_flow {
        let self_collapsing = is_self_collapsing(arena, tree, cid);
        let child_top = effective_top_margin(arena, tree, cid);

        // First contentful position: no anchor yet and no carried
        // margins. For a `collapse_first` parent this stays true through
        // the whole leading run of self-collapsing children — the run
        // leaves the carry empty (Issue 417, see below) — so every box
        // in the run, and the first contentful child after it, sits
        // flush at the parent's content top.
        let first_contentful = !seen_non_collapsing && carry == MarginSet::default();
        let new_rel_top: f32 = if first_contentful {
            // This is the first contentful position. If the parent
            // collapses with its first child, the child's top margin is
            // absorbed into the parent's outer margin (handled up a
            // level) — flush at content top. Otherwise it opens a gap.
            if collapse_first {
                0.0
            } else {
                // A negative top margin pulls the first child UP, above the
                // parent's content top (overlapping into the parent's
                // padding/border area) per CSS 2.1 §8.3 — so this must stay
                // signed. Clamping to 0 here silently dropped negative
                // `margin-top` on any first-in-flow child of a non-
                // collapsing parent (incl. the page root); left/right go
                // through taffy and bottom/siblings through the signed path
                // below, which is why only the top side appeared broken.
                child_top.value()
            }
        } else {
            // Collapse the running carry with this child's effective top.
            let mut set = carry;
            set.merge(child_top);
            prev_bottom + set.value()
        };

        let cur_rect = match tree.boxes.get(&cid) {
            Some(r) => *r,
            None => continue,
        };
        let target_y = parent_content_top + new_rel_top;
        let delta = target_y - cur_rect.y;
        if delta.abs() > 1e-6 {
            shift_subtree_y(arena, cid, delta, &mut tree.boxes);
        }
        let child_h = tree.boxes.get(&cid).map_or(cur_rect.h, |r| r.h);
        last_child_bottom_rel = new_rel_top + child_h;

        if self_collapsing {
            if first_contentful && collapse_first {
                // Issue 417 — a self-collapsing child in the leading run
                // of a collapsing parent: its whole adjoining margin set
                // was already absorbed into the parent's effective outer
                // top margin (`effective_top_margin` chains through the
                // run), which positioned the parent. Seeding the carry
                // from it here would re-apply the same components as an
                // internal gap before the next sibling — the margins
                // would count twice (parent 10 / spacer 20 / <p> landed
                // at div.y=10, p.y=30 instead of the single collapsed
                // max(10,20)=20 with both flush). Leave the carry empty:
                // the next sibling also sits flush at the content top.
            } else {
                // The block contributes no height and no anchor: its
                // margins merge into the carry run and propagate to the
                // next sibling. (Its own top margin already merged above
                // via `child_top`.)
                let mut set = carry;
                set.merge(child_top);
                set.merge(effective_bottom_margin(arena, tree, cid));
                carry = set;
            }
            // `prev_bottom` stays put — the empty block doesn't advance.
        } else {
            prev_bottom = new_rel_top + child_h;
            carry = effective_bottom_margin(arena, tree, cid);
            seen_non_collapsing = true;
        }
    }

    // --- Parent height fix-up -------------------------------------------
    //
    // taffy sized the parent to enclose the additive stack (including
    // every reserved inter-child margin and the trailing bottom margin of
    // the last child). After collapse the in-flow content now ends at
    // `last_child_bottom_rel` below the content top. The parent's
    // content height must enclose that (plus its bottom padding/border,
    // which taffy already added on top of its content box).
    //
    // Only blocks whose height is `auto` resize to their content; a block
    // with an explicit height keeps taffy's size (CSS 2.1 §8.3.1: a
    // parent/last-child collapse needs `height: auto`).
    //
    // A flex item the container sized (stretched to a line whose height
    // does not come from content, grown along a column) is the exception:
    // collapsing margins inside it must not shrink it (#165).
    if parent_height_is_auto(&parent_style) && !sized_by_container.contains(&parent) {
        let bottom_pad_border = parent_style.border.bottom.width + parent_padding.bottom;
        // The last in-flow child's bottom border-edge sits at
        // `last_child_bottom_rel` below the content top; its trailing
        // bottom margin lives *outside* the parent's content box (it
        // collapses with the parent's own bottom margin per §8.3.1, which
        // this parent exposes via `effective_bottom_margin` up a level).
        // So the parent's used height encloses exactly up to that edge.
        let mut content_bottom_rel = last_child_bottom_rel;
        let parent_establishes_bfc = establishes_bfc(arena, parent);
        // Issue 333 scope addition (Prince 12 parity — "Don't collapse
        // margins across block formatting context boundaries"): when the
        // parent establishes a BFC, the last in-flow child's bottom
        // margin can NOT collapse with the parent's own bottom margin —
        // it stays trapped inside, and the parent's auto height extends
        // to the child's bottom MARGIN edge (CSS 2.1 §10.6.7 "bottom
        // edge of the bottom margin of its last in-flow child if the
        // child's bottom margin does not collapse with the element's
        // bottom margin"). `carry` holds exactly that trailing collapsed
        // band. Gated on `seen_non_collapsing` so an all-self-collapsing
        // child run isn't double-counted (its single adjoining margin
        // band is already inside `last_child_bottom_rel` via the first
        // child's `new_rel_top`). The synthetic root keeps the
        // pre-Issue-333 behaviour (its height feeds pagination and CSS
        // gives the root's children's margins to the page area).
        if parent_establishes_bfc && seen_non_collapsing {
            content_bottom_rel += carry.value().max(0.0);
        }
        // Issue 333 — float containment (CSS 2.1 §10.6.7). taffy stacked
        // the parent's direct float children as ordinary block siblings,
        // so the additive height carries the SUM of the float heights.
        // The assemble-time placement pass later lifts the floats out of
        // that stack, so here the auto height must be recomputed from
        // the in-flow content alone — and, ONLY when the parent
        // establishes a BFC (or is the root), re-extended to cover the
        // lowest lifted float's bottom margin edge ("max" instead of
        // "sum"). A non-BFC auto-height parent lets its floats overflow
        // (height 0 for a float-only wrapper). The in-flow-only base is
        // what `last_child_bottom_rel` already measures (the reposition
        // loop above skips floats), so only the BFC cover is added.
        if fix_float_height && (parent_establishes_bfc || parent == arena.root) {
            // Issue 334 — the band placement needs the parent's
            // content-box width to decide whether same-side floats
            // share a band (side-by-side) or stack.
            let content_width = (parent_rect.w
                - parent_style.border.left.width
                - parent_padding.left
                - parent_style.border.right.width
                - parent_padding.right)
                .max(0.0);
            let cover = float_cover_bottom_rel(
                arena,
                &children,
                &float_children,
                tree,
                parent_content_top,
                content_width,
            );
            content_bottom_rel = content_bottom_rel.max(cover);
        }
        let new_h = (content_bottom_rel + content_top_offset + bottom_pad_border).max(0.0);
        if let Some(r) = tree.boxes.get_mut(&parent) {
            // Never grow past taffy's size (which already enclosed
            // everything); only shrink to remove collapsed surplus.
            if new_h < r.h {
                r.h = new_h;
            }
        }
    }
}

/// Record the items of flex container `owner` whose height came from the
/// container rather than from their content, so the margin-collapse height
/// fix-up leaves them alone (Flexbox 1 §9.4 step 11, §9.7). Must run before
/// anything inside `owner` moves: it reads taffy's own geometry.
///
/// Covered: a single-line column (an item grown by `flex-grow`) and a row
/// whose line height does not come from its items (fixed `height`,
/// `min-height`, stretched or grown by an outer container). Left to the
/// content-sized repair: a row whose line height is its tallest item, since
/// taffy measured that item with its inner margins still additive and the
/// other items would end up taller than it (decided conservatively: also
/// when that item turns out to have nothing to collapse), a baseline-aligned
/// row, a row with an item whose children this pass cannot measure (a
/// block-level image or SVG); wrapping containers and grids, whose line and
/// track heights this pass cannot recover. Those keep the behaviour from
/// before #165 until block margins reach taffy collapsed (#171).
fn mark_items_sized_by_flex_container(
    arena: &BoxArena,
    tree: &LayoutTree,
    owner: BoxId,
    items: &[BoxId],
    out: &mut BTreeSet<BoxId>,
) {
    use otisk_style::computed::style::{Display, SizeValue};
    use otisk_style::css::property::AlignItemsValue;
    let style = arena.get(owner).style();
    if matches!(style.display, Display::Grid | Display::InlineGrid)
        || style.flex.wrap != FlexWrapValue::Nowrap
    {
        return;
    }
    let Some(owner_rect) = tree.boxes.get(&owner).copied() else {
        return;
    };
    let flex_items = items.iter().copied().filter(|&item| {
        !matches!(
            arena.get(item).style().position,
            PositionValue::Absolute | PositionValue::Fixed
        )
    });
    let mut measured: Vec<(BoxId, f32, f32)> = Vec::new();
    let mut unmeasurable = false;
    let mut baseline = matches!(style.flex.align_items, AlignItemsValue::Baseline);
    for item in flex_items {
        baseline |= matches!(
            arena.get(item).style().flex_item.align_self,
            AlignItemsValue::Baseline
        );
        match content_sized_height(arena, tree, item) {
            ContentHeight::NoBlockChildren => {}
            ContentHeight::Unknown => unmeasurable = true,
            ContentHeight::Known(content) => {
                if let Some(r) = tree.boxes.get(&item) {
                    measured.push((item, r.h, content));
                }
            }
        }
    }
    let column = matches!(
        style.flex.direction,
        FlexDirectionValue::Column | FlexDirectionValue::ColumnReverse
    );
    // A row with a length height has a fixed line. Otherwise the line height
    // may have come from an item's own content, measured with its inner
    // margins additive: if so, those margins are about to collapse and the
    // line is too tall for the other items to keep. Bail out whenever that
    // cannot be ruled out: an item whose content this pass cannot measure,
    // or baseline alignment, where the line is not any one item's height.
    if !column && !matches!(style.height, SizeValue::Length(_)) {
        if unmeasurable || baseline {
            return;
        }
        let padding = tree.used_padding(owner, style);
        let content_h = owner_rect.h
            - style.border.top.width
            - padding.top
            - padding.bottom
            - style.border.bottom.width;
        let line_from_an_item = measured.iter().any(|&(item, _, content)| {
            let margin = tree.used_margin(item, arena.get(item).style());
            same_height(content + margin.top + margin.bottom, content_h)
        });
        if line_from_an_item {
            return;
        }
    }
    // Only an item the container made taller than its content: stretched,
    // grown, or held at a min-height. One clamped by its own max-height is
    // still content-sized and keeps the usual repair.
    for (item, h, content) in measured {
        if h > content && !same_height(h, content) {
            out.insert(item);
        }
    }
}

enum ContentHeight {
    /// Only inline content: the height fix-up never runs for the item.
    NoBlockChildren,
    /// A child this pass does not model (a block-level image or SVG, …).
    Unknown,
    Known(f32),
}

/// The border-box height taffy gives `item` when its block children size it:
/// the furthest margin-box end of its children stacked in order the way
/// taffy stacks them (margins additive and signed, floats stacked, relative
/// offsets ignored), plus the item's vertical padding and border.
fn content_sized_height(arena: &BoxArena, tree: &LayoutTree, item: BoxId) -> ContentHeight {
    let mut cursor: f32 = 0.0;
    let mut extent: Option<f32> = None;
    for &child in arena.get(item).children() {
        let child_style = arena.get(child).style();
        if matches!(
            child_style.position,
            PositionValue::Absolute | PositionValue::Fixed
        ) {
            continue;
        }
        let float = matches!(child_style.float, FloatValue::Left | FloatValue::Right);
        let Some(r) = tree.boxes.get(&child) else {
            return ContentHeight::Unknown;
        };
        if !in_flow_block(arena, child) && !float {
            return ContentHeight::Unknown;
        }
        let margin = tree.used_margin(child, child_style);
        cursor += margin.top + r.h + margin.bottom;
        extent = Some(extent.map_or(cursor, |e: f32| e.max(cursor)));
    }
    let Some(extent) = extent else {
        return ContentHeight::NoBlockChildren;
    };
    let style = arena.get(item).style();
    let padding = tree.used_padding(item, style);
    ContentHeight::Known(
        style.border.top.width + padding.top + extent + padding.bottom + style.border.bottom.width,
    )
}

/// Heights equal within 0.01pt, or a relative 1e-6 for very large values.
fn same_height(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.01_f32.max(a.abs().max(b.abs()) * 1e-6)
}

/// Issue 333 — the parent's direct children that are lifted floats
/// (block-shaped boxes with `float: left | right`). These are the boxes
/// whose stacked heights taffy summed into the parent and which the
/// assemble-time `compute_float_placements` pass lifts back to the top
/// of the containing block.
fn direct_float_block_children(arena: &BoxArena, children: &[BoxId]) -> Vec<BoxId> {
    children
        .iter()
        .copied()
        .filter(|c| {
            let is_block_shaped = matches!(
                arena.get(*c),
                Box::Block { .. }
                    | Box::Flex { .. }
                    | Box::Table {
                        kind: TableKind::Wrapper,
                        ..
                    }
            );
            is_block_shaped
                && matches!(
                    arena.get(*c).style().float,
                    FloatValue::Left | FloatValue::Right
                )
        })
        .collect()
}

/// Issue 333 — the lowest float bottom (margin edge) a BFC root must
/// cover, relative to the parent's content-box top (CSS 2.1 §10.6.7).
///
/// Mirrors the assemble-time lift (`compute_float_placements`) in the
/// container-local frame: each float rises to the bottom of the in-flow
/// content that PRECEDES it in child order (the "non-float baseline"),
/// then routes through the SAME band-placement core the painting pass
/// uses ([`crate::float_band::place_float`], Issue 334) — a same-side
/// float that fits beside the previous one shares its band (which
/// LOWERS the cover vs. the pre-334 unconditional stack), and one that
/// doesn't fit drops below the shortest blocking float.
///
/// Known conservative divergence: the placement pass clamps an
/// auto-width float to its pre-measured shrink-to-fit width (Issue
/// 298); this container-local mirror only sees taffy's stretched
/// `rect.w`, so auto-width same-side floats register as "don't fit"
/// and keep the stacked cover — taller than the painted band, never
/// shorter, so the BFC background can over-cover but never cut a
/// painted float off.
///
/// The float's bottom MARGIN edge counts (§10.6.7); negative bottom
/// margins clamp to 0 so the cover never undercuts the painted border
/// box — the same clamp `compute_float_placements` applies to float
/// margins.
fn float_cover_bottom_rel(
    arena: &BoxArena,
    children: &[BoxId],
    float_children: &[BoxId],
    tree: &LayoutTree,
    parent_content_top: f32,
    content_width: f32,
) -> f32 {
    use crate::float_band::{band_for_placement, place_float, FloatBand, PendingFloat};
    use otisk_style::css::property::ClearValue;

    let float_set: std::collections::BTreeSet<BoxId> = float_children.iter().copied().collect();
    let mut nf_bot_rel: f32 = 0.0;
    let mut bands: Vec<FloatBand> = Vec::new();
    let mut cover: f32 = 0.0;
    // Walk the parent's children in document order so the non-float
    // baseline only accumulates content ABOVE each float. The parent's
    // in-flow children are already at their collapsed positions (the
    // reposition loop ran before the height fix-up calls this).
    for &c in children {
        let Some(rect) = tree.boxes.get(&c).copied() else {
            continue;
        };
        if float_set.contains(&c) {
            let style = arena.get(c).style();
            let is_left = match style.float {
                FloatValue::Left => true,
                FloatValue::Right => false,
                _ => continue,
            };
            // Issue 357 — percent float margins resolve against the
            // containing block width; read the used values.
            let margin = tree.used_margin(c, style);
            let pending = PendingFloat {
                is_left,
                width: rect.w,
                height: rect.h,
                margin_left: margin.left.max(0.0),
                margin_right: margin.right.max(0.0),
                clear_left: matches!(style.clear, ClearValue::Left | ClearValue::Both),
                clear_right: matches!(style.clear, ClearValue::Right | ClearValue::Both),
            };
            let bp = place_float(&pending, nf_bot_rel, 0.0, content_width, &bands);
            bands.push(band_for_placement(&pending, bp));
            cover = cover.max(bp.y + rect.h + margin.bottom.max(0.0));
        } else if in_flow_block(arena, c) {
            nf_bot_rel = nf_bot_rel.max(rect.y + rect.h - parent_content_top);
        }
    }
    cover
}

/// The effective (propagated) **top** margin set of `id` — its own
/// `margin-top` collapsed through the top margins of its first in-flow
/// block children, recursively, plus (for an empty self-collapsing
/// block) its bottom margins.
///
/// A box that establishes its own BFC does NOT propagate its children's
/// margins outward (the first child's top margin is trapped inside),
/// so for a BFC root the effective top margin is just its own
/// `margin-top`.
fn effective_top_margin(arena: &BoxArena, tree: &LayoutTree, id: BoxId) -> MarginSet {
    let style = arena.get(id).style();
    // Issue 357 — percent margins resolve against the containing block
    // width at layout time; the used values harvested from taffy are
    // the §8.3.1 collapse inputs.
    let margin = tree.used_margin(id, style);
    let mut set = MarginSet::of(margin.top);

    if establishes_bfc(arena, id) {
        return set;
    }

    // Empty self-collapsing block: top and bottom margins are adjoining
    // (no border / padding / height / content between them) and collapse
    // together. The block's effective top margin then includes its
    // bottom margin too.
    if is_self_collapsing(arena, tree, id) {
        set.add(margin.bottom);
    }

    if can_collapse_with_first(style, &tree.used_padding(id, style)) {
        // Issue 417 — chain through the *leading run* of self-collapsing
        // children, not just the first child: a self-collapsing box's top
        // and bottom margins adjoin BOTH its neighbours (§8.3.1), so the
        // parent's top margin, every leading empty spacer's margins and
        // the first contentful child's effective top margin form one
        // adjoining set. Stopping at the first child dropped the later
        // run members from the parent's outer margin; the reflow loop's
        // absorbed-lead handling relies on this chain having consumed
        // the whole run.
        if let Some(children) = children_of(arena, id) {
            for &c in children {
                if !in_flow_block(arena, c) {
                    continue;
                }
                set.merge(effective_top_margin(arena, tree, c));
                if !is_self_collapsing(arena, tree, c) {
                    break;
                }
            }
        }
    }
    set
}

/// The effective (propagated) **bottom** margin set of `id` — symmetric
/// to [`effective_top_margin`].
fn effective_bottom_margin(arena: &BoxArena, tree: &LayoutTree, id: BoxId) -> MarginSet {
    let style = arena.get(id).style();
    // Issue 357 — used (percent-resolved) margin, see
    // [`effective_top_margin`].
    let margin = tree.used_margin(id, style);
    let mut set = MarginSet::of(margin.bottom);

    if establishes_bfc(arena, id) {
        return set;
    }

    if is_self_collapsing(arena, tree, id) {
        set.add(margin.top);
        // A self-collapsing block's top *and* bottom margins also collapse
        // with the descendants on both edges; the first/last walk below
        // covers the descendant side.
    }

    if can_collapse_with_last(style, &tree.used_padding(id, style)) && parent_height_is_auto(style)
    {
        if let Some(last) = last_in_flow_block(arena, id) {
            set.merge(effective_bottom_margin(arena, tree, last));
        }
    }
    set
}

/// `true` if `id` is an in-flow, block-level box that participates in
/// its parent's block formatting context's margin collapse. Out-of-flow
/// boxes (floats, absolute / fixed) are excluded.
fn in_flow_block(arena: &BoxArena, id: BoxId) -> bool {
    let is_block_shaped = matches!(
        arena.get(id),
        Box::Block { .. }
            | Box::Flex { .. }
            | Box::Table {
                kind: TableKind::Wrapper,
                ..
            }
    );
    if !is_block_shaped {
        return false;
    }
    let style = arena.get(id).style();
    if matches!(style.float, FloatValue::Left | FloatValue::Right) {
        return false;
    }
    if matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    ) {
        return false;
    }
    true
}

/// `true` if the block is "self-collapsing" per CSS 2.1 §8.3.1: it has
/// no border, no padding, no specified height (`auto` or zero), zero
/// used min-height (Issue 417) and no in-flow content, so its top and
/// bottom margins are adjoining and collapse together.
fn is_self_collapsing(arena: &BoxArena, tree: &LayoutTree, id: BoxId) -> bool {
    let style = arena.get(id).style();
    // Issue 357 — used (percent-resolved) padding: a percent padding
    // that resolves to a non-zero used value separates the margins; one
    // that resolves to 0 does not (used-value semantics, §8.3.1).
    let padding = tree.used_padding(id, style);
    if style.border.top.width != 0.0
        || style.border.bottom.width != 0.0
        || padding.top != 0.0
        || padding.bottom != 0.0
    {
        return false;
    }
    use otisk_style::computed::style::SizeValue;
    match style.height {
        SizeValue::Auto => {}
        SizeValue::Length(0.0) => {}
        // An explicit non-zero (or percentage) height separates the
        // margins.
        _ => return false,
    }
    // Issue 417 — CSS 2.1 §8.3.1 additionally requires **zero
    // min-height** for the top and bottom margins to be adjoining: an
    // empty `min-height: 40pt` spacer keeps its 40pt used height and
    // anchors the following sibling below it (it is NOT a transparent
    // collapse-through). Percent (and percent-bearing calc) min-height
    // follows the same used-value source policy as the Issue-357 percent
    // padding above: taffy already folded the resolved value into the
    // used rect, so probe the rect height — a
    // percent that resolves to 0 (indefinite containing-block height)
    // stays self-collapsing.
    match style.min_height {
        SizeValue::Auto => {}
        SizeValue::Length(l) if l <= 0.0 => {}
        SizeValue::Length(_) => return false,
        SizeValue::Percent(_) | SizeValue::Calc { .. } => {
            if tree.boxes.get(&id).map_or(0.0, |r| r.h) > 0.0 {
                return false;
            }
        }
    }
    // No in-flow block children and no inline content. We approximate
    // "no content" as: no in-flow block child. (A block with inline text
    // gets a non-zero measured height which would already have been
    // caught by the explicit-height branch only if specified; for the
    // self-collapse corner we additionally require no children at all.)
    //
    // Issue 302 — a block whose only child is a replaced element
    // (`Box::Image` / `Box::Svg`) is NOT self-collapsing: the replaced
    // element is in-flow content with intrinsic height, so the block's
    // top and bottom margins are separated by that content (CSS 2.1
    // §8.3.1 — a self-collapsing box has no in-flow content). Before
    // this guard a `figure > img` wrapper (the anonymous block the
    // box-tree builder wraps a block-level `<img>` in) was treated as
    // empty, so the margin-collapse reflow placed the figcaption flush
    // against the wrapper's top — overlapping the image (the floated
    // "DRINK ME" / "Pool of tears" figures dropped their captions onto
    // the picture).
    match arena.get(id) {
        Box::Block { children, .. } => {
            // Issue 333 — a BFC root containing floats is NOT
            // self-collapsing: CSS 2.1 §10.6.7 extends its auto height
            // to cover the floats' bottom edges (the height fix-up in
            // `reflow_bfc` performs that extension), so its top and
            // bottom margins are separated by real height. A NON-BFC
            // float-only wrapper stays self-collapsing — its floats
            // overflow and its used height is 0 (floats are not in-flow
            // content per §8.3.1).
            if establishes_bfc(arena, id)
                && !direct_float_block_children(arena, children).is_empty()
            {
                return false;
            }
            let has_in_flow_block = children.iter().any(|c| in_flow_block(arena, *c));
            let has_inline = children
                .iter()
                .any(|c| matches!(arena.get(*c), Box::Inline { .. } | Box::Text { .. }));
            let has_replaced = children
                .iter()
                .any(|c| matches!(arena.get(*c), Box::Image { .. } | Box::Svg { .. }));
            !has_in_flow_block && !has_inline && !has_replaced
        }
        _ => false,
    }
}

/// Last in-flow block child of `id`, if any.
fn last_in_flow_block(arena: &BoxArena, id: BoxId) -> Option<BoxId> {
    children_of(arena, id)?
        .iter()
        .rev()
        .copied()
        .find(|c| in_flow_block(arena, *c))
}

/// Children list for a block-shaped box.
fn children_of(arena: &BoxArena, id: BoxId) -> Option<&Vec<BoxId>> {
    match arena.get(id) {
        Box::Block { children, .. } | Box::Flex { children, .. } | Box::Table { children, .. } => {
            Some(children)
        }
        _ => None,
    }
}

/// CSS 2.1 §8.3.1: parent / first-child top margins collapse only if the
/// parent has no border-top and no padding-top.
fn can_collapse_with_first(style: &ComputedStyle, used_padding: &Edges) -> bool {
    used_padding.top == 0.0 && style.border.top.width == 0.0
}

/// Symmetric: parent / last-child bottom margins collapse only if the
/// parent has no border-bottom and no padding-bottom.
fn can_collapse_with_last(style: &ComputedStyle, used_padding: &Edges) -> bool {
    used_padding.bottom == 0.0 && style.border.bottom.width == 0.0
}

/// `true` when the block's `height` is `auto` (so it sizes to its
/// content and a last-child bottom margin can collapse through it).
fn parent_height_is_auto(style: &ComputedStyle) -> bool {
    use otisk_style::computed::style::SizeValue;
    matches!(style.height, SizeValue::Auto)
}

/// Shift the rect for `id` and every block-level descendant by `delta`
/// along y. Inline / text / image / svg descendants ride along too
/// (their rects, when present, are nested under the shifted block).
///
/// Issue 353 — re-parented abs boxes (CB = nearest positioned
/// ancestor, [`crate::taffy_bridge::abs_seeks_positioned_ancestor`])
/// only ride along when their containing block is itself inside the
/// shifted subtree: moving a *static* intermediate must not drag an
/// abs descendant that is anchored to a positioned box above the
/// shift root. The walk tracks whether a positioned box was crossed
/// on the path from the shift root down (inclusive of the root) and
/// skips a re-parented abs subtree until one was.
fn shift_subtree_y(arena: &BoxArena, id: BoxId, delta: f32, boxes: &mut BTreeMap<BoxId, Rect>) {
    shift_subtree_y_guarded(arena, id, delta, boxes, false);
}

/// See [`shift_subtree_y`]. `cb_on_path` — `true` when a `position !=
/// static` box sits on the walk path from the shift root to `id`'s
/// parent (so `id`'s nearest positioned ancestor is inside the shifted
/// subtree).
fn shift_subtree_y_guarded(
    arena: &BoxArena,
    id: BoxId,
    delta: f32,
    boxes: &mut BTreeMap<BoxId, Rect>,
    cb_on_path: bool,
) {
    if let Some(r) = boxes.get_mut(&id) {
        r.y += delta;
    }
    let cb_on_path =
        cb_on_path || crate::taffy_bridge::establishes_abs_containing_block(arena.get(id).style());
    let children: Option<&Vec<BoxId>> = match arena.get(id) {
        Box::Block { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. }
        | Box::InlineBlock { children, .. }
        | Box::Inline { children, .. } => Some(children),
        _ => None,
    };
    if let Some(children) = children {
        for c in children {
            if !cb_on_path && crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, *c) {
                // Anchored to a positioned ancestor (or the ICB) above
                // the shift root — its rect is independent of this
                // subtree's flow position.
                continue;
            }
            shift_subtree_y_guarded(arena, *c, delta, boxes, cb_on_path);
        }
    }
}
