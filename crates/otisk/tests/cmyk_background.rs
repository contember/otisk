//! Issue 97 — end-to-end CMYK for `background-color` (closes DEVIATIONS 73.B).
//!
//! Integration assertion: the `cmyk_background` fixture renders under
//! `ColorProfile::Fogra39` and the resulting PDF content stream must
//! carry the literal CMYK operands declared in source for every
//! `background-color: cmyk(...)` / `device-cmyk(...)` rule. Pre-Issue-97
//! the cascade collapsed the four components to sRGB at compute time
//! (Issue 70 → Issue 73 collapse) and the PDF emit pass then ICC-
//! converted them back to CMYK at the `re f` operator; Issue 97 widens
//! the `ComputedStyle.background_color` carrier to typed [`Color`] and
//! routes the rect fill through Issue 96's `set_fill_for_intent_color`
//! dispatcher so the components survive end-to-end.
//!
//! This test pins the **acceptance** bullets from the issue brief:
//!
//! * `<div style="background-color: cmyk(0.0, 1.0, 1.0, 0.0)">` under
//!   FOGRA39 emits `0 1 1 0 k` literally (no drift).
//! * `<div style="background-color: device-cmyk(0.7, 0.2, 0.1, 0.0)">`
//!   likewise — verbatim regardless of registered profiles.
//! * `<div style="background-color: rgb(0, 255, 0)">` with CMYK intent
//!   still ICC-converts (naïve GCR: pure green → `1 0 1 0 k`).
//! * Two consecutive renders are byte-identical (determinism gate).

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

/// Read the cmyk_background fixture and render it under FOGRA39.
fn render_cmyk_background_fogra39() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("cmyk_background", ".html"))
        .expect("read tests/fixtures/visual/cmyk_background.html");
    let css = std::fs::read_to_string(fixture_path("cmyk_background", ".css"))
        .expect("read tests/fixtures/visual/cmyk_background.css");
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("cmyk_background must render under FOGRA39")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (which Issue 96 introduced) — the PDF emitter wraps content streams
/// in `/Filter /FlateDecode`, so the raw bytes are zlib-compressed and a
/// naïve byte-grep on the file fails to find the author-declared CMYK
/// operands.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        // Walk backwards to find the dict header for this stream.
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

        // Only decompress streams whose dict declares `/FlateDecode` as
        // their (only) filter. Skip everything else (image XObjects,
        // ICC profile streams, etc.) so the concatenated text we
        // byte-grep on stays focused on content streams.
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

/// Acceptance bullet #1 — `<div style="background-color: cmyk(0.0, 1.0,
/// 1.0, 0.0)">` rendered under FOGRA39 must carry the literal `0 1 1 0
/// k` in the content stream. The four declared components must survive
/// end-to-end — no sRGB round-trip drift. This is the verbatim
/// acceptance bullet from the Issue 97 brief.
#[test]
fn issue97_managed_cmyk_background_landed_verbatim_under_fogra39() {
    let pdf = render_cmyk_background_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0 1 1 0 k"),
        "issue97 acc#1: managed cmyk(0,1,1,0) background must land verbatim as \
         `0 1 1 0 k` (lowercase `k` = fill) in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #2 — `<div style="background-color: device-cmyk(
/// 0.7, 0.2, 0.1, 0.0)">` rendered under FOGRA39 must carry the literal
/// `0.7 0.2 0.1 0 k`. Device CMYK is the author's explicit opt-out
/// from profile-managed conversion; the bytes flow through untouched.
#[test]
fn issue97_device_cmyk_background_landed_verbatim_under_fogra39() {
    let pdf = render_cmyk_background_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0.7 0.2 0.1 0 k"),
        "issue97 acc#2: device-cmyk(0.7,0.2,0.1,0) background must land verbatim as \
         `0.7 0.2 0.1 0 k` in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #3 — `<div style="background-color: rgb(0, 255,
/// 0)">` under FOGRA39 must still ICC-convert to CMYK at emit time.
/// The naïve GCR transform on pure green produces `(1, 0, 1, 0)` —
/// `K = 1 - max(0, 1, 0) = 0`, `C = (1-0-0)/(1-0) = 1`,
/// `M = (1-1-0)/(1-0) = 0`, `Y = (1-0-0)/(1-0) = 1` — so the pre-
/// Issue-97 behaviour for sRGB authors is preserved.
#[test]
fn issue97_rgb_green_background_still_icc_converts_to_cmyk_under_fogra39() {
    let pdf = render_cmyk_background_fogra39();
    assert!(
        contains_in_streams(&pdf, b"1 0 1 0 k"),
        "issue97 acc#3: rgb(0,255,0) background under FOGRA39 must still ICC-convert; \
         expected `1 0 1 0 k` from the naïve GCR transform on pure green",
    );
}

/// Determinism — two consecutive renders of the same fixture must
/// produce byte-identical PDFs. Strengthens the engine's standard
/// determinism contract at the typed-`Color` end-to-end seam for the
/// `background-color` carrier.
#[test]
fn issue97_cmyk_background_renders_deterministically() {
    let a = render_cmyk_background_fogra39();
    let b = render_cmyk_background_fogra39();
    assert_eq!(
        a,
        b,
        "issue97: two cmyk_background renders must be byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
