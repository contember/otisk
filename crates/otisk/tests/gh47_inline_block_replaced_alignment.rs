//! GH issue #47 — a replaced element inside an `inline-block`.
//!
//! The reporter's repro: an `<img>` in a `text-align: center`
//! `inline-block` is moved by neither alignment mechanism. The filed
//! cause is right and the filed symptom is not: because
//! `inline_block::measure_inline_block_box` lays the interior out with
//! the inline pipeline (no `LayoutTree` rects, no taffy leaf), the image
//! was not left flush-left — it was **dropped entirely**. Pre-fix the
//! rendered PDF for this fixture carried the image XObject but never
//! invoked it: there was no `Do` in the page content stream at all.
//!
//! The fix makes an in-flow, inline-level replaced element an atomic
//! inline in the inline-block's own formatting context (the Issue 265
//! path an inline `<svg>` already takes), so §16.2 is applied to it by
//! the very emit loop that aligns the surrounding text — the same
//! `resolve_text_align` / `resolve_text_align_last` GH #31 established
//! as the single keyword-resolution path.
//!
//! This file pins the end-to-end half: where the image's placement
//! matrix actually puts it in the PDF, and (under `raster-preview`) that
//! the preview backend agrees.

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG — the same minimal payload `gh31_text_align_replaced.rs`
/// uses. CSS sizes the box; all this has to do is decode.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// GH #47's repro, verbatim: an `<img>` inside an `inline-block`.
const HTML: &str = r#"<div class="d"><img src="tiny.png"></div>"#;

/// A 100 pt page with no margins, a 100 pt `inline-block`, and a 20 pt
/// image inside it — so the leftover is a round 80 pt.
fn css(decls: &str) -> String {
    format!(
        "@page {{ size: 100pt 60pt; margin: 0 }} \
         body {{ margin: 0; background: #fff }} \
         img {{ width: 20pt; height: 20pt }} \
         .d {{ display: inline-block; width: 100pt; {decls} }}"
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
/// `gh31_text_align_replaced.rs`.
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

/// Pull the `e` (x-translation) operand of the `cm` matrix immediately
/// preceding the page's `/IM0 Do` — i.e. where the image was painted.
///
/// Panics when the image is never invoked, which is exactly the pre-fix
/// state this issue is about.
fn image_translate_x(pdf: &[u8]) -> f32 {
    let stream = inflated_content_streams(pdf);
    let do_at = stream
        .find("/IM0 Do")
        .unwrap_or_else(|| panic!("no image XObject invocation in:\n{stream}"));
    let cm_at = stream[..do_at]
        .rfind(" cm")
        .expect("an image invocation is preceded by its placement matrix");
    let operands: Vec<&str> = stream[..cm_at].split_whitespace().collect();
    // `a b c d e f cm` — `e` is the second-to-last token before `cm`.
    operands[operands.len() - 2]
        .parse::<f32>()
        .expect("the cm x-translation is a number")
}

fn place(engine: &Engine, decls: &str) -> f32 {
    let pdf = engine
        .render(HTML, &css(decls))
        .unwrap_or_else(|e| panic!("gh47 fixture ({decls}) must render: {e:?}"))
        .bytes;
    image_translate_x(&pdf)
}

/// The reporter's case. A 20 pt image inside a 100 pt `inline-block`
/// lands at 0 / 40 / 80 pt for `left` / `center` / `right`. Pre-fix
/// there was no placement at all — the image never reached the page.
#[test]
fn gh47_pdf_places_the_image_per_text_align() {
    let engine = engine();
    assert!(
        place(&engine, "text-align: left").abs() < 0.01,
        "left keeps the image flush",
    );
    assert!(
        (place(&engine, "text-align: center") - 40.0).abs() < 0.01,
        "center puts the 20pt image at (100 − 20) / 2",
    );
    assert!(
        (place(&engine, "text-align: right") - 80.0).abs() < 0.01,
        "right puts the 20pt image at 100 − 20",
    );
}

/// The logical keywords and the `justify` last-line fallback behave for
/// the replaced element exactly as they do for text — and exactly as
/// GH #31 pinned them one level up, because it is the same resolution
/// code.
#[test]
fn gh47_pdf_honours_logical_keywords_and_justify_fallback() {
    let engine = engine();
    assert!(
        place(&engine, "text-align: start").abs() < 0.01,
        "ltr start"
    );
    assert!(
        (place(&engine, "text-align: end") - 80.0).abs() < 0.01,
        "ltr end = right",
    );
    assert!(
        (place(&engine, "direction: rtl; text-align: start") - 80.0).abs() < 0.01,
        "rtl start = right",
    );
    assert!(
        place(&engine, "direction: rtl; text-align: end").abs() < 0.01,
        "rtl end = left",
    );
    // CSS Text 3 §7.2 — a line with nothing to stretch falls back to the
    // start edge, as the last line of a justified paragraph does.
    assert!(
        place(&engine, "text-align: justify").abs() < 0.01,
        "justify degrades to start",
    );
    assert!(
        (place(&engine, "text-align: justify; text-align-last: center") - 40.0).abs() < 0.01,
        "an explicit text-align-last overrides the fallback",
    );
}

/// An `<img>` alongside text inside the same `inline-block`: both ride
/// the interior line's alignment, so the image moves and the text moves
/// with it.
#[test]
fn gh47_pdf_moves_an_image_that_shares_its_line_with_text() {
    let engine = engine();
    let render = |decls: &str| {
        engine
            .render(
                r#"<div class="d"><img src="tiny.png">ab</div>"#,
                &css(decls),
            )
            .unwrap_or_else(|e| panic!("gh47 mixed fixture ({decls}) must render: {e:?}"))
            .bytes
    };
    let flush = image_translate_x(&render("text-align: left"));
    let centred = image_translate_x(&render("text-align: center"));
    assert!(flush.abs() < 0.01, "left keeps the image flush");
    assert!(
        centred > flush + 1.0,
        "centring must move the image right; {flush} → {centred}",
    );
}

/// Raster path — the surface the report was filed against. Hash the
/// preview pixels for `left` / `center` / `right` and require all three
/// to differ: the fix lands in the shared layout, so both backends see
/// it. Pre-fix all three were identical (the image was absent).
#[cfg(feature = "raster-preview")]
#[test]
fn gh47_raster_preview_moves_the_image_like_the_pdf() {
    let engine = engine();
    let pixels = |align: &str| -> Vec<u8> {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(
                HTML,
                &css(&format!("text-align: {align}")),
                0,
                1.0,
                u64::MAX,
            )
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("gh47 raster ({align}) must render: {e:?}"))
            .rgba
    };
    let img: Vec<Vec<u8>> = ["left", "center", "right"]
        .iter()
        .map(|a| pixels(a))
        .collect();
    assert_ne!(img[0], img[1], "center must not paint like left (GH #47)");
    assert_ne!(img[1], img[2], "right must not paint like center (GH #47)");
    assert_ne!(img[0], img[2], "right must not paint like left (GH #47)");
}
