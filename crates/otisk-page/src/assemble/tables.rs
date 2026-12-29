//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Find the row `BoxId` that contains `cell_id` within a
/// [`TableLayout`]. Returns `None` if the cell isn't in the table (a
/// defensive fallthrough — every cell in `cells` was inserted from a
/// row).
///
/// Issue 60: with `rowspan > 1` a cell's `y` matches its **origin**
/// row's `y_top` — we still return that origin row, which is the one
/// whose break-offset the cell inherits.
pub(crate) fn row_for_cell(tl: &TableLayout, cell_id: BoxId) -> Option<BoxId> {
    let cell = tl.cells.get(&cell_id)?;
    // Look for an exact `y_top` match first (the rowspan-origin case);
    // fall through to the "vertical containment" rule for safety.
    for (row_id, row) in &tl.rows {
        if (cell.y - row.y_top).abs() < 1e-3 {
            return Some(*row_id);
        }
    }
    for (row_id, row) in &tl.rows {
        if cell.y + 1e-3 >= row.y_top && cell.y < row.y_top + row.height + 1e-3 {
            return Some(*row_id);
        }
    }
    None
}

/// Issue 60 — emit a cell's background / border / inline-glyph
/// fragments at a given strip y-coordinate. The cell's `(x, w, h)`
/// come from its [`CellPlacement`]; only the y is parameterised so
/// the caller can place the original cell and any header repeats
/// through the same code path.
///
/// Issue 61 — `suppress_borders` is `true` when the owning table has
/// `border-collapse: collapse`. In that case the per-cell border
/// emission is skipped and the table-level collapsed-edge post-pass
/// paints every edge exactly once.
///
/// Issue 350 — `table_layouts` + `wrapper_index` thread the full
/// table-layout slice down into [`emit_cell_block_subtree`] so a
/// nested `<table>` inside a block-bearing cell paints (mutual
/// recursion: cell → sub-tree → nested table → its cells → …).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_cell_at(
    arena: &BoxArena,
    measurer: &EngineInlineMeasurer<'_>,
    push: &mut dyn FnMut(usize, Fragment, &mut u32),
    dropped: &mut u32,
    cell_id: BoxId,
    cell: &otisk_layout::table::CellPlacement,
    wrapper_x: f32,
    cell_top_strip: f32,
    paging: Paging,
    artwork: &ArtworkPages<'_>,
    suppress_borders: bool,
    colored_bg_ancestor_set: &std::collections::BTreeSet<BoxId>,
    cell_subtrees: &BTreeMap<BoxId, otisk_layout::block::LayoutTree>,
    table_layouts: &[TableLayout],
    wrapper_index: &BTreeMap<BoxId, usize>,
) {
    let (page_idx, page_y) = paging.locate(cell_top_strip);
    let cell_style = arena.get(cell_id).style();
    // Issue 205 — CSS Box 3 §11. A `visibility: hidden` (or
    // `collapse`) table cell still occupies its layout space but emits
    // no background, border, or glyphs. v1 treats `collapse` as
    // `Hidden` here too (full row/column removal from layout is out
    // of scope).
    let visibility_hidden = matches!(
        cell_style.visibility,
        otisk_style::css::property::VisibilityValue::Hidden
            | otisk_style::css::property::VisibilityValue::Collapse
    );

    // Issue 97 — typed `Color` carrier.
    if let Some(bg) = cell_style
        .background_color
        .as_ref()
        .filter(|_| !visibility_hidden)
    {
        push(
            page_idx,
            Fragment::Rect(RectFragment {
                x: wrapper_x + paging.margins.left + cell.x,
                y: page_y,
                w: cell.w,
                h: cell.h,
                fill: Some(bg.clone()),
                spot: cell_style.background_spot.clone(),
                overprint_fill: resolve_overprint_fill_non_text(cell_style),
                radii: clamp_radii_to_box(cell_style.border_radii, cell.w, cell.h),
            }),
            dropped,
        );
    }
    if !suppress_borders && !visibility_hidden {
        let edges = border_edges_from(&cell_style.border);
        if edges.any_visible() {
            push(
                page_idx,
                Fragment::Border(BorderFragment {
                    x: wrapper_x + paging.margins.left + cell.x,
                    y: page_y,
                    w: cell.w,
                    h: cell.h,
                    edges,
                    radii: clamp_radii_to_box(cell_style.border_radii, cell.w, cell.h),
                    overprint_stroke: resolve_overprint_stroke(cell_style),
                }),
                dropped,
            );
        }
    }
    // Issue 158 — When `suppress_borders` is true (the owning table has
    // `border-collapse: collapse`) AND this cell declares
    // `border-image-source: url(...)`, the engine's Chrome-aligned
    // disposition is to *drop* the `border-image` and fall back to the
    // resolved solid `border-color` via the collapsed-edge post-pass
    // (Issue 61). The branch above already skips the per-cell
    // `Fragment::Border` emit for collapsed cells; the post-pass
    // (`emit_collapsed_edge_slot`) paints the solid stroke. v1 has no
    // `border-image` emit so the gate is decision-only today, but the
    // `cell_drops_border_image_for_collapsed_table` helper pins the
    // canonical answer for future Phase 9+ border-image emit work.
    debug_assert!(
        !suppress_borders
            || !cell_drops_border_image_for_collapsed_table(cell_style, suppress_borders)
            || matches!(
                cell_style.border_image_source,
                otisk_style::css::property::BorderImageSourceValue::Url(_)
            ),
        "Issue 158 — gate must only fire when border-image-source resolves to Url(...)"
    );
    // Issue 168 — the cell's inline content was shaped at the
    // *content-box* width during layout (`cell.w − padding_lr −
    // border_lr`), so the cache lookup must use the same key; and
    // glyphs must be offset by `padding.top/left + border.top.width /
    // border.left.width` so they sit inside the content box. The
    // background + border rects above intentionally use the outer
    // cell `(x, y, w, h)` and remain unchanged.
    let pad_lr = cell_style.padding.left + cell_style.padding.right;
    let bw_lr = cell_style.border.left.width + cell_style.border.right.width;
    let content_w = (cell.w - pad_lr - bw_lr).max(0.0);
    let inset_top = cell_style.padding.top + cell_style.border.top.width;
    let inset_left = cell_style.padding.left + cell_style.border.left.width;
    // Issue 370 — CSS 2.1 §17.5.3 cell content vertical shift. The table
    // layout pass resolved `cell.dy` from the cell's `vertical-align`
    // (top / middle / bottom / baseline) against the cell's content-box
    // height; it shifts the glyph lines + block sub-tree fragments DOWN
    // inside the content box. The background + border rects above stay at
    // the grid slot `(cell.x, cell.y, cell.w, cell.h)` and are unchanged.
    // Always `>= 0`, so single-line same-font rows (`dy == 0`) stay
    // byte-identical to the pre-370 top-flush disposition.
    let valign_dy = cell.dy;
    // Issue 259 — block-bearing cells: walk the cached
    // block-formatting-context sub-layout and paint each descendant
    // block's background + border + glyphs. The sub-layout's
    // coordinates are content-box-relative (i.e. NOT including the
    // cell's own padding + border), so the content-box origin
    // (`wrapper_x + paging.margins.left + cell.x + inset_left`,
    //  `cell_top_strip + inset_top`) is added per box.
    if let Some(subtree) = cell_subtrees.get(&cell_id) {
        if !visibility_hidden {
            emit_cell_block_subtree(
                arena,
                measurer,
                push,
                dropped,
                cell_id,
                subtree,
                wrapper_x + paging.margins.left + cell.x + inset_left,
                cell_top_strip + inset_top + valign_dy,
                paging,
                artwork,
                colored_bg_ancestor_set,
                table_layouts,
                wrapper_index,
            );
        }
        return;
    }
    if let Some(inline) = measurer
        .cached(cell_id, content_w)
        .filter(|_| !visibility_hidden)
    {
        for line in &inline.line_fragments {
            let line_top_strip = cell_top_strip + inset_top + valign_dy + line.y_top;
            let (line_page_idx, page_line_top) = paging.locate(line_top_strip);
            let page_x_origin = wrapper_x + paging.margins.left + cell.x + inset_left;
            for g in &line.glyphs {
                let page_x = page_x_origin + g.x;
                let overprint_fill = resolve_overprint_fill_text(
                    cell_style,
                    &g.color,
                    cell_id,
                    colored_bg_ancestor_set,
                );
                let glyph_y = page_line_top + g.y_offset_pt;
                // Issue 207 — `text-shadow` paints under each cell
                // glyph. See the main glyph loop in `layout_page` for
                // the reverse-iteration + blur-ignore rationale.
                for shadow in cell_style.text_shadow.iter().rev() {
                    let sx = page_x + shadow.offset_x;
                    let sy = glyph_y + shadow.offset_y;
                    let shadow_inner = InlineGlyph {
                        x: sx,
                        color: shadow.color.clone(),
                        ..g.clone()
                    };
                    push(
                        line_page_idx,
                        Fragment::Glyph(PlacedGlyph {
                            x: sx,
                            y: sy,
                            glyph: shadow_inner,
                            overprint_fill: None,
                        }),
                        dropped,
                    );
                }
                let inner = InlineGlyph {
                    x: page_x,
                    ..g.clone()
                };
                push(
                    line_page_idx,
                    Fragment::Glyph(PlacedGlyph {
                        x: page_x,
                        // Issue 174 — per-glyph baseline alignment.
                        y: glyph_y,
                        glyph: inner,
                        overprint_fill,
                    }),
                    dropped,
                );
            }
        }
    }
}

