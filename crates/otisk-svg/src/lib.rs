//! The SVG decode bridge: from SVG bytes to a parsed, font-resolved
//! `usvg::Tree`. It does NOT emit PDF; the Form-XObject conversion is
//! otisk-pdf's `svg_emit`, at emit time.
//!
//! 1. [`is_svg`] detects SVG bytes alongside the raster formats in the
//!    codec sniff.
//! 2. [`decode`] parses them with `usvg`, with the document's fonts
//!    projected into `usvg::Options.fontdb` so SVG `<text>` resolves to
//!    the same faces as HTML text.
//! 3. The resulting tree is carried in an [`SvgDocument`], interned into
//!    the box tree via `DecodedImage::Svg` (otisk-image).
//!
//! Parsing up front keeps the codec sniff synchronous and lets the box
//! tree's image dedup cache hold one parsed tree per unique URL, however
//! many `<img>` elements reference it.
//!
//! ## Colour and cascade
//!
//! - [`SvgCascade`] carries the `font-family` / `font-size` / `color` the
//!   HTML cascade gives the SVG. This crate reads it ([`decode`] /
//!   [`build_options`]) but does not derive it.
//! - usvg's `Color` is RGB-only, so `device-cmyk()` and CSS Color 5
//!   `color()` literals become sRGB inside the tree. [`cmyk_recovery`]
//!   reads them from the raw XML first so the emitter can put the CMYK /
//!   spot values back into the Form XObject's content stream.

use std::sync::Arc;

use thiserror::Error;

/// Issue 385 — the CSS default replaced-element / default object size
/// (CSS 2.1 §10.3.2 + CSS Images 3 §5.3). An SVG with neither a `width`
/// / `height` attribute nor a `viewBox` falls back to this; an SVG with
/// a `viewBox` but no `width` / `height` uses the default WIDTH and
/// derives the height from the viewBox aspect ratio.
pub const DEFAULT_OBJECT_WIDTH: f32 = 300.0;
/// Height half of [`DEFAULT_OBJECT_WIDTH`] — CSS default object size is
/// 300 × 150.
pub const DEFAULT_OBJECT_HEIGHT: f32 = 150.0;

/// Issue 385 — parse a CSS length attribute like SVG's `width="100"`
/// or `width="100px"` into resolved CSS pixels. Returns `None` when the
/// attribute is absent / unparseable. Accepts bare numbers (interpreted
/// as user-units == CSS pixels) and the `px` suffix. Other CSS length
/// units (`em`, `pt`, `%`, …) are out of scope for the MVP.
///
/// This is the single shared parser used by BOTH the `<img src="*.svg">`
/// decode path ([`decode`]) and the inline-`<svg>` box-tree path
/// (`otisk_box_tree::tree::SvgViewport`), so the two cannot diverge.
#[must_use]
pub fn parse_length_attr(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let numeric = trimmed.strip_suffix("px").unwrap_or(trimmed);
    numeric.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Issue 385 — parse the four numbers in an SVG `viewBox="x y w h"`
/// attribute. Returns `None` when the attribute is absent or malformed.
/// Whitespace and commas both separate values per SVG 2 §8.2.
///
/// Shared parser — see [`parse_length_attr`] for the unification
/// rationale.
#[must_use]
pub fn parse_view_box(value: &str) -> Option<(f32, f32, f32, f32)> {
    let mut iter = value
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().ok());
    let x = iter.next()??;
    let y = iter.next()??;
    let w = iter.next()??;
    let h = iter.next()??;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    Some((x, y, w, h))
}

/// Issue 385 — resolve the intrinsic content size in CSS pixels per CSS
/// sizing semantics (CSS 2.1 §10.3.2 + CSS Images 3 §5.3 + SVG 2 §8),
/// NOT usvg's SVG-spec resolution (which resolves a missing `height` to
/// 100% of the viewBox height — the wrong answer for CSS layout).
///
/// This is the ONE canonical resolver, called by both the
/// `<img src="*.svg">` decode path and the inline-`<svg>` box-tree path,
/// so the `<img>` and inline `<svg>` sizing can never diverge again.
///
/// Resolution, given the declared `width` / `height` attributes (each
/// `None` when absent) and the parsed `view_box`:
/// 1. Both `width` and `height` set → use them verbatim.
/// 2. Exactly one set + a `viewBox` present → derive the missing axis
///    from the viewBox aspect ratio (this is the concrete bug fix:
///    `width=50` + `viewBox 0 0 100 60` → `50 × 30`, not usvg's
///    `50 × 60`).
/// 3. Exactly one set, no usable `viewBox` → the set axis + the CSS
///    default for the other axis (300 wide / 150 tall).
/// 4. Neither set + a `viewBox` present → the SVG has an intrinsic
///    aspect RATIO but NO intrinsic size; CSS default sizing applies.
///    We resolve to the default object WIDTH (300) and derive the
///    height from the ratio (300 × 300·vbh/vbw). See the Issue 385
///    DEVIATION note: Chrome stretches a ratio-only replaced element to
///    the available inline size; the engine's replaced-element path
///    sizes from a concrete intrinsic, so the default-object-width
///    reading is used here.
/// 5. Otherwise (nothing usable) → the CSS default object size
///    300 × 150.
#[must_use]
pub fn resolve_intrinsic_size(
    width: Option<f32>,
    height: Option<f32>,
    view_box: Option<(f32, f32, f32, f32)>,
) -> (f32, f32) {
    match (width, height, view_box) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((_, _, vbw, vbh))) if vbw > 0.0 && vbh > 0.0 => (w, w * vbh / vbw),
        (None, Some(h), Some((_, _, vbw, vbh))) if vbw > 0.0 && vbh > 0.0 => (h * vbw / vbh, h),
        (Some(w), None, _) => (w, DEFAULT_OBJECT_HEIGHT),
        (None, Some(h), _) => (DEFAULT_OBJECT_WIDTH, h),
        (None, None, Some((_, _, vbw, vbh))) if vbw > 0.0 && vbh > 0.0 => {
            (DEFAULT_OBJECT_WIDTH, DEFAULT_OBJECT_WIDTH * vbh / vbw)
        }
        _ => (DEFAULT_OBJECT_WIDTH, DEFAULT_OBJECT_HEIGHT),
    }
}

