//! GH issue #31 — `text-align` does not align an inline replaced element.
//!
//! The reporter's repro: an `<img>` in a `text-align: center` block
//! renders flush left. Their pixel hashes were byte-identical for
//! `left` / `center` / `right` while the same block's *text* moved for
//! all three, isolating the failure to replaced elements.
//!
//! CSS 2.1 §16.2 defines `text-align` over inline-level content, and a
//! replaced element is inline-level, so the image belongs in the middle
//! of its line box. The fix is a layout post-pass
//! (`otisk-layout`'s `text_align_replaced`), so it lands **once** for
//! both output backends: the PDF emitter and the raster preview
//! position their fragments from the same `LayoutTree` rects. This file
//! pins both — the PDF half unconditionally, the raster half under the
//! `raster-preview` feature (the surface the report was filed against).

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG (8-bit, non-interlaced) — the same minimal payload
/// `issue_270_img_in_td.rs` uses. Its intrinsic size is irrelevant here
/// (CSS sizes the box); what matters is that it decodes and reaches the
/// page as an image XObject.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

const HTML: &str = r#"<div class="d"><img src="tiny.png"></div>"#;

/// The reporter's stylesheet, parameterised on the alignment: a 100pt
/// page with no margins, a 100pt block, and a 20pt image inside it.
fn css(align: &str) -> String {
    format!(
        "@page {{ size: 100pt 40pt; margin: 0 }} \
         body {{ margin: 0; background: #fff }} \
         img {{ width: 20pt; height: 20pt }} \
         .d {{ width: 100pt; text-align: {align} }}"
    )
}

fn engine() -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed")
}

/// Decompress the `/FlateDecode` content streams in `pdf` (skipping
/// image XObjects) and return them concatenated. Mirrors the helper in
/// `tests/cmyk_background.rs`.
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

/// Pull the `e` (x-translation) operand of the `cm` matrix that
/// immediately precedes the page's `/IM0 Do` invocation — i.e. where the
/// image was actually painted.
///
/// The emitter writes one `q <a> <b> <c> <d> <e> <f> cm /IM0 Do Q`
/// group per image placement, so scanning back from `/IM0 Do` to the
/// nearest `cm` is unambiguous.
fn image_translate_x(pdf: &[u8]) -> f32 {
    let stream = inflated_content_streams(pdf);
    let do_at = stream
        .find("/IM0 Do")
        .unwrap_or_else(|| panic!("no image XObject invocation in:\n{stream}"));
    let cm_at = stream[..do_at]
        .rfind(" cm")
        .expect("an image invocation is preceded by its placement matrix");
    let operands: Vec<&str> = stream[..cm_at].split_whitespace().collect();
    // `a b c d e f cm` — `e` is the fifth of the six, i.e. the
    // second-to-last token before `cm`.
    operands[operands.len() - 2]
        .parse::<f32>()
        .expect("the cm x-translation is a number")
}

/// PDF path — the image's placement matrix moves with `text-align`.
/// A 20pt image in a 100pt block sits at 0pt / 40pt / 80pt for
/// `left` / `center` / `right`. Pre-fix all three emitted 0.
#[test]
fn gh31_pdf_places_the_image_per_text_align() {
    let engine = engine();
    let render = |align: &str| {
        let pdf = engine
            .render(HTML, &css(align))
            .unwrap_or_else(|e| panic!("gh31 fixture ({align}) must render: {e:?}"))
            .bytes;
        image_translate_x(&pdf)
    };
    assert!(
        (render("left") - 0.0).abs() < 0.01,
        "left keeps the image flush",
    );
    assert!(
        (render("center") - 40.0).abs() < 0.01,
        "center puts the 20pt image at (100 − 20) / 2",
    );
    assert!(
        (render("right") - 80.0).abs() < 0.01,
        "right puts the 20pt image at 100 − 20",
    );
}

/// PDF path — the logical keywords and the `justify` last-line fallback
/// behave the same for the replaced element as they do for text.
#[test]
fn gh31_pdf_honours_logical_keywords_and_justify_fallback() {
    let engine = engine();
    let render = |decls: &str| {
        let full = format!(
            "@page {{ size: 100pt 40pt; margin: 0 }} \
             body {{ margin: 0 }} img {{ width: 20pt; height: 20pt }} \
             .d {{ width: 100pt; {decls} }}"
        );
        let pdf = engine
            .render(HTML, &full)
            .unwrap_or_else(|e| panic!("gh31 fixture ({decls}) must render: {e:?}"))
            .bytes;
        image_translate_x(&pdf)
    };
    assert!(
        (render("text-align: start")).abs() < 0.01,
        "ltr start = left"
    );
    assert!(
        (render("text-align: end") - 80.0).abs() < 0.01,
        "ltr end = right",
    );
    // CSS Text 3 §7.2 — a line with nothing to stretch falls back to
    // the start edge, exactly as the last line of a justified paragraph
    // does for text.
    assert!(
        (render("text-align: justify")).abs() < 0.01,
        "justify degrades to start",
    );
    assert!(
        (render("text-align: justify; text-align-last: center") - 40.0).abs() < 0.01,
        "an explicit text-align-last overrides the fallback",
    );
}

/// Raster path — the reporter's own reproduction, verbatim in shape:
/// hash the rendered pixels for `left` / `center` / `right` and require
/// all three to differ. Pre-fix the three image hashes were identical
/// while the three text hashes differed; the text control is kept so a
/// future regression cannot pass this test by breaking `text-align`
/// wholesale.
#[cfg(feature = "raster-preview")]
#[test]
fn gh31_raster_preview_moves_the_image_like_text() {
    let engine = engine();
    let pixels = |html: &str, align: &str| -> Vec<u8> {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(html, &css(align), 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("gh31 raster ({align}) must render: {e:?}"))
            .rgba
    };

    let img: Vec<Vec<u8>> = ["left", "center", "right"]
        .iter()
        .map(|a| pixels(HTML, a))
        .collect();
    assert_ne!(img[0], img[1], "center must not paint like left (GH #31)");
    assert_ne!(img[1], img[2], "right must not paint like center (GH #31)");
    assert_ne!(img[0], img[2], "right must not paint like left (GH #31)");

    // The control the report used to isolate the bug: text already
    // moved for all three values, and still must.
    let text: Vec<Vec<u8>> = ["left", "center", "right"]
        .iter()
        .map(|a| pixels(r#"<div class="d">ABC</div>"#, a))
        .collect();
    assert_ne!(text[0], text[1]);
    assert_ne!(text[1], text[2]);
    assert_ne!(text[0], text[2]);
}
