//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 89 — emit one collapsed-border edge slot as either a filled
/// rectangle (for `Solid` style — byte-identical to Issue 61's original
/// emit so the `table_collapse` visual baseline stays pinned) or a
/// `Fragment::Border` with a single visible side (for `Dashed`,
/// `Dotted`, `Double` — so the PDF emitter's existing dash-pattern +
/// double-stroke path picks them up).
///
/// `is_horizontal = true` means the edge runs along the X axis (top /
/// bottom of a cell strip); `false` means vertical. The painted strip
/// rectangle stored in `edge` has the merged width as its short axis;
/// for the `Fragment::Border` path we reconstruct the centre line and
/// emit a one-side border of length = the strip's long axis.
///
/// Dash pattern decision (61.3): we delegate to
/// `crate::pdf::content::apply_dash_and_caps` — `[width*2 width*2]`
/// for dashed (butt caps), `[0 width*2]` for dotted (round caps), and
/// the existing emit_double_segment helper for `Double`. At corner
/// intersections the dashes do NOT share a phase across perpendicular
/// edges (Phase 6 work — see DEVIATIONS.md 61.3). The visual artifact
/// is a possible misaligned dash boundary at the corner; the gap-
/// length / dot-pitch are stable across the run.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_collapsed_edge_slot(
    edge: &CollapsedEdge,
    is_horizontal: bool,
    wrapper_strip_y_origin: f32,
    wrapper_x_origin: f32,
    paging: Paging,
    push: &mut dyn FnMut(usize, Fragment, &mut u32),
    dropped: &mut u32,
) {
    let edge_top_strip = wrapper_strip_y_origin + edge.y;
    let (page_idx, page_y) = paging.locate(edge_top_strip);
    let edge_x = wrapper_x_origin + edge.x;
    // Issue 122 (Phase 6 follow-up to Issue 98) — `CollapsedEdge.color`
    // widened from `Rgb` to typed `Color`. The solid-edge fast path
    // (filled rectangle) is byte-identical to Issue 61's original emit
    // only for `Color::Rgb`; `Color::Cmyk` / `Color::Named` /
    // `Color::Spot` must route through `Fragment::Border` so the PDF
    // emitter dispatches the stroke through
    // `set_stroke_for_intent_color` (Issue 98's helper) and
    // author-declared `cmyk(0, 0, 0, 1)` lands as `0 0 0 1 K` under a
    // CMYK output intent.
    //
    // Variant-keyed dispatch:
    //
    //   * `BorderStyle::Solid` AND `Color::Rgb(_)` → filled
    //     rectangle (preserves the `table_collapse` golden + every
    //     WASM-parity baseline; the engine default + every
    //     pre-Issue-122 fixture lands on this branch).
    //   * everything else → `Fragment::Border` with a single visible
    //     side (the Issue 89 styled-edge path, extended in Issue 122
    //     to also carry author-declared typed CMYK / Named / Spot on
    //     solid edges; the PDF emitter handles all three variants via
    //     the typed stroke helper).
    let solid_rgb_fast_path = matches!(edge.style, BorderStyle::Solid)
        && matches!(edge.color, otisk_style::css::value::Color::Rgb(_));
    if solid_rgb_fast_path {
        // Solid edge — paint as a filled rectangle. Byte-identical
        // to Issue 61's original emit so existing `table_collapse`
        // baselines stay pinned (the PDF operator sequence is
        // `<color> rg <x> <y> <w> <h> re f`).
        let otisk_style::css::value::Color::Rgb(rgb) = edge.color else {
            unreachable!("guarded by `solid_rgb_fast_path` above")
        };
        push(
            page_idx,
            Fragment::Rect(RectFragment {
                x: edge_x,
                y: page_y,
                w: edge.w,
                h: edge.h,
                fill: Some(otisk_style::css::value::Color::Rgb(rgb)),
                spot: None,
                overprint_fill: None,
                // Table-edge hairline (Issue 61's `re f` fast path);
                // never rounded — the WASM-parity SHA-256 baseline
                // pins the byte sequence.
                radii: BorderRadii::default(),
            }),
            dropped,
        );
    } else {
        // Styled edge (dashed / dotted / double / groove / outset /
        // ridge / inset) OR a typed solid edge (Issue 122 — `Color::Cmyk`
        // / `Color::Named` / `Color::Spot`). Convert into a
        // `Fragment::Border` with a single visible side so the PDF
        // emitter's existing dashed / dotted / double path applies for
        // the style branch and `set_stroke_for_intent_color` lights up
        // CMYK / Named / Spot on the colour branch.
        //
        // Issue 98 — `BorderEdge.color` is typed `Color`; the slot's
        // own colour clones in directly (no `Color::Rgb` wrapping).
        let edge_color = edge.color.clone();
        let one = BorderEdge {
            width: edge.width,
            style: edge.style,
            color: edge_color.clone(),
        };
        let none = BorderEdge {
            width: 0.0,
            style: BorderStyle::None,
            color: edge_color,
        };
        // Reconstruct the segment's geometry. The painted strip in
        // `edge` is centred on the boundary line: for a horizontal
        // edge `edge.h == edge.width` and the centre line sits at
        // `edge.y + edge.h/2`. We emit a degenerate-height border
        // box at that centre line, with the visible side carrying
        // the stroke. The PDF emitter strokes along the box's edge
        // (with the line-cap / dash pattern set per style).
        // Issue 98 — `BorderEdge` is no longer `Copy`; clone the
        // `none` template (and the `one` template on the vertical
        // path) so we can populate every slot without moving.
        let (fx, fy, fw, fh, edges) = if is_horizontal {
            let cy = page_y + edge.h / 2.0;
            (
                edge_x,
                cy,
                edge.w,
                0.0,
                BorderEdges {
                    top: one,
                    right: none.clone(),
                    bottom: none.clone(),
                    left: none,
                },
            )
        } else {
            let cx = edge_x + edge.w / 2.0;
            (
                cx,
                page_y,
                0.0,
                edge.h,
                BorderEdges {
                    top: none.clone(),
                    right: none.clone(),
                    bottom: none,
                    left: one,
                },
            )
        };
        push(
            page_idx,
            Fragment::Border(BorderFragment {
                x: fx,
                y: fy,
                w: fw,
                h: fh,
                edges,
                radii: BorderRadii::default(),
                overprint_stroke: None,
            }),
            dropped,
        );
    }
}

