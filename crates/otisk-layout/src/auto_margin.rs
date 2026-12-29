//! Horizontal `margin: auto` resolution post-pass — CSS 2.1 §10.3.3
//! (non-replaced) and §10.3.4 (replaced).
//!
//! ## Why a post-pass
//!
//! The [`super::taffy_bridge`] lowers every block's computed `margin-*`
//! through [`super::taffy_bridge::edges_to_rect_lpa`], which always emits
//! a concrete `LengthPercentageAuto::length(..)`. An `auto` margin
//! resolves to `0.0` in the computed [`ComputedStyle`] (the keyword is
//! dropped by the compute pass — see
//! [`otisk_style::computed::compute`]), so taffy receives `0` for the
//! horizontal margins and pins a definite-width block flush against its
//! containing block's content-left edge. That is wrong for the common
//! "`width: W; margin: V auto`" centring idiom (Issue 301).
//!
//! Rather than teach the bridge to emit `LengthPercentageAuto::auto()`
//! (which would also change taffy's behaviour for `width: auto` blocks,
//! the over-constrained case, and the flex-column cross-axis path — a
//! much wider blast radius than the bug warrants and a wasm-parity
//! risk), this pass re-resolves the horizontal position of exactly the
//! boxes that opted in: an **in-flow, block-level box with a definite
//! used width and at least one `auto` horizontal margin** (or an `rtl`
//! over-constrained one).
//!
//! ## Replaced elements — §10.3.4 (GH issue #46)
//!
//! CSS 2.1 §10.3.4 ("Block-level, replaced elements in normal flow")
//! is one sentence long: *"The used value of `width` is determined as
//! for inline replaced elements. Then the rules for non-replaced
//! block-level elements are applied to determine the margins."* So a
//! block-level `<img>` / block-level inline `<svg>` runs **the same**
//! §10.3.3 margin algorithm as a `Box::Block` — `margin: 0 auto`
//! centres it, `margin-left: auto` alone right-aligns it, and the
//! over-constrained tie is broken by `direction` identically. The pass
//! originally gated on [`Box::Block`] alone, so the canonical
//! `img { display: block; margin: 0 auto }` centring idiom silently did
//! nothing (GH issue #46).
//!
//! The **one** place the two sections diverge is width definiteness.
//! For a non-replaced block, `width: auto` means "fill the containing
//! block", so there is no remainder and auto margins compute to zero —
//! hence the [`width_is_definite`] bail below. For a replaced element
//! `width: auto` resolves through §10.3.2 to the intrinsic width (or
//! the intrinsic ratio applied to a definite height), which is *always*
//! a definite used width and is generally **narrower** than the
//! containing block. That leaves a real remainder for the auto margins
//! to absorb, so replaced boxes skip the definiteness bail entirely and
//! read their used width straight off the (already final) rect. It also
//! changes what "over-constrained" means: a replaced box with
//! `width: auto` and two definite margins *is* over-constrained,
//! because its used width is fixed by its intrinsic size and cannot
//! flex to satisfy the §10.3.3 equality.
//!
//! Which boxes are replaced: [`Box::Image`] (an `<img>`, and the
//! synthetic `content: url()` box — [`otisk_box_tree::build`] emits the
//! same `Box::Image` variant for it, wrapped in an anonymous block) and
//! [`Box::Svg`] (an inline `<svg>` element). Those are the only two
//! replaced variants in [`otisk_box_tree::tree::Box`]. Block-*level* is
//! read off the computed `display`'s outside axis, so an `<img>` at its
//! initial `display: inline` is left to [`super::text_align_replaced`]
//! (GH issue #31), which owns §16.2 for the inline-level half. The two
//! passes remain disjoint: this one takes `outside() == Block`, that
//! one takes `outside() == Inline`.
//!
//! ## The §10.3.3 resolution
//!
//! Let `S = containing_block_content_width − used_border_box_width` be
//! the space left over after the block's border box is placed. The
//! computed-style flags [`ComputedStyle::margin_left_auto`] /
//! [`ComputedStyle::margin_right_auto`] say which side margins were
//! `auto`:
//!
//! * **both `auto`** → split equally: `margin-left = margin-right = S/2`
//!   (centre). Negative `S` (block wider than container) still splits,
//!   matching browsers (the box overflows symmetrically).
//! * **exactly one `auto`** → that side absorbs the remainder; the other
//!   keeps its specified length. `margin-left: auto` → right-align;
//!   `margin-right: auto` → left-align.
//! * **neither `auto`** (over-constrained, both margins + width definite)
//!   → CSS 2.1 §10.3.3 says one margin is ignored. For `direction: ltr`
//!   the *used* `margin-right` is overridden so the box sits at
//!   `content-left + margin-left`; for `direction: rtl` the *used*
//!   `margin-left` is overridden so the box's right edge sits at
//!   `content-right − margin-right`. The over-constrained case only
//!   needs a position fix-up when taffy mis-placed it — taffy already
//!   honours `margin-left` for the ltr case, so the ltr over-constrained
//!   path is a no-op; only `rtl` needs the carve-out here.
//!
//! `direction` is honoured for the one-auto and over-constrained cases:
//! it only matters for breaking the over-constrained tie, since the
//! one-auto and both-auto results are direction-independent (an `auto`
//! margin absorbs the same remainder regardless of writing direction).
//!
//! ## Coordinate model
//!
//! Like [`super::margin_collapse`], we operate on the resolved
//! border-box [`Rect`]s. taffy reports `x` as the block's border-box
//! left edge in page-relative points. We compute the corrected
//! border-box left and shift the block's whole sub-tree by the delta so
//! descendant rects ride along.

