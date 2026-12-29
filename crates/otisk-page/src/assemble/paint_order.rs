//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Whether `id` is a `Box::Block` whose children are exclusively inline
/// / text (the case where the inline measurer's cached layout drives
/// glyph emission).
pub(crate) fn has_inline_children(arena: &BoxArena, id: BoxId) -> bool {
    matches!(
        block::classify_block_children(arena, id),
        block::ChildClass::InlineOnly
    )
}

/// Issue 490 — the document's `position: absolute` subtrees.
///
/// An absolutely positioned box is out of flow: its coordinates are
/// relative to the box it was laid out against
/// ([`otisk_layout::taffy_bridge::abs_layout_anchor`]), so its whole
/// subtree must move with that anchor and must never be bounced, sliced
/// or counted by the in-flow page-break machinery. Every box inside such
/// a subtree (blocks, inlines, images, text) maps to its **outermost**
/// absolute ancestor-or-self; a nested absolute box rides with the outer
/// one, since its own anchor is inside the outer subtree and so moves
/// with it anyway.
///
/// Both maps are empty for a document without `position: absolute`,
/// which keeps every such document on the pre-490 path.
#[derive(Debug, Default)]
pub(crate) struct OutOfFlow {
    root_of: BTreeMap<BoxId, BoxId>,
    anchor_of_root: BTreeMap<BoxId, BoxId>,
}

impl OutOfFlow {
    pub(crate) fn build(arena: &BoxArena) -> Self {
        let mut oof = Self::default();
        oof.walk(arena, arena.root, None);
        oof
    }

    fn walk(&mut self, arena: &BoxArena, id: BoxId, root: Option<BoxId>) {
        let root = root.or_else(|| {
            let anchor = otisk_layout::taffy_bridge::abs_layout_anchor(arena, id)?;
            self.anchor_of_root.insert(id, anchor);
            Some(id)
        });
        if let Some(r) = root {
            self.root_of.insert(id, r);
        }
        if let Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. } = arena.get(id)
        {
            for &c in children {
                self.walk(arena, c, root);
            }
        }
    }

    /// The outermost absolute box whose subtree contains `id`.
    pub(crate) fn root(&self, id: BoxId) -> Option<BoxId> {
        self.root_of.get(&id).copied()
    }

    /// The box `id`'s out-of-flow subtree was laid out against.
    pub(crate) fn anchor(&self, id: BoxId) -> Option<BoxId> {
        self.root(id)
            .and_then(|r| self.anchor_of_root.get(&r).copied())
    }

    /// Every anchor, so page assembly can record where each one painted.
    pub(crate) fn anchors(&self) -> std::collections::BTreeSet<BoxId> {
        self.anchor_of_root.values().copied().collect()
    }
}

/// Build a `BoxId → nearest block-ancestor BoxId` lookup so the emit
/// walk can attribute every laid-out box to its containing block
/// (whose offset it inherits).
///
/// Walks the whole arena from the synthetic root. Each box maps to its
/// nearest `Box::Block` ancestor (or to itself if the box IS a block).
/// Boxes that didn't pick up a layout rect are dropped to keep the
/// lookup tight.
pub(crate) fn build_block_ancestor_map(
    arena: &BoxArena,
    tree: &otisk_layout::block::LayoutTree,
) -> BTreeMap<BoxId, BoxId> {
    let mut map: BTreeMap<BoxId, BoxId> = BTreeMap::new();
    walk_block_ancestor(arena, arena.root, arena.root, &mut map);
    map.retain(|k, _| tree.boxes.contains_key(k));
    map
}

/// Issue 77 — resolve the per-fragment fill-overprint flag for a
/// non-text fragment (a `Rect` background or a `Shadow`). The auto
/// policy is documented in [`OverprintPolicyValue`]: on non-text
/// fragments `auto` collapses to "no ExtGState" (the PDF default of
/// knockout); only explicit `overprint` / `knockout` declarations
/// produce a flag.
///
/// Returning `None` keeps the produced PDF byte stream byte-identical
/// to the pre-Issue-77 emit (the WASM-parity baseline keys off this).
pub(crate) fn resolve_overprint_fill_non_text(
    style: &otisk_style::computed::style::ComputedStyle,
) -> Option<bool> {
    match style.overprint_fill {
        OverprintPolicyValue::Auto => None,
        OverprintPolicyValue::Overprint => Some(true),
        OverprintPolicyValue::Knockout => Some(false),
    }
}

/// Issue 77 — mirror of [`resolve_overprint_fill_non_text`] for the
/// stroke side (`Property::OverprintStroke` → `/OP` ExtGState entry).
pub(crate) fn resolve_overprint_stroke(
    style: &otisk_style::computed::style::ComputedStyle,
) -> Option<bool> {
    match style.overprint_stroke {
        OverprintPolicyValue::Auto => None,
        OverprintPolicyValue::Overprint => Some(true),
        OverprintPolicyValue::Knockout => Some(false),
    }
}