/// Issue 89 (61.3) — gating predicate for the rounded-outer-rectangle
/// path. Returns `true` iff all four outer edges (top row, bottom row,
/// left column, right column) of the collapsed grid resolved to the
/// same `Solid` style with the same width and the same colour. The
/// rounded-rect outer border emit takes a single width/colour/style;
/// non-uniform outer edges (e.g. one side dashed, the others solid)
/// fall back to the per-edge straight emit with square corners. Hidden
/// or `None`-style contributors at any outer slot also disable the
/// rounded path — a missing outer edge can't follow a curve.
pub(crate) fn outer_edges_uniform_solid(
    edges: &CollapsedEdges,
    n_rows: usize,
    n_cols: usize,
) -> bool {
    if n_rows == 0 || n_cols == 0 {
        return false;
    }
    // Issue 122 — `CollapsedEdge.color` widened from `Rgb` to typed
    // [`otisk_style::css::value::Color`]. Compare via `Color`'s
    // derived `PartialEq` (variant-aware: two `Color::Rgb` triples
    // match iff their bytes match; two `Color::Cmyk` quadruples match
    // iff every f32 channel matches AND the `mode` matches). The width
    // comparison stays an `abs() < 1e-3` epsilon so f32-derived widths
    // don't trip uniformity over an integer-stable colour comparison.
    let probe = |slot: &Option<CollapsedEdge>| -> Option<(f32, otisk_style::css::value::Color)> {
        let e = slot.as_ref()?;
        if !matches!(e.style, BorderStyle::Solid) {
            return None;
        }
        if !e.is_visible() {
            return None;
        }
        Some((e.width, e.color.clone()))
    };
    let mut reference: Option<(f32, otisk_style::css::value::Color)> = None;
    let check = |s: &Option<CollapsedEdge>,
                 reference: &mut Option<(f32, otisk_style::css::value::Color)>|
     -> bool {
        let Some(p) = probe(s) else { return false };
        match reference {
            None => {
                *reference = Some(p);
                true
            }
            Some(r) => (r.0 - p.0).abs() < 1e-3 && r.1 == p.1,
        }
    };
    // Top + bottom rows.
    for c in 0..n_cols {
        if !check(&edges.horizontals[0][c], &mut reference) {
            return false;
        }
        if !check(&edges.horizontals[n_rows][c], &mut reference) {
            return false;
        }
    }
    // Left + right columns.
    for row in &edges.verticals[..n_rows] {
        if !check(&row[0], &mut reference) {
            return false;
        }
        if !check(&row[n_cols], &mut reference) {
            return false;
        }
    }
    reference.is_some()
}