/// GH issue #32 — parse a percentage length attribute like SVG's
/// `width="100%"` into the bare percentage number (`100.0`). Returns
/// `None` when the attribute is absent, has no `%` suffix, or the
/// numeric part does not parse.
///
/// [`parse_length_attr`] deliberately rejects percentages (it resolves
/// to concrete CSS pixels and a percentage has no meaning without a
/// containing block). The two parsers are complements: exactly one of
/// them accepts any given well-formed `width` / `height` attribute, and
/// the caller that owns a containing block ([`resolve_used_size`])
/// combines them.
#[must_use]
pub fn parse_percentage_attr(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    let numeric = trimmed.strip_suffix('%')?;
    numeric
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// GH issue #32 — resolve the **used** content size in CSS pixels for a
/// replaced `<svg>` whose containing block width is known.
///
/// [`resolve_intrinsic_size`] answers "what is this SVG's *intrinsic*
/// size", which is the right question for `<img src="*.svg">` (the
/// image is an external resource sized from its own metadata). It is
/// only half the answer for an `<svg>` element in the document, where
/// CSS 2.1 §10.3.2's last clause applies:
///
/// > if `height` and `width` both have computed value `auto` and the
/// > element has an intrinsic ratio but no intrinsic height or width,
/// > … the used value of `width` is calculated from the constraint
/// > equation used for block-level, non-replaced elements in normal
/// > flow
///
/// i.e. a `viewBox`-only `<svg>` — which has a ratio and no intrinsic
/// size — fills its containing block on the inline axis and derives the
/// block axis from the ratio. That is the "responsive SVG" behaviour
/// every icon set relies on, and the case GH #32 was filed against: the
/// engine used the 300 px default object width instead, which on a
/// small page pushed the box off the page and rendered nothing.
///
/// Every other combination defers to [`resolve_intrinsic_size`] — a
/// declared axis still wins, one declared axis still derives the other
/// through the `viewBox` ratio, and an SVG with neither a declared size
/// nor a ratio still lands on the 300 × 150 default object size (which
/// is also where a `None` / degenerate `cb_width` lands).
///
/// `width` / `height` are the *specified* axis values in CSS px —
/// percentages must already be resolved against the containing block by
/// the caller (see `otisk_box_tree::tree::SvgViewport::used_size_px`).
#[must_use]
pub fn resolve_used_size(
    width: Option<f32>,
    height: Option<f32>,
    view_box: Option<(f32, f32, f32, f32)>,
    cb_width: Option<f32>,
) -> (f32, f32) {
    if let (None, None, Some((_, _, vbw, vbh)), Some(cbw)) = (width, height, view_box, cb_width) {
        if vbw > 0.0 && vbh > 0.0 && cbw > 0.0 && cbw.is_finite() {
            return (cbw, cbw * vbh / vbw);
        }
    }
    resolve_intrinsic_size(width, height, view_box)
}

/// One axis of a `viewBox` → viewport mapping: `(scale, translate)`, the
/// same arithmetic usvg applies to the root group (SVG 2 §8.2).
fn view_box_axis(
    vb_origin: f32,
    vb_len: f32,
    viewport: f32,
    scale: f32,
    align: ViewBoxAlign,
) -> (f32, f32) {
    let start = -vb_origin * scale;
    let room = viewport - vb_len * scale;
    let t = match align {
        ViewBoxAlign::Min => start,
        ViewBoxAlign::Mid => start + room / 2.0,
        ViewBoxAlign::Max => start + room,
    };
    (scale, t)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ViewBoxAlign {
    Min,
    Mid,
    Max,
}

/// The parsed `preserveAspectRatio` value: `None` for `none` (stretch),
/// otherwise the x / y alignment and whether it is `slice`. An empty or
/// unparseable value is the SVG 2 §8.2 default `xMidYMid meet`.
fn parse_preserve_aspect_ratio(value: &str) -> Option<(ViewBoxAlign, ViewBoxAlign, bool)> {
    let mut words = value.split_ascii_whitespace().peekable();
    if words.peek() == Some(&"defer") {
        words.next();
    }
    let default = Some((ViewBoxAlign::Mid, ViewBoxAlign::Mid, false));
    let Some(align) = words.next() else {
        return default;
    };
    if align == "none" {
        return None;
    }
    let axis = |s: &str| match s {
        "Min" => Some(ViewBoxAlign::Min),
        "Mid" => Some(ViewBoxAlign::Mid),
        "Max" => Some(ViewBoxAlign::Max),
        _ => None,
    };
    // `xMinYMax` and friends: always 8 ASCII bytes.
    let (Some(x), Some(y)) = (
        align
            .strip_prefix('x')
            .and_then(|r| r.get(..3))
            .and_then(axis),
        align
            .get(4..5)
            .filter(|c| *c == "Y")
            .and(align.get(5..8))
            .and_then(axis),
    ) else {
        return default;
    };
    if align.len() != 8 {
        return default;
    }
    let slice = words.next() == Some("slice");
    Some((x, y, slice))
}

/// Where to draw a whole decoded SVG so that its `viewBox` maps into a
/// laid-out box the way SVG 2 §8.2 says, instead of being stretched.
///
/// usvg maps the root `viewBox` into its own render viewport
/// (`render_size`, `usvg::Tree::size()`), and both paint backends scale
/// that viewport onto the destination non-uniformly. When the box has
/// another aspect ratio than the render viewport (a `height="100%"` svg
/// in a definite flex item, CSS `width` / `height` over the attributes)
/// a plain stretch loses the `preserveAspectRatio` alignment: a `slice`
/// crop stretches instead of covering, a `meet` graphic distorts.
///
/// Because both mappings are axis-aligned scale + translate, the right
/// draw is the same draw into another rect: this returns `(x, y, w, h)`,
/// relative to the box origin and in the box's units, such that drawing
/// the render viewport into it puts the viewBox exactly where a viewport
/// of `dest_w` × `dest_h` would. The caller clips to the box (an `<svg>`
/// element's UA `overflow` is `hidden`).
///
/// The render viewport must hold the whole viewBox, i.e. have its aspect
/// ratio; [`fit_root_to_view_box`] makes sure it does for an `<svg>`
/// element. Under `meet`, content outside the viewBox is not shown.
///
/// Returns `None` when the plain stretch is already right, so the caller
/// keeps its existing draw byte for byte: no or a degenerate `viewBox`,
/// `preserveAspectRatio="none"`, degenerate sizes, or a box with the
/// render viewport's aspect ratio (relative difference under 1e-4).
#[must_use]
pub fn viewport_draw_rect(
    view_box: Option<(f32, f32, f32, f32)>,
    preserve_aspect_ratio: &str,
    render_size: (f32, f32),
    dest_w: f32,
    dest_h: f32,
) -> Option<(f32, f32, f32, f32)> {
    let (vbx, vby, vbw, vbh) = view_box?;
    let (rw, rh) = render_size;
    let valid = |v: f32| v.is_finite() && v > 0.0;
    if !(valid(vbw) && valid(vbh) && valid(rw) && valid(rh) && valid(dest_w) && valid(dest_h)) {
        return None;
    }
    if ((rw / rh) / (dest_w / dest_h) - 1.0).abs() < 1e-4 {
        return None;
    }
    let (ax, ay, slice) = parse_preserve_aspect_ratio(preserve_aspect_ratio)?;
    let uniform = |w: f32, h: f32| {
        let (sx, sy) = (w / vbw, h / vbh);
        if slice {
            sx.max(sy)
        } else {
            sx.min(sy)
        }
    };
    let (si, sd) = (uniform(rw, rh), uniform(dest_w, dest_h));
    let (six, tix) = view_box_axis(vbx, vbw, rw, si, ax);
    let (siy, tiy) = view_box_axis(vby, vbh, rh, si, ay);
    let (sdx, tdx) = view_box_axis(vbx, vbw, dest_w, sd, ax);
    let (sdy, tdy) = view_box_axis(vby, vbh, dest_h, sd, ay);
    // render space → viewBox (inverse of the usvg root transform) →
    // box space; the render viewport's corners land on the draw rect.
    let (kx, ky) = (sdx / six, sdy / siy);
    Some((tdx - kx * tix, tdy - ky * tiy, kx * rw, ky * rh))
}

/// Issue 385 — the parsed root-`<svg>` sizing attributes:
/// `(width, height, viewBox)`. Each component is `None` when the
/// corresponding attribute is absent or unparseable. This is exactly the
/// argument shape [`resolve_intrinsic_size`] consumes.
pub type SvgSizeAttrs = (Option<f32>, Option<f32>, Option<(f32, f32, f32, f32)>);

/// Issue 385 — scan the raw SVG bytes for the root `<svg>` element's
/// `width`, `height`, and `viewBox` attributes WITHOUT a full XML parse.
///
/// usvg's `Tree::size()` follows SVG-spec sizing (a missing `height`
/// resolves to 100% of the viewBox height), which is wrong for CSS
/// `<img>` layout. To run the CSS-correct [`resolve_intrinsic_size`] we
/// need the author's literal attributes, so we lex just the opening
/// `<svg …>` tag here. roxmltree (used by [`cmyk_recovery`]) would also
/// work, but a focused lexer keeps the decode path allocation-light and
/// avoids a second full parse of the document.
///
/// Returns `(width, height, view_box)` with each component `None` when
/// the corresponding attribute is absent or unparseable — exactly the
/// shape [`resolve_intrinsic_size`] consumes.
#[must_use]
pub fn scan_svg_attrs(bytes: &[u8]) -> SvgSizeAttrs {
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        // Lossy fall-back: attribute values we care about (numbers,
        // viewBox) are ASCII, so a lossy decode preserves them. The
        // alloc only happens for non-UTF-8 input, which is rare.
        Err(_) => return scan_svg_attrs_str(&String::from_utf8_lossy(bytes)),
    };
    scan_svg_attrs_str(text)
}

fn scan_svg_attrs_str(text: &str) -> SvgSizeAttrs {
    let Some(tag) = svg_open_tag(text) else {
        return (None, None, None);
    };
    let width = scan_attr(tag, "width").and_then(parse_length_attr);
    let height = scan_attr(tag, "height").and_then(parse_length_attr);
    let view_box = scan_attr(tag, "viewbox").and_then(parse_view_box);
    (width, height, view_box)
}

/// Issue 385 — true when the root `<svg>` start tag TEXTUALLY declares
/// any of `width`, `height`, or `viewBox` — regardless of whether the
/// value is a px length [`parse_length_attr`] can resolve.
///
/// [`decode`] uses this to decide its fallback: when the lexer parses no
/// usable px attributes but the tag DOES declare one (e.g. `width="100mm"`
/// / `width="50%"`), the engine defers to usvg's unit-resolved
/// `tree.size()` instead of the CSS default object size — preserving the
/// pre-Issue-385 `<img>` sizing for unit / percentage SVGs. A truly
/// attribute-less SVG returns `false` here and correctly lands on the CSS
/// default (300 × 150).
#[must_use]
pub fn svg_root_declares_size(bytes: &[u8]) -> bool {
    let owned;
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => {
            owned = String::from_utf8_lossy(bytes).into_owned();
            owned.as_str()
        }
    };
    let Some(tag) = svg_open_tag(text) else {
        return false;
    };
    scan_attr(tag, "width").is_some()
        || scan_attr(tag, "height").is_some()
        || scan_attr(tag, "viewbox").is_some()
}

/// Isolate the root `<svg>` element's start-tag attribute string from a
/// full SVG document. Returns the substring between `<svg` and the `>`
/// that closes the start tag, or `None` when there is no root `<svg`.
///
/// Attribute values never legally contain a raw `>`, so the first `>`
/// after the tag name ends the open tag. The byte after `<svg` must be
/// whitespace, `>` or `/` so `<svgfoo` does not match.
fn svg_open_tag(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let svg_pos = lower.find("<svg")?;
    let after = svg_pos + 4;
    if let Some(c) = lower.as_bytes().get(after) {
        if !(c.is_ascii_whitespace() || *c == b'>' || *c == b'/') {
            return None;
        }
    }
    let tag_end = lower[after..]
        .find('>')
        .map_or(lower.len(), |rel| after + rel);
    // `text` shares the byte layout of `lower` (ASCII lowercase does not
    // change byte length), so the indices are valid in `text`.
    Some(&text[after..tag_end])
}

/// Extract the value of attribute `name` (matched case-insensitively)
/// from an already-isolated start-tag attribute string. Returns the raw
/// (un-entity-decoded) value; the values we read (lengths, viewBox) do
/// not contain XML entities in practice.
fn scan_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    scan_attr_span(tag, name).map(|(_, v0, v1)| &tag[v0..v1])
}

/// [`scan_attr`] as byte offsets into `tag`: `(name_start, value_start,
/// value_end)`; the closing quote is at `value_end`.
fn scan_attr_span(tag: &str, name: &str) -> Option<(usize, usize, usize)> {
    let lower = tag.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(name) {
        let idx = search_from + rel;
        // Left boundary: the attribute name must be preceded by
        // whitespace or the tag start (so `viewbox` does not match the
        // tail of `preserveviewbox`, and `width` does not match
        // `strokewidth`).
        let left_ok = idx == 0 || lower.as_bytes()[idx - 1].is_ascii_whitespace();
        let after = idx + name.len();
        // Right boundary: next non-space char must be `=`.
        let mut j = after;
        let bytes = lower.as_bytes();
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let eq_ok = bytes.get(j) == Some(&b'=');
        if left_ok && eq_ok {
            j += 1; // past '='
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Value is quoted (`"` or `'`).
            let &quote = bytes.get(j)?;
            if quote != b'"' && quote != b'\'' {
                search_from = after;
                continue;
            }
            let val_start = j + 1;
            let rel_end = tag[val_start..].find(quote as char)?;
            return Some((idx, val_start, val_start + rel_end));
        }
        search_from = after;
    }
    None
}

