//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 57 — one figure-float's resolved on-page position.
///
/// `delta_x` / `delta_y` are added to every fragment whose originating
/// `BoxId` is the float or any descendant of the float, so a single
/// taffy-laid subtree shifts as one rigid block onto the float's
/// target rect (margin-aligned, baseline-stacked when more than one
/// float on the same side).
///
/// The vertical extent `(y_top, y_bot)` is in content-strip
/// coordinates (post-shift, pre-page-split); the inline pipeline
/// narrows lines whose y-range intersects `[y_top, y_bot)`. `right_x`
/// is the right edge after shift (also content-strip space), used by
/// the per-side narrowing.
#[derive(Clone, Debug)]
pub(crate) struct FloatPlacement {
    /// Issue 298 — the originating float's `BoxId`. Carried so the
    /// emit walk can look up the float's own flow offset
    /// (`block_offsets[box_id]`) and lift the zone's content-strip
    /// `y_top` / `y_bot` into the same **flowed multi-page strip**
    /// y-space the inline-bearing blocks are compared in. Without this
    /// the zone (content-strip y, no flow offset) and the block
    /// (`rect.y + offset`, flowed) live in different frames, so a
    /// float on page N leaks its narrowing onto page N+1 (symptom B).
    pub(crate) box_id: BoxId,
    /// Side of the containing block this float was placed against.
    pub(crate) side: otisk_style::css::property::FloatValue,
    /// X-shift applied to every descendant fragment (taffy's resolved
    /// x → margin-aligned x).
    pub(crate) delta_x: f32,
    /// Y-shift applied to every descendant fragment (taffy's resolved
    /// y → stacked-after-previous-same-side-float y). Always >= 0 in
    /// the Phase 3 implementation (the float never moves up).
    pub(crate) delta_y: f32,
    /// Shifted left edge in content-strip coordinates (page-x space —
    /// already includes `margins.left` and the per-side snap).
    pub(crate) left_x: f32,
    /// Shifted right edge in content-strip coordinates.
    pub(crate) right_x: f32,
    /// Shifted top edge in content-strip y-space (no flow offset yet).
    pub(crate) y_top: f32,
    /// Shifted bottom edge in content-strip y-space.
    pub(crate) y_bot: f32,
    /// Issue 302 — the float's own `margin-left` / `margin-right` (the
    /// intended gutter between the float and the wrapped body text). The
    /// CSS 2.1 §9.5 line-box exclusion uses the float's **margin box**,
    /// so a `float: left` with `margin-right` pushes wrapped lines that
    /// much further right, and a `float: right` with `margin-left` pulls
    /// the wrapped-line right edge that much further left. Both default
    /// to `0.0` for the pre-Issue-302 float fixtures (margin-free
    /// figures), keeping their goldens / the WASM-parity baseline
    /// byte-identical. Applied only to the axis-aligned (border-box)
    /// narrowing path — a `shape-outside` float's margin maps through
    /// `shape-margin`, which is a separate axis left untouched here.
    pub(crate) margin_left: f32,
    pub(crate) margin_right: f32,
    /// Issue 110 (closes 93.A) — resolved `shape-outside` value for
    /// the float. [`ShapeOutside::None`] (the default) drops back to
    /// axis-aligned border-box wrapping (the pre-Issue-110 behaviour
    /// preserved for the WASM-parity baseline). Non-`None` values
    /// route per-line narrowing through [`shape_x_extent_for_line`]
    /// instead of the rect-based intersection.
    pub(crate) shape: otisk_style::css::property::ShapeOutside,
}

