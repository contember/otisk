//! Per-FC box-tree constructor for `display: inline` / `inline-block`.
//!
//! Float and `position: absolute|fixed` blockification (CSS Display 3
//! §3.3 / CSS 2.1 §9.7) is hoisted into the [`super::build::emit_node`]
//! dispatch, so this function only handles the natural inline /
//! inline-block path.

use std::sync::Arc;

use otisk_dom::{Document, NodeId};
use otisk_style::computed::style::{ComputedStyle, Display};
use otisk_style::computed::tree::StyleMap;

use super::build::{
    add_pseudo_children, build_children, record_element_id, record_link_target, BuildContext,
};
use super::tree::{Box, BoxArena, BoxId};

/// CSS inheritance (Cascade Level 4 §3.3): a text node inherits from
/// its DOM parent — the inline element itself (e.g. `<strong>`), NOT
/// the nearest block ancestor. The recursion passes `&style` (this
/// inline's own computed style) so synthesised `Box::Text` children
/// pick up the inline element's cascaded `color` / `font-*` values.
///
/// Issue 173 — `display: inline-block` builds a dedicated
/// `Box::InlineBlock` variant. The inline shaping pass
/// (`layout::inline_block`) pre-measures the sub-layout and the inline
/// collector emits the result as an atomic K-P box on the parent line
/// (CSS 2.1 §9.2.4). `display: inline` keeps the transparent-walk
/// behaviour.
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
    // Issue 47 — inline elements honour `::before` / `::after` just
    // like blocks; the synthetic text boxes flow with the rest of the
    // inline children.
    let children = add_pseudo_children(arena, doc, node, children, ctx);
    let id = BoxId(arena.boxes.len() as u32);
    let is_inline_block = matches!(style.display, Display::InlineBlock);
    if is_inline_block {
        arena.boxes.push(Box::InlineBlock {
            children,
            style,
            dom_node: Some(node),
        });
    } else {
        arena.boxes.push(Box::Inline {
            children,
            style,
            dom_node: Some(node),
        });
    }
    record_element_id(ctx, doc, node, id);
    record_link_target(ctx, doc, node, local_name, id);
    out.push(id);
}