/// `bytes` with the root `<svg>`'s `width` / `height` attributes replaced
/// by `width` × `height` user units, or `None` when the document has no
/// root `<svg>` start tag or is not UTF-8.
fn with_root_size(bytes: &[u8], width: f32, height: f32) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let tag = svg_open_tag(text)?;
    // `svg_open_tag` returns a subslice of `text`.
    let tag_at = tag.as_ptr() as usize - text.as_ptr() as usize;
    let mut cut: Vec<(usize, usize)> = ["width", "height"]
        .iter()
        .filter_map(|name| scan_attr_span(tag, name))
        .map(|(n0, _, v1)| (n0, v1 + 1))
        .collect();
    cut.sort_unstable();
    let mut new_tag = format!(" width=\"{width}\" height=\"{height}\"");
    let mut at = 0;
    for (start, end) in cut {
        new_tag.push_str(&tag[at..start]);
        at = end;
    }
    new_tag.push_str(&tag[at..]);
    let mut out = String::with_capacity(text.len() + 32);
    out.push_str(&text[..tag_at]);
    out.push_str(&new_tag);
    out.push_str(&text[tag_at + tag.len()..]);
    Some(out.into_bytes())
}

/// The source of an inline `<svg>` element, rewritten so that usvg's
/// render viewport has the proportions of the `viewBox`, or `None` when
/// it already has them (or nothing can be said: no `viewBox`,
/// `preserveAspectRatio="none"`, a `width` / `height` in a unit the
/// lexer does not resolve, non-UTF-8 bytes).
///
/// An `<svg>` element's viewport is the box layout gives it, which only
/// the page assembler knows; it draws the decoded SVG into that box with
/// [`viewport_draw_rect`]. That mapping needs the render viewport to hold
/// the whole `viewBox`. usvg sizes its viewport from the attributes alone
/// (a missing `width` / `height` is 100 %, and a percentage resolves
/// against the `viewBox`), so `width="960"` with `viewBox="0 0 75 60"`
/// becomes a 960 × 60 viewport, and `width="200" height="100"` with a
/// square `viewBox` a 2:1 one, and with `slice` the part of the `viewBox`
/// outside it is gone before the box is known. Rewriting the root size
/// before the one parse keeps every `viewBox` unit in the render, at the
/// same width usvg would have used.
///
/// Only for `<svg>` elements: an `<img src="*.svg">` or a CSS image is
/// drawn by its own sizing rules and keeps the source as authored.
#[must_use]
pub fn fit_root_to_view_box(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let tag = svg_open_tag(text)?;
    let (_, _, vbw, vbh) = scan_attr(tag, "viewbox").and_then(parse_view_box)?;
    if !(vbw > 0.0 && vbh > 0.0) {
        return None;
    }
    if scan_attr(tag, "preserveaspectratio")
        .is_some_and(|p| parse_preserve_aspect_ratio(p).is_none())
    {
        return None;
    }
    // usvg's resolution of one root axis (`convert_doc` /
    // `resolve_svg_size`): absent is 100 %, a percentage is of the
    // viewBox, a number (or `px`) is itself.
    let axis = |name: &str, vb_len: f32| -> Option<f32> {
        match scan_attr(tag, name).map(str::trim) {
            None => Some(vb_len),
            Some(v) => match v.strip_suffix('%') {
                Some(p) => p.trim().parse::<f32>().ok().map(|p| vb_len * p / 100.0),
                None => parse_length_attr(v),
            },
        }
    };
    let (w, h) = (axis("width", vbw)?, axis("height", vbh)?);
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return None;
    }
    if ((w / h) / (vbw / vbh) - 1.0).abs() < 1e-4 {
        return None;
    }
    with_root_size(bytes, w, w * vbh / vbw)
}

// Issue 262 (Phase 9) — parallel-XML CMYK / spot-colour recovery. See
// `cmyk_recovery.rs` for the pre-parse pass that captures CMYK / spot /
// ICC-named colours BEFORE usvg drops them to sRGB.
pub mod cmyk_recovery;

// The SVG → PDF emit tier (Form-XObject splice + cross-pipeline font
// dedup) lives in `crate::svg_emit`, not here: it consumes the PDF
// emitter and the box tree, so it sits *above* the box tree while this
// decode core sits below it. Splitting them is what lets this module
// become the standalone `otisk-svg` crate.

/// HTML cascade values plumbed into the SVG decode pass.
///
/// CSS Color 4 §4.4 + SVG 2 §6.3 say SVG presentation attributes can
/// reference `currentColor`, `font-family`, and `font-size` from the
/// containing-document cascade. We pull these three off the HTML
/// element that hosts the `<img src="*.svg">` (or, in Issue 256, the
/// inline `<svg>` element) and pass them through to `usvg::Options`
/// so resolution at parse time matches the surrounding HTML.
///
/// Defaults match `usvg::Options::default()` so a caller that has no
/// HTML cascade context (e.g. a unit test decoding raw SVG bytes
/// directly) gets reasonable behaviour.
#[derive(Clone, Debug)]
pub struct SvgCascade {
    /// Default `font-family` for SVG `<text>` without an explicit
    /// `font-family` attribute. Goes to `usvg::Options.font_family`
    /// — note: it's a single string (usvg owns the fallback chain
    /// internally), so the caller serialises the HTML cascade's
    /// `font-family` list with comma-separation if multiple families
    /// are configured.
    pub font_family: String,
    /// Default `font-size` in CSS points (pt). usvg interprets the
    /// value as user-space units; the engine emits SVG at 1 px = 1 pt
    /// (no DPI scaling), matching the existing `<img>` codepath.
    pub font_size: f32,
    /// `currentColor` resolution for SVG fill / stroke. Stored as an
    /// 8-bit sRGB triple — usvg's `Color` is RGB-only, so any
    /// non-RGB HTML cascade colour (CMYK, spot) is squashed to its
    /// RGB fallback here. The squash is logged via
    /// `crate::diag::DiagCode::SvgCmykColorDropped` at decode time
    /// by the caller (the engine pipeline) so authors learn about
    /// the limitation without the diagnostic being attached to every
    /// SVG decode that happens to use a CSS literal CMYK.
    pub current_color: [u8; 3],
}

impl Default for SvgCascade {
    /// Mirrors `usvg::Options::default()` — Times New Roman, 12pt,
    /// black currentColor. Suitable for tests; production callers
    /// pass values resolved off [`otisk_style::computed::style::ComputedStyle`].
    fn default() -> Self {
        Self {
            font_family: "Times New Roman".to_owned(),
            font_size: 12.0,
            current_color: [0, 0, 0],
        }
    }
}

impl SvgCascade {
    /// Issue 261 — project the HTML cascade off a [`ComputedStyle`] into
    /// the carrier shape `decode` / `build_options` consume.
    ///
    /// This is the production constructor for every carrier-register
    /// site (`<img src="*.svg">`, `background-image: url(*.svg)`,
    /// `content: url(*.svg)`, inline `<svg>`). Before Issue 261 each
    /// site passed [`SvgCascade::default`] (Times New Roman 12pt
    /// black) which dropped the surrounding HTML cascade — an inline
    /// `<svg>` inside `<p style="font-family: Inter; color: red">`
    /// rendered its `<text>` glyphs with the engine default face and
    /// black. After Issue 261 the cascade flows through.
    ///
    /// Field projections:
    /// * `font_family` — the first declared family in
    ///   `style.font_family`. usvg's `Options.font_family` is a single
    ///   string; SVG `<text>` with an explicit `font-family` attribute
    ///   overrides per-element. Empty list (the engine's default
    ///   "use the bundled fallback") projects to the empty string —
    ///   which lets usvg fall back to its own default (the engine's
    ///   bundled face is discovered through the fontdb either way).
    /// * `font_size` — `style.font_size` in CSS points, 1:1.
    /// * `current_color` — the RGB collapse of `style.color`. The
    ///   collapse goes through [`otisk_style::css::value::Color::to_rgb_fallback`]
    ///   so CMYK / Named / Spot / Mix / CurrentColor variants all
    ///   surface a concrete RGB triple. Alpha is NOT tracked (usvg's
    ///   `Color` is RGB-only); the project's existing
    ///   `SvgCmykColorDropped` diagnostic already covers the
    ///   non-sRGB-loss case.
    #[must_use]
    pub fn from_computed_style(style: &otisk_style::computed::style::ComputedStyle) -> Self {
        let font_family = style
            .font_family
            .first()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_default();
        let rgb = style.color.to_rgb_fallback();
        Self {
            font_family,
            font_size: style.font_size,
            current_color: [rgb.r, rgb.g, rgb.b],
        }
    }
}