/// Issue 57 — compute every figure float's `FloatPlacement` + a
/// per-floated-`BoxId` descendant map.
///
/// Returns a `(BoxId → FloatPlacement)` lookup keyed on **every** box
/// that should shift with the float (the float box itself plus every
/// descendant in the float's subtree). The exclusion-zone vector is a
/// document-order list of placements used by the inline-pipeline
/// re-shape pass.
///
/// Algorithm (Issue 334 — band-based CSS 2.1 §9.5.1 placement; the
/// pinned supported subset lives in [`otisk_layout::float_band`]):
///
/// 1. Walk `floats` in document order.
/// 2. For each entry, look up the float's taffy rect (parent-relative
///    coords already baked into `tree.boxes[box_id]`).
/// 3. Pick the target `(target_x, target_y)` via
///    [`otisk_layout::float_band::place_float`]:
///    * the candidate top is `max(non-float baseline, containing
///      block's content top)` (rules 4 + 6),
///    * a same-side float goes BESIDE the previous one when its margin
///      box fits on the band, else drops below the shortest blocking
///      float (rules 1-3, 5, 7),
///    * `clear` on the float itself lowers the candidate below the
///      cleared side's float bottoms (§9.5.2).
/// 4. Compute the delta. Stamp every descendant of the float with the
///    same delta (descendants travel as one rigid subtree).
pub(crate) fn compute_float_placements(
    arena: &BoxArena,
    tree: &otisk_layout::block::LayoutTree,
    floats: &[otisk_box_tree::FloatEntry],
    column_layouts: &[ColumnLayout],
    shrink_to_fit: &BTreeMap<BoxId, f32>,
    drop_cap_paint_delta_y: &BTreeMap<BoxId, f32>,
) -> (BTreeMap<BoxId, FloatPlacement>, Vec<FloatPlacement>) {
    use otisk_style::css::property::FloatValue;
    let mut out: BTreeMap<BoxId, FloatPlacement> = BTreeMap::new();
    let mut zones: Vec<FloatPlacement> = Vec::new();
    if floats.is_empty() {
        return (out, zones);
    }

    // Issue 151 — column-aware float placement. CSS Multi-column 1
    // §3.5: a float declared inside a `column-count: N` container
    // anchors to the edge of its DECLARING COLUMN (the column the
    // float lives in by source order), not to the container's outer
    // edge. Pre-Issue-151 the engine snapped every float to the
    // page-content edge — for a page-stretched multi-column container
    // that coincided with the LAST column's right edge, so a
    // `float: right` declared as the FIRST child of `.cols` painted
    // inside column 1 instead of column 0 (Phase 6 visual diff
    // diagnosis, ~61k pixel delta against Chrome). With column-aware
    // anchoring the float lands in column 0 and the in-flow text of
    // column 0 wraps around it on the float's left side; column 1
    // paints at its natural origin, unaffected.
    //
    // We precompute two structures (a float walks up the arena with
    // `arena.parent` to find its nearest multi-column ancestor):
    //   1. A `BoxId → ColumnLayout index` map keyed on every
    //      descendant of a multi-column container (built from the
    //      container's `inline_overrides` keys plus a separate walk
    //      of the container subtree so float boxes — which are
    //      block-level and don't appear in `inline_overrides` — are
    //      also resolvable).
    //   2. The float → declaring-column-index map, computed below
    //      per-float by walking the in-flow content order.
    let mc_ancestor_for_float: BTreeMap<BoxId, usize> = {
        let mut m: BTreeMap<BoxId, usize> = BTreeMap::new();
        for entry in floats {
            // Walk up from the float to its nearest multi-column
            // container. The float entry itself is a `Box::Block`
            // (figure floats route through `Display::Block`); a
            // multi-column container is identified by appearing as
            // a `column_layouts[i].container`.
            let mc_lookup: BTreeMap<BoxId, usize> = column_layouts
                .iter()
                .enumerate()
                .map(|(i, cl)| (cl.container, i))
                .collect();
            let mut cur = arena.parent(entry.box_id);
            while let Some(pid) = cur {
                if let Some(&i) = mc_lookup.get(&pid) {
                    m.insert(entry.box_id, i);
                    break;
                }
                cur = arena.parent(pid);
            }
        }
        m
    };

    // Issue 93 (57.2) — "lift to non-float baseline".
    //
    // Taffy lays floats out as ordinary block siblings, so a `float:
    // left` followed by a `float: right` ends up stacked vertically
    // (R at y = L_taffy_y + L_height). The spec says floats rise to
    // the top of their containing block, subject only to clearance and
    // SAME-side stacking. An opposite-side float should be ABLE to sit
    // at the same y as a preceding opposite-side float.
    //
    // Compute the "non-float baseline" `nf_bot` per float entry: the
    // maximum `taffy_y + taffy_h` of every block that (a) appears
    // before this float in BoxId order AND (b) is not itself a float
    // (nor a descendant of one). That value is the y this float MAY
    // NOT rise above (since lifting it past would overlap non-floated
    // content). A float's final candidate y becomes the larger of
    // `nf_bot` and the per-side `same_side_stack_bot`.
    let float_id_set: std::collections::BTreeSet<BoxId> = floats.iter().map(|e| e.box_id).collect();
    let float_top_ancestor: BTreeMap<BoxId, BoxId> = {
        let mut m = BTreeMap::new();
        stamp_float_top_ancestor(arena, arena.root, None, &float_id_set, &mut m);
        m
    };
    // For each float box_id, compute the non-float baseline y as the
    // max bottom of every preceding (in BoxId order) non-float block.
    let mut nf_baseline: BTreeMap<BoxId, f32> = BTreeMap::new();
    let mut running_nf_bot: f32 = 0.0;
    // Walk every taffy-known box in BoxId order so the baseline
    // monotonically accumulates non-float contributions.
    let mut ids_sorted: Vec<BoxId> = tree.boxes.keys().copied().collect();
    ids_sorted.sort_by_key(|id| id.0);
    for id in &ids_sorted {
        if float_id_set.contains(id) {
            nf_baseline.insert(*id, running_nf_bot);
            continue;
        }
        if float_top_ancestor.contains_key(id) {
            // Descendant of a float — skip, doesn't contribute to the
            // non-float baseline.
            continue;
        }
        if let Some(r) = tree.boxes.get(id) {
            let bot = r.y + r.h;
            if bot > running_nf_bot {
                running_nf_bot = bot;
            }
        }
    }

    // Issue 334 — placed float bands (CSS 2.1 §9.5.1; the supported
    // subset is pinned in `otisk_layout::float_band`). Replaces the
    // pre-334 per-side stacked-bottom trackers: a new same-side float
    // now goes BESIDE the previous one when its margin box fits on the
    // band (rule 3) and drops below the shortest blocking float
    // otherwise, instead of unconditionally stacking downward. The
    // band list is global; the helper scopes interactions to each
    // float's anchoring span (page strip vs declaring column).
    let mut bands: Vec<otisk_layout::float_band::FloatBand> = Vec::new();

    for entry in floats {
        let Some(rect) = tree.boxes.get(&entry.box_id).copied() else {
            continue;
        };
        // Issue 298 — CSS 2.1 §10.3.5: a float with `width: auto` is
        // sized **shrink-to-fit**, NOT stretched to its containing
        // block. Taffy lays a `Box::Block` float out at the full
        // content width (`rect.w == content_width`), which is correct
        // for in-flow blocks but wrong for floats — the `::first-letter`
        // drop cap (a single-glyph floated block) then carries a
        // 306 pt-wide exclusion zone and swallows its own paragraph's
        // entire measure, so the lines never indent and the cap glyph
        // overlaps the text (symptom A). When the float's style declares
        // an explicit inline-size we keep taffy's width; otherwise we
        // clamp to the pre-measured shrink-to-fit content width (border-
        // box: content extent + horizontal padding + border). The
        // figure floats in the gallery all set an explicit `width`, so
        // their zones are unchanged (the map only carries auto-width
        // floats) and the existing float goldens / WASM-parity baseline
        // stay byte-identical.
        let w = shrink_to_fit
            .get(&entry.box_id)
            .copied()
            .map_or(rect.w, |stf| stf.min(rect.w));
        let h = rect.h;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        // Issue 110 (closes 93.A) — capture the float's resolved
        // `shape-outside` value. The default (`ShapeOutside::None`)
        // restores the pre-Issue-110 axis-aligned-rect behaviour so
        // the WASM-parity baseline stays byte-identical. For
        // `Circle { cx: NaN, cy: NaN }` (parser sentinel for
        // omitted `at <pos>`), we fill in the float's geometric
        // center in local content-box coordinates here so the
        // per-line intersection only sees fully-resolved values.
        let raw_shape = arena.get(entry.box_id).style().shape_outside.clone();
        let shape = match raw_shape {
            otisk_style::css::property::ShapeOutside::Circle { r, cx, cy }
                if cx.is_nan() || cy.is_nan() =>
            {
                otisk_style::css::property::ShapeOutside::Circle {
                    r,
                    cx: w * 0.5,
                    cy: h * 0.5,
                }
            }
            other => other,
        };
        // Containing-block bounds. Phase 3 anchors floats to the
        // PAGE's content area (not the nearest block). The Phase 4
        // refinement that respects an inner block's effective inline
        // bounds is filed as DEVIATIONS.md 57.6.
        //
        // Issue 151 — for a float whose nearest block ancestor is a
        // multi-column container, the anchor is the DECLARING
        // COLUMN's edge (CSS Multi-column 1 §3.5), not the page-
        // content edge. We resolve the declaring column index from
        // source order (see `declaring_column_for_float`) and offset
        // `(page_left, page_right_minus_w)` by the column's strip x.
        let root_w = tree
            .boxes
            .get(&arena.root)
            .map_or(rect.w, |r| r.w.max(rect.w));
        let (anchor_left, anchor_right_minus_w) =
            if let Some(&cl_idx) = mc_ancestor_for_float.get(&entry.box_id) {
                let cl = &column_layouts[cl_idx];
                let col_idx = declaring_column_for_float(arena, cl, entry.box_id)
                    .min(cl.column_count.saturating_sub(1));
                // Multi-column container is itself laid out by taffy at
                // some `(container_x, container_y)`. The container's
                // content-box left equals the container's rect.x (taffy
                // gives border-box origin but our containers carry no
                // border/padding in Phase 7 fixtures — and even if they
                // did, the per-column x_offset is local to the
                // container's content-box). The column's strip-x range is
                //   [container.x + col_idx * (col_w + gap),
                //    container.x + col_idx * (col_w + gap) + col_w].
                let container_x = tree.boxes.get(&cl.container).map(|r| r.x).unwrap_or(0.0);
                let col_left = container_x + (col_idx as f32) * (cl.column_width + cl.column_gap);
                let col_right = col_left + cl.column_width;
                (col_left, (col_right - w).max(col_left))
            } else {
                let page_left = 0.0_f32; // content-strip x origin
                                         // tree was laid out at `content_width`; the rect.x of the
                                         // root is 0 so the content strip extends from x=0 to
                                         // x=content_width. We retrieve content_width via the
                                         // root's rect width.
                (page_left, root_w - w)
            };
        let is_left = match entry.side {
            FloatValue::Left => true,
            FloatValue::Right => false,
            // Non-figure values shouldn't reach this list — defensive arm.
            _ => continue,
        };
        // Issue 302 / 334 — the float's own horizontal margins, read
        // up-front because the band placement separates same-band
        // margin boxes by them (CSS 2.1 §9.5: floats never overlap
        // each other's MARGIN boxes). Negative margins clamp to 0 (a
        // negative gutter would let floats/text overlap, which neither
        // the band model nor the exclusion band models).
        let float_style = arena.get(entry.box_id).style();
        // Issue 357 — percent float margins read through the used
        // (taffy-resolved) values.
        let float_margin = tree.used_margin(entry.box_id, float_style);
        let margin_left = float_margin.left.max(0.0);
        let margin_right = float_margin.right.max(0.0);
        // Issue 334 — §9.5.2 clearance on the float itself: a float
        // with `clear` starts below every earlier float on the cleared
        // side(s). Pre-334 this held only by accident (same-side floats
        // always stacked); with band placement it needs the explicit
        // flags.
        let clear_left = matches!(
            float_style.clear,
            otisk_style::css::property::ClearValue::Left
                | otisk_style::css::property::ClearValue::Both
        );
        let clear_right = matches!(
            float_style.clear,
            otisk_style::css::property::ClearValue::Right
                | otisk_style::css::property::ClearValue::Both
        );
        // Phase 3 used `candidate_y = rect.y` (the taffy-assigned
        // sequential y). Phase 4 lifts the float to its non-float
        // baseline so opposite-side simultaneous floats overlap.
        //
        // Issue 334 — CSS 2.1 §9.5.1 rule 4: the float's outer top may
        // not be higher than the top of its CONTAINING BLOCK. The
        // non-float baseline alone let a wrapper's first float rise to
        // the preceding sibling's bottom border edge — painting in the
        // collapsed-margin gap ABOVE its own wrapper (the Issue 333
        // fixture documented the 6-12pt artifact). Clamp the candidate
        // to the nearest block-container ancestor's content-box top.
        let nf_bot = nf_baseline.get(&entry.box_id).copied().unwrap_or(rect.y);
        let cb_top = {
            let mut top = 0.0_f32;
            let mut cur = arena.parent(entry.box_id);
            while let Some(pid) = cur {
                if pid == arena.root {
                    break;
                }
                let is_container = matches!(
                    arena.get(pid),
                    Box::Block { .. }
                        | Box::Flex { .. }
                        | Box::InlineBlock { .. }
                        | Box::Table { .. }
                );
                if is_container {
                    if let Some(r) = tree.boxes.get(&pid) {
                        let ps = arena.get(pid).style();
                        // Issue 357 — used (percent-resolved) padding.
                        top = r.y + ps.border.top.width + tree.used_padding(pid, ps).top;
                        break;
                    }
                }
                cur = arena.parent(pid);
            }
            top
        };
        let candidate_y = nf_bot.max(cb_top);
        // Issue 334 — band-based placement (CSS 2.1 §9.5.1 rules 1-3,
        // 5-7 + §9.5.2 float clearance; see `otisk_layout::float_band`
        // for the pinned subset). The floated `::first-letter` drop cap
        // keeps the legacy edge snap: its vertical placement is
        // overridden by `drop_cap_paint_delta_y` below and its painted
        // band still registers in `bands` so subsequent floats avoid
        // it.
        let pending = otisk_layout::float_band::PendingFloat {
            is_left,
            width: w,
            height: h,
            margin_left,
            margin_right,
            clear_left,
            clear_right,
        };
        let (target_x, target_y) = if drop_cap_paint_delta_y.contains_key(&entry.box_id) {
            let tx = if is_left {
                anchor_left
            } else {
                anchor_right_minus_w
            };
            (tx, candidate_y)
        } else {
            let anchor_right = anchor_right_minus_w + w;
            let bp = otisk_layout::float_band::place_float(
                &pending,
                candidate_y,
                anchor_left,
                anchor_right,
                &bands,
            );
            (bp.x, bp.y)
        };
        let delta_x = target_x - rect.x;
        // Issue 303 — drop-cap vertical alignment. For a floated
        // `::first-letter` we OVERRIDE the CSS 2.1 §9.5.1 non-float-
        // baseline lift with a paint offset that lands the cap's
        // CAP-HEIGHT (top of the uppercase glyph) on the paragraph's
        // first body line cap-height. The override is expressed
        // relative to the float's natural taffy `rect.y` (which
        // coincides with the body's first line-box top, since the cap
        // sits immediately before the body text in normal flow), so we
        // assign `delta_y` directly from the precomputed value rather
        // than from `target_y − rect.y`.
        //
        // The exclusion zone (`y_top` / `y_bot`) is anchored on the
        // PAINTED cap band so the surrounding body lines narrow around
        // where the cap actually renders. For ordinary figure floats
        // `drop_cap_paint_delta_y` carries no entry and the pre-Issue-303
        // `target_y`-based placement is byte-identical.
        let (delta_y, zone_y_top, zone_y_bot) =
            if let Some(&paint_dy) = drop_cap_paint_delta_y.get(&entry.box_id) {
                let painted_top = rect.y + paint_dy;
                // Issue 304 — the cap's BOTTOM margin extends the exclusion
                // band below the painted cap box so the body text that
                // resumes full-width clears the cap by the requested gap.
                // CSS 2.1 §9.5: line-box exclusion clears the float's
                // MARGIN box; for a drop cap `h` (the taffy border box)
                // already folds in the cap's padding-bottom, but the
                // margin lives outside the border box and was previously
                // dropped. Adding it here is what lets a `margin-bottom`
                // on `::first-letter` open a tasteful gap to the resuming
                // line. Negative margins clamp to 0 (a negative gutter
                // would pull text up into the cap, which the band never
                // models). Caps without a bottom margin keep `painted_top
                // + h` verbatim, so the WASM-parity fixtures (whose caps
                // declare none) stay byte-identical.
                let cap_margin_bottom = tree
                    .used_margin(entry.box_id, arena.get(entry.box_id).style())
                    .bottom
                    .max(0.0);
                // Narrow from the body's first line top (rect.y) down to
                // the bottom of the painted cap band PLUS its bottom
                // margin, so line 1 narrows even though the cap ink
                // descends slightly below it and the resuming line clears
                // the requested gap.
                (
                    paint_dy,
                    rect.y.min(painted_top),
                    painted_top + h + cap_margin_bottom,
                )
            } else {
                let dy = target_y - rect.y;
                (dy, target_y, target_y + h)
            };
        // Issue 302 — `margin_left` / `margin_right` (read up-front for
        // the band placement) also ride on the exclusion zone. CSS 2.1
        // §9.5: the line-box exclusion clears the float's MARGIN box,
        // so the declared gutter (`margin-left` on a `float: right`, or
        // `margin-right` on a `float: left`) separates the wrapped body
        // text from the figure.
        let placement = FloatPlacement {
            box_id: entry.box_id,
            side: entry.side,
            delta_x,
            delta_y,
            left_x: target_x,
            right_x: target_x + w,
            y_top: zone_y_top,
            y_bot: zone_y_bot,
            margin_left,
            margin_right,
            shape,
        };
        // Issue 334 — register the placed band so later floats avoid
        // it (rule 3) and never rise above it (rule 5). The zone's
        // y-range is used (for a drop cap that's the PAINTED cap band,
        // mirroring the pre-334 stacked-bottom update; for ordinary
        // floats it equals `target_y .. target_y + h`).
        bands.push(otisk_layout::float_band::FloatBand {
            is_left,
            left: target_x - margin_left,
            right: target_x + w + margin_right,
            y_top: zone_y_top,
            y_bot: zone_y_bot,
        });
        // Stamp every descendant (including the float box itself).
        // The clone keeps the per-shape `Vec<(f32, f32)>` cheap to
        // share — placements are read-only after this point.
        stamp_float_subtree(arena, entry.box_id, &placement, &mut out);
        zones.push(placement);
    }
    (out, zones)
}