/// Issue 339 — emit `background-color` + `border` fragments for every
/// atomic inline-block placed on `line`, at the placement's outer
/// (border-box) rect. Mirrors the block-box decoration emit (Rect
/// before Border, radii clamped to the box, overprint flags resolved
/// from the box's own style); the caller invokes this BEFORE pushing
/// the line's glyph fragments so the decoration paints underneath the
/// already-spliced sub-glyphs (painter's algorithm).
///
/// Boxes without a `background-color` and without a visible border
/// edge emit nothing — every undecorated inline-block (the entire
/// pre-339 corpus) keeps its fragment stream byte-identical.
///
/// A line never straddles a page boundary, so the single `page_idx` /
/// `page_line_top` pair the caller resolved for the line locates the
/// decoration too (same rule the Issue 265 atomic-SVG emit uses).
pub(crate) fn emit_inline_block_decorations(
    arena: &BoxArena,
    line: &otisk_layout::inline::LineFragment,
    page_x_origin: f32,
    page_line_top: f32,
    emit: &mut dyn FnMut(Fragment),
) {
    for placement in &line.atomic_block_placements {
        let style = match arena.get(placement.box_id) {
            Box::InlineBlock { style, .. } => style,
            // Placements are only recorded for `Box::InlineBlock`
            // nodes; defend anyway (a stale BoxId must not panic the
            // assembler).
            _ => continue,
        };
        let x = page_x_origin + placement.x;
        let y = page_line_top + placement.top_pt;
        let w = placement.outer_w_pt;
        let h = placement.outer_h_pt;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        if let Some(bg) = style.background_color.as_ref() {
            emit(Fragment::Rect(RectFragment {
                x,
                y,
                w,
                h,
                fill: Some(bg.clone()),
                spot: style.background_spot.clone(),
                overprint_fill: resolve_overprint_fill_non_text(style),
                radii: clamp_radii_to_box(style.border_radii, w, h),
            }));
        }
        let edges = border_edges_from(&style.border);
        if edges.any_visible() {
            emit(Fragment::Border(BorderFragment {
                x,
                y,
                w,
                h,
                edges,
                radii: clamp_radii_to_box(style.border_radii, w, h),
                overprint_stroke: resolve_overprint_stroke(style),
            }));
        }
    }
}

/// Issue 382 — emit `background-color` + `border` fragments for every
/// styled inline span (`<span style="background:…; border:…">`) whose
/// glyphs land on `line`, one per line fragment the span crosses (CSS
/// 2.1 §10.6.1). Mirrors [`emit_inline_block_decorations`]: Rect
/// (background) before Border, radii clamped to the painted box,
/// overprint flags resolved from the box's own style; the caller
/// invokes it before pushing the glyph fragments the decoration must
/// sit under (that line's, or under `-gs-inline-decoration-layer: block`
/// the whole block's). Spans are recorded outermost-first (document
/// order) on each line, so an inner span's decoration is emitted after —
/// and therefore paints over — its ancestor's.
///
/// `box-decoration-break` (the span's own computed value) selects the
/// per-fragment side policy:
///
/// * `slice` (the initial value) — the left border edge and the left
///   `border-radius` corners paint only on the span's FIRST line
///   fragment (`first_fragment`), the right ones only on its LAST
///   (`last_fragment`); interior fragments are open and square on both
///   sides (the box is one continuous flow that wraps).
/// * `clone` — every fragment is a whole box: both side rails, all four
///   rounded corners.
///
/// The inline layout already folded the matching horizontal padding into
/// each fragment's `x` / `w`.
///
/// Boxes with neither a background nor a visible border emit nothing
/// (the inline layout already gates recording on
/// `inline_box_has_visible_decoration`, so the per-line list is empty
/// for undecorated spans — the entire pre-382 corpus). A line never
/// straddles a page boundary, so the caller's single `page_idx` /
/// `page_line_top` pair locates the decoration (same rule the Issue 265
/// / 339 atomic emits use).
pub(crate) fn emit_inline_span_decorations(
    arena: &BoxArena,
    line: &otisk_layout::inline::LineFragment,
    page_x_origin: f32,
    page_line_top: f32,
    emit: &mut dyn FnMut(Fragment),
) {
    for deco in &line.inline_span_decorations {
        let style = match arena.get(deco.box_id) {
            Box::Inline { style, .. } => style,
            // Decorations are only recorded for `Box::Inline` nodes;
            // defend anyway (a stale BoxId must not panic the assembler).
            _ => continue,
        };
        let x = page_x_origin + deco.x;
        let y = page_line_top + deco.top_pt;
        let w = deco.w;
        let h = deco.h;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        // Which sides close the span on this fragment. Under
        // `box-decoration-break: clone` both do on every fragment (each
        // line is a whole box). Under `slice` (the initial value) the
        // left side closes only on the span's first fragment and the
        // right side only on its last, the same left-to-right reading
        // the inline layout uses to place the padding.
        let (closes_left, closes_right) =
            if matches!(style.box_decoration_break, BoxDecorationBreakValue::Clone_) {
                (true, true)
            } else {
                (deco.first_fragment, deco.last_fragment)
            };
        // `border-radius` rounds only the corners on a closed side; an
        // open side runs on to the next line square (CSS Backgrounds 3
        // §5.3, CSS Fragmentation 3 §6.2).
        let mut radii = style.border_radii;
        if !closes_left {
            radii.top_left = CornerRadius::default();
            radii.bottom_left = CornerRadius::default();
        }
        if !closes_right {
            radii.top_right = CornerRadius::default();
            radii.bottom_right = CornerRadius::default();
        }
        let radii = clamp_radii_to_box(radii, w, h);
        // Background — one filled rect per line fragment.
        if let Some(bg) = style.background_color.as_ref() {
            emit(Fragment::Rect(RectFragment {
                x,
                y,
                w,
                h,
                fill: Some(bg.clone()),
                spot: style.background_spot.clone(),
                overprint_fill: resolve_overprint_fill_non_text(style),
                radii,
            }));
        }
        // Border — the side rails paint only on a closed side. Top /
        // bottom rails always paint (they run parallel to the wrap
        // axis). A suppressed side becomes the invisible zero-width /
        // `None` stand-in the Issue 332 slicer uses, so the PDF emit
        // strokes nothing on that edge.
        let mut edges = border_edges_from(&style.border);
        if !closes_left {
            edges.left = suppressed_edge(&edges.left);
        }
        if !closes_right {
            edges.right = suppressed_edge(&edges.right);
        }
        if edges.any_visible() {
            emit(Fragment::Border(BorderFragment {
                x,
                y,
                w,
                h,
                edges,
                radii,
                overprint_stroke: resolve_overprint_stroke(style),
            }));
        }
    }
}