/// One parsed SVG document.
///
/// The carrier alongside `crate::image::DecodedImage` raster variants.
/// Owns the parsed `usvg::Tree` (already font-resolved against the
/// engine's fontdb at parse time) plus the declared SVG viewport
/// — the intrinsic dimensions that resolve `auto` width/height per
/// CSS Images 3 §5.1 ("default object size"). Conversion to a PDF
/// Form XObject is deferred to Issue 253+: the carrier holds the
/// parsed tree once per unique URL via the URL-keyed dedup cache in
/// `crate::box_tree::tree::BoxArena::image_index_by_url`.
///
/// The tree is wrapped in `Arc` because `usvg::Tree` is not `Clone`;
/// `Arc` keeps `crate::image::DecodedImage` `Clone` so existing
/// engine code (which `.clone()`s decoded images through
/// `BuildResult` propagation) doesn't need a special-case branch.
#[derive(Clone, Debug)]
pub struct SvgDocument {
    /// The parsed usvg tree. Wrapped in `Arc` for cheap clones; tree
    /// is read-only after decode (no engine code mutates it).
    pub tree: Arc<usvg::Tree>,
    /// CSS intrinsic width in user units (≈ CSS px at 1 px = 1 pt).
    ///
    /// Issue 385 — resolved via [`resolve_intrinsic_size`] from the
    /// author's literal `width` / `height` / `viewBox` attributes at
    /// decode time, NOT from `usvg::Tree::size()`. usvg's size follows
    /// SVG-spec sizing (a missing `height` becomes 100% of the viewBox
    /// height); CSS `<img>` layout wants the height derived from the
    /// viewBox aspect ratio. `tree.size()` is reserved solely for the
    /// svg2pdf render viewport (the Form XObject's internal `/Matrix`).
    pub width: f32,
    /// CSS intrinsic height — same shape + Issue 385 resolution as
    /// [`Self::width`].
    pub height: f32,
    /// Issue 262 (Phase 9) — non-sRGB colour overrides extracted via
    /// the parallel-XML pre-parse. `is_empty()` is the common case
    /// (no `device-cmyk()` / `color()` / `spot-color()` declarations);
    /// the surface emit pass (`crate::svg_emit::emit::emit_svg_form_xobject`)
    /// short-circuits the content-stream rewrite entirely when the
    /// plan is empty, preserving byte-identity for the existing 9-
    /// fixture WASM-parity baseline.
    ///
    /// Wrapped in `Arc` to keep `SvgDocument: Clone` cheap (the plan
    /// can carry a handful of `String` allocations per recovered
    /// element).
    pub cmyk_recovery: Arc<cmyk_recovery::CmykRecoveryPlan>,
    /// Issue 432 — gradient stop recovery carried out of the Issue 389
    /// pre-process. Each entry pairs a gradient's deterministic sRGB
    /// approximations (the post-process match key) with the author's
    /// original `device-cmyk()` / `spot-color()` stop colours, so the
    /// emit pass can rewrite the svg2pdf-emitted shading dictionary from
    /// sRGB ICCBased to a true `/DeviceCMYK` (or single-spot
    /// `/Separation`) shading. Empty for every gradient without a
    /// non-sRGB stop — the post-process short-circuits, keeping
    /// pure-sRGB gradients byte-identical.
    ///
    /// `Arc`-wrapped for the same cheap-clone reason as
    /// [`Self::cmyk_recovery`].
    pub gradient_recovery: Arc<Vec<cmyk_recovery::GradientRecovery>>,
    /// Issue 465 — hrefs of `<image>` elements the asset resolver could
    /// not satisfy (missing, refused, or bytes in no format usvg
    /// accepts).
    ///
    /// usvg's own behaviour for an unresolvable `<image>` is to drop it
    /// silently, which is how GH#18 reached a user as "the image is just
    /// blank". Collecting the hrefs lets the caller raise the same
    /// `E0011 ImageLoadFailed` diagnostic an HTML `<img>` failure
    /// produces, so a missing asset is *reported* rather than inferred
    /// from an empty region of the page.
    ///
    /// Empty for every document whose images all resolved — and for
    /// every document parsed without a resolver, which is what keeps the
    /// no-resolver path byte-identical.
    pub unresolved_hrefs: Vec<String>,
}

impl SvgDocument {
    /// Width in pixels (= points at 72 DPI) for parity with
    /// `crate::image::DecodedImage::width`.
    ///
    /// Rounded up to the nearest integer because the box-tree
    /// builder records intrinsic dimensions as `u32`; the original
    /// `f32` width is preserved on [`Self::width`] for callers that
    /// need the fractional value.
    #[must_use]
    pub fn pixel_width(&self) -> u32 {
        self.width.ceil().max(1.0) as u32
    }

    /// Height counterpart of [`Self::pixel_width`].
    #[must_use]
    pub fn pixel_height(&self) -> u32 {
        self.height.ceil().max(1.0) as u32
    }
}

/// Error returned from [`decode`] when SVG bytes fail to parse, or
/// from [`emit::emit_svg_form_xobject`] when svg2pdf's chunk
/// conversion fails (Issue 253).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SvgError {
    /// `usvg::Tree::from_data` rejected the bytes.
    #[error("usvg parse error: {0}")]
    Parse(String),
    /// usvg refused the SVG because it passes one of its limits: it nests
    /// deeper than `usvg::MAX_NESTING`, refers to itself in a loop, takes
    /// too many conversion steps, or has an overlong selector.
    #[error("{0}")]
    TooDeep(String),
    /// `svg2pdf::to_chunk` rejected the parsed tree at PDF emit time
    /// (Issue 253). Carries the upstream error's `Display` form so the
    /// engine's `E0021 SvgFontLoadError` / future emit-surface
    /// diagnostics can quote it.
    #[error("svg2pdf emit error: {0}")]
    Emit(String),
}

impl From<usvg::Error> for SvgError {
    fn from(error: usvg::Error) -> Self {
        if error.is_limit() {
            Self::TooDeep(error.to_string())
        } else {
            Self::Parse(error.to_string())
        }
    }
}

/// True if `bytes` look like an SVG document.
///
/// Detection mirrors what browsers do: skip an optional UTF-8 BOM +
/// leading whitespace, then accept any prolog (XML declaration,
/// `<!DOCTYPE ...>`, `<!-- ... -->` comments) before the **first
/// element** must be `<svg`. This is strict enough to reject HTML
/// documents that happen to contain an inline `<svg>` mid-body, while
/// still tolerating the full range of SVG prologs encountered in the
/// wild.
///
/// Returns `false` for empty input, for HTML (`<!DOCTYPE html>` /
/// `<html`), and for anything that doesn't start with `<` after
/// stripping the prolog.
#[must_use]
pub fn is_svg(bytes: &[u8]) -> bool {
    let mut i = 0;
    // UTF-8 BOM.
    if bytes.len() >= 3 && bytes[0..3] == [0xEF, 0xBB, 0xBF] {
        i = 3;
    }
    // Walk past optional prolog constructs in any order until we hit
    // the first element open. Each construct is one of:
    //   * whitespace
    //   * `<?xml ... ?>`  XML declaration / processing instruction
    //   * `<!DOCTYPE ...>`  document type declaration
    //   * `<!-- ... -->`  XML comment
    // Anything else is the first element — for SVG it must be `<svg`
    // (case-insensitive, with a non-letter boundary). The 8 KiB cap
    // is a defensive cutoff so a hostile multi-megabyte comment can't
    // make this O(N) on the whole document.
    let cap = bytes.len().min(8 * 1024);
    while i < cap {
        // Skip whitespace.
        if matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            return false;
        }
        // Already at `<`. Inspect the byte that follows.
        if i + 1 >= cap {
            return false;
        }
        match bytes[i + 1] {
            b'?' => {
                // XML PI / declaration. Consume through `?>`.
                let mut j = i + 2;
                while j + 1 < cap && !(bytes[j] == b'?' && bytes[j + 1] == b'>') {
                    j += 1;
                }
                if j + 1 >= cap {
                    return false;
                }
                i = j + 2;
            }
            b'!' => {
                // Either DOCTYPE or `<!-- ... -->` comment, or
                // `<![CDATA[ ... ]]>` (rare in prologs but tolerate).
                if bytes[i + 2..].starts_with(b"--") {
                    // Comment.
                    let mut j = i + 4;
                    while j + 2 < cap
                        && !(bytes[j] == b'-' && bytes[j + 1] == b'-' && bytes[j + 2] == b'>')
                    {
                        j += 1;
                    }
                    if j + 2 >= cap {
                        return false;
                    }
                    i = j + 3;
                } else {
                    // DOCTYPE or CDATA. Consume to the next `>` —
                    // SVG / XML DOCTYPEs do not legally contain
                    // unescaped `>` inside their internal subset, so
                    // the naive scan is safe enough for sniffing.
                    let mut j = i + 2;
                    while j < cap && bytes[j] != b'>' {
                        j += 1;
                    }
                    if j >= cap {
                        return false;
                    }
                    i = j + 1;
                }
            }
            _ => {
                // First real element. Must be `<svg` (case-insensitive)
                // with a non-letter boundary, otherwise this is not
                // SVG.
                let tail = &bytes[i + 1..cap];
                let needle = b"svg";
                if tail.len() < needle.len() {
                    return false;
                }
                for (k, exp) in needle.iter().enumerate() {
                    if tail[k].to_ascii_lowercase() != *exp {
                        return false;
                    }
                }
                // Reject `<svgX` where X is an ASCII letter.
                if tail.len() > needle.len() && tail[needle.len()].is_ascii_alphabetic() {
                    return false;
                }
                return true;
            }
        }
    }
    false
}

/// Build a `usvg::Options` populated with the cascade values + the
/// engine's font database. The fontdb is moved into the options'
/// `Arc<fontdb::Database>` slot via `fontdb_mut` so usvg's text
/// resolver sees every face the HTML pipeline saw.
///
/// The function is split out from [`decode`] so unit tests can
/// inspect the options without running a full parse, and so callers
/// who pre-build options once per render (Issue 253+) can call it
/// directly.
#[must_use]
pub fn build_options<'a>(cascade: &SvgCascade, fontdb: fontdb::Database) -> usvg::Options<'a> {
    build_options_with_resolver(cascade, fontdb, None)
}

/// Issue 465 — [`build_options`] plus an [`AssetResolver`] for SVG
/// `<image href="...">`.
///
/// usvg resolves an `<image>` href through
/// `usvg::Options::image_href_resolver`, whose **default** string arm
/// treats the href as a filesystem path relative to `resources_dir`. The
/// engine leaves `resources_dir` unset and has no filesystem to speak of
/// (and under WASM there is none at all), so an external-href `<image>`
/// resolved to nothing, painted nothing, and emitted no diagnostic. A
/// `data:` href worked, because that is usvg's *other* arm and it decodes
/// in-process — which is exactly why the bug looked like "resolver bytes
/// never paint" when the resolver was never consulted in the first place.
///
/// With `None` an external href resolves to nothing; no file is read.
///
/// Resolution goes through [`AssetResolver::resolve`], not `fetch`, so the
/// `data:` interception and the deny-by-default containment on the one
/// egress path apply here exactly as they do for HTML assets. A refused or
/// missing href yields `None` — the image is absent, and the caller
/// surfaces that as a diagnostic rather than a silent blank.
#[must_use]
pub fn build_options_with_resolver<'a>(
    cascade: &SvgCascade,
    fontdb: fontdb::Database,
    resolver: Option<&'a dyn otisk_asset::AssetResolver>,
) -> usvg::Options<'a> {
    build_options_collecting(cascade, fontdb, resolver, None)
}