/// Issue 153 — multi-column ↔ line-breaker coordination.
///
/// For each `ColumnLayout` whose columns are intruded by an in-column
/// float (CSS Multi-column §3.5), re-shape the affected descendant
/// blocks' inline layouts with per-line target widths that reflect the
/// float's narrowing inside the declaring column. Lines whose y-range
/// overlaps the float wrap at `column_width − float_intrusion`; lines
/// outside resume at the full `column_width`. After re-shaping, the
/// column splitter is re-run on the new inline overrides to recompute
/// per-line column placements.
///
/// Pre-Issue-153 the engine shaped every column at a uniform width and
/// clipped overflowing glyphs at emit time — visible as truncated tail
/// glyphs (e.g. "flo" instead of "float") at the float's left edge.
/// This pass closes that defect while keeping column text-distribution
/// intact: each line still belongs to the column the original uniform-
/// width pass assigned it to (we read per-line column membership from
/// the existing placements), so the column 0 / column 1 text split
/// matches the spec's "float in declaring column" requirement
/// established by Issue 151.
///
/// The re-shape only affects blocks where:
///   1. The block is a descendant of a multi-column container.
///   2. At least one float in `exclusion_zones` (a) is anchored to that
///      container's declaring column AND (b) overlaps that column's
///      x-range.
///   3. The float is not the block itself (a float never wraps around
///      its own content — same guard as the standard inline narrow).
pub(crate) fn reshape_columns_for_in_column_floats(
    arena: &BoxArena,
    tree: &otisk_layout::block::LayoutTree,
    measurer: &EngineInlineMeasurer<'_>,
    column_layouts: &mut [ColumnLayout],
    exclusion_zones: &[FloatPlacement],
    float_placements: &BTreeMap<BoxId, FloatPlacement>,
) {
    use otisk_layout::knuth_plass::LineWidths;

    // Set of float `BoxId`s — used to skip self-narrowing.
    let float_boxes: std::collections::BTreeSet<BoxId> = float_placements.keys().copied().collect();

    for cl in column_layouts.iter_mut() {
        let Some(container_rect) = tree.boxes.get(&cl.container).copied() else {
            continue;
        };
        // Strip-coordinate column ranges: `compute_float_placements`
        // writes float `left_x` / `right_x` in the same content-strip
        // x-space as `container_rect.x + col_idx * (col_w + gap)`.
        let mut column_strips: Vec<(f32, f32)> = Vec::with_capacity(cl.column_count as usize);
        for col_idx in 0..cl.column_count {
            let col_left = container_rect.x + (col_idx as f32) * (cl.column_width + cl.column_gap);
            let col_right = col_left + cl.column_width;
            column_strips.push((col_left, col_right));
        }
        // Per-column intrusions: for each column index, the (left, right)
        // intrusion amounts and the float's y-range in container-local
        // y. Phase 7 scope keys on the worst-case intrusion per side per
        // column (sufficient for the load-bearing fixture; multi-float-
        // per-column would aggregate similarly to the inline-narrow
        // pipeline).
        #[derive(Clone, Copy)]
        struct ColIntrusion {
            left: f32,
            right: f32,
            y_top_local: f32,
            y_bot_local: f32,
        }
        let mut by_column: BTreeMap<u32, Vec<ColIntrusion>> = BTreeMap::new();
        for z in exclusion_zones {
            // The container-local y-range. `z.y_top` / `z.y_bot` are
            // content-strip y from `compute_float_placements`; the
            // container's content-box top in strip-y is `container_rect.y`.
            let y_top_local = z.y_top - container_rect.y;
            let y_bot_local = z.y_bot - container_rect.y;
            if y_bot_local <= 0.0 {
                continue;
            }
            for (col_idx, &(col_left, col_right)) in column_strips.iter().enumerate() {
                if z.right_x <= col_left || z.left_x >= col_right {
                    continue;
                }
                // Issue 153 — scoped to RIGHT-float intrusions only.
                // The pre-Issue-153 left-float path (Issue 110's
                // `col_narrow_left` shift + emit-time clip) was the
                // approved baseline for `float_multicolumn.golden.png`
                // and other fixtures; widening the K-P re-shape to
                // left floats would require regenerating multiple
                // unrelated goldens (each producing slightly different
                // break points). Issue 153's load-bearing defect is
                // the right-float tail-glyph truncation in
                // `float_right_in_column`; scoping the re-shape to the
                // right side keeps the change surface focused on that
                // single fixture's regression.
                if !matches!(z.side, otisk_style::css::property::FloatValue::Right) {
                    continue;
                }
                let intrusion_right = (col_right - z.left_x).max(0.0);
                if intrusion_right <= 0.0 {
                    continue;
                }
                by_column
                    .entry(col_idx as u32)
                    .or_default()
                    .push(ColIntrusion {
                        left: 0.0,
                        right: intrusion_right,
                        y_top_local,
                        y_bot_local,
                    });
            }
        }
        if by_column.is_empty() {
            continue;
        }
        // Re-shape every inline-bearing descendant that has at least
        // one line in an affected column. Collect first to avoid a
        // borrow-clash on `cl` while we walk the placements map.
        let mut blocks_to_reshape: Vec<BoxId> = Vec::new();
        {
            let mut seen: std::collections::BTreeSet<BoxId> = std::collections::BTreeSet::new();
            for (&(block_id, _), p) in &cl.placements {
                if float_boxes.contains(&block_id) {
                    continue;
                }
                if by_column.contains_key(&p.column_index) && seen.insert(block_id) {
                    blocks_to_reshape.push(block_id);
                }
            }
        }
        if blocks_to_reshape.is_empty() {
            continue;
        }
        for block_id in &blocks_to_reshape {
            // Compute per-line widths from the EXISTING placements.
            // The pre-Issue-153 column split assigned each line to a
            // column at uniform width; we honour that assignment when
            // deriving the float-band overlap (the line's
            // `y_in_column` is local to its column's batch). Lines in
            // a column with no intrusion stay at `col_w`; lines in an
            // affected column inside the float's y-band shrink to
            // `col_w − intrusion`.
            let Some(existing) = cl.inline_overrides.get(block_id) else {
                continue;
            };
            // Gather (line_idx, placement) for this block in line order.
            let mut line_placements: Vec<(usize, LinePlacement)> = Vec::new();
            for (&(b, line_idx), p) in &cl.placements {
                if b == *block_id {
                    line_placements.push((line_idx, *p));
                }
            }
            line_placements.sort_by_key(|(i, _)| *i);
            // Derive per-line width for each existing line.
            let mut widths: Vec<f32> = Vec::with_capacity(line_placements.len());
            for (line_idx, placement) in &line_placements {
                let line_top =
                    placement.y_in_column + (placement.batch_index as f32) * cl.column_height;
                // Line height ≈ next line's top - this line's top
                // (final line falls back to total height).
                let line_bot = if *line_idx + 1 < existing.line_fragments.len() {
                    existing.line_fragments[*line_idx + 1].y_top
                        - existing.line_fragments[*line_idx].y_top
                        + line_top
                } else {
                    existing.total_height_pt - existing.line_fragments[*line_idx].y_top + line_top
                };
                let mut max_intrusion = 0.0_f32;
                if let Some(intrusions) = by_column.get(&placement.column_index) {
                    for it in intrusions {
                        // Container-local y overlap.
                        if line_top >= it.y_bot_local || line_bot <= it.y_top_local {
                            continue;
                        }
                        let total = it.left + it.right;
                        if total > max_intrusion {
                            max_intrusion = total;
                        }
                    }
                }
                let line_width = (cl.column_width - max_intrusion).max(1.0);
                widths.push(line_width);
            }
            // Apply a small safety margin (~0.5pt) — the line-breaker
            // measures glue at ideal width but glyph advance is read
            // from rustybuzz directly. The shrink keeps the chosen
            // break flush against the narrowed edge without crossing
            // it. Empirically aligns with the `slack` constants in
            // `issue_136_*` tests.
            for w in widths.iter_mut() {
                *w = (*w - 0.5).max(1.0);
            }
            let line_widths = LineWidths::PerLine {
                widths,
                fallback: cl.column_width.max(1.0),
            };
            let new_layout = measurer.layout_per_line(*block_id, &line_widths);
            cl.inline_overrides.insert(*block_id, new_layout);
        }
        // Re-run the column splitter on the updated overrides.
        // Issue 191 — `redistribute_lines` widened to read the
        // `LayoutTree` (it needs the container's content-box width
        // to record `SpannerPlacement::outer_width`).
        redistribute_lines(arena, tree, cl);
    }
}