/// Issue 352 — emit the absolutely positioned descendants of every
/// atomic inline-block placed on `line`, at their resolved
/// padding-box-relative positions (CSS 2.1 §10.1; geometry solved by
/// `otisk_layout::inline_block::resolve_abs_children` and carried on
/// [`otisk_layout::inline_block::InlineBlockFragment::abs_children`]).
///
/// Painter order: the caller invokes this AFTER the line's in-flow
/// glyphs — a positioned box paints above the in-flow content of its
/// formatting context (CSS 2.1 Appendix E §E.2 step 8). Per child the
/// internal order mirrors the block-box emit: background `Rect`, then
/// `Border`, then the interior glyphs (text shadows under each glyph,
/// Issue 207 reverse-iteration, blur ignored).
///
/// A line never straddles a page boundary, so the caller's single
/// `page_idx` / `page_line_top` pair locates the abs children too —
/// a child whose insets push it past the page edge stays on its host
/// line's page (same rule the Issue 265 / 339 atomic emits use;
/// abs-positioned badges are line-scale by construction).
///
/// Lines without an inline-block, and inline-blocks without abs
/// descendants, emit nothing — every pre-352 document keeps its
/// fragment stream byte-identical.
pub(crate) fn emit_inline_block_abs_children(
    arena: &BoxArena,
    line: &otisk_layout::inline::LineFragment,
    inline_block_fragments: &otisk_layout::inline_block::InlineBlockFragments,
    page_x_origin: f32,
    page_line_top: f32,
    colored_bg_ancestor_set: &std::collections::BTreeSet<BoxId>,
    emit: &mut dyn FnMut(Fragment),
) {
    for placement in &line.atomic_block_placements {
        let Some(fragment) = inline_block_fragments.get(&placement.box_id) else {
            continue;
        };
        if fragment.abs_children.is_empty() {
            continue;
        }
        let ib_x = page_x_origin + placement.x;
        let ib_y = page_line_top + placement.top_pt;
        for child in &fragment.abs_children {
            let style = arena.get(child.box_id).style();
            let x = ib_x + child.x;
            let y = ib_y + child.y;
            if child.w > 0.0 && child.h > 0.0 {
                if let Some(bg) = style.background_color.as_ref() {
                    emit(Fragment::Rect(RectFragment {
                        x,
                        y,
                        w: child.w,
                        h: child.h,
                        fill: Some(bg.clone()),
                        spot: style.background_spot.clone(),
                        overprint_fill: resolve_overprint_fill_non_text(style),
                        radii: clamp_radii_to_box(style.border_radii, child.w, child.h),
                    }));
                }
                let edges = border_edges_from(&style.border);
                if edges.any_visible() {
                    emit(Fragment::Border(BorderFragment {
                        x,
                        y,
                        w: child.w,
                        h: child.h,
                        edges,
                        radii: clamp_radii_to_box(style.border_radii, child.w, child.h),
                        overprint_stroke: resolve_overprint_stroke(style),
                    }));
                }
            }
            // Interior glyphs are content-box-relative (see
            // `AbsInlineBlockChild::layout`).
            let inset_x = style.border.left.width + style.padding.left;
            let inset_y = style.border.top.width + style.padding.top;
            for lf in &child.layout.line_fragments {
                for g in &lf.glyphs {
                    let gx = x + inset_x + g.x;
                    let gy = y + inset_y + lf.y_top + g.y_offset_pt;
                    let overprint_fill = resolve_overprint_fill_text(
                        style,
                        &g.color,
                        child.box_id,
                        colored_bg_ancestor_set,
                    );
                    for shadow in style.text_shadow.iter().rev() {
                        let sx = gx + shadow.offset_x;
                        let sy = gy + shadow.offset_y;
                        let shadow_inner = InlineGlyph {
                            x: sx,
                            color: shadow.color.clone(),
                            ..g.clone()
                        };
                        emit(Fragment::Glyph(PlacedGlyph {
                            x: sx,
                            y: sy,
                            glyph: shadow_inner,
                            overprint_fill: None,
                        }));
                    }
                    let inner = InlineGlyph { x: gx, ..g.clone() };
                    emit(Fragment::Glyph(PlacedGlyph {
                        x: gx,
                        y: gy,
                        glyph: inner,
                        overprint_fill,
                    }));
                }
            }
        }
    }
}