use crate::block::{LayoutTree, Rect};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_style::computed::style::{ComputedStyle, DisplayOutside, SizeValue};
use otisk_style::css::property::{DirectionValue, FloatValue, PositionValue};

/// Apply CSS 2.1 §10.3.3 horizontal margin resolution to every in-flow,
/// block-level box with a definite width that carries an `auto`
/// horizontal margin (or is over-constrained under `rtl`) — including
/// block-level replaced boxes, which §10.3.4 routes through the very
/// same rules (GH issue #46).
///
/// Runs after [`super::margin_collapse`] so the vertical positions and
/// heights are already final; this pass only ever shifts boxes
/// horizontally, never vertically, so the two passes are independent.
pub(crate) fn resolve_auto_margins(arena: &BoxArena, layout_tree: &mut LayoutTree) {
    // Walk every block-shaped box. For each, re-resolve the horizontal
    // position of its direct block children against its own content box.
    // A top-down walk is unnecessary: each child's correction is a pure
    // function of its own (already-final) border-box width and its
    // parent's (already-final) content box, and shifting a child moves
    // only that child's sub-tree — never a sibling or the parent.
    let ids: Vec<BoxId> = layout_tree.boxes.keys().copied().collect();
    for parent_id in ids {
        resolve_children_of(arena, parent_id, layout_tree);
    }
}

fn resolve_children_of(arena: &BoxArena, parent_id: BoxId, layout_tree: &mut LayoutTree) {
    let children: Vec<BoxId> = match arena.get(parent_id) {
        Box::Block { children, .. } => children.clone(),
        // Flex / table containers run their own (flex / table) main-axis
        // distribution; CSS 2.1 §10.3.3 is specific to block-level boxes
        // in a block formatting context. Their children are not subject
        // to this resolution.
        _ => return,
    };
    let Some(parent_rect) = layout_tree.boxes.get(&parent_id).copied() else {
        return;
    };
    let parent_style = arena.get(parent_id).style();
    // Containing-block content box (CSS 2.1 §10.1): the parent's
    // border-box inset by its border + padding. Issue 357 — percent
    // padding reads through the used (taffy-resolved) values.
    let parent_padding = layout_tree.used_padding(parent_id, parent_style);
    let content_left = parent_rect.x + parent_style.border.left.width + parent_padding.left;
    let content_width = (parent_rect.w
        - parent_style.border.left.width
        - parent_style.border.right.width
        - parent_padding.left
        - parent_padding.right)
        .max(0.0);

    for child_id in children {
        let Some(child_rect) = layout_tree.boxes.get(&child_id).copied() else {
            continue;
        };
        let Some(new_x) = corrected_left(
            arena,
            layout_tree,
            child_id,
            child_rect,
            content_left,
            content_width,
        ) else {
            continue;
        };
        let dx = new_x - child_rect.x;
        if dx.abs() > 1e-6 {
            shift_subtree_x(arena, child_id, dx, layout_tree);
        }
    }
}