/// Issue 303 — the body first-line cap-height offset for a drop-cap
/// float's paragraph: `body_ascent − body_cap_height` in points,
/// measured down from the body line-box top.
///
/// A floated `::first-letter` drop cap inherits the *pseudo-element's*
/// font (large, bold), but it must align its cap-height with the
/// *paragraph body* text's cap-height. The body face is resolved from
/// the drop-cap float's parent block — the originating paragraph — whose
/// computed `font-family` / `font-size` / `font-weight` carry the body
/// typography. Returns `0.0` when the parent block is missing or its
/// face has a degenerate `unitsPerEm` (the caller then aligns the cap
/// ink-top with the body line-box top, an acceptable fallback).
pub(crate) fn drop_cap_body_cap_offset(
    arena: &BoxArena,
    cap_box: &BoxId,
    font_provider: &dyn FontProvider,
) -> f32 {
    // The drop-cap float is inserted as the first child of the
    // originating paragraph's box (see `box_tree::build::apply_first_letter`),
    // so the paragraph is the float's parent block.
    let Some(parent) = arena.parent(*cap_box) else {
        return 0.0;
    };
    let style = arena.get(parent).style();
    let style_key = match style.font_style {
        otisk_style::css::property::FontStyleValue::Normal => {
            otisk_layout::inline::FontStyle::Normal
        }
        otisk_style::css::property::FontStyleValue::Italic
        | otisk_style::css::property::FontStyleValue::Oblique(_) => {
            otisk_layout::inline::FontStyle::Italic
        }
    };
    let Some(handle) = font_provider.lookup(&style.font_family, style.font_weight, style_key)
    else {
        return 0.0;
    };
    let face = &font_provider.face(handle).face;
    let upem = f32::from(face.units_per_em());
    if upem <= 0.0 {
        return 0.0;
    }
    let size = style.font_size;
    let ascent = f32::from(face.ascender()) * size / upem;
    let cap_height = face
        .capital_height()
        .map(|c| f32::from(c) * size / upem)
        .unwrap_or(ascent * 0.7);
    ascent - cap_height
}