/// Issue 77 — resolve the per-glyph fill-overprint flag for a text
/// fragment. The auto heuristic flips to overprint = true only when
/// **all three** of the following hold:
///
/// 1. The cascade's `-gs-overprint-fill` is `auto` (no explicit
///    declaration to honour).
/// 2. The glyph's resolved colour is exactly pure black (`r == g == b
///    == 0`).
/// 3. The originating box is in the pre-computed
///    [`build_colored_bg_ancestor_set`] — i.e. the box (or some
///    ancestor) carries a non-white, non-transparent
///    `background-color`. The heuristic conservatively avoids
///    flipping every black paragraph on a white page to overprint
///    (the pragmatic note in the Issue 77 brief calls this out
///    explicitly).
///
/// Explicit `overprint` / `knockout` declarations bypass the
/// heuristic and emit the corresponding ExtGState entry verbatim.
pub(crate) fn resolve_overprint_fill_text(
    style: &otisk_style::computed::style::ComputedStyle,
    glyph_color: &otisk_style::css::value::Color,
    box_id: BoxId,
    colored_bg_ancestor_set: &std::collections::BTreeSet<BoxId>,
) -> Option<bool> {
    match style.overprint_fill {
        OverprintPolicyValue::Overprint => Some(true),
        OverprintPolicyValue::Knockout => Some(false),
        OverprintPolicyValue::Auto => {
            // Issue 96 — typed `Color`. Pure-black is either
            // `Color::Rgb(0,0,0)` or `Color::Cmyk { c=m=y=0, k=1 }`.
            let is_pure_black = match glyph_color {
                otisk_style::css::value::Color::Rgb(rgb) => rgb.r == 0 && rgb.g == 0 && rgb.b == 0,
                otisk_style::css::value::Color::Cmyk { c, m, y, k, .. } => {
                    *c == 0.0 && *m == 0.0 && *y == 0.0 && (*k - 1.0).abs() < 1e-6
                }
                otisk_style::css::value::Color::Named { .. }
                | otisk_style::css::value::Color::Spot { .. }
                | otisk_style::css::value::Color::CurrentColor
                | otisk_style::css::value::Color::Mix { .. } => false,
            };
            if is_pure_black && colored_bg_ancestor_set.contains(&box_id) {
                Some(true)
            } else {
                None
            }
        }
    }
}

/// Issue 77 — pre-compute the `BTreeSet<BoxId>` of boxes whose
/// computed `background-color` is non-white-and-non-transparent — i.e.
/// the boxes the engine's overprint-`auto` heuristic considers
/// "coloured backdrops". A glyph fragment is flipped to overprint = true
/// when its origin box is descended from any member of this set.
///
/// The heuristic is the conservative form documented in the Issue 77
/// brief (paraphrased): pure-black text on a non-white background is
/// the canonical case where four-plate misregistration causes ghosting.
/// Detecting "non-white background underneath the fragment" exactly is
/// hard (the painter's algorithm + per-fragment z-order is page-
/// assembly-time information), so we approximate it by walking the box
/// tree once and flagging every box whose **self or ancestor**
/// `background-color` is non-white AND non-transparent. The flag is
/// inherited downward through the box tree, mirroring the painter's-
/// algorithm intuition that descendants paint on top of their ancestor.
///
/// White (`#ffffff`) is treated as "no colored backdrop" — the canvas
/// default. `None` (transparent — CSS Backgrounds 3 §3.10's initial
/// value) means the box doesn't paint anything, so the parent's flag
/// stays. Spot-color backgrounds are conservatively treated as
/// "coloured" (the spot's fallback CMYK is rarely pure white, and
/// trapping is precisely the scenario spot colors target).
pub(crate) fn build_colored_bg_ancestor_set(arena: &BoxArena) -> std::collections::BTreeSet<BoxId> {
    let mut out: std::collections::BTreeSet<BoxId> = std::collections::BTreeSet::new();
    walk_colored_bg_ancestor(arena, arena.root, false, &mut out);
    out
}

pub(crate) fn walk_colored_bg_ancestor(
    arena: &BoxArena,
    id: BoxId,
    ancestor_colored: bool,
    out: &mut std::collections::BTreeSet<BoxId>,
) {
    let style = arena.get(id).style();
    let self_colored = is_box_background_colored(style);
    let now = ancestor_colored || self_colored;
    if now {
        out.insert(id);
    }
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            walk_colored_bg_ancestor(arena, c, now, out);
        }
    }
}

/// The alpha an element's `opacity` gives its transparency group, or
/// `None` when it is 1.
///
/// Any `opacity` below 1 opens a group, even one whose alpha rounds to
/// 255 in the PDF's `/ca`: the group still isolates the element (CSS
/// Color 4 §3.2), so a `mix-blend-mode` child blends with its siblings
/// inside it and not with the page behind. The emitter invokes a group
/// whose alpha rounds to opaque with a bare `Do` (no ExtGState), and the
/// preview composites it with the alpha in force, as that `Do` does.
pub(crate) fn group_alpha(opacity: f32) -> Option<f32> {
    (opacity < 1.0).then(|| opacity.clamp(0.0, 1.0))
}

/// Issue 80 — for every box in the arena, record the nearest ancestor
/// (exclusive) that opens a transparency group: a non-`Normal`
/// `mix-blend-mode`, an `opacity` below 1 or a CSS mask. The map is
/// empty when no element does (the WASM-parity baseline fast path) —
/// every lookup returns `None` and the page assembler skips the
/// group-allocation branch entirely.
pub(crate) fn build_blend_parent_map(arena: &BoxArena) -> BTreeMap<BoxId, BoxId> {
    let mut out: BTreeMap<BoxId, BoxId> = BTreeMap::new();
    walk_blend_parent(arena, arena.root, None, &mut out);
    out
}

pub(crate) fn walk_blend_parent(
    arena: &BoxArena,
    id: BoxId,
    current_parent: Option<BoxId>,
    out: &mut BTreeMap<BoxId, BoxId>,
) {
    if let Some(p) = current_parent {
        out.insert(id, p);
    }
    // Issue 234 (M3) — a paintable CSS mask opens a content group exactly
    // as a non-`Normal` blend mode does, so it must also become the
    // enclosing group for the subtree below it; otherwise a masked
    // container's children would paint into the page's outer stream and
    // escape the mask. The test is deliberately looser than the
    // assembler's (no geometry here, only the arena): over-reporting a
    // parent is harmless — the assembler's walk-up skips any ancestor
    // that did not actually register a group — while under-reporting
    // would silently unmask descendants.
    let style = arena.get(id).style();
    // `filter: blur()` opens a group too: the blur applies to the whole
    // subtree, so the children paint into the blurred layer.
    let opens_group = style.mix_blend_mode != BlendMode::Normal
        || group_alpha(style.opacity).is_some()
        || super::filter_blur_sigma(&style.filter) > 0.0
        || style.mask.painted_layers().is_some_and(|layers| {
            layers.iter().all(|layer| {
                layer
                    .source
                    .asset_url()
                    .is_some_and(|url| arena.image_index_by_url.contains_key(url))
            })
        });
    let next_parent = if opens_group {
        Some(id)
    } else {
        current_parent
    };
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            walk_blend_parent(arena, c, next_parent, out);
        }
    }
}