/// Issue 259 — paint a block-bearing cell's content. Walks the cached
/// [`otisk_layout::block::LayoutTree`] sub-tree and emits per-box
/// backgrounds + borders + inline glyphs. The cell's own outer
/// background + border were already painted by the caller
/// (`emit_cell_at`); this function paints inside the cell's content-box.
///
/// `content_box_x_strip`, `content_box_y_strip` give the cell's
/// content-box top-left in flat-strip coordinates (i.e. with
/// `cell_top_strip + inset_top` already accumulated, and
/// `wrapper_x + paging.margins.left + cell.x + inset_left` on the x axis).
/// Per-descendant offsets within the sub-layout add to these origins.
///
/// Issue 350 — `table_layouts` + `wrapper_index` resolve nested
/// `<table>` wrappers reached by the sub-tree walk: a wrapper with a
/// sub-layout rect paints its full table (caption, cells, collapsed
/// edges) via [`emit_nested_table_at`] at the rect's strip position.
/// Pre-350 the loop painted only the wrapper's own background/border
/// and the table's content silently vanished.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_cell_block_subtree(
    arena: &BoxArena,
    measurer: &EngineInlineMeasurer<'_>,
    push: &mut dyn FnMut(usize, Fragment, &mut u32),
    dropped: &mut u32,
    cell_id: BoxId,
    subtree: &otisk_layout::block::LayoutTree,
    content_box_x_strip: f32,
    content_box_y_strip: f32,
    paging: Paging,
    artwork: &ArtworkPages<'_>,
    colored_bg_ancestor_set: &std::collections::BTreeSet<BoxId>,
    table_layouts: &[TableLayout],
    wrapper_index: &BTreeMap<BoxId, usize>,
) {
    // Paint per-box backgrounds + borders for every descendant block in
    // the sub-tree, EXCEPT the synthetic root (keyed by `cell_id` —
    // its background + border were already painted by the cell's outer
    // emission).
    //
    // Issue 335 — iteration follows a DFS PRE-order walk of the arena
    // sub-tree (parents before their descendants), NOT BTreeMap BoxId
    // order. The box-tree builder allocates ids bottom-up (children
    // before their parent), so the previous BoxId-ordered loop painted
    // a nested container's background AFTER — i.e. on top of — its
    // own children's backgrounds and glyphs (the Issue 335 probe's
    // padded float parent blanked out its float and text entirely).
    // CSS 2.2 Appendix E paints a box's background before its
    // descendants' content within one stacking context; pre-order
    // restores that. Flat cells (every painted box a direct child of
    // the cell) are byte-identical either way — sibling order equals
    // BoxId order there.
    let mut paint_order: Vec<BoxId> = Vec::with_capacity(subtree.boxes.len());
    let mut dfs: Vec<BoxId> = vec![cell_id];
    while let Some(id) = dfs.pop() {
        if id != cell_id && subtree.boxes.contains_key(&id) {
            paint_order.push(id);
        }
        match arena.get(id) {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => {
                // Reverse so the LIFO stack pops them in declaration
                // order.
                dfs.extend(children.iter().rev().copied());
            }
            _ => {}
        }
    }
    // An absolutely positioned box in the cell goes to the page of its
    // containing block, or of the cell when that lies outside: the cell's
    // layout placed it against the cell then. Content that starts below that
    // page goes on to the next one. A table that is itself inside kept
    // artwork has the page already, and so has everything in it.
    let mut artwork_pages: BTreeMap<BoxId, (Paging, BTreeMap<BoxId, BoxMove>)> = BTreeMap::new();
    let unmoved = BoxMove::default();
    let place = |b: BoxId| -> Option<LaidOut> {
        let r = subtree.boxes.get(&b)?;
        let style = arena.get(b).style();
        let top = content_box_y_strip + r.y;
        Some(LaidOut {
            top,
            h: r.h,
            content_bottom: top + r.h
                - subtree.used_padding(b, style).bottom
                - style.border.bottom.width,
        })
    };
    let lines = |b: BoxId| -> Vec<(f32, f32)> {
        let Some(laid) = place(b).filter(|_| has_inline_children(arena, b)) else {
            return Vec::new();
        };
        let style = arena.get(b).style();
        let content_top = laid.top + subtree.used_padding(b, style).top + style.border.top.width;
        measurer.cached_for_box(b).map_or_else(Vec::new, |inline| {
            line_extents(inline)
                .map(|(y, h)| (content_top + y, h))
                .collect()
        })
    };
    let layout = ArtworkLayout {
        arena,
        place: &place,
        lines: &lines,
        has_columns: &|_| false,
    };
    for box_id in &paint_order {
        let rect = &subtree.boxes[box_id];
        let bx = content_box_x_strip + rect.x;
        let by_strip = content_box_y_strip + rect.y;
        let root = artwork
            .out_of_flow
            .root(*box_id)
            .filter(|root| !paging.is_whole() && subtree.boxes.contains_key(root));
        let (paging, own_move) = root.map_or((paging, &unmoved), |root| {
            let (paging, moves) = artwork_pages.entry(root).or_insert_with(|| {
                let art = &subtree.boxes[&root];
                let container = artwork
                    .out_of_flow
                    .anchor(root)
                    .and_then(|anchor| subtree.boxes.get(&anchor))
                    .or_else(|| subtree.boxes.get(&cell_id));
                let paging = container.map_or(paging, |c| {
                    artwork.paging_in_cell(
                        (content_box_y_strip + c.y, c.h),
                        StripBox {
                            x: content_box_x_strip + art.x,
                            top: content_box_y_strip + art.y,
                            w: art.w,
                            h: art.h,
                        },
                    )
                });
                (paging, artwork.moves(paging, root, &layout))
            });
            (*paging, moves.get(box_id).unwrap_or(&unmoved))
        });
        let style = arena.get(*box_id).style();
        let bw = rect.w;
        let bh = rect.h + own_move.growth;
        // Where a line of this box goes, given its place before the moves.
        let line_at = |top: f32| paging.locate(top + own_move.lines.at(top));
        let unmoved_strip = by_strip;
        let by_strip = by_strip + own_move.shift;
        let (page_idx, page_y) = paging.locate(by_strip);
        if let Some(bg) = style.background_color.as_ref() {
            push(
                page_idx,
                Fragment::Rect(RectFragment {
                    x: bx,
                    y: page_y,
                    w: bw,
                    h: bh,
                    fill: Some(bg.clone()),
                    spot: style.background_spot.clone(),
                    overprint_fill: resolve_overprint_fill_non_text(style),
                    radii: clamp_radii_to_box(style.border_radii, bw, bh),
                }),
                dropped,
            );
        }
        let edges = border_edges_from(&style.border);
        if edges.any_visible() {
            push(
                page_idx,
                Fragment::Border(BorderFragment {
                    x: bx,
                    y: page_y,
                    w: bw,
                    h: bh,
                    edges,
                    radii: clamp_radii_to_box(style.border_radii, bw, bh),
                    overprint_stroke: resolve_overprint_stroke(style),
                }),
                dropped,
            );
        }
        // Issue 270 — `Box::Image` inside a block-bearing cell sub-tree.
        // Mirrors the main-walk image arm (search `Fragment::Image`):
        // emit a `Fragment::Image` referencing the box's `image_idx`,
        // sized by `resolve_object_fit` against the sub-layout rect.
        // The sub-tree iteration would otherwise drop image (and SVG)
        // boxes — the loop only emits backgrounds + borders + inline
        // glyphs, so an `<img>` inside `<td>` (alongside any block
        // sibling) rendered as nothing pre-Issue-270.
        if let Box::Image {
            image_idx,
            intrinsic_w,
            intrinsic_h,
            ..
        } = arena.get(*box_id)
        {
            let fit = resolve_object_fit(
                bx,
                page_y,
                bw,
                bh,
                otisk_layout::px_to_pt(*intrinsic_w as f32),
                otisk_layout::px_to_pt(*intrinsic_h as f32),
                style.object_fit,
                style.object_position,
            );
            let orientation = resolve_image_orientation(
                &arena.images[image_idx.idx()].decoded,
                style.image_orientation,
            );
            push(
                page_idx,
                Fragment::Image(crate::fragment::ImageFragment {
                    x: fit.dst_x,
                    y: fit.dst_y,
                    w: fit.dst_w,
                    h: fit.dst_h,
                    clip_box: fit.clip,
                    image_idx: *image_idx,
                    orientation,
                }),
                dropped,
            );
        }
        // Issue 350 — `Box::Table { kind: Wrapper }` inside a
        // block-bearing cell sub-tree: paint the nested table's
        // content (caption, cells, collapsed edges) at the wrapper's
        // sub-layout rect. The wrapper's own background + border were
        // already emitted by the generic Rect/Border arms above (same
        // painter order the main walk gives a top-level wrapper: the
        // per-box walk paints its decoration, the table-emit loop
        // paints the grid on top). The nested wrapper has no entry in
        // the MAIN taffy tree (it's a leaf of the cell's sub-layout),
        // so the per-`tl` emit loop's `tree.boxes` lookup skips it —
        // pre-350 that skip was the "nested tables render NOTHING"
        // paint bug. Depth-2 nesting recurses naturally: the nested
        // table's own block-bearing cells route back through
        // `emit_cell_at` → this function.
        if matches!(
            arena.get(*box_id),
            Box::Table {
                kind: TableKind::Wrapper,
                ..
            }
        ) {
            if let Some(tl) = wrapper_index.get(box_id).map(|i| &table_layouts[*i]) {
                emit_nested_table_at(
                    arena,
                    measurer,
                    push,
                    dropped,
                    tl,
                    bx,
                    by_strip,
                    paging,
                    artwork,
                    colored_bg_ancestor_set,
                    table_layouts,
                    wrapper_index,
                );
            }
        }
        // Inline-bearing blocks inside the cell sub-tree carry their
        // glyphs via the inline measurer cache (the sub-tree's measure
        // closure consults the measurer keyed by BoxId). Paint each
        // cached line + glyph relative to this block's content-box
        // origin.
        if has_inline_children(arena, *box_id) {
            // Issue 357 — percent padding inside the cell sub-layout
            // reads through the sub-tree's used (taffy-resolved)
            // values.
            let used_pad_b = subtree.used_padding(*box_id, style);
            let pad_lr_b = used_pad_b.left + used_pad_b.right;
            let bw_lr_b = style.border.left.width + style.border.right.width;
            let inner_w = (bw - pad_lr_b - bw_lr_b).max(0.0);
            let inset_top_b = used_pad_b.top + style.border.top.width;
            let inset_left_b = used_pad_b.left + style.border.left.width;
            // Issue 335 — fall back to the most-recent-width cache
            // entry when the exact-width lookup misses. The sub-
            // layout's measure closure was invoked at taffy's
            // UN-rounded available width, while `inner_w` derives from
            // the rounded `rect.w` — the same DEVIATION 45.6 pitfall
            // [`EngineInlineMeasurer::cached_for_box`] documents for
            // the main glyph walk (which switched long ago). Without
            // the fallback a nested inline-bearing block inside a
            // block-bearing cell silently emitted NO glyphs whenever
            // the bits differed (e.g. any inset float parent — the
            // Issue 335 probe).
            let inline = measurer
                .cached(*box_id, inner_w)
                .or_else(|| measurer.cached_for_box(*box_id));
            if let Some(inline) = inline {
                // `-gs-inline-decoration-layer: block`: every inline-span
                // decoration of the block first, then the lines' content
                // (same order as the main walk).
                let decorations_first =
                    style.inline_decoration_layer == InlineDecorationLayerValue::Block;
                if decorations_first {
                    for line in &inline.line_fragments {
                        let line_top_strip = unmoved_strip + inset_top_b + line.y_top;
                        let (line_page_idx, page_line_top) = line_at(line_top_strip);
                        emit_inline_span_decorations(
                            arena,
                            line,
                            bx + inset_left_b,
                            page_line_top,
                            &mut |frag: Fragment| {
                                push(line_page_idx, frag, dropped);
                            },
                        );
                    }
                }
                for line in &inline.line_fragments {
                    let line_top_strip = unmoved_strip + inset_top_b + line.y_top;
                    let (line_page_idx, page_line_top) = line_at(line_top_strip);
                    let page_x_origin = bx + inset_left_b;
                    // Issue 339 — inline-block decoration inside a cell
                    // sub-tree, mirroring the main-walk emit: before
                    // the replaced elements and the glyphs of the line.
                    emit_inline_block_decorations(
                        arena,
                        line,
                        page_x_origin,
                        page_line_top,
                        &mut |frag: Fragment| {
                            push(line_page_idx, frag, dropped);
                        },
                    );
                    // Issue 382 — styled inline-span decoration in this
                    // sub-tree (cell / blockquote / aside flow), same
                    // per-line-fragment emit as the main walk. Before
                    // the line's content (or all of them before the
                    // first line, above).
                    if !decorations_first {
                        emit_inline_span_decorations(
                            arena,
                            line,
                            page_x_origin,
                            page_line_top,
                            &mut |frag: Fragment| {
                                push(line_page_idx, frag, dropped);
                            },
                        );
                    }
                    // Issue 265 — atomic inline `<svg>` placements
                    // inside a cell sub-tree, mirroring the main-walk
                    // emit (see the `atomic_svg_placements` loop near
                    // line 2479). Each placement emits one
                    // `Fragment::Image` at the line-baseline-aligned
                    // position.
                    for placement in &line.atomic_svg_placements {
                        let svg_x = page_x_origin + placement.x;
                        let svg_y = page_line_top + placement.baseline_top_pt;
                        // The viewBox maps into the laid-out box.
                        let (dst_x, dst_y, dst_w, dst_h, clip_box) = svg_viewport_fit(
                            arena,
                            placement.box_id,
                            svg_x,
                            svg_y,
                            placement.outer_w_pt,
                            placement.outer_h_pt,
                        )
                        .map_or(
                            (
                                svg_x,
                                svg_y,
                                placement.outer_w_pt,
                                placement.outer_h_pt,
                                None,
                            ),
                            |f| (f.dst_x, f.dst_y, f.dst_w, f.dst_h, f.clip),
                        );
                        push(
                            line_page_idx,
                            Fragment::Image(crate::fragment::ImageFragment {
                                x: dst_x,
                                y: dst_y,
                                w: dst_w,
                                h: dst_h,
                                clip_box,
                                image_idx: placement.image_idx,
                                // Inline SVG carrier — no EXIF; identity.
                                orientation: crate::fragment::ImagePlacementOrientation::default(),
                            }),
                            dropped,
                        );
                    }
                    for g in &line.glyphs {
                        let page_x = page_x_origin + g.x;
                        let overprint_fill = resolve_overprint_fill_text(
                            style,
                            &g.color,
                            *box_id,
                            colored_bg_ancestor_set,
                        );
                        let glyph_y = page_line_top + g.y_offset_pt;
                        for shadow in style.text_shadow.iter().rev() {
                            let sx = page_x + shadow.offset_x;
                            let sy = glyph_y + shadow.offset_y;
                            let shadow_inner = InlineGlyph {
                                x: sx,
                                color: shadow.color.clone(),
                                ..g.clone()
                            };
                            push(
                                line_page_idx,
                                Fragment::Glyph(PlacedGlyph {
                                    x: sx,
                                    y: sy,
                                    glyph: shadow_inner,
                                    overprint_fill: None,
                                }),
                                dropped,
                            );
                        }
                        let inner = InlineGlyph {
                            x: page_x,
                            ..g.clone()
                        };
                        push(
                            line_page_idx,
                            Fragment::Glyph(PlacedGlyph {
                                x: page_x,
                                y: glyph_y,
                                glyph: inner,
                                overprint_fill,
                            }),
                            dropped,
                        );
                    }
                    // Issue 352 — abs descendants of inline-blocks
                    // inside a cell sub-tree, mirroring the main-walk
                    // emit (positioned content paints above the
                    // in-flow glyphs).
                    emit_inline_block_abs_children(
                        arena,
                        line,
                        &inline.inline_block_fragments,
                        page_x_origin,
                        page_line_top,
                        colored_bg_ancestor_set,
                        &mut |frag: Fragment| {
                            push(line_page_idx, frag, dropped);
                        },
                    );
                }
            }
        }
    }
}