/// Issue 151 — resolve the **declaring column index** for a float
/// nested inside a multi-column container, by walking the container's
/// children in source order and tracking which column the running
/// flow occupies when the float is reached.
///
/// CSS Multi-column 1 §3.5: "Floats in multi-column layout work as
/// in normal block flow with the following exception: A float
/// originating in a column does not affect columns other than the
/// column in which the float originated." The "declaring column" is
/// the column the float lives in by source order.
///
/// For the Phase 7 acceptance case (the `float_right_in_column`
/// fixture — a `float: right` as the first child of `.cols`), this
/// returns `0`. For floats declared later in the container, we
/// approximate: the column counter increments per inline-bearing
/// child block's first line until we hit the float box. This handles
/// the common cases without needing a circular column-fed-by-float
/// pass.
pub(crate) fn declaring_column_for_float(
    arena: &BoxArena,
    cl: &ColumnLayout,
    float_id: BoxId,
) -> u32 {
    // Walk up from the float to find the IMMEDIATE child of the
    // multi-column container that contains the float in its subtree
    // (or is the float itself). That child's position in source order
    // is what we measure.
    let mut node = float_id;
    let mut chain: Vec<BoxId> = vec![node];
    while let Some(p) = arena.parent(node) {
        if p == cl.container {
            break;
        }
        chain.push(p);
        node = p;
    }
    // `node` is now the direct child of `cl.container` that contains
    // `float_id` in its subtree. The float's declaring column is
    // determined by how much content precedes `node` in source order.
    //
    // Scan the container's children in document order; for each one
    // BEFORE the target, query the line-placement map to find the
    // furthest column the sibling's content reached. The target's
    // declaring column is the column the FIRST line of the target's
    // subtree would land in — which the column layout has already
    // computed for any inline-bearing descendant of `node`.
    //
    // Look up the FIRST line of the float's enclosing direct child:
    // walk `node`'s subtree in document order and pick the smallest
    // (block_id, line_index) key in `cl.placements` whose block_id is
    // in `node`'s subtree.
    let direct_child = node;
    if direct_child == float_id {
        // The float itself is the direct child. Its declaring column
        // is the column where the FIRST line of the FIRST in-flow
        // sibling AFTER the float would land. If no such sibling
        // exists, default to column 0 (top of the container).
        if let Some(first_line_col) = first_line_column_after(arena, cl, direct_child) {
            return first_line_col;
        }
        return 0;
    }
    // The direct child wraps the float; use its first line's column
    // (the float lives in the same column as the wrapping block).
    if let Some(col) = first_line_column_in_subtree(arena, cl, direct_child) {
        return col;
    }
    // Last resort: search for the FIRST line in any sibling AFTER
    // `direct_child` in document order; the float's column matches.
    if let Some(col) = first_line_column_after(arena, cl, direct_child) {
        return col;
    }
    0
}

/// Helper for `declaring_column_for_float`: returns the column index of
/// the first line found inside `id`'s subtree (document order).
pub(crate) fn first_line_column_in_subtree(
    arena: &BoxArena,
    cl: &ColumnLayout,
    id: BoxId,
) -> Option<u32> {
    fn walk(arena: &BoxArena, cl: &ColumnLayout, id: BoxId) -> Option<u32> {
        if let Some(p) = cl.placements.get(&(id, 0)) {
            return Some(p.column_index);
        }
        if let Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. } = arena.get(id)
        {
            for &c in children {
                if let Some(col) = walk(arena, cl, c) {
                    return Some(col);
                }
            }
        }
        None
    }
    walk(arena, cl, id)
}

/// Helper for `declaring_column_for_float`: returns the column index of
/// the first line found AFTER `id` among `cl.container`'s direct
/// children (document order).
pub(crate) fn first_line_column_after(
    arena: &BoxArena,
    cl: &ColumnLayout,
    id: BoxId,
) -> Option<u32> {
    if let Box::Block { children, .. } = arena.get(cl.container) {
        let mut past = false;
        for &c in children {
            if past {
                if let Some(col) = first_line_column_in_subtree(arena, cl, c) {
                    return Some(col);
                }
            }
            if c == id {
                past = true;
            }
        }
    }
    None
}

/// Recursive walk that stamps `placement` onto every box in the
/// subtree rooted at `id`. Used by [`compute_float_placements`] so a
/// descendant of a float inherits the same shift.
pub(crate) fn stamp_float_subtree(
    arena: &BoxArena,
    id: BoxId,
    placement: &FloatPlacement,
    out: &mut BTreeMap<BoxId, FloatPlacement>,
) {
    out.insert(id, placement.clone());
    match arena.get(id) {
        Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::InlineBlock { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. } => {
            for &c in children {
                stamp_float_subtree(arena, c, placement, out);
            }
        }
        Box::Text { .. } | Box::Image { .. } | Box::Svg { .. } => {}
    }
}

/// Issue 57 — narrow the available inline width for a line whose
/// y-range `[line_y_top, line_y_bot)` intersects an active float's
/// exclusion zone.
///
/// Returns `(x_offset_from_block_origin, narrowed_width)`. The line's
/// glyphs paint at `block_x + margins.left + x_offset` and the K-P
/// pipeline shapes them at `narrowed_width`. An empty `zones` slice
/// returns `(0.0, block_w)` — the byte-identical pre-Issue-57 path.
///
/// Issue 110 (closes 93.A) — when a float carries a non-`None`
/// `shape-outside`, the per-line intrusion is computed from the
/// SHAPE's intersection with `[line_y_top, line_y_bot)` rather than
/// from the float's axis-aligned border box. Shape geometry lives in
/// the float's local content-box coordinates; the helper converts the
/// line's strip-space y-range into local y by subtracting `z.y_top`
/// and the local intrusion span back into strip-space x by adding
/// `z.left_x`. See [`shape_x_extent_local_for_line`] for the per-
/// shape resolver.
/// Issue 298 — extra block height a float-narrowed inline-bearing block
/// needs beyond taffy's un-narrowed measurement.
///
/// Taffy measures an inline block at its full content width, so its
/// recorded `rect.h` is the height of the *un-narrowed* line set. When a
/// float overlaps the block, the emit walk re-shapes the overlapping
/// lines at the narrowed width (`measure_inline_block_with_links` at
/// `worst_narrowed_w`), which packs less text per line and therefore
/// produces MORE lines for the same prose — the block renders TALLER
/// than taffy thinks. Pre-Issue-298 nothing reserved that extra height,
/// so the next block rode up over the narrowed paragraph's tail (the
/// opening drop-cap paragraph overlapping "So she was considering …",
/// and the page-6 "New Zealand …" stack — symptom C).
///
/// This returns the additional height (in points) the narrowed layout
/// occupies over `inline.total_height_pt`, i.e. exactly the
/// `constant_shift` the emit walk applies to the resumed full-width
/// lines. The pagination pass adds it to `flow_offset_y` AFTER the
/// block, shifting every later sibling down so nothing overlaps. The
/// geometry is computed in the block's LOCAL frame (content-strip zones
/// vs the block's taffy `rect.y`), which is offset-invariant — the float
/// and the block it narrows always share a page, so their relative
/// y-positions don't depend on the flow offset. Returns `0.0` when no
/// float overlaps the block or the narrowing adds no lines (the common
/// case; the WASM-parity baseline never reaches a non-zero result
/// because it has no floats).
#[allow(clippy::too_many_arguments)]
pub(crate) fn narrow_height_extra(
    box_id: BoxId,
    rect_x: f32,
    rect_w: f32,
    rect_y: f32,
    rect_h: f32,
    inline: &otisk_layout::inline::InlineLayout,
    zones: &[FloatPlacement],
    measurer: &EngineInlineMeasurer<'_>,
) -> f32 {
    if zones.is_empty() {
        return 0.0;
    }
    let block_top = rect_y;
    let block_bot = block_top + rect_h.max(inline.total_height_pt);
    let active: Vec<FloatPlacement> = zones
        .iter()
        .filter(|z| {
            block_top < z.y_bot
                && block_bot > z.y_top
                && z.left_x < rect_x + rect_w
                && z.right_x > rect_x
        })
        .cloned()
        .collect();
    if active.is_empty() {
        return 0.0;
    }
    // Build the SAME per-line widths the emit walk uses (see the
    // `per_line_layout` construction in the inline-emit path) so the
    // reserved height matches what is painted exactly: estimate each
    // line's y-band from the cached layout's uniform line pitch, narrow
    // the band lines, full width below.
    let line_count = inline.line_fragments.len().max(1);
    let pitch = if line_count > 1 {
        inline.line_fragments[1].y_top - inline.line_fragments[0].y_top
    } else {
        inline.total_height_pt
    }
    .max(1.0);
    let probe_lines = line_count + 3;
    let mut widths: Vec<f32> = Vec::with_capacity(probe_lines);
    let mut any_narrowed = false;
    for i in 0..probe_lines {
        let band_top = block_top + (i as f32) * pitch;
        let band_bot = band_top + pitch;
        let (_, w_line) = narrowed_line_width(rect_x, rect_w, band_top, band_bot, &active);
        if w_line < rect_w - 1e-3 {
            any_narrowed = true;
        }
        widths.push(w_line.max(1.0));
    }
    if !any_narrowed {
        return 0.0;
    }
    let line_widths = otisk_layout::knuth_plass::LineWidths::PerLine {
        widths,
        fallback: rect_w.max(1.0),
    };
    // The measurer's per-line entry point is the one the emit walk
    // paints with, so the re-shape sees the same percentage-height basis
    // and typography options as the lines it reserves room for.
    let nl = measurer.layout_per_line(box_id, &line_widths);
    // The per-line layout's total height is the block's real rendered
    // height; the surplus over taffy's un-narrowed measure is the extra
    // the pagination pass must reserve below this block.
    (nl.total_height_pt - inline.total_height_pt).max(0.0)
}