/// Issue 220 — resolve a [`TransformOrigin`] against the box's
/// border-box dimensions into a `(dx, dy)` offset from the top-left
/// corner, in engine-frame points (y-down).
///
/// Per CSS Transforms 1 §3:
///   * `<percentage>` is a fraction of the corresponding box dimension
///     (`50%` of a 200pt-wide box → `100pt`).
///   * `<length>` lands verbatim: the compute pass resolved it to `pt`.
pub(crate) fn resolve_transform_origin(
    origin: &otisk_style::css::property::TransformOrigin,
    box_w: f32,
    box_h: f32,
) -> (f32, f32) {
    use otisk_style::css::value::{LengthUnit, LengthValue};
    let resolve = |l: LengthValue, extent: f32| match l.unit {
        LengthUnit::Percent => l.value * 0.01 * extent,
        _ => l.value,
    };
    (resolve(origin.x, box_w), resolve(origin.y, box_h))
}

/// Issue 192 part B — compose a CSS Transforms 1 `<transform-list>`
/// into a PDF `cm` matrix `[a b c d e f]`.
///
/// The transform applies around `transform-origin` which defaults to
/// the box centre `(50% 50%)`. We translate to the origin, apply the
/// functions, then translate back — the standard
/// `T(origin) · F · T(-origin)` similarity. The resulting affine matrix
/// maps engine-frame painting coordinates so the transformed glyphs land
/// at the visually-rotated position.
///
/// `F` is the list multiplied left to right, `F = f1 · f2 · … · fn`
/// (CSS Transforms 1 §6.1), so on a point the *last* function acts first:
/// `translate(20pt) scale(2)` scales, then moves by 20pt.
///
/// The `cm` operator concatenates THIS matrix to the current CTM, so
/// the matrix is interpreted in PDF coordinates (y-up). The caller
/// supplies the box centre in PDF coordinates; rotation directions
/// match CSS spec (positive angle = counter-clockwise in y-up).
///
/// Issue 431 — `box_w` / `box_h` are the element's own border-box
/// dimensions: translate percentages resolve against them (width for
/// X, height for Y) per CSS Transforms 1 §6. A zero extent zeroes the
/// percentage term (multiplication, not division — no NaN).
pub(crate) fn compose_transform_matrix(
    list: &otisk_style::css::property::TransformList,
    origin_x_pdf: f32,
    origin_y_pdf: f32,
    box_w: f32,
    box_h: f32,
) -> [f32; 6] {
    use otisk_style::css::property::TransformFunction;
    use otisk_style::css::value::{LengthUnit, LengthValue};

    // Start with identity in PDF coordinates, then prepend a
    // translation to the origin so the matrix composes around
    // (origin_x, origin_y).
    let mut m = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];

    // Helper: compose `m` ← `m × n` (PDF post-multiplication).
    let compose = |a: [f32; 6], b: [f32; 6]| -> [f32; 6] {
        // a = [a0 a1 a2 a3 a4 a5] = | a0 a1 0 |
        //                           | a2 a3 0 |
        //                           | a4 a5 1 |
        // b = [b0 b1 b2 b3 b4 b5] (same layout)
        // out = a × b
        [
            a[0] * b[0] + a[1] * b[2],
            a[0] * b[1] + a[1] * b[3],
            a[2] * b[0] + a[3] * b[2],
            a[2] * b[1] + a[3] * b[3],
            a[4] * b[0] + a[5] * b[2] + b[4],
            a[4] * b[1] + a[5] * b[3] + b[5],
        ]
    };

    // Translate so the origin sits at PDF (0, 0).
    m = compose(m, [1.0, 0.0, 0.0, 1.0, -origin_x_pdf, -origin_y_pdf]);

    // PDF matrices act on row vectors, `p × m`, so in `m × n` it is `m`
    // that acts first. The function that acts first on a point is the
    // list's last (see above), so the list is post-multiplied from the
    // end.
    for func in list.0.iter().rev() {
        let n = match *func {
            TransformFunction::Rotate(rad) => {
                // CSS Transforms 1 §11.2 — positive `rotate()` is
                // CLOCKWISE in screen (y-down) coordinates. The PDF
                // content stream lives in y-up, where the same
                // numeric angle in `[c, s, -s, c, …]` would describe
                // a counter-clockwise rotation — i.e. the visual
                // direction would be wrong. Negate the angle when
                // emitting the matrix so the resulting rotation in
                // PDF y-up matches the CSS rotation direction in
                // y-down. (Issue 273 — without this negation,
                // `rotate(-90deg)` on a `position: absolute` side
                // strip placed the rotated glyphs on the OPPOSITE
                // side of the box centre from where Chrome / Prince
                // render them.)
                let c = rad.cos();
                let s = (-rad).sin();
                [c, s, -s, c, 0.0, 0.0]
            }
            TransformFunction::Translate(tx, ty) => {
                // The compute pass resolved lengths to `pt`; a
                // percentage resolves against the element's own border
                // box (X against width, Y against height; CSS
                // Transforms 1 §6).
                let resolve = |l: LengthValue, extent: f32| match l.unit {
                    LengthUnit::Percent => l.value * 0.01 * extent,
                    _ => l.value,
                };
                let tx = resolve(tx, box_w);
                let ty = resolve(ty, box_h);
                // Engine y-down: positive ty moves downward. PDF
                // y-up: positive ty moves upward. Flip the sign.
                [1.0, 0.0, 0.0, 1.0, tx, -ty]
            }
            TransformFunction::Scale(sx, sy) => [sx, 0.0, 0.0, sy, 0.0, 0.0],
            TransformFunction::Matrix([a, b, c, d, e, f]) => {
                // A CSS matrix acts in y-down space and its `e` / `f` are
                // CSS pixels (CSS Transforms 1 §12: `matrix()` takes
                // plain numbers, read as `px`). Reflected through the
                // y-flip about the origin, `(x, y) → (x, -y)`, the same
                // map in PDF y-up is `[a, -b, -c, d, e, -f]`.
                const PT_PER_PX: f32 = 0.75;
                [a, -b, -c, d, e * PT_PER_PX, -f * PT_PER_PX]
            }
        };
        m = compose(m, n);
    }

    // Translate the origin back.
    m = compose(m, [1.0, 0.0, 0.0, 1.0, origin_x_pdf, origin_y_pdf]);

    m
}

