//! Per-FC box-tree constructor for `display: block`.
//!
//! Split out from [`super::build::emit_node`]'s dispatch to its own
//! module, mirroring Servo's `BlockFormattingContext::construct` shape:
//! one entry point per formatting context.

use std::sync::Arc;

use otisk_dom::{Document, NodeId, NodeKind};
use otisk_style::computed::counters::format_counter;
use otisk_style::computed::style::{ComputedStyle, SizeValue};
use otisk_style::computed::tree::StyleMap;
use otisk_style::css::cascade::PseudoKind;
use otisk_style::css::property::{
    CounterStyle, FloatValue, ListStylePositionValue, ListStyleTypeValue,
};

use super::anon::wrap_inline_runs;
use super::build::{
    add_pseudo_children, apply_first_letter, build_children, record_element_id, record_link_target,
    BuildContext,
};
use super::tree::{Box, BoxArena, BoxId};

/// Recurses into children, layers in `::before` / `::after` synthetic
/// text boxes (Issue 47), folds inline runs into anonymous blocks per
/// CSS 2.1 §9.2.1.1, then pushes a `Box::Block` and records the
/// universal side-tables (element-id, link-target) plus the float-
/// entry sidecar (CSS 2.1 §9.5, Issue 57) when `figure_float_side`
/// is set.
#[allow(clippy::too_many_arguments)]
pub(super) fn construct(
    arena: &mut BoxArena,
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    style: Arc<ComputedStyle>,
    local_name: &markup5ever::LocalName,
    figure_float_side: Option<FloatValue>,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    let mut children: Vec<BoxId> = Vec::new();
    build_children(doc, styles, node, &style, arena, &mut children, ctx);
    // Issue 47 — prepend / append synthetic `::before` / `::after`
    // text boxes before the anonymous-block wrap so the generated
    // text participates in the §9.2.1.1 wrapping algorithm just like
    // any other inline-level child would.
    let children = add_pseudo_children(arena, doc, node, children, ctx);
    // Issue 291 — list-item marker. A block-level `<li>` whose
    // `list-style-type` is not `none` gets a synthetic marker box
    // prepended to its content (CSS Lists 3 §3.3), inserted AFTER the
    // `::before` pseudo so the order is marker → `::before` → content.
    // For the default `list-style-position: outside`, the returned
    // style carries a negative `text-indent` so the marker hangs into
    // the list's padding and wrapped lines align under the content.
    // CSS Lists 3 §3.4 — the `::marker` pseudo styles the marker
    // (color / font-size / …) independently of the item content.
    let marker_pseudo = ctx.pseudo_style(node, PseudoKind::Marker);
    let (children, style) =
        apply_list_marker(arena, doc, node, local_name, style, marker_pseudo, children);
    // Issue 296 — `::first-letter`. Split the first typographic letter
    // unit of the block's first in-flow text into its own inline-level
    // (or, with `float: left`, floated drop-cap) box carrying the
    // pseudo style. Runs after the marker / `::before` / `::after`
    // synthesis so the first-letter unit is taken from the *content*
    // (not from a synthetic marker), and before the anonymous-block
    // wrap so the resulting box participates in line layout / the float
    // exclusion machinery. No-op (children returned unchanged) when no
    // `::first-letter` rule matched this element — the byte-identical
    // pre-Issue-296 path the WASM-parity baseline keys off.
    let children = apply_first_letter(arena, node, children, ctx);
    let children = wrap_inline_runs(arena, children, &style);
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Block {
        children,
        style,
        dom_node: Some(node),
    });
    record_element_id(ctx, doc, node, id);
    record_link_target(ctx, doc, node, local_name, id);
    if let Some(side) = figure_float_side {
        ctx.record_float(id, side);
    }
    out.push(id);
}

/// Hanging-indent reserve (in `em`) for `outside` markers: the first
/// line outdents by this much so the marker sits in the list's padding
/// and the content's left edge stays put. Bullets need less room than
/// numbers (`10.` is wider than `•`).
const MARKER_BULLET_RESERVE_EM: f32 = 1.0;
const MARKER_NUMBER_RESERVE_EM: f32 = 1.6;