/// Compute the corrected border-box left edge for `child_id`, or `None`
/// if §10.3.3 / §10.3.4 does not apply (not a block-level box in normal
/// flow, a non-replaced box with `width: auto`, or no `auto` margin and
/// not an `rtl` over-constrained box).
fn corrected_left(
    arena: &BoxArena,
    layout_tree: &LayoutTree,
    child_id: BoxId,
    child_rect: Rect,
    content_left: f32,
    content_width: f32,
) -> Option<f32> {
    // Only in-flow, block-level boxes participate. `Box::Block` is the
    // non-replaced shape (the same gate margin-collapse uses); `Box::Image`
    // / `Box::Svg` are the two replaced shapes, which §10.3.4 routes
    // through these identical rules (GH issue #46). A `Box::Flex` /
    // `Box::Table` wrapper establishes its own sizing and is excluded
    // (their centring is governed by their own algorithms).
    let replaced = match arena.get(child_id) {
        Box::Block { .. } => false,
        Box::Image { .. } | Box::Svg { .. } => true,
        _ => return None,
    };
    let style = arena.get(child_id).style();
    // §10.3.4 is "block-level replaced elements". A replaced box at the
    // initial `display: inline` (the default for `<img>` / `<svg>`) is
    // inline-level: its auto margins compute to zero (§10.3.2) and its
    // horizontal placement is `text-align`'s business — owned by
    // `super::text_align_replaced` (GH issue #31). Non-replaced boxes
    // keep the pre-existing gate (a `Box::Block` is block-level by
    // construction, including the blockified-inline boxes `build` routes
    // through this variant).
    if replaced && style.display.outside() != Some(DisplayOutside::Block) {
        return None;
    }
    // Out-of-flow boxes use §10.3.7 / §10.3.8 (the abs-pos solver), not
    // §10.3.3.
    if matches!(style.float, FloatValue::Left | FloatValue::Right) {
        return None;
    }
    if matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    ) {
        return None;
    }
    // §10.3.3 only fires for a *definite* used width. With `width: auto`
    // a non-replaced block stretches to fill the content box (its
    // margins, if auto, compute to 0 — already correct) so there is no
    // remainder to distribute.
    //
    // A replaced box never stretches: §10.3.4 defers to §10.3.2, where
    // `width: auto` resolves to the intrinsic width (or the intrinsic
    // ratio applied to a definite height). Its used width is therefore
    // always definite and is already baked into `child_rect.w` by the
    // taffy bridge's replaced-leaf sizing, so the bail does not apply
    // (GH issue #46).
    if !replaced && !width_is_definite(style) {
        return None;
    }

    let left_auto = style.margin_left_auto;
    let right_auto = style.margin_right_auto;
    let rtl = matches!(style.direction, DirectionValue::Rtl);
    // Issue 357 — the specified (non-auto) side may be a percent;
    // resolve through the used values so the absorbed remainder is
    // measured against the same numbers taffy used.
    let margin = layout_tree.used_margin(child_id, style);

    // Remaining space after the border box is placed inside the content
    // box, before either margin is applied.
    let remaining = content_width - child_rect.w;

    let new_x = match (left_auto, right_auto) {
        // Both auto → centre.
        (true, true) => content_left + remaining / 2.0,
        // Left auto only → right-align: margin-right keeps its specified
        // value, margin-left absorbs the rest.
        (true, false) => content_left + (remaining - margin.right),
        // Right auto only → left-align: margin-left keeps its specified
        // value (the common, already-correct case), margin-right absorbs
        // the rest.
        (false, true) => content_left + margin.left,
        // Neither auto → over-constrained (width + both margins definite).
        // §10.3.3: ignore one margin. For ltr ignore margin-right — taffy
        // already placed the box at `content_left + margin-left`, so no
        // correction is needed. For rtl ignore margin-left and pin the
        // right edge at `content-right − margin-right`.
        (false, false) => {
            if rtl {
                content_left + remaining - margin.right
            } else {
                return None;
            }
        }
    };
    Some(new_x)
}

/// `true` when a **non-replaced** block's `width` resolves to a definite
/// length (not `auto`). Replaced boxes never consult this — §10.3.4
/// defers their width to §10.3.2, which is always definite. taffy
/// resolves a `Percent` width to a length before this pass
/// runs, so the rect's width already reflects it; the style still says
/// `Percent`, which is also definite for §10.3.3 (the used width is
/// known). Only `auto` is indefinite here.
fn width_is_definite(style: &ComputedStyle) -> bool {
    matches!(style.width, SizeValue::Length(_) | SizeValue::Percent(_))
}

/// Shift `root`'s rect and every descendant rect by `dx` on the x axis.
/// Mirrors the sub-tree shift in [`super::margin_collapse`] but on the
/// horizontal axis only.
///
/// Issue 353 — like `margin_collapse::shift_subtree_y`, a re-parented
/// abs descendant ([`crate::taffy_bridge::abs_seeks_positioned_ancestor`])
/// only rides along when its containing block (nearest positioned
/// ancestor) is itself inside the shifted subtree; otherwise its rect
/// is anchored above the shift root and must not move.
fn shift_subtree_x(arena: &BoxArena, root: BoxId, dx: f32, layout_tree: &mut LayoutTree) {
    // Stack entries carry "a positioned box sits on the path from the
    // shift root to this box's parent" (the root itself always shifts —
    // it is the target of the correction).
    let mut stack: Vec<(BoxId, bool)> = vec![(root, false)];
    while let Some((id, cb_on_path)) = stack.pop() {
        if let Some(rect) = layout_tree.boxes.get_mut(&id) {
            rect.x += dx;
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
                    if !cb_on_path && crate::taffy_bridge::abs_seeks_positioned_ancestor(arena, *c)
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
