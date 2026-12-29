//! GH issue #32 — an inline `<svg>` renders nothing unless it carries
//! absolute `width` / `height`.
//!
//! The reporter's repro puts one `<svg>` inside a 40 × 40 pt block on a
//! 100 × 100 pt page in three forms and hashes the rasterised page:
//! absolute `width="40" height="40"` painted, while `viewBox`-only and
//! `width="100%" height="100%"` produced pixels **byte-identical to an
//! empty `<svg>`**. The same three payloads behind
//! `<img src="data:image/svg+xml;base64,…">` all painted, which is what
//! made the failure specific to the inline element rather than to SVG.
//!
//! Cause: the inline path sized the box from
//! `SvgViewport::intrinsic_size()` alone. A `viewBox`-only SVG has an
//! intrinsic *ratio* but no intrinsic *size*, and that helper answers
//! the question "how big is this SVG on its own" with the CSS 2.1
//! §10.3.2 default object width (300 px = 225 pt). A 225 pt-tall line
//! box does not fit what the block's 30 pt margin leaves of a 100 pt
//! page, so the line broke to page 2 and page 1 — the one the reporter
//! rasterised — came back blank. A percentage `width` never even
//! reached layout: the px-only attribute parser rejected `100%`, so it
//! read as an absent attribute.
//!
//! Fix: size the element per CSS replaced-element rules — CSS `width` /
//! `height` over the presentation attributes, percentages and a bare
//! `viewBox` resolved against the containing block, the 300 × 150
//! default object size only when there is neither a declared size nor a
//! ratio.
//!
//! Every assertion below is written so that "renders nothing" cannot
//! pass it: the three payload variants are each compared against the
//! empty-`<svg>` control, not against a fixed hash.

use otisk::Engine;

/// The reporter's payload: a red circle filling a 40 × 40 viewBox.
const CIRCLE: &str = r##"<circle cx="20" cy="20" r="18" fill="#c00"/>"##;

/// The reporter's stylesheet — a 100 pt page holding one 40 × 40 pt
/// block inset by 30 pt so a correctly sized icon lands well inside the
/// page and an incorrectly sized one runs off it.
const CSS: &str = "@page { size: 100pt 100pt; margin: 0 } \
                   body { margin: 0; background: #fff } \
                   .d { width: 40pt; height: 40pt; margin: 30pt }";

/// `<svg>` with absolute dimensions — the one form that already worked.
fn absolute() -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" width="40" height="40">{CIRCLE}</svg>"#
    )
}

/// `<svg>` with a `viewBox` and nothing else — what nearly every icon
/// set ships.
fn viewbox_only() -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40">{CIRCLE}</svg>"#)
}

/// `<svg width="100%" height="100%">` — what the reporter's icon
/// pipeline substitutes so the host element controls the size.
fn percent() -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" width="100%" height="100%">{CIRCLE}</svg>"#
    )
}

/// The control: same root element, no drawable content. Anything that
/// renders must differ from this.
#[cfg(feature = "raster-preview")]
fn empty() -> String {
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"></svg>"#.to_string()
}

fn engine() -> Engine {
    Engine::builder().build().expect("engine builds")
}

/// Minimal RFC 4648 base64 — the reporter's `<img>` control needs a data
/// URI and the engine has no base64 encoder in its public surface.
#[cfg(feature = "raster-preview")]
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------------
// PDF path — exact geometry.
// ---------------------------------------------------------------------

/// Decompress the `/FlateDecode` content streams in `pdf` (skipping
/// image XObjects) and return them concatenated. Mirrors the helper in
/// `tests/gh31_text_align_replaced.rs`.
fn inflated_content_streams(pdf: &[u8]) -> String {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        let dict_start = (0..abs_stream)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict_str = String::from_utf8_lossy(&pdf[dict_start..abs_stream]).into_owned();
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&d);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `(a, d)` scale operands of the `cm` matrix immediately preceding
/// the page's `/IM0 Do` — i.e. the used width and height, in points, the
/// SVG's Form XObject was painted at. The emitter normalises every SVG
/// Form XObject to a unit box, so the placement matrix *is* the used
/// size.
fn painted_size_pt(pdf: &[u8]) -> (f32, f32) {
    let stream = inflated_content_streams(pdf);
    let do_at = stream
        .find("/IM0 Do")
        .unwrap_or_else(|| panic!("no SVG XObject invocation in:\n{stream}"));
    let cm_at = stream[..do_at]
        .rfind(" cm")
        .expect("an XObject invocation is preceded by its placement matrix");
    let ops: Vec<&str> = stream[..cm_at].split_whitespace().collect();
    // `a b c d e f cm` — `a` is six back from `cm`, `d` is three back.
    let a = ops[ops.len() - 6]
        .parse::<f32>()
        .expect("cm `a` is a number");
    let d = ops[ops.len() - 3]
        .parse::<f32>()
        .expect("cm `d` is a number");
    (a, d)
}

