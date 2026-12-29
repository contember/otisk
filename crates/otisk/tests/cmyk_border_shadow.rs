//! Issue 98 — end-to-end CMYK for `border-color` + `box-shadow` colour
//! (closes DEVIATIONS 73.C + 73.D + 73.E).
//!
//! Integration assertion: the `cmyk_border_shadow` fixture renders under
//! `ColorProfile::Fogra39` and the resulting PDF content stream must
//! carry the literal CMYK operands declared in source for every
//! `border: <w> solid cmyk(...)` / `device-cmyk(...)` rule (stroke
//! operator) and every `box-shadow: ... cmyk(...)` rule (sharp-path
//! fill operator). Pre-Issue-98 those declarations collapsed to sRGB
//! at parse time (Issue 70 boundary collapse), then the PDF emit pass
//! ICC-converted them back to CMYK at the `S` / `f` operator —
//! introducing the ≤ 2/255 per-channel drift Phase 4 deviation 73 had
//! documented. Issue 98 widens the carriers end-to-end and routes the
//! stroke / shadow emits through the typed-`Color` dispatchers so the
//! four components reach the content stream verbatim.
//!
//! This test pins the **acceptance** bullets from the issue brief:
//!
//! * `border: 2pt solid cmyk(0.5, 0.5, 0.5, 1.0)` under FOGRA39 emits
//!   the literal `0.5 0.5 0.5 1 k` (Issue 379 — solid borders fill
//!   mitered trapezoids, so the verbatim CMYK lands on the lowercase
//!   fill operator, not the uppercase stroke operator).
//! * `border: 2pt solid device-cmyk(0.6, 0.3, 0.2, 0.0)` under FOGRA39
//!   emits `0.6 0.3 0.2 0 k` verbatim.
//! * `box-shadow: 0 4pt 0 cmyk(0.0, 0.0, 0.0, 0.5)` under FOGRA39 emits
//!   `0 0 0 0.5 k` (lowercase `k` = fill — sharp-shadow path is filled).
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

/// Read the cmyk_border_shadow fixture and render it under FOGRA39.
fn render_cmyk_border_shadow_fogra39() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("cmyk_border_shadow", ".html"))
        .expect("read tests/fixtures/visual/cmyk_border_shadow.html");
    let css = std::fs::read_to_string(fixture_path("cmyk_border_shadow", ".css"))
        .expect("read tests/fixtures/visual/cmyk_border_shadow.css");
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("cmyk_border_shadow must render under FOGRA39")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (Issue 96) and `tests/cmyk_background.rs` (Issue 97) — the PDF
/// emitter wraps content streams in `/Filter /FlateDecode`, so the raw
/// bytes are zlib-compressed and a naïve byte-grep on the file would
/// miss the author-declared CMYK operands.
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

/// `true` if `pdf` (or any of its inflated content streams) contains
/// the byte substring `needle`.
fn contains_in_streams(pdf: &[u8], needle: &[u8]) -> bool {
    let inflated = extract_inflated_content_streams(pdf);
    pdf.windows(needle.len()).any(|w| w == needle)
        || inflated.windows(needle.len()).any(|w| w == needle)
}

/// Acceptance bullet #1 — `border: 2pt solid cmyk(0.5, 0.5, 0.5, 1.0)`
/// rendered under FOGRA39 must carry the literal `0.5 0.5 0.5 1 K`
/// in the content stream (uppercase `K` = stroke). The four declared
/// components survive end-to-end — no sRGB round-trip drift. This is
/// the verbatim acceptance bullet from the Issue 98 brief.
#[test]
fn issue98_managed_cmyk_border_landed_verbatim_under_fogra39() {
    let pdf = render_cmyk_border_shadow_fogra39();
    // Issue 379 — solid borders now FILL mitered trapezoids, so the
    // verbatim CMYK quadruple lands on the fill operator (lowercase `k`)
    // rather than the stroke operator (uppercase `K`). The four declared
    // components still survive end-to-end with no sRGB round-trip drift.
    assert!(
        contains_in_streams(&pdf, b"0.5 0.5 0.5 1 k"),
        "issue98 acc#1 (Issue 379): managed cmyk(0.5,0.5,0.5,1) solid border must land \
         verbatim as `0.5 0.5 0.5 1 k` (lowercase `k` = fill) in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #2 — `border: 2pt solid device-cmyk(0.6, 0.3, 0.2,
/// 0.0)` rendered under FOGRA39 must carry `0.6 0.3 0.2 0 K` verbatim.
/// Device CMYK is the author's explicit opt-out from profile-managed
/// conversion; the bytes flow through untouched.
#[test]
fn issue98_device_cmyk_border_landed_verbatim_under_fogra39() {
    let pdf = render_cmyk_border_shadow_fogra39();
    // Issue 379 — solid border fills (lowercase `k`); device-CMYK still
    // bypasses profile conversion, so the four components flow verbatim.
    assert!(
        contains_in_streams(&pdf, b"0.6 0.3 0.2 0 k"),
        "issue98 acc#2 (Issue 379): device-cmyk(0.6,0.3,0.2,0) solid border must land \
         verbatim as `0.6 0.3 0.2 0 k` (lowercase fill) in the FOGRA39 content stream",
    );
}

/// Acceptance bullet #3 — `box-shadow: 0 4pt 0 cmyk(0.0, 0.0, 0.0,
/// 0.5)` rendered under FOGRA39 must carry the literal `0 0 0 0.5 k`
/// (lowercase `k` — the sharp-shadow path is a filled path, not a
/// stroke). The four declared components survive verbatim — this is
/// the headline `box-shadow` acceptance bullet from the Issue 98 brief.
#[test]
fn issue98_managed_cmyk_box_shadow_landed_verbatim_under_fogra39() {
    let pdf = render_cmyk_border_shadow_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0 0 0 0.5 k"),
        "issue98 acc#3: managed cmyk(0,0,0,0.5) box-shadow must land verbatim as \
         `0 0 0 0.5 k` (lowercase `k` = fill — sharp-shadow path is filled) in \
         the FOGRA39 content stream",
    );
}

/// Determinism — two consecutive renders of the same fixture must
/// produce byte-identical PDFs. Strengthens the engine's standard
/// determinism contract at the typed-`Color` end-to-end seam for the
/// stroke + shadow carriers.
#[test]
fn issue98_cmyk_border_shadow_renders_deterministically() {
    let a = render_cmyk_border_shadow_fogra39();
    let b = render_cmyk_border_shadow_fogra39();
    assert_eq!(
        a,
        b,
        "issue98: two cmyk_border_shadow renders must be byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
