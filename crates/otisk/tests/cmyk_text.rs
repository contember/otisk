//! Issue 96 — typed-`Color` end-to-end (closes DEVIATIONS 73.A + 74.A).
//!
//! Integration assertion: the `cmyk_text` fixture renders under
//! `ColorProfile::Fogra39` and the resulting PDF content stream must
//! carry the literal CMYK operands declared in source. Today's
//! `color: cmyk(...)` / `color: device-cmyk(...)` round-tripped
//! through sRGB at the cascade boundary (Issue 70 → Issue 73 collapse)
//! and again through `set_fill_for_intent` at emit time; Issue 96
//! widens the `ComputedStyle.color` carrier to typed [`Color`] so the
//! components survive end-to-end.
//!
//! This test pins the **acceptance** bullets from the issue brief:
//!
//! * `<p style="color: cmyk(0.2, 0.4, 0.6, 0.0)">` under FOGRA39 emits
//!   `0.2 0.4 0.6 0 k` literally (no drift).
//! * `<p style="color: device-cmyk(0.5, 0.3, 0.7, 0.0)">` likewise —
//!   verbatim regardless of registered profiles.
//! * `<p style="color: rgb(255, 0, 0)">` with CMYK intent still
//!   ICC-converts to `0 1 1 0 k` via the FOGRA39 path.

use otisk::{ColorProfile, Engine};

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Read the cmyk_text fixture and render it under FOGRA39.
fn render_cmyk_text_fogra39() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("cmyk_text", ".html"))
        .expect("read tests/fixtures/visual/cmyk_text.html");
    let css = std::fs::read_to_string(fixture_path("cmyk_text", ".css"))
        .expect("read tests/fixtures/visual/cmyk_text.css");
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("cmyk_text must render under FOGRA39")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. The PDF emitter wraps content streams in
/// `/Filter /FlateDecode`, so the raw bytes are zlib-compressed and a
/// naïve byte-grep on the file fails to find author-declared CMYK
/// operands. This helper finds every `stream … endstream` block whose
/// declared filter is `FlateDecode` and inflates the payload via
/// `flate2`.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        // Walk backwards to find the dict header for this stream.
        let dict_end = abs_stream; // `<<...>>\nstream\n`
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

        // Only decompress streams whose dict declares `/FlateDecode` as
        // their (only) filter. Skip everything else (image XObjects,
        // ICC profile streams, etc.) so the concatenated text we
        // byte-grep on stays focused on content streams. `miniz_oxide`
        // is the same pure-Rust deflate the engine itself uses for
        // emit-side compression.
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

/// `true` if `pdf` (or any of its inflated content streams) contains
/// the byte substring `needle`. Walks the raw bytes first, then the
/// decompressed content streams; both are checked because some
/// implementations may emit colour operators outside flate streams in
/// edge cases.
fn contains_in_streams(pdf: &[u8], needle: &[u8]) -> bool {
    let inflated = extract_inflated_content_streams(pdf);
    pdf.windows(needle.len()).any(|w| w == needle)
        || inflated.windows(needle.len()).any(|w| w == needle)
}

/// Acceptance bullet #1 — `<p style="color: cmyk(0.2, 0.4, 0.6, 0.0)">`
/// rendered under FOGRA39 must carry the literal `0.2 0.4 0.6 0 k` in
/// the content stream. The four declared components must survive
/// end-to-end — no sRGB round-trip drift.
#[test]
fn issue96_managed_cmyk_landed_verbatim_in_content_stream_under_fogra39() {
    let pdf = render_cmyk_text_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0.2 0.4 0.6 0 k"),
        "issue96 acc#1: managed cmyk(0.2,0.4,0.6,0) must land verbatim as \
         `0.2 0.4 0.6 0 k` in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #2 — `<p style="color: device-cmyk(0.5, 0.3, 0.7,
/// 0.0)">` rendered under FOGRA39 must carry the literal `0.5 0.3 0.7
/// 0 k`. Device CMYK is the author's explicit opt-out from
/// profile-managed conversion; the bytes flow through untouched.
#[test]
fn issue96_device_cmyk_landed_verbatim_in_content_stream_under_fogra39() {
    let pdf = render_cmyk_text_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0.5 0.3 0.7 0 k"),
        "issue96 acc#2: device-cmyk(0.5,0.3,0.7,0) must land verbatim as \
         `0.5 0.3 0.7 0 k` in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #3 — `<p style="color: rgb(255, 0, 0)">` under
/// FOGRA39 must still ICC-convert to CMYK at emit time. The naïve GCR
/// transform produces `(0, 1, 1, 0)` on the pure-red corner — the
/// pre-Issue-96 behaviour for sRGB authors is preserved.
#[test]
fn issue96_rgb_red_still_icc_converts_to_cmyk_under_fogra39() {
    let pdf = render_cmyk_text_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0 1 1 0 k"),
        "issue96 acc#3: rgb(255,0,0) under FOGRA39 must still ICC-convert; \
         expected `0 1 1 0 k` from the naïve GCR transform",
    );
}

/// Determinism — two consecutive renders of the same fixture must
/// produce byte-identical PDFs. Strengthens the engine's standard
/// determinism contract at the typed-`Color` end-to-end seam.
#[test]
fn issue96_cmyk_text_renders_deterministically() {
    let a = render_cmyk_text_fogra39();
    let b = render_cmyk_text_fogra39();
    assert_eq!(
        a,
        b,
        "issue96: two cmyk_text renders must be byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