pub(crate) fn narrowed_line_width(
    block_x: f32,
    block_w: f32,
    line_y_top: f32,
    line_y_bot: f32,
    zones: &[FloatPlacement],
) -> (f32, f32) {
    use otisk_style::css::property::{FloatValue, ShapeOutside};
    let mut narrow_left: f32 = 0.0;
    let mut narrow_right: f32 = 0.0;
    let line_left = block_x;
    let line_right = block_x + block_w;
    for z in zones {
        // Skip floats whose y-range doesn't overlap the line.
        if line_y_top >= z.y_bot || line_y_bot <= z.y_top {
            continue;
        }
        // Skip floats whose x-range doesn't overlap the line's
        // horizontal extent (e.g. a float against the page's right
        // margin for a narrower descendant block).
        if z.right_x <= line_left || z.left_x >= line_right {
            continue;
        }
        // Issue 110 — pick the effective `(shape_left_x, shape_right_x)`
        // pair for this line. For `ShapeOutside::None` we fall back to
        // the float's border-box rect (the pre-Issue-110 behaviour);
        // for the basic shapes we compute the line-y-range's union
        // intersection against the shape geometry.
        let (eff_left, eff_right) = match &z.shape {
            // Issue 302 — extend the border-box band by the float's
            // margin on the text-facing side so wrapped lines clear the
            // float's MARGIN box (CSS 2.1 §9.5), not just its border box.
            // A `float: left` excludes its `margin-right` (text sits to
            // the right); a `float: right` excludes its `margin-left`.
            // The far side keeps the border edge — the gutter only
            // matters between the float and the body text. Both margins
            // are `0.0` for the pre-Issue-302 margin-free float fixtures,
            // so their narrowing is byte-identical.
            ShapeOutside::None => (z.left_x - z.margin_left, z.right_x + z.margin_right),
            shape => {
                let local_y_top = (line_y_top - z.y_top).max(0.0);
                let local_y_bot = (line_y_bot - z.y_top).min(z.y_bot - z.y_top);
                if local_y_bot <= local_y_top {
                    continue;
                }
                let zone_w = z.right_x - z.left_x;
                let zone_h = z.y_bot - z.y_top;
                if let Some((lx, rx)) =
                    shape_x_extent_local_for_line(shape, local_y_top, local_y_bot, zone_w, zone_h)
                {
                    (z.left_x + lx, z.left_x + rx)
                } else {
                    // Line lies entirely outside the shape — no
                    // intrusion this y-strip.
                    continue;
                }
            }
        };
        if eff_right <= line_left || eff_left >= line_right {
            continue;
        }
        match z.side {
            FloatValue::Left => {
                let intrusion = (eff_right - line_left).max(0.0);
                if intrusion > narrow_left {
                    narrow_left = intrusion;
                }
            }
            FloatValue::Right => {
                let intrusion = (line_right - eff_left).max(0.0);
                if intrusion > narrow_right {
                    narrow_right = intrusion;
                }
            }
            _ => {}
        }
    }
    let narrowed = (block_w - narrow_left - narrow_right).max(0.0);
    (narrow_left, narrowed)
}

/// Issue 110 (closes 93.A) — return the leftmost / rightmost x-extent
/// of a basic-shape `shape` against the strip
/// `[local_y_top, local_y_bot)` in the float's LOCAL content-box
/// coordinates (origin = float's top-left, `(0,0)` to `(zone_w, zone_h)`).
///
/// Returns `None` when the strip lies entirely outside the shape
/// (the line passes through clear space — no intrusion). The returned
/// `(lx, rx)` pair is then translated back into strip-space by the
/// caller via `(z.left_x + lx, z.left_x + rx)`.
///
/// Per-shape semantics:
///
/// * `Inset(i)` — rectangle inset uniformly by `i` from all four
///   sides. Returns `(i, zone_w - i)` whenever the strip overlaps
///   `[i, zone_h - i)`; otherwise `None`.
/// * `Circle { r, cx, cy }` — at line-mid-y `ym`, the circle's chord
///   half-width is `sqrt(r^2 - (ym - cy)^2)`. We pick the WORST-CASE
///   intrusion across the strip's y-range so a tall line still wraps
///   conservatively (returns `(cx - chord, cx + chord)`).
/// * `Polygon(points)` — scan-line algorithm: for each polygon edge,
///   compute the x-coordinate where the edge crosses the strip's
///   y-range. The leftmost / rightmost crossing across all edges +
///   any vertex strictly inside the strip define `(lx, rx)`.
///   Closed-polygon assumption: the last vertex implicitly connects
///   back to the first.
pub(crate) fn shape_x_extent_local_for_line(
    shape: &otisk_style::css::property::ShapeOutside,
    local_y_top: f32,
    local_y_bot: f32,
    zone_w: f32,
    zone_h: f32,
) -> Option<(f32, f32)> {
    use otisk_style::css::property::ShapeOutside;
    match shape {
        ShapeOutside::None => Some((0.0, zone_w)),
        ShapeOutside::Inset(i) => {
            let inset = i.max(0.0).min((zone_w * 0.5).min(zone_h * 0.5));
            if local_y_bot <= inset || local_y_top >= zone_h - inset {
                return None;
            }
            Some((inset, (zone_w - inset).max(inset)))
        }
        ShapeOutside::Circle { r, cx, cy } => {
            // Worst-case (widest) chord across the strip's y-range:
            // the closest y-value to `cy` produces the widest chord.
            let r = *r;
            let cx = *cx;
            let cy = *cy;
            if r <= 0.0 {
                return None;
            }
            // Strip's closest y to `cy`.
            let closest_y = if cy < local_y_top {
                local_y_top
            } else if cy > local_y_bot {
                local_y_bot
            } else {
                cy
            };
            let dy = (closest_y - cy).abs();
            if dy >= r {
                return None;
            }
            let chord = (r * r - dy * dy).sqrt();
            let lx = (cx - chord).max(0.0);
            let rx = (cx + chord).min(zone_w);
            if rx <= lx {
                return None;
            }
            Some((lx, rx))
        }
        ShapeOutside::Polygon(points) => {
            if points.len() < 3 {
                return None;
            }
            // Scan-line crossings: for every edge (p_i, p_{i+1 mod N})
            // and the strip [local_y_top, local_y_bot), compute the
            // x-range the edge occupies within the strip. Track the
            // overall (min_x, max_x) across all edges; also include
            // any vertex inside the strip.
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let n = points.len();
            for i in 0..n {
                let (x0, y0) = points[i];
                let (x1, y1) = points[(i + 1) % n];
                // Skip edges that lie entirely outside the strip.
                let edge_y_min = y0.min(y1);
                let edge_y_max = y0.max(y1);
                if edge_y_max < local_y_top || edge_y_min > local_y_bot {
                    continue;
                }
                // Vertex contributions: a vertex inside the strip
                // pulls min/max immediately.
                if y0 >= local_y_top && y0 <= local_y_bot {
                    min_x = min_x.min(x0);
                    max_x = max_x.max(x0);
                }
                // Edge-strip-boundary intersections.
                if (y1 - y0).abs() < 1e-6 {
                    // Horizontal edge; only contributes if its y lies
                    // in the strip — handled by the vertex branch
                    // above for both endpoints.
                    continue;
                }
                let t_top = ((local_y_top - y0) / (y1 - y0)).clamp(0.0, 1.0);
                let t_bot = ((local_y_bot - y0) / (y1 - y0)).clamp(0.0, 1.0);
                let x_at_top = x0 + (x1 - x0) * t_top;
                let x_at_bot = x0 + (x1 - x0) * t_bot;
                // Only fold in the intersection if the edge actually
                // crosses or sits inside the strip (one of the t
                // values produced a point at the strip boundary).
                if (y0 >= local_y_top && y0 <= local_y_bot)
                    || (y1 >= local_y_top && y1 <= local_y_bot)
                    || (y0 < local_y_top && y1 > local_y_bot)
                    || (y0 > local_y_bot && y1 < local_y_top)
                {
                    min_x = min_x.min(x_at_top).min(x_at_bot);
                    max_x = max_x.max(x_at_top).max(x_at_bot);
                }
            }
            if !min_x.is_finite() || !max_x.is_finite() || max_x <= min_x {
                return None;
            }
            // Clamp to the float's local content-box.
            let lx = min_x.max(0.0);
            let rx = max_x.min(zone_w);
            if rx <= lx {
                return None;
            }
            Some((lx, rx))
        }
    }
}

