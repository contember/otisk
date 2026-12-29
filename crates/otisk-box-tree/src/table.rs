//! Per-FC box-tree constructor for the ten CSS 2.1 §17 table-related
//! display values (`table`, `inline-table`, `table-row-group`,
//! `table-header-group`, `table-footer-group`, `table-row`,
//! `table-cell`, `table-column-group`, `table-column`,
//! `table-caption`).

use std::sync::Arc;

use otisk_dom::{Document, NodeId};
use otisk_style::computed::style::ComputedStyle;
use otisk_style::computed::tree::StyleMap;

use super::anon::{normalize_table_children, wrap_inline_runs};
use super::build::{
    add_pseudo_children, build_children, cell_has_block_child, cell_spans_from_attrs,
    col_span_from_attrs, insert_block_break_separators, record_element_id, record_link_target,
    table_kind_for, BuildContext,
};
use super::tree::{Box, BoxArena, BoxId, TableKind};

/// The `kind` tag (derived from `style.display` via
/// [`table_kind_for`]) mirrors the computed display so the layout
/// pass can dispatch on it without re-reading `style.display`.
///
/// Runs the CSS 2.1 §17.2.1 anonymous-table HTML fixup
/// ([`normalize_table_children`]), then the §9.2.1.1 anonymous-block
/// wrap for any stray inline runs the fixup left in cells / captions.
/// Cells with at least one block-shaped descendant are tagged
/// `block_bearing_cells` (Issue 259) so `layout::table` routes them
/// through a real block sub-layout; inline-only cells get the Issue
/// 247 synthetic `\n` separator instead. HTML `colspan` / `rowspan` /
/// `<col span>` attributes are captured onto the arena's per-id
/// side-tables.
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
    let kind = table_kind_for(style.display);
    let mut children: Vec<BoxId> = Vec::new();
    // `table-column` / `table-column-group` carry no rendered content
    // (CSS 2.1 §17.4) but we still recurse so a `<col>` with author-
    // provided `width` cascade reaches the layout pass (Issue 86).
    build_children(doc, styles, node, &style, arena, &mut children, ctx);
    // Issue 47 — synthetic pseudo-element text boxes are prepended /
    // appended like any inline-level child; inside a table sub-tree
    // they participate in the anonymous-table fixup below.
    let children = add_pseudo_children(arena, doc, node, children, ctx);
    // Issue 86 (60.2) — CSS 2.1 §17.2.1 anonymous-table HTML fixup.
    let children = normalize_table_children(arena, children, kind, &style);
    // §9.2.1.1 anonymous-block wrap for any stray inline runs the
    // table fixup left in caption / bare-cell positions.
    let children = wrap_inline_runs(arena, children, &style);
    // CSS 2.1 §17.5.1 — every table-cell establishes a block
    // formatting context. Issue 259 routes cells with any block-shaped
    // child through a real block sub-layout (tagged via
    // `arena.block_bearing_cells`); inline-only cells keep the
    // existing inline-measure path. For inline-only cells with a rare
    // "single block descendant + inline sibling" mix the Issue 247
    // synthetic-`\n` separator still applies.
    let (children, is_block_bearing) = if matches!(kind, TableKind::Cell) {
        let bb = cell_has_block_child(arena, &children);
        let children = if bb {
            children
        } else {
            insert_block_break_separators(arena, children, &style, node)
        };
        (children, bb)
    } else {
        (children, false)
    };
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Table {
        kind,
        children,
        style,
        dom_node: Some(node),
    });
    if is_block_bearing {
        arena.block_bearing_cells.insert(id);
    }
    // Issue 60 — record `colspan` / `rowspan` for `<td>` / `<th>`.
    // Issue 87 (60.4) — `rowspan="0"` is the HTML "span to end of
    // row-group" sentinel, stored separately so the layout pass can
    // resolve the concrete row count when it walks the containing
    // `<thead>` / `<tbody>` / `<tfoot>`.
    if matches!(kind, TableKind::Cell) {
        let (cs, rs, rs_sentinel) = cell_spans_from_attrs(doc, node);
        if cs != 1 || rs != 1 {
            arena.cell_spans.insert(id, (cs, rs));
        }
        if rs_sentinel {
            arena.cell_rowspan_sentinels.insert(id);
        }
    }
    // Issue 86 (60.3) — record `<col span>` so the layout pass can
    // repeat the declared column width across N consecutive grid
    // columns.
    if matches!(kind, TableKind::Column) {
        let span = col_span_from_attrs(doc, node);
        if span != 1 {
            arena.col_spans.insert(id, span);
        }
    }
    record_element_id(ctx, doc, node, id);
    record_link_target(ctx, doc, node, local_name, id);
    out.push(id);
}