/// Issue 465 — [`build_options_with_resolver`] that also records the
/// hrefs it could not resolve into `failures`, so the caller can raise a
/// diagnostic instead of leaving a silently blank region.
///
/// The collector is a `Mutex` because usvg requires the resolver closure
/// to be `Send + Sync`; contention is nil (parsing one tree is
/// single-threaded) and the lock is only taken on the failure path.
///
/// An SVG image that would pass usvg's limits where it stands is left out
/// and recorded too.
#[must_use]
pub(crate) fn build_options_collecting<'a>(
    cascade: &SvgCascade,
    fontdb: fontdb::Database,
    resolver: Option<&'a dyn otisk_asset::AssetResolver>,
    failures: Option<&'a std::sync::Mutex<Vec<String>>>,
) -> usvg::Options<'a> {
    let mut opts = build_options_inner(cascade, fontdb);
    let report = move |href: String| {
        if let Some(mut failures) = failures.and_then(|f| f.lock().ok()) {
            failures.push(href);
        }
    };

    // The `data:` arm is usvg's own.
    let usvg_resolve_data = usvg::ImageHrefResolver::default_data_resolver();
    opts.image_href_resolver.resolve_data = Box::new(move |mime, data, opts| {
        let resolved = usvg_resolve_data(mime, data, opts);
        if opts.limits.take_refused_image() {
            report(format!("data:{mime}"));
        }
        resolved
    });

    if let Some(resolver) = resolver {
        let open = OpenSvgs::default();
        opts.image_href_resolver.resolve_string =
            Box::new(move |href: &str, opts: &usvg::Options| {
                let resolved = resolver.resolve(href).ok().and_then(|bytes| {
                    if is_svg_bytes(&bytes) {
                        open.nest(href, || {
                            usvg::Tree::from_data(&bytes, opts)
                                .ok()
                                .map(usvg::ImageKind::SVG)
                        })
                    } else {
                        bitmap_kind_from_bytes(bytes)
                    }
                });
                if resolved.is_none() {
                    report(href.to_owned());
                }
                resolved
            });
    }
    opts
}

/// The hrefs of the SVG images being converted at one moment, each inside
/// the one before it.
///
/// Locked only because usvg wants its resolvers `Sync`; one tree is parsed
/// on one thread.
#[derive(Default)]
struct OpenSvgs(std::sync::Mutex<Vec<String>>);

impl OpenSvgs {
    /// Run `convert` for the SVG image at `href`, or return `None` when that
    /// image is inside itself.
    fn nest<T>(&self, href: &str, convert: impl FnOnce() -> Option<T>) -> Option<T> {
        let hrefs = || {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if hrefs().iter().any(|open| open == href) {
            return None;
        }
        hrefs().push(href.to_owned());
        let converted = convert();
        hrefs().pop();
        converted
    }
}

/// Issue 465 — classify resolver-returned bytes into a `usvg::ImageKind`.
///
/// Mirrors usvg's own default-resolver sniffing (magic bytes, not the
/// href's extension) so a resolver-fed image is treated exactly like a
/// `data:` one. SVG is text, so the caller sniffs it before the binary
/// magics here and parses it through `Tree::from_data` with the same
/// options: an `<image>` pointing at an SVG resolves its own fonts and
/// nested images through the same resolver.
fn bitmap_kind_from_bytes(bytes: Vec<u8>) -> Option<usvg::ImageKind> {
    let data = Arc::new(bytes);
    match data.as_slice() {
        [0xFF, 0xD8, 0xFF, ..] => Some(usvg::ImageKind::JPEG(data)),
        [0x89, b'P', b'N', b'G', ..] => Some(usvg::ImageKind::PNG(data)),
        [b'G', b'I', b'F', b'8', ..] => Some(usvg::ImageKind::GIF(data)),
        // RIFF....WEBP
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => {
            Some(usvg::ImageKind::WEBP(data))
        }
        _ => None,
    }
}

/// `true` when `bytes` look like an SVG document (or a gzipped one).
fn is_svg_bytes(bytes: &[u8]) -> bool {
    // SVGZ — gzip magic. usvg decompresses it itself in `from_data`.
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return true;
    }
    // Otherwise look for an `<svg` token near the start, past any BOM,
    // XML declaration, doctype or comment.
    let head_len = bytes.len().min(1024);
    let head = &bytes[..head_len];
    head.windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg"))
}

/// The pre-465 body of [`build_options`], unchanged.
fn build_options_inner<'a>(cascade: &SvgCascade, fontdb: fontdb::Database) -> usvg::Options<'a> {
    // Issue 261 — project the HTML cascade's `color` into a usvg
    // stylesheet so `fill="currentColor"` / `stroke="currentColor"` on
    // SVG elements resolve to the surrounding HTML element's colour.
    // usvg has no first-class "current color" option; injecting a
    // `svg { color: ... }` rule via `style_sheet` is the canonical
    // path (usvg merges the user stylesheet ahead of the SVG's own
    // styles, with author rules still winning per CSS cascade).
    //
    // `:root` is unsupported by usvg's simplecss-backed selector
    // engine; `svg` matches the root SVG element and cascades the
    // `color` property to every descendant per the SVG 2 §6.3
    // presentation-attribute rules.
    //
    // Gating: ONLY inject the stylesheet when the cascade carries a
    // non-default (non-black) `current_color`. Black is usvg's own
    // implicit default for `color`, so suppressing the rule there
    // keeps `build_options(default)` byte-identical with the pre-261
    // path — load-bearing for the wasm_parity corpus where existing
    // SVG fixtures use `SvgCascade::default()` and must keep their
    // SHA-256.
    let [r, g, b] = cascade.current_color;
    let style_sheet = if (r, g, b) == (0, 0, 0) {
        None
    } else {
        Some(format!("svg {{ color: #{r:02x}{g:02x}{b:02x}; }}"))
    };
    let mut opts = usvg::Options {
        font_family: cascade.font_family.clone(),
        font_size: cascade.font_size,
        style_sheet,
        ..usvg::Options::default()
    };
    *opts.fontdb_mut() = fontdb;
    // An SVG never reads a file by itself: without an asset resolver its
    // `<image href>`s stay empty.
    opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
    opts
}

/// Parse `bytes` as an SVG document.
///
/// `cascade` carries HTML cascade values (font-family, font-size,
/// currentColor). `fontdb` is the engine's font registry projected
/// into `fontdb::Database` form via
/// `crate::text::FontCache::to_fontdb`; usvg's text resolver looks
/// here when an SVG `<text>` references a CSS font family.
///
/// Returns [`SvgError::Parse`] when usvg rejects the bytes. The
/// caller (the codec sniff in `crate::image` or the box-tree
/// `<img>` handler) is responsible for surfacing the failure as an
/// `E0020 SvgParseError` diagnostic.
///
/// Determinism: usvg's parser is a pure function of the bytes +
/// options; given the same fontdb (which we build deterministically
/// from a `BTreeMap`), two calls produce structurally identical
/// trees. `Arc::new(tree)` is the only allocation that doesn't get
/// hashed at parse time; the contents are identical.
///
/// # Errors
///
/// Returns [`SvgError::TooDeep`] when the SVG passes one of usvg's limits,
/// references that form a loop included, and
/// [`SvgError::Parse`] when `usvg::Tree::from_data` rejects
/// the input (malformed XML, unsupported construct, truncated
/// stream, …). Any usvg error variant is squashed to its `Display`
/// form — the engine's diagnostic surface preserves it via
/// `E0020 SvgParseError` (the localised wrapper preserves the
/// inner message under the `{$reason}` placeholder).
pub fn decode(
    bytes: &[u8],
    cascade: &SvgCascade,
    fontdb: fontdb::Database,
) -> Result<SvgDocument, SvgError> {
    decode_with_resolver(bytes, cascade, fontdb, None)
}