/// Issue 332 — `true` when the vertical extent `[top_y, top_y + h)`
/// crosses at least one page boundary in the flat content strip.
///
/// Used as the activation gate for the per-page decoration slicers
/// ([`emit_paginated_rect`] / [`emit_paginated_border`]): a box that
/// stays on a single page must take the pre-existing single-fragment
/// emit path verbatim so the byte-identical baseline holds for every
/// non-fragmenting fixture. Mirrors the [`page_index_for`] /
/// [`page_index_for_bottom`] floor conventions — a box whose bottom
/// lands exactly on a page boundary counts as same-page (no slicing).
pub(crate) fn rect_spans_pages(top_y: f32, h: f32, content_height: f32) -> bool {
    if content_height <= 0.0 || h <= 0.0 {
        return false;
    }
    page_index_for(top_y.max(0.0), content_height)
        != page_index_for_bottom(top_y + h, content_height)
}

/// Issue 332 — per-slice corner-radius retention (css-break-3 §3.4).
///
/// Under `box-decoration-break: slice`, only the corners whose
/// original box edge lies inside this slice survive: the top slice
/// keeps top-left / top-right, the bottom slice keeps bottom-left /
/// bottom-right, intermediate slices square all four corners (their
/// top + bottom edges are page boundaries the box itself doesn't
/// see). Under `clone` every fragment is a complete self-contained
/// box, so `keep_top` / `keep_bottom` are both forced `true` by the
/// callers and all four corners survive on every slice.
pub(crate) fn slice_corner_radii(
    radii: BorderRadii,
    keep_top: bool,
    keep_bottom: bool,
) -> BorderRadii {
    BorderRadii {
        top_left: if keep_top {
            radii.top_left
        } else {
            CornerRadius::default()
        },
        top_right: if keep_top {
            radii.top_right
        } else {
            CornerRadius::default()
        },
        bottom_right: if keep_bottom {
            radii.bottom_right
        } else {
            CornerRadius::default()
        },
        bottom_left: if keep_bottom {
            radii.bottom_left
        } else {
            CornerRadius::default()
        },
    }
}

/// Issue 332 — an invisible stand-in for a border edge suppressed at
/// an interior fragmentation break (`box-decoration-break: slice`).
/// Width 0 + `BorderStyle::None` fails [`BorderEdge::is_visible`], so
/// neither the straight-edge nor the rounded PDF emit path strokes
/// it. The colour is carried over (harmless — never painted) so the
/// fragment stays structurally well-formed.
pub(crate) fn suppressed_edge(edge: &BorderEdge) -> BorderEdge {
    BorderEdge {
        width: 0.0,
        style: BorderStyle::None,
        color: edge.color.clone(),
    }
}

/// Issue 93 (57.3) — emit a box's background rectangle as one
/// `RectFragment` per page the box overlaps. Originally the figure-
/// float slicer; Issue 332 generalised it to any page-crossing box
/// (`box-decoration-break` at fragmentation, css-break-3 §3.4).
///
/// A box taller than the remaining page space is "fractured" at the
/// page boundary: each page receives a slice whose top + height stay
/// inside that page's content strip. For floats, inline lines on each
/// page narrow against the corresponding slice's x-extent via the
/// existing exclusion-zone pass.
///
/// `shifted_y` is the box's top-y in content-strip coordinates
/// (pre-`margins.top`); `h` is the box's full height. `content_height`
/// is the per-page content area height; `margins` is consulted by the
/// inner `locate()` to produce page-local y values.
///
/// `decoration_break` selects the per-slice corner policy:
/// [`BoxDecorationBreakValue::Slice`] (the initial value) squares the
/// corners at interior break edges; [`BoxDecorationBreakValue::Clone_`]
/// keeps all four rounded corners on every slice (each fragment paints
/// as a complete box).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_paginated_rect(
    page_x: f32,
    shifted_y: f32,
    w: f32,
    h: f32,
    // Issue 97 — typed `Color` carrier. `Color::Named` / `Color::Spot`
    // own `String`s so the slice loop must `.clone()` per page; the
    // overhead is the same allocation the spot side already does
    // (`spot.clone()` per slice).
    fill: Option<otisk_style::css::value::Color>,
    spot: Option<otisk_color::spot::SpotPaint>,
    overprint_fill: Option<bool>,
    // Clamped per-corner radii for the unsliced box. See
    // [`slice_corner_radii`] for the per-slice retention policy.
    radii: BorderRadii,
    decoration_break: BoxDecorationBreakValue,
    content_height: f32,
    margins: Margins,
    push: &mut dyn FnMut(usize, Fragment),
) {
    if content_height <= 0.0 || h <= 0.0 {
        let (page_idx, page_y) = locate(shifted_y, content_height, margins);
        push(
            page_idx,
            Fragment::Rect(RectFragment {
                x: page_x,
                y: page_y,
                w,
                h,
                fill,
                spot,
                overprint_fill,
                radii,
            }),
        );
        return;
    }
    let clone_decorations = matches!(decoration_break, BoxDecorationBreakValue::Clone_);
    let mut y = shifted_y;
    let bot = shifted_y + h;
    let first_y = shifted_y;
    while y < bot - 1e-3 {
        let (page_idx, page_y) = locate(y, content_height, margins);
        // The slice on `page_idx` extends from `y` to `min(bot,
        // next-page-top)` in content-strip space.
        let page_top = page_idx as f32 * content_height;
        let next_page_top = (page_idx as f32 + 1.0) * content_height;
        let slice_top = y;
        let slice_bot = bot.min(next_page_top);
        let slice_h = (slice_bot - slice_top).max(0.0);
        let _ = page_top;
        if slice_h <= 0.0 {
            break;
        }
        // Preserve only the corners whose original edge lies inside
        // this slice (or all corners under `clone`). A slice starting
        // at the box's top (`slice_top == first_y`) keeps the
        // top-left / top-right corners; a slice ending at the box's
        // bottom (`slice_bot >= bot`) keeps bottom-left/bottom-right.
        let is_top_slice = (slice_top - first_y).abs() < 1e-3;
        let is_bottom_slice = slice_bot >= bot - 1e-3;
        let slice_radii = slice_corner_radii(
            radii,
            clone_decorations || is_top_slice,
            clone_decorations || is_bottom_slice,
        );
        // Re-clamp against the slice height so a tall radius on a
        // short slice doesn't overflow (CSS Backgrounds 3 §5.5).
        let slice_radii = clamp_radii_to_box(slice_radii, w, slice_h);
        push(
            page_idx,
            Fragment::Rect(RectFragment {
                x: page_x,
                y: page_y,
                w,
                h: slice_h,
                // Issue 97 — typed `Color` is `!Copy` (`Named` / `Spot`
                // own `String`s), so the per-slice fill clones.
                fill: fill.clone(),
                spot: spot.clone(),
                overprint_fill,
                radii: slice_radii,
            }),
        );
        y = slice_bot;
        if (y - next_page_top).abs() < 1e-4 {
            // Advance to the next page's top exactly so the next
            // `locate()` doesn't get stuck on a boundary value.
            y = next_page_top;
        }
        if slice_bot >= bot - 1e-3 {
            break;
        }
    }
}

