//! Issue 378 — margin boxes inherit the document-root font.
//!
//! Per css-page-3 §7.2 the page context — and therefore each margin box
//! (`@top-*` / `@bottom-*` folios, running heads) — inherits inherited
//! properties from the ROOT element. Issue 123 threaded `color`; the
//! `font-family` / `font-size` (plus `font-weight` / `font-style` /
//! `letter-spacing`) stayed hard-coded to the bundled UA defaults, so a
//! `body { font-size: 20pt }` document silently rendered its page numbers
//! at 12pt in the bundled face.
//!
//! Issue 378 closes that thread: the pipeline resolves the `<body>`
//! element's full inherited font set after the cascade pass and passes it
//! verbatim into the margin-box emit as the per-property fallback. A
//! margin box's own `font-size` / `font-family` declaration still wins.
//!
//! Acceptance: `body { font-size: 20pt }` with an
//! `@page { @bottom-center { content: counter(page) } }` rule lands the
//! folio glyphs at 20pt (`20 Tf`) in the inflated content stream — NOT
//! the pre-378 `12 Tf`. An author `@bottom-center { font-size: 9pt }`
//! override lands `9 Tf` regardless of the body size.

use otisk::Engine;

/// Render `html` + `css` with the default engine; return PDF bytes.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("Issue 378 margin-box render must succeed")
        .bytes
}

/// Decompress every `/FlateDecode` content stream and concatenate. Same
/// helper as `tests/issue_123_body_color_margin_box.rs`.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        let dict_end = abs_stream;
        let dict_start = (0..dict_end)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict_slice = &pdf[dict_start..dict_end];
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        let dict_str = String::from_utf8_lossy(dict_slice);
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(decompressed) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&decompressed);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

fn streams_contain(pdf: &[u8], needle: &[u8]) -> bool {
    let inflated = extract_inflated_content_streams(pdf);
    inflated.windows(needle.len()).any(|w| w == needle)
}

const HTML: &str = "<body><p>Document body.</p></body>";

/// Acceptance — a `body { font-size: 20pt }` document with a folio rule
/// lands the page-counter glyphs at 20pt (`20 Tf`), inheriting the body
/// size, and does NOT keep the pre-378 12pt default.
#[test]
fn issue_378_folio_inherits_body_font_size() {
    let css = "body { font-size: 20pt; }\n\
               @page { @bottom-center { content: counter(page); } }";
    let pdf = render(HTML, css);
    assert!(
        streams_contain(&pdf, b"20 Tf"),
        "Issue 378 acceptance: `body {{ font-size: 20pt }}` must thread to \
         the `@bottom-center {{ content: counter(page) }}` folio so it \
         emits `20 Tf` (the inherited body size), not the pre-378 12pt. \
         PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Author override — `@bottom-center { font-size: 9pt }` wins over the
/// 20pt body default; the folio emits `9 Tf`.
#[test]
fn issue_378_author_margin_box_font_size_wins() {
    let css = "body { font-size: 20pt; }\n\
               @page { @bottom-center { content: counter(page); font-size: 9pt; } }";
    let pdf = render(HTML, css);
    assert!(
        streams_contain(&pdf, b"9 Tf"),
        "Issue 378: an explicit `@bottom-center {{ font-size: 9pt }}` must \
         win over the inherited 20pt body default and emit `9 Tf`. PDF \
         size: {} bytes.",
        pdf.len(),
    );
}

/// Determinism — two renders of the inheriting document are byte-
/// identical (the body-font fallback introduces no f32-sensitive drift).
#[test]
fn issue_378_inheriting_folio_renders_deterministically() {
    let css = "body { font-size: 20pt; }\n\
               @page { @bottom-center { content: counter(page); } }";
    let a = render(HTML, css);
    let b = render(HTML, css);
    assert_eq!(
        a,
        b,
        "Issue 378: two inheriting-folio renders must be byte-identical \
         ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