/// Issue 291 — attach a list-item marker to a `<li>`.
///
/// Returns `(children, style)` unchanged for non-`<li>` elements or
/// when the resolved `list-style-type` is `none`. Otherwise a synthetic
/// marker [`Box::Text`] is prepended. The marker box is styled by the
/// `::marker` pseudo (`marker_pseudo`) when the author supplied one —
/// so `li::marker { font-size; color }` sizes / recolours the bullet
/// (CSS Lists 3 §3.4, the standards-blessed knob) — falling back to the
/// `<li>`'s own style at natural size otherwise (no auto-scaling).
///
/// For the default `list-style-position: outside`, the returned style
/// carries a negative `text-indent` so the first line outdents into the
/// list's `padding-left`: the marker hangs to the left and wrapped
/// lines align under the content (CSS Lists 3 §3.2). `inside` leaves the
/// marker in the inline flow with no indent change.
fn apply_list_marker(
    arena: &mut BoxArena,
    doc: &Document,
    node: NodeId,
    local_name: &markup5ever::LocalName,
    style: Arc<ComputedStyle>,
    marker_pseudo: Option<Arc<ComputedStyle>>,
    mut children: Vec<BoxId>,
) -> (Vec<BoxId>, Arc<ComputedStyle>) {
    if local_name.as_ref() != "li" {
        return (children, style);
    }
    let Some((text, is_bullet)) = list_marker_text(&style, doc, node) else {
        return (children, style);
    };
    // Marker box style: the `::marker` pseudo if the author supplied one
    // (lets them size / recolour the marker), else the `<li>`'s own
    // style at natural size.
    let marker_style = marker_pseudo.unwrap_or_else(|| Arc::clone(&style));
    let mid = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text,
        style: Arc::clone(&marker_style),
        dom_node: node,
        // Markers are bullet glyphs / digits — language-neutral for
        // shaping, so no `lang` tag is plumbed through.
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });
    children.insert(0, mid);

    // Outside (default): hang the marker via a negative first-line
    // indent sized to the marker's own font (so a larger `::marker`
    // hangs proportionally). Inside: leave the inline flow unchanged.
    let out_style = if matches!(style.list_style_position, ListStylePositionValue::Outside) {
        let reserve_em = if is_bullet {
            MARKER_BULLET_RESERVE_EM
        } else {
            MARKER_NUMBER_RESERVE_EM
        };
        let mut s = (*style).clone();
        s.text_indent = SizeValue::Length(-reserve_em * marker_style.font_size);
        Arc::new(s)
    } else {
        style
    };
    (children, out_style)
}

/// Build the marker string for a list item, or `None` when
/// `list-style-type: none`. The returned bool flags a *bullet* glyph
/// (`disc` / `circle` / `square`) so the caller can size the hang
/// reserve accordingly. The trailing U+2002 EN SPACE (0.5em) separates
/// the marker from the item content: a fixed-width space that the
/// inline shaper does not collapse, sized so the marker's total advance
/// is close to the hang reserve (so the first line's text aligns with
/// the wrapped lines under `outside` positioning).
fn list_marker_text(style: &ComputedStyle, doc: &Document, node: NodeId) -> Option<(String, bool)> {
    let (glyph, is_bullet) = match &style.list_style_type {
        ListStyleTypeValue::None_ => return None,
        ListStyleTypeValue::Disc => ("\u{2022}".to_string(), true), // •
        ListStyleTypeValue::Circle => ("\u{25CB}".to_string(), true), // ○
        ListStyleTypeValue::Square => ("\u{25AA}".to_string(), true), // ▪
        ListStyleTypeValue::String(s) => (s.clone(), false),
        // Ordered styles: number by the item's 1-based position among
        // its `<li>` siblings (CSS Lists 3 §3.3). `start` / `<li value>`
        // are a documented follow-up.
        ordered => {
            let counter_style = match ordered {
                ListStyleTypeValue::LowerRoman => CounterStyle::LowerRoman,
                ListStyleTypeValue::UpperRoman => CounterStyle::UpperRoman,
                ListStyleTypeValue::LowerAlpha => CounterStyle::LowerAlpha,
                ListStyleTypeValue::UpperAlpha => CounterStyle::UpperAlpha,
                // Decimal, decimal-leading-zero, lower-greek + any
                // unrecognised custom-ident fall back to decimal (MVP).
                _ => CounterStyle::Decimal,
            };
            (
                format!("{}.", format_counter(li_ordinal(doc, node), counter_style)),
                false,
            )
        }
    };
    Some((format!("{glyph}\u{2002}"), is_bullet))
}

/// 1-based position of `node` among the `<li>` element siblings of its
/// DOM parent. Used to number ordered-list markers. Returns 1 when the
/// node has no parent (defensive — a rooted `<li>` is degenerate).
fn li_ordinal(doc: &Document, node: NodeId) -> i32 {
    let Some(parent) = doc.node(node).parent else {
        return 1;
    };
    let mut n = 0;
    for sib in doc.children(parent) {
        if let NodeKind::Element { local_name, .. } = &doc.node(sib).kind {
            if local_name.as_ref() == "li" {
                n += 1;
                if sib == node {
                    return n;
                }
            }
        }
    }
    n.max(1)
}
