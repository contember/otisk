//! Per-FC box-tree constructor for `display: flex` / `inline-flex` and
//! `display: grid` / `inline-grid`.
//!
//! Flex and grid containers build the same box-tree shape, so one
//! constructor serves both. **There is no separate `Box::Grid` variant**:
//! a grid container is emitted as a [`Box::Flex`] carrier, a
//! child-bearing formatting-context root that gets one taffy node per
//! blockified child. The taffy bridge (`otisk_layout::taffy_bridge`)
//! reads the carrier's `style.display` and promotes the taffy node to
//! `taffy::Display::Grid`, mapping the grid-* properties onto taffy's
//! native CSS Grid algorithm. Reusing the carrier keeps the public `Box`
//! enum (and every exhaustive `match` over it across the layout / page /
//! emit tiers) unchanged.

use std::sync::Arc;

use otisk_dom::{Document, NodeId};
use otisk_style::computed::style::ComputedStyle;
use otisk_style::computed::tree::StyleMap;

use super::build::{
    add_pseudo_children, build_children, record_element_id, record_link_target, wrap_flex_items,
    BuildContext,
};
use super::tree::{Box, BoxArena, BoxId};

/// CSS Flexbox 1 §4 and CSS Grid 2 §6: a flex or grid container's direct
/// children become items regardless of their own `display`. Even
/// `display: inline` children get "blockified" into items. We implement
/// that by wrapping every inline / text child run in an anonymous block
/// (via [`wrap_flex_items`]); once wrapped, every direct child of the
/// container is a `Box::Block` (or another `Box::Flex` for a nested flex
/// or grid container) and the taffy bridge can emit one taffy node per
/// child without a special inline-item code path.
#[allow(clippy::too_many_arguments)]
pub(super) fn construct(
    arena: &mut BoxArena,
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    style: Arc<ComputedStyle>,
    local_name: &markup5ever::LocalName,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    let mut children: Vec<BoxId> = Vec::new();
    build_children(doc, styles, node, &style, arena, &mut children, ctx);
    // Synthetic pseudo-element text boxes participate in the container's
    // blockification just like any inline-text child.
    let children = add_pseudo_children(arena, doc, node, children, ctx);
    let children = wrap_flex_items(arena, children, &style);
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Flex {
        children,
        style,
        dom_node: Some(node),
    });
    record_element_id(ctx, doc, node, id);
    record_link_target(ctx, doc, node, local_name, id);
    out.push(id);
}