fn render_pdf(html: &str, css: &str) -> Vec<u8> {
    engine()
        .render(html, css)
        .unwrap_or_else(|e| panic!("gh32 fixture must render: {e:?}"))
        .bytes
}

/// A `viewBox`-only inline `<svg>` fills its 40 × 40 pt containing block
/// (CSS 2.1 §10.3.2: an intrinsic ratio with no intrinsic size resolves
/// against the containing block). Pre-fix it was 225 pt square — the
/// 300 px default object width — which is why its line left the page.
#[test]
fn gh32_viewbox_only_svg_sizes_to_its_containing_block() {
    let pdf = render_pdf(&format!(r#"<div class="d">{}</div>"#, viewbox_only()), CSS);
    let (w, h) = painted_size_pt(&pdf);
    assert!(
        (w - 40.0).abs() < 0.01 && (h - 40.0).abs() < 0.01,
        "viewBox-only <svg> must fill the 40x40pt block; painted {w}x{h}pt",
    );
}

/// `width="100%" height="100%"` resolves against the same containing
/// block, so it lands on the same size. Pre-fix the px-only attribute
/// parser dropped the percentage and this was indistinguishable from an
/// attribute-less `<svg>`.
#[test]
fn gh32_percentage_attrs_size_to_the_containing_block() {
    let pdf = render_pdf(&format!(r#"<div class="d">{}</div>"#, percent()), CSS);
    let (w, h) = painted_size_pt(&pdf);
    assert!(
        (w - 40.0).abs() < 0.01 && (h - 40.0).abs() < 0.01,
        "width/height=100% must fill the 40x40pt block; painted {w}x{h}pt",
    );
}

/// Absolute `width` / `height` attributes keep their pre-fix behaviour
/// exactly — this is the case that already worked and must not regress.
#[test]
fn gh32_absolute_attrs_are_unchanged() {
    let pdf = render_pdf(&format!(r#"<div class="d">{}</div>"#, absolute()), CSS);
    let (w, h) = painted_size_pt(&pdf);
    // 40 CSS px = 30 pt (CSS Values 3 §5.2: 1 px = 0.75 pt).
    assert!(
        (w - 30.0).abs() < 0.01 && (h - 30.0).abs() < 0.01,
        "absolute 40x40 attrs must stay 40 CSS px (30pt); painted {w}x{h}pt",
    );
}

/// CSS `width` / `height` beat the presentation attributes, as for any
/// replaced element (CSS Cascade 4 §6.4.4 ranks a presentation attribute
/// below every author rule).
#[test]
fn gh32_css_size_wins_over_the_attributes() {
    let css = format!("{CSS} svg {{ width: 12pt; height: 12pt }}");
    let pdf = render_pdf(&format!(r#"<div class="d">{}</div>"#, absolute()), &css);
    let (w, h) = painted_size_pt(&pdf);
    assert!(
        (w - 12.0).abs() < 0.01 && (h - 12.0).abs() < 0.01,
        "CSS 12pt must beat the width=\"40\" attribute; painted {w}x{h}pt",
    );
}

/// Neither a declared size nor a `viewBox` ratio: nothing to resolve
/// against, so the CSS 2.1 §10.3.2 default object size applies —
/// 300 × 150 CSS px = 225 × 112.5 pt.
#[test]
fn gh32_no_viewbox_and_no_attrs_uses_the_300x150_default() {
    let css = "@page { size: 600pt 600pt; margin: 0 } body { margin: 0 }";
    let html = format!(r#"<div><svg xmlns="http://www.w3.org/2000/svg">{CIRCLE}</svg></div>"#);
    let pdf = render_pdf(&html, css);
    let (w, h) = painted_size_pt(&pdf);
    assert!(
        (w - 225.0).abs() < 0.01 && (h - 112.5).abs() < 0.01,
        "no viewBox + no attrs must use the 300x150px default object size \
         (225x112.5pt); painted {w}x{h}pt",
    );
}

/// The same rules apply to a `display: block` `<svg>` — the box tree
/// routes it through taffy rather than the inline pipeline, and taffy
/// resolves the containing-block percentage itself.
#[test]
fn gh32_block_level_viewbox_only_svg_fills_its_containing_block() {
    let css = format!("{CSS} svg {{ display: block }}");
    let pdf = render_pdf(&format!(r#"<div class="d">{}</div>"#, viewbox_only()), &css);
    let (w, h) = painted_size_pt(&pdf);
    assert!(
        (w - 40.0).abs() < 0.01 && (h - 40.0).abs() < 0.01,
        "block-level viewBox-only <svg> must fill the 40x40pt block; painted {w}x{h}pt",
    );
}

// ---------------------------------------------------------------------
// Raster path — the surface the report was filed against.
// ---------------------------------------------------------------------

/// The reporter's own measurement: the SHA-256 of the rasterised page,
/// as a short hex prefix.
#[cfg(feature = "raster-preview")]
fn page_digest(html: &str, css: &str) -> String {
    use sha2::Digest;
    let page = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .unwrap_or_else(|e| panic!("gh32 raster must render: {e:?}"));
    let mut hasher = sha2::Sha256::new();
    hasher.update(&page.rgba);
    format!("{:x}", hasher.finalize())[..16].to_string()
}

/// The headline assertion, in the reporter's own terms: each of the
/// three payload variants must rasterise to something OTHER than the
/// empty-`<svg>` control. "Renders nothing" cannot pass this.
#[cfg(feature = "raster-preview")]
#[test]
fn gh32_every_inline_svg_variant_differs_from_the_empty_control() {
    let wrap = |svg: &str| format!(r#"<div class="d">{svg}</div>"#);
    let control = page_digest(&wrap(&empty()), CSS);
    for (name, svg) in [
        ("absolute 40x40", absolute()),
        ("viewBox only", viewbox_only()),
        ("width/height 100%", percent()),
    ] {
        let got = page_digest(&wrap(&svg), CSS);
        assert_ne!(
            got, control,
            "inline <svg> ({name}) rasterised byte-identically to an empty \
             <svg> — GH #32's exact symptom",
        );
    }
}

/// The two responsive forms describe the same box, so they must agree
/// with each other — as they already did through `<img>`.
#[cfg(feature = "raster-preview")]
#[test]
fn gh32_viewbox_only_and_percent_agree() {
    let wrap = |svg: &str| format!(r#"<div class="d">{svg}</div>"#);
    assert_eq!(
        page_digest(&wrap(&viewbox_only()), CSS),
        page_digest(&wrap(&percent()), CSS),
        "viewBox-only and width/height=100% resolve against the same \
         containing block and must rasterise identically",
    );
}

/// The reporter's control case: the same three payloads behind
/// `<img src="data:image/svg+xml;base64,…">` still render. This path was
/// already correct and the fix must leave it that way.
#[cfg(feature = "raster-preview")]
#[test]
fn gh32_img_data_uri_still_renders_every_variant() {
    let wrap = |svg: &str| {
        format!(
            r#"<div class="d"><img width="40" height="40" src="data:image/svg+xml;base64,{}"></div>"#,
            base64(svg.as_bytes())
        )
    };
    let control = page_digest(&wrap(&empty()), CSS);
    for (name, svg) in [
        ("absolute 40x40", absolute()),
        ("viewBox only", viewbox_only()),
        ("width/height 100%", percent()),
    ] {
        let got = page_digest(&wrap(&svg), CSS);
        assert_ne!(
            got, control,
            "<img src=\"data:…\"> ({name}) must still render — it is the \
             reporter's control case",
        );
    }
}

/// An empty `<svg>` really does paint nothing, so the comparisons above
/// are meaningful rather than accidentally true.
#[cfg(feature = "raster-preview")]
#[test]
fn gh32_the_empty_control_is_blank() {
    let page = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(
            &format!(r#"<div class="d">{}</div>"#, empty()),
            CSS,
            0,
            1.0,
            u64::MAX,
        )
        .map(|preview| preview.page)
        .expect("control renders");
    // `as_chunks::<4>()` (stable at the declared MSRV) rather than
    // `chunks_exact(4)`, per the Issue 482 precedent in `otisk-style`:
    // an RGBA buffer's length is a multiple of four, so the remainder
    // half of the tuple is provably empty. Satisfies
    // `clippy::chunks_exact_to_as_chunks`, new in clippy 1.98.
    let inked = page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| !(p[0] == 255 && p[1] == 255 && p[2] == 255))
        .count();
    assert_eq!(inked, 0, "the empty-<svg> control must be pure paper");
}