/// Issue 80 — return the page-coordinate paint bbox of a fragment, in
/// engine y-down coordinates (top-left + size). `None` for fragments
/// that don't paint geometry (link annotations, which are folded into
/// `/Annots` rather than the content stream). Used by the page
/// assembler to grow each [`BlendGroup`]'s `/BBox` entry as fragments
/// are pushed.
pub(crate) fn fragment_paint_bbox(fragment: &Fragment) -> Option<(f32, f32, f32, f32)> {
    match fragment {
        Fragment::Rect(r) => Some((r.x, r.y, r.w, r.h)),
        Fragment::Border(b) => Some((b.x, b.y, b.w, b.h)),
        // A blurred shadow paints a halo past its rect: the PDF's bitmap
        // pads it by `ceil(blur_radius)` on every side, the preview by the
        // blur rounded up in device pixels. One point more than the PDF's
        // pad holds both, so a group's `/BBox` (and the preview's layer)
        // does not cut the halo off.
        Fragment::Shadow(s) => {
            let pad = if s.blur_radius > 0.0 {
                s.blur_radius.ceil() + 1.0
            } else {
                0.0
            };
            Some((s.x - pad, s.y - pad, s.w + 2.0 * pad, s.h + 2.0 * pad))
        }
        Fragment::Image(im) => Some((im.x, im.y, im.w, im.h)),
        Fragment::BackgroundImage(bi) => Some((bi.clip_x, bi.clip_y, bi.clip_w, bi.clip_h)),
        // Issue 439 — the gradient paints inside its clip rect.
        Fragment::Gradient(g) => Some((g.clip_x, g.clip_y, g.clip_w, g.clip_h)),
        // Glyph bbox: use a small placeholder centred on the pen
        // baseline. The form XObject's bbox can overshoot the actual
        // glyph painted area without affecting compositing (PDF 1.7
        // §8.10.2 — `/BBox` is the rect the form is GUARANTEED to
        // paint inside; a larger box is conservative). We use the
        // glyph's font size as a height proxy and 1pt as a width
        // proxy; the run scanner extends the group bbox over every
        // glyph in the run.
        Fragment::Glyph(g) => {
            // `g.y` is the line box's top; both painters put the baseline
            // at `y + ascent - baseline_shift - gpos_y` and the pen at
            // `x + gpos_x`. Without the font's metrics here, the box is a
            // conservative em-based one around that: from half an em
            // above the line top (accents, a negative ascent) to two ems
            // below it (ascent plus descent), and from a quarter em left
            // of the pen to 1.75 em right of it (wide glyphs, overhangs).
            let fs = g.glyph.font_size_pt.max(0.5);
            let x = g.x + g.glyph.gpos_x_offset_pt - 0.25 * fs;
            let y = g.y - g.glyph.baseline_shift_pt - g.glyph.gpos_y_offset_pt - 0.5 * fs;
            Some((x, y, 2.0 * fs, 2.5 * fs))
        }
        Fragment::Link(_) => None,
        // Issue 192 — transform markers paint nothing of their own.
        Fragment::TransformBegin { .. } | Fragment::TransformEnd => None,
        // Issue 196 — clip markers paint nothing of their own.
        Fragment::ClipBegin { .. } | Fragment::ClipEnd => None,
        // Issue 229 — clip-path shape clip markers paint nothing.
        Fragment::ClipBeginInset { .. }
        | Fragment::ClipBeginPolygon { .. }
        | Fragment::ClipPathEnd => None,
        // Issue 199 — opacity markers paint nothing of their own.
        Fragment::OpacityBegin { .. } | Fragment::OpacityEnd => None,
    }
}

/// Issue 77 — `true` iff the box's own `background-color` paints a
/// **coloured** backdrop: non-transparent AND non-pure-white. Spot-
/// colour backgrounds (`background_spot`) always count as coloured —
/// trapping is precisely the scenario spot colors target.
pub(crate) fn is_box_background_colored(
    style: &otisk_style::computed::style::ComputedStyle,
) -> bool {
    if style.background_spot.is_some() {
        return true;
    }
    // Issue 97 — `background_color` is now typed `Color`. The overprint
    // heuristic still operates on the sRGB-collapsed view: a managed
    // CMYK background colours the box regardless of which plate the
    // colour lands on, so the bare `to_rgb_fallback` is sufficient for
    // the "is this box coloured at all?" question. Registry-aware
    // accuracy is not required for this heuristic.
    match style.background_color_as_rgb() {
        // Transparent (`background-color: transparent` or unset) — the
        // box paints nothing, so the parent's flag stays.
        None => false,
        // Pure white (`#ffffff`) is the canvas default — not a
        // "coloured backdrop" for the overprint heuristic.
        Some(rgb) => !(rgb.r == 255 && rgb.g == 255 && rgb.b == 255),
    }
}