/// Issue 465 — [`decode`] with an [`AssetResolver`] for `<image href>`.
///
/// Passing `None` is byte-identical to [`decode`]. See
/// [`build_options_with_resolver`] for why the default usvg behaviour
/// resolves nothing in this engine.
///
/// # Errors
///
/// Same as [`decode`].
pub fn decode_with_resolver(
    bytes: &[u8],
    cascade: &SvgCascade,
    fontdb: fontdb::Database,
    resolver: Option<&dyn otisk_asset::AssetResolver>,
) -> Result<SvgDocument, SvgError> {
    // The pre-passes below recurse over the elements before usvg gets to
    // check them. They read plain text only, so an SVGZ is left to usvg.
    if std::str::from_utf8(bytes).is_ok_and(usvg::nests_too_deep) {
        return Err(usvg::Error::NestingLimitReached.into());
    }

    // Issue 262 (Phase 9) — run the parallel-XML CMYK / spot pre-parse
    // BEFORE handing bytes to usvg. usvg normalises every colour to
    // sRGB at parse time; the pre-parse captures `device-cmyk(...)` /
    // `color(--name ...)` / `spot-color(...)` declarations so the
    // emit pass can rewrite svg2pdf's emitted sRGB operators to
    // honour the author's declared colour space.
    //
    // Failure is soft — a malformed XML stream produces an empty plan
    // with `parse_failed = true`; usvg may still succeed (it is more
    // permissive than roxmltree about whitespace + entity recovery)
    // and the engine falls back to the pre-Issue-262 W0022 path.
    let plan = cmyk_recovery::analyze_svg(bytes);
    // Issue 432 — carry the original CMYK / spot gradient stop colours
    // out of the pre-process so the emit pass can rewrite svg2pdf's
    // sRGB shading dictionary to true DeviceCMYK / Separation ink. Reads
    // the ORIGINAL bytes (the 389 approximation only changes what usvg
    // parses for the ramp; the declared colours live in the source).
    let gradient_recovery = cmyk_recovery::analyze_gradients(bytes);
    // Issue 465 — collect unresolvable `<image href>`s during the parse
    // so the caller can diagnose them; usvg itself drops them silently.
    let href_failures = std::sync::Mutex::new(Vec::new());
    let opts = build_options_collecting(cascade, fontdb, resolver, Some(&href_failures));

    // Issue 389 — pre-process gradient `<stop>` declarations so a
    // non-sRGB `stop-color` (`device-cmyk()` / `cmyk()` / `color()` /
    // `spot-color()`) is approximated to its sRGB `#rrggbb` BEFORE usvg
    // sees it. usvg would otherwise drop the unparseable value to
    // SVG-initial black and collapse the whole brand gradient to a flat
    // black fill — strictly worse than a correctly-shaped colour ramp.
    //
    // `approximate_gradient_stops` returns `None` for any SVG without a
    // non-sRGB gradient stop (the overwhelmingly common case, including
    // every pure-sRGB gradient), so usvg receives the ORIGINAL `bytes`
    // unchanged and the emit path stays byte-identical to the pre-389
    // baseline — load-bearing for the wasm_parity SHA-256 corpus.
    //
    // Note: `analyze_svg` above + `scan_svg_attrs` below both read the
    // ORIGINAL `bytes`. Gradient subtrees are non-rendered containers
    // the fill/stroke recovery walk skips (`SKIP_SUBTREES`), and the
    // root sizing attributes are untouched by the stop rewrite, so the
    // approximation only changes what usvg parses for the gradient
    // ramp.
    let approximated = cmyk_recovery::approximate_gradient_stops(bytes);
    let usvg_bytes: &[u8] = approximated.as_deref().unwrap_or(bytes);
    let tree = usvg::Tree::from_data(usvg_bytes, &opts)?;
    // Issue 385 — derive the LAYOUT intrinsic size from the author's
    // literal `width` / `height` / `viewBox` attributes via the
    // CSS-correct [`resolve_intrinsic_size`], NOT from `tree.size()`.
    //
    // usvg's `tree.size()` follows SVG-spec sizing: a missing `height`
    // resolves to 100% of the viewBox height, so `width="50"` +
    // `viewBox="0 0 100 60"` yields `50 × 60`. CSS layout wants the
    // height derived from the viewBox aspect ratio instead (`50 × 30`,
    // matching Chrome). This is the same logic the inline-`<svg>` path
    // (`otisk_box_tree::tree::SvgViewport::intrinsic_size`) already
    // uses; routing both through `resolve_intrinsic_size` keeps them
    // unified.
    //
    // `tree.size()` is still the RENDER viewport: svg2pdf reads
    // `doc.tree` directly and sets the Form XObject's internal `/Matrix`
    // to normalise that viewport to a unit (1 × 1) box, so the engine's
    // placement `cm` scales the unit box to whatever layout size these
    // intrinsics drive — the scale math stays correct even when the
    // layout size differs from usvg's `tree.size()`.
    let (attr_w, attr_h, attr_vb) = scan_svg_attrs(bytes);
    let (width, height) = if attr_w.is_none()
        && attr_h.is_none()
        && attr_vb.is_none()
        && svg_root_declares_size(bytes)
    {
        // The lexer parsed NO usable px `width` / `height` / `viewBox`,
        // yet the root tag DOES textually declare at least one of them —
        // i.e. it uses a unit / percentage the px-only
        // [`parse_length_attr`] cannot resolve (`100mm`, `50%`, …). usvg
        // DID resolve those to concrete px; defer to its `tree.size()` so
        // unit-bearing `<img>` SVGs keep their pre-Issue-385 sizing. (The
        // CSS-vs-usvg divergence the issue fixes only bites the
        // `width` + `viewBox` shape, which the lexer parses and routes
        // through `resolve_intrinsic_size` above.)
        let size = tree.size();
        (size.width(), size.height())
    } else {
        // Either the lexer parsed usable attrs (→ CSS-correct sizing) or
        // the SVG is truly attribute-less (→ CSS default object size
        // 300 × 150, NOT usvg's content-bbox default).
        resolve_intrinsic_size(attr_w, attr_h, attr_vb)
    };
    Ok(SvgDocument {
        tree: Arc::new(tree),
        width,
        height,
        cmyk_recovery: Arc::new(plan),
        gradient_recovery: Arc::new(gradient_recovery),
        // Issue 465 — drained after the parse; empty unless a resolver
        // was supplied AND an `<image href>` failed to resolve.
        unresolved_hrefs: href_failures
            .lock()
            .map(|mut f| std::mem::take(&mut *f))
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal well-formed SVG — 100×60 viewport, single rectangle.
    /// Kept tiny so the parse test stays inline and runs offline.
    const VALID_SVG: &[u8] = br#"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="100" height="60" viewBox="0 0 100 60">
  <rect x="10" y="10" width="80" height="40" fill="red"/>
</svg>"#;

    /// Malformed SVG — unclosed root element. `usvg::Tree::from_data`
    /// surfaces this via its `roxmltree`-backed parser as an
    /// `Error::ElementsLimitReached` / `Error::ParsingFailed`
    /// variant; either flavour comes through `SvgError::Parse`.
    const MALFORMED_SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg'><rect></svg";

    fn near4(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
        let n = |x: f32, y: f32| (x - y).abs() < 1e-3;
        n(a.0, b.0) && n(a.1, b.1) && n(a.2, b.2) && n(a.3, b.3)
    }

    /// A 75 × 60 viewBox, usvg viewport
    /// 960 × 60 (`height="100%"` of the viewBox), laid out 960 × 1011.
    #[test]
    fn viewport_draw_rect_slice_covers_the_box() {
        let r = viewport_draw_rect(
            Some((45.0, 20.0, 75.0, 60.0)),
            "xMidYMid slice",
            (960.0, 60.0),
            960.0,
            1011.0,
        )
        .expect("aspect differs → corrected");
        // usvg's root transform maps viewBox → render viewport with scale
        // 12.8 and offsets (−576, −610). Map a viewBox point through it,
        // then through the returned draw rect, into box space.
        let to_box = |vx: f32, vy: f32| {
            let (rx, ry) = (vx * 12.8 - 576.0, vy * 12.8 - 610.0);
            (r.0 + rx / 960.0 * r.2, r.1 + ry / 60.0 * r.3)
        };
        // Slice by height: the viewBox top and bottom touch the box's.
        let (_, top) = to_box(45.0, 20.0);
        let (_, bottom) = to_box(45.0, 80.0);
        assert!(
            top.abs() < 1e-2 && (bottom - 1011.0).abs() < 1e-2,
            "{top}..{bottom}"
        );
        // Uniform scale 1011/60, centred: the sides are cropped evenly.
        let (left, _) = to_box(45.0, 20.0);
        let (right, _) = to_box(120.0, 20.0);
        assert!((left + 151.875).abs() < 1e-2 && (right - 1111.875).abs() < 1e-2);
        // The issue's red/blue edge (viewBox x = 75).
        let (edge, _) = to_box(75.0, 20.0);
        assert!((edge - 353.625).abs() < 1e-2, "edge {edge}");
    }

    #[test]
    fn viewport_draw_rect_meet_letterboxes() {
        // Square viewBox, square render viewport, tall box: a centred
        // 120 × 120 square in a 120 × 200 box.
        let r = viewport_draw_rect(Some((0.0, 0.0, 10.0, 10.0)), "", (10.0, 10.0), 120.0, 200.0)
            .expect("corrected");
        assert!(near4(r, (0.0, 40.0, 120.0, 120.0)), "{r:?}");
        let r = viewport_draw_rect(
            Some((0.0, 0.0, 10.0, 10.0)),
            "xMinYMax meet",
            (10.0, 10.0),
            120.0,
            200.0,
        )
        .expect("corrected");
        assert!(near4(r, (0.0, 80.0, 120.0, 120.0)), "{r:?}");
    }

    #[test]
    fn viewport_draw_rect_keeps_the_stretch_where_it_is_right() {
        let vb = Some((0.0, 0.0, 10.0, 10.0));
        // Same aspect: uniform scaling is already exact.
        assert_eq!(viewport_draw_rect(vb, "", (10.0, 10.0), 50.0, 50.0), None);
        // `none` stretches by definition.
        assert_eq!(
            viewport_draw_rect(vb, "none", (10.0, 10.0), 50.0, 90.0),
            None
        );
        assert_eq!(
            viewport_draw_rect(vb, "defer none", (10.0, 10.0), 50.0, 90.0),
            None
        );
        // No viewBox, degenerate sizes.
        assert_eq!(viewport_draw_rect(None, "", (10.0, 10.0), 50.0, 90.0), None);
        assert_eq!(viewport_draw_rect(vb, "", (10.0, 10.0), 0.0, 90.0), None);
        assert_eq!(
            viewport_draw_rect(Some((0.0, 0.0, 0.0, 10.0)), "", (10.0, 10.0), 50.0, 90.0),
            None
        );
    }

    #[test]
    fn with_root_size_replaces_only_the_root_size() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width='960px' viewBox="0 0 75 60" height="100%"><rect width="5" height="5"/></svg>"#;
        let out = String::from_utf8(with_root_size(src, 960.0, 768.0).unwrap()).unwrap();
        assert_eq!(
            out,
            r#"<svg width="960" height="768" xmlns="http://www.w3.org/2000/svg"  viewBox="0 0 75 60" ><rect width="5" height="5"/></svg>"#
        );
        assert!(with_root_size(b"<html></html>", 1.0, 1.0).is_none());
    }

    /// The rewritten source gives usvg a render viewport with the
    /// viewBox's proportions, at the width usvg would have used.
    #[test]
    fn fit_root_to_view_box_gives_the_render_viewport_the_view_box_aspect() {
        let size_of = |src: &[u8]| {
            let fitted = fit_root_to_view_box(src).expect("rewritten");
            let s = decode(&fitted, &SvgCascade::default(), fontdb::Database::new())
                .unwrap()
                .tree
                .size();
            (s.width(), s.height())
        };
        let near2 =
            |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3;
        // `width` + percentage (or missing) `height`: usvg's 960 × 60.
        for src in [
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="960" height="100%" viewBox="45 20 75 60" preserveAspectRatio="xMidYMid slice"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="960px" viewBox="45 20 75 60"/>"#[..],
        ] {
            assert!(near2(size_of(src), (960.0, 768.0)), "{:?}", size_of(src));
        }
        // Absolute attributes of another aspect than the viewBox.
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 100" preserveAspectRatio="xMidYMid slice"/>"#;
        assert!(near2(size_of(src), (200.0, 200.0)));
        // Nothing to do: the aspect already agrees, no viewBox, `none`,
        // or a unit the lexer does not resolve.
        for src in [
            &br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 75 60"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%" viewBox="0 0 75 60"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="150" height="120" viewBox="0 0 75 60"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="960"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="960" viewBox="0 0 75 60" preserveAspectRatio="none"/>"#[..],
            &br#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" viewBox="0 0 75 60"/>"#[..],
        ] {
            assert!(fit_root_to_view_box(src).is_none(), "{}", String::from_utf8_lossy(src));
        }
    }

    #[test]
    fn preserve_aspect_ratio_parses_like_svg2() {
        use ViewBoxAlign::{Max, Mid, Min};
        assert_eq!(parse_preserve_aspect_ratio(""), Some((Mid, Mid, false)));
        assert_eq!(parse_preserve_aspect_ratio("none"), None);
        assert_eq!(
            parse_preserve_aspect_ratio("xMinYMax slice"),
            Some((Min, Max, true))
        );
        assert_eq!(
            parse_preserve_aspect_ratio("defer xMaxYMin"),
            Some((Max, Min, false))
        );
        // Garbage is the default, not a stretch.
        assert_eq!(
            parse_preserve_aspect_ratio("bogus"),
            Some((Mid, Mid, false))
        );
        assert_eq!(
            parse_preserve_aspect_ratio("xMidYMidd"),
            Some((Mid, Mid, false))
        );
    }

    #[test]
    fn is_svg_accepts_canonical_forms() {
        assert!(is_svg(VALID_SVG));
        assert!(is_svg(b"<svg></svg>"));
        assert!(is_svg(b"  <svg/>"));
        assert!(is_svg(b"\n<svg/>"));
        // UTF-8 BOM
        let mut bom_svg = vec![0xEF, 0xBB, 0xBF];
        bom_svg.extend_from_slice(b"<svg/>");
        assert!(is_svg(&bom_svg));
        // XML prolog + comment + DOCTYPE in front of the svg root.
        let with_prolog = br#"<?xml version="1.0"?>
<!-- a comment -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#;
        assert!(is_svg(with_prolog));
    }

    #[test]
    fn is_svg_rejects_non_svg() {
        assert!(!is_svg(b""));
        assert!(!is_svg(b"GIF89a"));
        assert!(!is_svg(&[0xFF, 0xD8, 0xFF])); // JPEG SOI
        assert!(!is_svg(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])); // PNG
                                                                             // HTML — leading `<` but no `<svg` in the prolog.
        assert!(!is_svg(b"<!DOCTYPE html><html><body></body></html>"));
        assert!(!is_svg(b"<html><body><svg/></body></html>"));
        // Plain text without any `<`.
        assert!(!is_svg(b"hello world"));
    }

    #[test]
    fn decode_well_formed_svg_returns_document() {
        let cascade = SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let doc = decode(VALID_SVG, &cascade, fontdb).expect("valid SVG must parse");
        assert!(doc.width > 0.0, "width must be positive; got {}", doc.width);
        assert!(
            doc.height > 0.0,
            "height must be positive; got {}",
            doc.height
        );
        // The SVG declares width=100 height=60 viewBox 0 0 100 60.
        assert!(
            (doc.width - 100.0).abs() < 0.5,
            "expected width ≈ 100; got {}",
            doc.width
        );
        assert!(
            (doc.height - 60.0).abs() < 0.5,
            "expected height ≈ 60; got {}",
            doc.height
        );
    }

    #[test]
    fn decode_malformed_svg_surfaces_parse_error() {
        let cascade = SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let err = decode(MALFORMED_SVG, &cascade, fontdb).expect_err("malformed SVG must reject");
        match err {
            SvgError::Parse(msg) => assert!(!msg.is_empty(), "parse error must carry a message"),
            other => panic!("expected SvgError::Parse, got {other:?}"),
        }
    }

    #[test]
    fn pixel_dimensions_match_floor_ceiling() {
        let cascade = SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let doc = decode(VALID_SVG, &cascade, fontdb).unwrap();
        // 100×60 SVG rounds to 100×60 px.
        assert_eq!(doc.pixel_width(), 100);
        assert_eq!(doc.pixel_height(), 60);
    }

    /// Issue 261 — `from_computed_style` round-trip. Build a
    /// `ComputedStyle` with an explicit family + size + color, project
    /// to `SvgCascade`, and confirm each field lands. The empty-family
    /// case is checked separately below.
    #[test]
    fn from_computed_style_projects_family_size_color() {
        use otisk_style::atom::AtomString;
        use otisk_style::computed::style::ComputedStyle;
        use otisk_style::css::value::{Color, Rgb};

        let style = ComputedStyle {
            font_family: std::sync::Arc::new(vec![
                AtomString::new("Inter"),
                AtomString::new("sans-serif"),
            ]),
            font_size: 18.0,
            color: Color::Rgb(Rgb::new(255, 0, 0)),
            ..ComputedStyle::default()
        };

        let cascade = SvgCascade::from_computed_style(&style);
        assert_eq!(cascade.font_family, "Inter");
        assert!(
            (cascade.font_size - 18.0).abs() < f32::EPSILON,
            "font_size mismatch: {}",
            cascade.font_size
        );
        assert_eq!(cascade.current_color, [255, 0, 0]);
    }

    /// Issue 261 — empty `font_family` list projects to the empty
    /// string (lets usvg fall back to its own default), and a CMYK
    /// `style.color` collapses through `to_rgb_fallback` rather than
    /// panicking. Also confirms the default `ComputedStyle` projects
    /// to a black currentColor (so the wasm_parity SHAs hold).
    #[test]
    fn from_computed_style_handles_empty_family_and_default_color() {
        use otisk_style::computed::style::ComputedStyle;

        let style = ComputedStyle::default();
        let cascade = SvgCascade::from_computed_style(&style);
        assert_eq!(
            cascade.font_family, "",
            "default ComputedStyle has empty font_family list → empty string"
        );
        assert_eq!(
            cascade.current_color,
            [0, 0, 0],
            "default ComputedStyle has black color"
        );
    }

    /// Issue 385 — the shared `resolve_intrinsic_size` resolver pins all
    /// four CSS attribute shapes (geometry confirmed against Chrome via
    /// `getBoundingClientRect`; see the issue's handoff):
    ///   * both attrs        → use verbatim
    ///   * width + viewBox    → height from AR (the concrete bug)
    ///   * height + viewBox   → width from AR
    ///   * viewBox only       → default object width (300) + AR height
    ///   * neither            → default object size 300×150
    #[test]
    fn resolve_intrinsic_size_pins_four_shapes() {
        // Both attrs: width=50 height=40 → 50×40 (Chrome: 50×40).
        assert_eq!(
            resolve_intrinsic_size(Some(50.0), Some(40.0), None),
            (50.0, 40.0)
        );
        // width=50 + viewBox 100×60 → 50×30 (Chrome: 50×30). The bug:
        // usvg gives 50×60.
        assert_eq!(
            resolve_intrinsic_size(Some(50.0), None, Some((0.0, 0.0, 100.0, 60.0))),
            (50.0, 30.0)
        );
        // height=30 + viewBox 100×60 → 50×30 (Chrome: 50×30).
        assert_eq!(
            resolve_intrinsic_size(None, Some(30.0), Some((0.0, 0.0, 100.0, 60.0))),
            (50.0, 30.0)
        );
        // viewBox 100×60 only → 300 × (300·60/100) = 300×180.
        assert_eq!(
            resolve_intrinsic_size(None, None, Some((0.0, 0.0, 100.0, 60.0))),
            (300.0, 180.0)
        );
        // Neither → 300×150 (Chrome: 300×150).
        assert_eq!(resolve_intrinsic_size(None, None, None), (300.0, 150.0));
    }

    /// GH issue #32 — `parse_percentage_attr` is the exact complement of
    /// [`parse_length_attr`]: each accepts what the other rejects, so an
    /// author's `width` attribute always lands in exactly one of them.
    #[test]
    fn parse_percentage_attr_complements_the_length_parser() {
        assert_eq!(parse_percentage_attr("100%"), Some(100.0));
        assert_eq!(parse_percentage_attr(" 50 % "), Some(50.0));
        assert_eq!(parse_percentage_attr("33.5%"), Some(33.5));
        assert_eq!(parse_percentage_attr("0%"), Some(0.0));
        // A negative percentage is invalid on a sizing attribute.
        assert_eq!(parse_percentage_attr("-10%"), None);
        // Everything the length parser accepts, this one rejects.
        assert_eq!(parse_percentage_attr("40"), None);
        assert_eq!(parse_percentage_attr("40px"), None);
        assert_eq!(parse_percentage_attr(""), None);
        assert_eq!(parse_percentage_attr("%"), None);
        assert_eq!(parse_length_attr("100%"), None);
    }

    /// GH issue #32 — `resolve_used_size` changes exactly one of
    /// [`resolve_intrinsic_size`]'s branches: `viewBox`-only (a ratio
    /// with no intrinsic size) fills the containing block instead of
    /// taking the 300 px default object width. Every other shape, and a
    /// missing / degenerate containing block, defers to the intrinsic
    /// resolver unchanged.
    #[test]
    fn resolve_used_size_only_changes_the_ratio_only_branch() {
        let vb = Some((0.0, 0.0, 100.0, 60.0));
        // viewBox only + a 400px containing block → 400 × 240.
        assert_eq!(
            resolve_used_size(None, None, vb, Some(400.0)),
            (400.0, 240.0)
        );
        // No containing block → the intrinsic answer, verbatim.
        assert_eq!(
            resolve_used_size(None, None, vb, None),
            resolve_intrinsic_size(None, None, vb)
        );
        // A degenerate containing block is not a percentage base.
        assert_eq!(
            resolve_used_size(None, None, vb, Some(0.0)),
            resolve_intrinsic_size(None, None, vb)
        );
        // A declared axis still wins over the containing block.
        assert_eq!(
            resolve_used_size(Some(50.0), None, vb, Some(400.0)),
            (50.0, 30.0)
        );
        assert_eq!(
            resolve_used_size(None, Some(30.0), vb, Some(400.0)),
            (50.0, 30.0)
        );
        // No ratio to derive the block axis from → the default object
        // size, containing block or not.
        assert_eq!(
            resolve_used_size(None, None, None, Some(400.0)),
            (DEFAULT_OBJECT_WIDTH, DEFAULT_OBJECT_HEIGHT)
        );
    }

    /// Issue 385 — degenerate viewBox (zero / negative axis) cannot
    /// supply an aspect ratio; the resolver falls back to the default
    /// object size rather than dividing by zero.
    #[test]
    fn resolve_intrinsic_size_degenerate_viewbox_falls_back() {
        assert_eq!(
            resolve_intrinsic_size(Some(50.0), None, Some((0.0, 0.0, 0.0, 60.0))),
            (50.0, DEFAULT_OBJECT_HEIGHT)
        );
        assert_eq!(
            resolve_intrinsic_size(None, None, Some((0.0, 0.0, 100.0, 0.0))),
            (DEFAULT_OBJECT_WIDTH, DEFAULT_OBJECT_HEIGHT)
        );
    }

    /// Issue 385 — the raw-byte attribute scanner reads `width` /
    /// `height` / `viewBox` off the root `<svg>` start tag without a
    /// full XML parse, matching attribute names case-insensitively and
    /// respecting word boundaries (so `stroke-width` does not match
    /// `width`).
    #[test]
    fn scan_svg_attrs_reads_root_tag() {
        // width + viewBox, no height (the bug shape).
        let (w, h, vb) =
            scan_svg_attrs(br#"<svg xmlns="x" width="50" viewBox="0 0 100 60"><rect/></svg>"#);
        assert_eq!(w, Some(50.0));
        assert_eq!(h, None);
        assert_eq!(vb, Some((0.0, 0.0, 100.0, 60.0)));
        // Case-insensitive viewBox + px suffix + prolog.
        let (w, h, vb) = scan_svg_attrs(
            br#"<?xml version="1.0"?><SVG WIDTH="120px" HEIGHT="80px" VIEWBOX="0 0 12 8"/>"#,
        );
        assert_eq!(w, Some(120.0));
        assert_eq!(h, Some(80.0));
        assert_eq!(vb, Some((0.0, 0.0, 12.0, 8.0)));
        // A `stroke-width` on the root must NOT be read as `width`.
        let (w, _, _) = scan_svg_attrs(br#"<svg stroke-width="3" height="10"/>"#);
        assert_eq!(w, None, "stroke-width must not satisfy the `width` scan");
        // No `<svg` → all None.
        assert_eq!(scan_svg_attrs(b"<html></html>"), (None, None, None));
    }

    /// Issue 385 — end-to-end: a `width` + `viewBox` SVG decoded through
    /// `decode` yields the CSS-correct AR-derived height (50×30), NOT
    /// usvg's SVG-spec 50×60. This is the regression the issue fixes.
    #[test]
    fn decode_width_plus_viewbox_uses_css_aspect_ratio() {
        const WIDTH_VB_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="50" viewBox="0 0 100 60"><rect width="100" height="60" fill="red"/></svg>"#;
        let doc = decode(
            WIDTH_VB_SVG,
            &SvgCascade::default(),
            fontdb::Database::new(),
        )
        .expect("valid SVG must parse");
        assert!(
            (doc.width - 50.0).abs() < 0.01,
            "expected CSS width 50; got {}",
            doc.width
        );
        assert!(
            (doc.height - 30.0).abs() < 0.01,
            "expected CSS AR-derived height 30 (NOT usvg's 60); got {}",
            doc.height
        );
    }

    /// Issue 385 — a truly attribute-less SVG (`<svg>` with no width /
    /// height / viewBox) decodes to the CSS default object size 300×150,
    /// NOT usvg's content-bbox default (which would be the rect's 10×10).
    #[test]
    fn decode_attrless_svg_uses_css_default_object_size() {
        const ATTRLESS_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10" fill="red"/></svg>"#;
        let doc = decode(
            ATTRLESS_SVG,
            &SvgCascade::default(),
            fontdb::Database::new(),
        )
        .expect("valid SVG must parse");
        assert!(
            (doc.width - 300.0).abs() < 0.01 && (doc.height - 150.0).abs() < 0.01,
            "attrless SVG must be 300×150 (CSS default), not usvg's 10×10; got {}×{}",
            doc.width,
            doc.height
        );
    }

    /// Issue 385 — a unit-bearing SVG (`width="100mm"` / `height="50mm"`,
    /// no viewBox) the px-only lexer cannot parse defers to usvg's
    /// unit-resolved `tree.size()` (≈ 377.95×188.98) rather than
    /// collapsing to the CSS default object size. This preserves the
    /// pre-Issue-385 `<img>` behaviour for unit-bearing SVGs.
    #[test]
    fn decode_unit_bearing_svg_defers_to_usvg_size() {
        const MM_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm"><rect width="100%" height="100%" fill="red"/></svg>"#;
        assert!(
            svg_root_declares_size(MM_SVG),
            "the mm SVG must be detected as declaring a size attribute"
        );
        let doc = decode(MM_SVG, &SvgCascade::default(), fontdb::Database::new())
            .expect("valid SVG must parse");
        // 100mm at 96 DPI ≈ 377.95 px; 50mm ≈ 188.98 px.
        assert!(
            (doc.width - 377.95).abs() < 1.0 && (doc.height - 188.98).abs() < 1.0,
            "unit-bearing SVG must keep usvg's resolved px size (≈378×189), \
             not the 300×150 default; got {}×{}",
            doc.width,
            doc.height
        );
    }

    /// Issue 385 — `viewBox`-only decode yields the default object width
    /// (300) with an AR-derived height, NOT usvg's viewBox dims.
    #[test]
    fn decode_viewbox_only_uses_default_object_width() {
        const VB_ONLY_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 60"><rect width="100" height="60" fill="red"/></svg>"#;
        let doc = decode(VB_ONLY_SVG, &SvgCascade::default(), fontdb::Database::new())
            .expect("valid SVG must parse");
        assert!(
            (doc.width - 300.0).abs() < 0.01,
            "expected default object width 300; got {}",
            doc.width
        );
        assert!(
            (doc.height - 180.0).abs() < 0.01,
            "expected AR-derived height 180; got {}",
            doc.height
        );
    }

    /// Issue 261 — non-default `current_color` ends up in the
    /// generated `style_sheet` injected into `usvg::Options`. The
    /// presence of the rule is what makes SVG `fill="currentColor"`
    /// resolve to the host element's colour at parse time.
    #[test]
    fn build_options_injects_current_color_stylesheet() {
        let cascade = SvgCascade {
            font_family: "Inter".to_owned(),
            font_size: 16.0,
            current_color: [0xAA, 0xBB, 0xCC],
        };
        let opts = build_options(&cascade, fontdb::Database::new());
        let ss = opts
            .style_sheet
            .as_deref()
            .expect("non-black currentColor → stylesheet");
        assert!(
            ss.contains("#aabbcc"),
            "stylesheet must carry the hex triple; got {ss}"
        );
        assert!(
            ss.contains("color"),
            "stylesheet must target the `color` property; got {ss}"
        );
        // `svg` selector, not `:root` — usvg's simplecss backend
        // doesn't support `:root`; the root SVG element matches `svg`
        // and `color` cascades to every descendant per SVG 2 §6.3.
        assert!(
            ss.starts_with("svg"),
            "stylesheet must target the `svg` element; got {ss}"
        );
    }

    /// Neither [`decode`] nor the options read a file when there is no
    /// asset resolver.
    #[test]
    fn without_a_resolver_no_file_is_read() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../otisk/tests/fixtures/deep_documents/pixel.svg"
        );
        assert!(std::path::Path::new(file).exists());
        let opts = build_options(&SvgCascade::default(), fontdb::Database::new());
        assert!((opts.image_href_resolver.resolve_string)(file, &opts).is_none());

        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\
             <image width='9' height='9' href='{file}'/></svg>"
        );
        let doc = decode(
            svg.as_bytes(),
            &SvgCascade::default(),
            fontdb::Database::new(),
        )
        .expect("decodes");
        assert!(!doc.tree.root().has_children());
    }

    /// Issue 261 — the default cascade emits NO stylesheet. This is the
    /// load-bearing invariant for wasm_parity: existing SVG fixtures
    /// (whose host elements have the default black `color`) project to
    /// `current_color: [0,0,0]` and must NOT inject a stylesheet, so
    /// their PDF bytes stay identical to the pre-261 corpus.
    #[test]
    fn build_options_omits_stylesheet_for_default_cascade() {
        let opts = build_options(&SvgCascade::default(), fontdb::Database::new());
        assert!(
            opts.style_sheet.is_none(),
            "default cascade must NOT inject a stylesheet (wasm_parity SHA invariant)"
        );
    }
}