/// Issue 208 — does the cascaded outline paint anything? Mirrors
/// [`BorderEdge::is_visible`] for the single-stroke outline. CSS UI 4
/// §3.2 — `outline-style: none | hidden` suppresses the paint
/// entirely; the compute pass also forces `width = 0` in that case via
/// [`apply_outline_shorthand`], but we belt-and-brace here so a manually
/// constructed style with `style: None, width: 5` cannot leak.
pub(crate) fn outline_visible(style: &otisk_style::computed::style::ComputedStyle) -> bool {
    style.outline.width > 0.0
        && !matches!(
            style.outline.style,
            otisk_style::computed::style::BorderStyle::None
                | otisk_style::computed::style::BorderStyle::Hidden
        )
}

/// Flatten [`Border`] (per-side, with style + width + color) into the
/// page-fragment [`BorderEdges`] shape. The PDF emitter (Issue 21)
/// consumes the latter directly.
///
/// Issue 98 — `BorderSide.color` widened to typed `Color`. The
/// flattening preserves the typed variant by `.clone()` (the
/// fragment carrier likewise stores typed `Color` now); a future PDF
/// emit pass dispatches the stroke colour through
/// `crate::pdf::content::set_stroke_for_intent_color` verbatim.
pub(crate) fn border_edges_from(border: &Border) -> BorderEdges {
    fn edge(side: &otisk_style::computed::style::BorderSide) -> BorderEdge {
        // `BorderStyle::None` / `Hidden` zero the width out, mirroring
        // CSS Backgrounds 3 §3.5. The compute pass already forces this
        // on the longhand path; we belt-and-brace here so a manually-
        // constructed style with `style: None, width: 5` cannot leak.
        let width = match side.style {
            BorderStyle::None | BorderStyle::Hidden => 0.0,
            _ => side.width,
        };
        BorderEdge {
            width,
            style: side.style,
            color: side.color.clone(),
        }
    }
    BorderEdges {
        top: edge(&border.top),
        right: edge(&border.right),
        bottom: edge(&border.bottom),
        left: edge(&border.left),
    }
}

/// Issue 158 — `border-image` × `border-collapse: collapse` interaction.
///
/// Neither CSS 2.1 §17.6 nor CSS Backgrounds 3 §6 specifies how a
/// `border-image` declaration on a table cell interacts with
/// `border-collapse: collapse`. Browsers diverge: Chrome drops the
/// border-image entirely and falls back to the resolved solid
/// `border-color`; Firefox renders the border-image only on the outer
/// edges of the table (the inner shared edges still fall back).
///
/// **Engine choice — Chrome-aligned (drop border-image for collapsed
/// cells).** Rationale: (a) the collapsed-edge post-pass
/// (`build_collapsed_edges` + `emit_collapsed_edge_slot`) already
/// owns every shared-edge stroke; routing a 9-slice image emit
/// through that path would require resolving the merged slice region
/// across both cells of every shared edge, which is undefined per
/// spec. (b) Chrome's choice is the conservative print-engine
/// disposition and matches the engine's Phase 7 alignment trajectory
/// (Issue 142 `text-align`, Issue 149 `vertical-align`, Issue 155
/// `<details>` summary fallback). (c) It produces a single
/// deterministic answer with no per-edge / per-corner ambiguity.
///
/// Returns `true` when the cell is inside a `border-collapse:
/// collapse` table (signalled by `suppress_borders` — the same flag
/// the collapsed-edge post-pass keys off in `emit_cell_at`) AND its
/// `border-image-source` resolves to a `url(...)`. When `true`, the
/// caller MUST skip any `border-image` emit and fall through to the
/// solid `border-color` path (which Issue 61 already routes through
/// the collapsed-edge post-pass).
///
/// **NOTE:** v1 has NO `border-image` emit pass — Issue 228 wired the
/// parser + computed-style surface only; the page assembler and PDF
/// emitter both silently ignore `border_image_source`. So today this
/// gate is the *canonical decision site* future border-image emit
/// work (Phase 9+) keys off; it produces no observable behaviour
/// change in v1.1 because the emit branch it would prevent does not
/// yet exist. The gate ships now so the decision is documented, has
/// regression coverage, and closes DEVIATIONS 61.1.
pub(crate) fn cell_drops_border_image_for_collapsed_table(
    cell_style: &otisk_style::computed::style::ComputedStyle,
    suppress_borders: bool,
) -> bool {
    use otisk_style::css::property::BorderImageSourceValue;
    suppress_borders
        && !matches!(
            cell_style.border_image_source,
            BorderImageSourceValue::None_
        )
}