pub(crate) fn walk_block_ancestor(
    arena: &BoxArena,
    id: BoxId,
    current_block: BoxId,
    out: &mut BTreeMap<BoxId, BoxId>,
) {
    // `Box::Block`, `Box::Flex`, and `Box::Table { Wrapper }` all
    // carry a layout rect — for the page-flow ancestor map any of
    // them qualifies as a "block ancestor".
    let next_block = match arena.get(id) {
        Box::Block { .. }
        | Box::Flex { .. }
        | Box::Table {
            kind: TableKind::Wrapper,
            ..
        } => id,
        _ => current_block,
    };
    out.insert(id, next_block);
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            walk_block_ancestor(arena, c, next_block, out);
        }
    }
}

/// Issue 56 — depth-first walk that stamps the nearest block-shaped
/// ancestor onto every `Box::Text` whose `dom_node` is in `targets`.
///
/// Unlike the shared `ancestor_map`, this walk does **not** filter
/// out boxes that lack a layout rect — `Box::Text` always lacks one.
/// We only stamp the boxes whose DOM-node id we actually need (the
/// footnote calls), keeping the map tight.
pub(crate) fn walk_for_footnote_calls(
    arena: &BoxArena,
    id: BoxId,
    current_block: BoxId,
    targets: &std::collections::BTreeSet<otisk_dom::NodeId>,
    out: &mut BTreeMap<BoxId, BoxId>,
) {
    let next_block = match arena.get(id) {
        Box::Block { .. }
        | Box::Flex { .. }
        | Box::Table {
            kind: TableKind::Wrapper,
            ..
        } => id,
        _ => current_block,
    };
    if let Box::Text { dom_node, .. } = arena.get(id) {
        if targets.contains(dom_node) {
            // First match wins — the call Text is emitted before any
            // body marker Text with the same dom_node (the call's
            // BoxId is strictly smaller).
            out.entry(id).or_insert(current_block);
        }
    }
    if let Box::Block { children, .. }
    | Box::Inline { children, .. }
    | Box::Flex { children, .. }
    | Box::Table { children, .. } = arena.get(id)
    {
        for &c in children {
            walk_for_footnote_calls(arena, c, next_block, targets, out);
        }
    }
}

/// Walk the arena depth-first from `root` and append **every** BoxId
/// to `out` in document order (parent before children). The painter
/// walk in the main emit loop uses this so a container's background
/// paints underneath its children — see the "Walk the arena in
/// document order" rationale block above the loop. FU5 (2026-05-14
/// Phase 2 audit) regressed when `tree.boxes`' BoxId iteration order
/// diverged from document order because containers built via
/// `box_tree::build` allocate themselves AFTER their children.
///
/// Issue 271 / Issue 369 — CSS 2.1 §9.9 "Layered presentation" + App E.
///
/// Within a single stacking context the engine emits paint order:
///   step 2  negative-`z-index` positioned descendants (ascending z, back)
///   step 3  in-flow non-positioned block-level descendants
///   step 4  floats (not modelled separately — folded into step 3 flow)
///   step 5  in-flow inline-level descendants (folded into step 3 flow)
///   step 7  `z-index: auto`/`0` positioned descendants (DOM order)
///   step 8  positive-`z-index` positioned descendants (ascending z, front)
/// preserving DOM order to break ties at equal z (App E.2 stable order).
///
/// Stacking-context scope (Issue 369 v1): the **root** box and every
/// **positioned** box (`position != static`) whose computed `z-index` is
/// an integer (`!= auto`) establish a stacking context. `opacity < 1`,
/// `transform`, and the other CSS Transforms / Compositing context
/// triggers are deliberately **out of scope** here — they paint as plain
/// content in their parent context (documented deviation; revisit when
/// those properties land their own paint isolation).
///
/// A positioned box with `z-index: auto` does NOT establish a context:
/// its own positioned descendants float up and participate in the
/// nearest ancestor stacking context's z-sort (§9.9.1). "Positioned"
/// follows CSS Positioned Layout 3 §3 — `relative`, `absolute`, `fixed`,
/// and `running` are positioned; only `static` is in-flow non-positioned.
/// `running` elements are removed from body flow upstream and don't reach
/// this walk in practice; treating them as positioned is the conservative
/// §9.9 step-5 shape should they ever leak.
///
/// Determinism: the sort is a stable sort on integer keys `(z, dom_seq)`
/// where `dom_seq` is the document-order index of the positioned subtree
/// root. When every positioned box has `z-index: auto` the negative and
/// positive buckets are empty and the auto bucket is emitted in pure DOM
/// order — byte-identical to the pre-Issue-369 partition (verified by the
/// HEAD-baseline sweep: zero SHA shifts on the all-auto corpus).
pub(crate) fn collect_all_in_doc_order(arena: &BoxArena, id: BoxId, out: &mut Vec<BoxId>) {
    // The root box always heads a stacking context (CSS 2.1 §9.9.1). Every
    // box is painted via the same layered walk; `seq` is the shared
    // document-order counter that keys the stable z-sort.
    let mut seq: usize = 0;
    paint_box_layered(arena, id, out, &mut seq);
}