/// Issue 350 — paint a nested table wrapper found inside a
/// block-bearing cell's sub-layout.
///
/// `origin_x_strip` / `origin_y_strip` give the wrapper's border-box
/// top-left in page-x / flat-strip coordinates (`margins.left` already
/// included on the x axis — the sub-tree walk accumulated it). The
/// emit sequence mirrors the main per-`tl` loop offset into the
/// sub-tree coordinate space: caption (background + cached glyphs) →
/// cells via [`emit_cell_at`] (mutual recursion — a nested table's own
/// block-bearing cells handle depth-2 nesting) → collapsed-edge
/// post-pass via [`emit_collapsed_edge_slot`].
///
/// Deliberately NOT mirrored from the main loop (v1 scope, documented
/// here so the divergence is auditable):
///
///   * **Row-break offsets / thead-tfoot page replay.** A nested table
///     lives inside a cell, and the outer table's row-break pass moves
///     a straddling row — cell content included — to the next page as
///     a unit (CSS Fragmentation 3 §5.1 rows avoid breaks). The nested
///     grid therefore never straddles a page boundary on its own, and
///     each fragment's `locate(...)` lands on the host row's page.
///   * **Rounded collapsed-outer-edge folding (Issue 89).** A nested
///     `border-collapse: collapse` table with `border-radius` keeps
///     square per-edge strokes (the main loop's rounded-outer special
///     case is an optimisation for the top-level paint path).
///   * **Issue 276 `overflow: hidden` cell dropping.** The HOST cell's
///     placement already went through the outer loop's clip gate; a
///     nested table inherits its host cell's disposition.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_nested_table_at(
    arena: &BoxArena,
    measurer: &EngineInlineMeasurer<'_>,
    push: &mut dyn FnMut(usize, Fragment, &mut u32),
    dropped: &mut u32,
    tl: &TableLayout,
    origin_x_strip: f32,
    origin_y_strip: f32,
    paging: Paging,
    artwork: &ArtworkPages<'_>,
    colored_bg_ancestor_set: &std::collections::BTreeSet<BoxId>,
    table_layouts: &[TableLayout],
    wrapper_index: &BTreeMap<BoxId, usize>,
) {
    // -- Caption (Issue 340 — `cap.y` already encodes top vs bottom
    //    stacking; no row-break offset applies inside a cell).
    if let Some(cap) = tl.caption {
        let cap_top_strip = origin_y_strip + cap.y;
        let (page_idx, page_y) = paging.locate(cap_top_strip);
        let cap_style = arena.get(cap.caption_id).style();
        if let Some(bg) = cap_style.background_color.as_ref() {
            push(
                page_idx,
                Fragment::Rect(RectFragment {
                    x: origin_x_strip + cap.x,
                    y: page_y,
                    w: cap.w,
                    h: cap.h,
                    fill: Some(bg.clone()),
                    spot: cap_style.background_spot.clone(),
                    overprint_fill: resolve_overprint_fill_non_text(cap_style),
                    radii: clamp_radii_to_box(cap_style.border_radii, cap.w, cap.h),
                }),
                dropped,
            );
        }
        // Caption inline content from the cache primed at the nested
        // table's resolved width (the layout pass measured it there).
        if let Some(inline) = measurer.cached(cap.caption_id, tl.width) {
            for line in &inline.line_fragments {
                let line_top_strip = cap_top_strip + line.y_top;
                let (line_page_idx, page_line_top) = paging.locate(line_top_strip);
                let page_x_origin = origin_x_strip + cap.x;
                for g in &line.glyphs {
                    let page_x = page_x_origin + g.x;
                    let overprint_fill = resolve_overprint_fill_text(
                        cap_style,
                        &g.color,
                        cap.caption_id,
                        colored_bg_ancestor_set,
                    );
                    let glyph_y = page_line_top + g.y_offset_pt;
                    // Issue 207 — `text-shadow` under each caption
                    // glyph; same reverse-iteration + blur-ignore as
                    // the main caption loop.
                    for shadow in cap_style.text_shadow.iter().rev() {
                        let sx = page_x + shadow.offset_x;
                        let sy = glyph_y + shadow.offset_y;
                        let shadow_inner = InlineGlyph {
                            x: sx,
                            color: shadow.color.clone(),
                            ..g.clone()
                        };
                        push(
                            line_page_idx,
                            Fragment::Glyph(PlacedGlyph {
                                x: sx,
                                y: sy,
                                glyph: shadow_inner,
                                overprint_fill: None,
                            }),
                            dropped,
                        );
                    }
                    let inner = InlineGlyph {
                        x: page_x,
                        ..g.clone()
                    };
                    push(
                        line_page_idx,
                        Fragment::Glyph(PlacedGlyph {
                            x: page_x,
                            y: glyph_y,
                            glyph: inner,
                            overprint_fill,
                        }),
                        dropped,
                    );
                }
            }
        }
    }

    // -- Cells. `emit_cell_at` adds `margins.left` to `wrapper_x`
    //    internally; `origin_x_strip` already carries it, so deduct it
    //    here rather than fork the cell emitter's coordinate contract.
    for (cell_id, cell) in &tl.cells {
        emit_cell_at(
            arena,
            measurer,
            push,
            dropped,
            *cell_id,
            cell,
            origin_x_strip - paging.margins.left,
            origin_y_strip + cell.y,
            paging,
            artwork,
            tl.collapsed_edges.is_some(),
            colored_bg_ancestor_set,
            &tl.cell_subtrees,
            table_layouts,
            wrapper_index,
        );
    }

    // -- Collapsed-border post-pass (Issue 61): cells first, then
    //    edges, matching the main painter-order invariant.
    if let Some(edges) = &tl.collapsed_edges {
        for row in &edges.horizontals {
            for slot in row.iter().flatten() {
                if slot.is_visible() {
                    emit_collapsed_edge_slot(
                        slot,
                        true,
                        origin_y_strip,
                        origin_x_strip,
                        paging,
                        push,
                        dropped,
                    );
                }
            }
        }
        for row in &edges.verticals {
            for slot in row.iter().flatten() {
                if slot.is_visible() {
                    emit_collapsed_edge_slot(
                        slot,
                        false,
                        origin_y_strip,
                        origin_x_strip,
                        paging,
                        push,
                        dropped,
                    );
                }
            }
        }
    }
}