/// Issue 332 — emit a box's border as one `BorderFragment` per page
/// the border-box overlaps (`box-decoration-break` at fragmentation,
/// css-break-3 §3.4).
///
/// Same page-walk as [`emit_paginated_rect`] (float-stall guard via
/// the `1e-3` epsilon, `content_height <= 0` short-circuit). Per
/// slice, under `slice` (the initial value): the top edge paints only
/// on the first fragment, the bottom edge only on the last, and the
/// left/right rails paint on every fragment at that fragment's
/// height; corner radii follow the same retention policy
/// ([`slice_corner_radii`]). Under `clone`, every fragment paints all
/// four edges and keeps all four corners (re-clamped to the slice
/// height) — note the known v1 limitation that cloned edges do not
/// participate in fragmentation layout (no extra space is reserved at
/// the break for the repeated edges).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_paginated_border(
    page_x: f32,
    shifted_y: f32,
    w: f32,
    h: f32,
    edges: BorderEdges,
    radii: BorderRadii,
    overprint_stroke: Option<bool>,
    decoration_break: BoxDecorationBreakValue,
    content_height: f32,
    margins: Margins,
    push: &mut dyn FnMut(usize, Fragment),
) {
    if content_height <= 0.0 || h <= 0.0 {
        let (page_idx, page_y) = locate(shifted_y, content_height, margins);
        push(
            page_idx,
            Fragment::Border(BorderFragment {
                x: page_x,
                y: page_y,
                w,
                h,
                edges,
                radii,
                overprint_stroke,
            }),
        );
        return;
    }
    let clone_decorations = matches!(decoration_break, BoxDecorationBreakValue::Clone_);
    let mut y = shifted_y;
    let bot = shifted_y + h;
    let first_y = shifted_y;
    while y < bot - 1e-3 {
        let (page_idx, page_y) = locate(y, content_height, margins);
        let next_page_top = (page_idx as f32 + 1.0) * content_height;
        let slice_top = y;
        let slice_bot = bot.min(next_page_top);
        let slice_h = (slice_bot - slice_top).max(0.0);
        if slice_h <= 0.0 {
            break;
        }
        let is_top_slice = (slice_top - first_y).abs() < 1e-3;
        let is_bottom_slice = slice_bot >= bot - 1e-3;
        let keep_top = clone_decorations || is_top_slice;
        let keep_bottom = clone_decorations || is_bottom_slice;
        let slice_edges = BorderEdges {
            top: if keep_top {
                edges.top.clone()
            } else {
                suppressed_edge(&edges.top)
            },
            right: edges.right.clone(),
            bottom: if keep_bottom {
                edges.bottom.clone()
            } else {
                suppressed_edge(&edges.bottom)
            },
            left: edges.left.clone(),
        };
        let slice_radii =
            clamp_radii_to_box(slice_corner_radii(radii, keep_top, keep_bottom), w, slice_h);
        push(
            page_idx,
            Fragment::Border(BorderFragment {
                x: page_x,
                y: page_y,
                w,
                h: slice_h,
                edges: slice_edges,
                radii: slice_radii,
                overprint_stroke,
            }),
        );
        y = slice_bot;
        if (y - next_page_top).abs() < 1e-4 {
            // Advance to the next page's top exactly so the next
            // `locate()` doesn't get stuck on a boundary value.
            y = next_page_top;
        }
        if slice_bot >= bot - 1e-3 {
            break;
        }
    }
}

/// Issue 57 — compute the y-advance a `clear` directive requires for a
/// block laid out at content-strip y `block_y`.
///
/// Returns the additional vertical offset (in points, always >= 0) the
/// block's top edge needs to push downward so it sits at or below the
/// bottom of every preceding same-side float in `zones`. `None_`
/// always returns `0.0`.
pub(crate) fn clearance_advance(
    clear: otisk_style::css::property::ClearValue,
    block_y: f32,
    zones: &[FloatPlacement],
) -> f32 {
    use otisk_style::css::property::{ClearValue, FloatValue};
    let mut required_bot: f32 = block_y;
    for z in zones {
        let matches = match clear {
            ClearValue::None_ => false,
            ClearValue::Left => matches!(z.side, FloatValue::Left),
            ClearValue::Right => matches!(z.side, FloatValue::Right),
            ClearValue::Both => {
                matches!(z.side, FloatValue::Left | FloatValue::Right)
            }
            // Issue 137 — logical-direction clears (`inline-start` /
            // `inline-end`) are resolved to a physical variant by the
            // compute pass' `fixup_logical_clears`. These arms are
            // defensive: the cascade boundary never hands a logical
            // clear to the page assembler. Mirrors the wildcard arms in
            // the float-placement match above (Issue 112).
            ClearValue::InlineStart | ClearValue::InlineEnd => false,
        };
        // Issue 298 — only clear floats that START at or above this
        // block (`z.y_top <= block_y`). A `clear`ed block drops below
        // the floats it would otherwise overlap (CSS 2.1 §9.5.2 — the
        // relevant floats are the earlier ones whose bottom is below the
        // block's hypothetical top). Now that the zones are FLOWED into
        // the multi-page strip, a float on a LATER page carries a y_top
        // far below this block; without this guard a `clear: both` block
        // on page 1 would "clear" a float on page 15 and acquire a
        // multi-page clearance advance (the ch3 figure paragraph then
        // slid two pages down and overlapped chapter 4). The guard
        // leaves the established single-page `clear` behaviour unchanged
        // (those floats all sit above the clearing block) and the
        // WASM-parity baseline (no floats) untouched.
        if matches && z.y_top <= block_y + 1e-3 && z.y_bot > required_bot {
            required_bot = z.y_bot;
        }
    }
    (required_bot - block_y).max(0.0)
}

/// Walk the arena depth-first from `root` and append every
/// `Box::Block` / `Box::Flex` / `Box::Table { Wrapper }`-typed BoxId
/// to `out` in document order. Mirrors the `BoxId` order the layout's
/// `BTreeMap` iterates in, so the block offsets land in the same
/// iteration the emit walk uses.
/// Issue 57 — recursive walk that records, for every visited box, the
/// nearest enclosing top-level float ([`FloatEntry::box_id`]). A box
/// without any float ancestor doesn't appear in the map. The float
/// box itself maps to itself.
///
/// Used by the flow-offset loop to decide whether a block descends
/// from a float (in which case it inherits the float's offset and
/// skips break-* bookkeeping) or sits in normal flow downstream of a
/// float (in which case it picks up the post-reclaim offset and
/// shifts up by the float's taffy height).
pub(crate) fn stamp_float_top_ancestor(
    arena: &BoxArena,
    id: BoxId,
    current_float: Option<BoxId>,
    float_top_set: &std::collections::BTreeSet<BoxId>,
    out: &mut BTreeMap<BoxId, BoxId>,
) {
    let next_float = if float_top_set.contains(&id) {
        Some(id)
    } else {
        current_float
    };
    if let Some(ft) = next_float {
        out.insert(id, ft);
    }
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            stamp_float_top_ancestor(arena, c, next_float, float_top_set, out);
        }
    }
}

pub(crate) fn collect_blocks_in_doc_order(arena: &BoxArena, id: BoxId, out: &mut Vec<BoxId>) {
    if matches!(
        arena.get(id),
        Box::Block { .. }
            | Box::Flex { .. }
            | Box::Table {
                kind: TableKind::Wrapper,
                ..
            }
    ) {
        out.push(id);
    }
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            collect_blocks_in_doc_order(arena, c, out);
        }
    }
}