/// Issue 369 — `true` when ANY box in the arena carries an explicit
/// (non-`auto`) `z-index`. The whole z-layering machinery is a no-op for
/// documents that never declare `z-index`: `collect_all_in_doc_order`
/// degenerates to the pre-Issue-369 DOM-order partition, and the
/// table-cell splice below is skipped, so the emitted fragment stream is
/// byte-identical to HEAD (the determinism / WASM-parity invariant the
/// spec requires — verified by the all-auto corpus sweep).
pub(crate) fn document_has_explicit_z_index(arena: &BoxArena) -> bool {
    arena.boxes.iter().any(|b| {
        matches!(
            b.style().z_index,
            otisk_style::css::property::ZIndexValue::Integer(_)
        )
    })
}

/// A positioned child collected for its parent's §9.9 z-sort. `dom_seq` is
/// a monotonically-increasing document-order index assigned during the
/// structural walk, so a stable sort on `(z, dom_seq)` reproduces "DOM
/// order within equal z" (CSS 2.1 App E.2).
pub(crate) struct StackingItem {
    box_id: BoxId,
    z: i32,
    dom_seq: usize,
}

/// Returns the resolved `z-index` integer for a positioned box, or `None`
/// for `z-index: auto`. Non-positioned boxes have no effective z-index (it
/// does not apply — CSS Position 3 §6.4), so callers gate on
/// `position != static` first.
pub(crate) fn resolved_z_index(arena: &BoxArena, id: BoxId) -> Option<i32> {
    match arena.get(id).style().z_index {
        otisk_style::css::property::ZIndexValue::Integer(z) => Some(z),
        otisk_style::css::property::ZIndexValue::Auto => None,
    }
}

#[inline]
pub(crate) fn is_positioned(arena: &BoxArena, id: BoxId) -> bool {
    !matches!(
        arena.get(id).style().position,
        otisk_style::css::property::PositionValue::Static,
    )
}

pub(crate) fn children_of(arena: &BoxArena, id: BoxId) -> &[BoxId] {
    match arena.get(id) {
        Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. } => children,
        _ => &[],
    }
}

/// Paint the subtree rooted at `id` into `out` in CSS 2.1 §9.9 "Layered
/// presentation" order, recursing through every child. `seq` is the shared
/// document-order counter used to key the stable z-sort; it advances as
/// each box is visited so DOM order is preserved at equal z.
///
/// Layered order within `id`:
///   step 1  `id`'s own background / borders (emitted first)
///   step 2  negative-`z-index` positioned children (ascending z, back)
///   step 3-5 in-flow non-positioned children (document order)
///   step 7  `z-index: auto`/`0` positioned children (DOM order)
///   step 8  positive-`z-index` positioned children (ascending z, front)
///
/// Stacking-context scope (Issue 369 v1): a positioned box with an integer
/// `z-index` would, in full CSS, isolate its subtree into a new stacking
/// context so its descendants cannot interleave with the parent's layers.
/// The engine applies the §9.9 split at EVERY box (not only true context
/// roots) and keeps each positioned subtree contiguous — equivalent to a
/// proper context for the common single-level case the probes exercise,
/// and a deterministic, conservative approximation for deeper nesting.
/// `opacity < 1`, `transform`, and the other CSS Transforms / Compositing
/// context triggers are deliberately **out of scope** here — they paint as
/// plain content in document order (documented deviation).
///
/// "Positioned" follows CSS Positioned Layout 3 §3: `relative`,
/// `absolute`, `fixed`, and `running` are positioned; only `static` is
/// in-flow non-positioned. `running` elements are removed from body flow
/// upstream and don't reach this walk in practice.
///
/// Determinism / no-op for the all-`auto` corpus: when no positioned box
/// has an integer `z-index`, the negative and positive buckets are empty
/// and the auto bucket emits in pure DOM order — byte-identical to the
/// pre-Issue-369 partition (verified by the HEAD-baseline sweep: zero SHA
/// shifts on the all-auto corpus).
pub(crate) fn paint_box_layered(
    arena: &BoxArena,
    id: BoxId,
    out: &mut Vec<BoxId>,
    seq: &mut usize,
) {
    // Step 1: this box's own background / borders paint first.
    out.push(id);
    *seq += 1;

    // Split children into in-flow (non-positioned) and positioned buckets,
    // assigning each a document-order `dom_seq` for the stable z-sort.
    let mut in_flow: Vec<BoxId> = Vec::new();
    let mut positioned: Vec<StackingItem> = Vec::new();
    for &c in children_of(arena, id) {
        if is_positioned(arena, c) {
            // `z-index: auto` resolves to 0 for the sort slot (§9.9 step 7).
            let z = resolved_z_index(arena, c).unwrap_or(0);
            positioned.push(StackingItem {
                box_id: c,
                z,
                dom_seq: *seq,
            });
        } else {
            in_flow.push(c);
        }
        // Advance `seq` past the child whether or not it is deferred, so
        // the next sibling's `dom_seq` reflects true document order.
        *seq += 1;
    }

    // Stable-sort positioned children by (z, dom_seq). `sort_by_key` is
    // stable, so equal z preserves document order (App E.2).
    positioned.sort_by_key(|it| (it.z, it.dom_seq));
    let split = positioned.partition_point(|it| it.z < 0);
    let (negative, non_negative) = positioned.split_at(split);

    // Step 2: negative-z positioned children, behind the in-flow content.
    for it in negative {
        paint_box_layered(arena, it.box_id, out, seq);
    }
    // Steps 3-5: in-flow non-positioned children, in document order.
    for &c in &in_flow {
        paint_box_layered(arena, c, out, seq);
    }
    // Steps 7-8: z:auto/0 children then positive-z children (the slice is
    // sorted so z==0/auto precede any z>0; auto resolves to 0 with DOM
    // order as tiebreak — identical paint slot to an explicit 0).
    for it in non_negative {
        paint_box_layered(arena, it.box_id, out, seq);
    }
}
