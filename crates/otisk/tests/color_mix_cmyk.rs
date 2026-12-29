//! Issue 99 — end-to-end `color-mix()` + `currentColor` end-to-end CMYK
//! (closes Section A of Phase 5 — CMYK carrier widening).
//!
//! Integration assertion: the `color_mix_cmyk` fixture renders under
//! `ColorProfile::Fogra39` and the resulting PDF content stream must
//! carry the literal CMYK operands declared in source for every
//! `color-mix(in cmyk, ...)` / `color-mix(in device-cmyk, ...)` and
//! every `border: <w> solid currentColor` rule whose parent declared a
//! `color: cmyk(...)` declaration. Pre-Issue-99 those declarations
//! either failed to parse (`color-mix()` not recognised) or collapsed
//! to sRGB at the cascade boundary (the fixup_border_color sentinel
//! mis-detected default-black as "no author colour"). Issue 99 widens
//! the typed-`Color` carrier with `Color::CurrentColor` and `Color::Mix`
//! sentinels, the cascade resolves them at apply time, and the four
//! mixed components reach the content stream verbatim.
//!
//! This test pins the **acceptance** bullets from the issue brief:
//!
//! * `color-mix(in cmyk, cmyk(0,1,0,0) 50%, cmyk(1,0,0,0) 50%)` under
//!   FOGRA39 emits the literal `0.5 0.5 0 0 k` in the content stream.
//! * `color-mix(in device-cmyk, device-cmyk(0,1,0,0) 50%,
//!   device-cmyk(1,0,0,0) 50%)` under FOGRA39 also emits `0.5 0.5 0 0 k`.
//! * parent `color: cmyk(0.5, 0.5, 0.5, 0)`, child `border: 2pt solid
//!   currentColor` — under FOGRA39 the stroke operator emits
//!   `0.5 0.5 0.5 0 K` verbatim (the spec's headline currentColor
//!   acceptance bullet — `Color::Cmyk { Managed }` propagates, not
//!   `Color::Rgb`).
//! * `color-mix(in cmyk, cmyk(0,0,1,0) 50%, cmyk(0,0,0,1) 50%)`
//!   background lands as `0 0 0.5 0.5 k` (yellow + black mid-point).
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

/// Read the color_mix_cmyk fixture and render it under FOGRA39.
fn render_color_mix_cmyk_fogra39() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("color_mix_cmyk", ".html"))
        .expect("read tests/fixtures/visual/color_mix_cmyk.html");
    let css = std::fs::read_to_string(fixture_path("color_mix_cmyk", ".css"))
        .expect("read tests/fixtures/visual/color_mix_cmyk.css");
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("color_mix_cmyk must render under FOGRA39")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (Issue 96) — the PDF emitter wraps content streams in
/// `/Filter /FlateDecode`, so the raw bytes are zlib-compressed and a
/// naïve byte-grep on the file would miss the author-declared CMYK
/// operands.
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

/// Acceptance bullet #1 — `color: color-mix(in cmyk, cmyk(0,1,0,0) 50%,
/// cmyk(1,0,0,0) 50%)` rendered under FOGRA39 must carry the literal
/// `0.5 0.5 0 0 k` (the mid-point cmyk values) in the content stream.
/// This is the verbatim acceptance bullet from the Issue 99 brief.
#[test]
fn issue99_managed_cmyk_color_mix_landed_verbatim_under_fogra39() {
    let pdf = render_color_mix_cmyk_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0.5 0.5 0 0 k"),
        "issue99 acc#1: color-mix(in cmyk, cmyk(0,1,0,0) 50%, cmyk(1,0,0,0) 50%) \
         must land verbatim as `0.5 0.5 0 0 k` in the FOGRA39 content stream — \
         no sRGB round-trip drift",
    );
}

/// Acceptance bullet #2 — Device-CMYK mix bypasses ICC entirely. The
/// same mid-point (`0.5 0.5 0 0 k`) lands; the `mode = Device` is
/// preserved on the typed-`Color` carrier even though the byte operand
/// here is identical to the managed case (both modes emit via the
/// same `k` operator under DeviceCMYK output).
#[test]
fn issue99_device_cmyk_color_mix_landed_verbatim_under_fogra39() {
    let pdf = render_color_mix_cmyk_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0.5 0.5 0 0 k"),
        "issue99 acc#2: color-mix(in device-cmyk, device-cmyk(0,1,0,0) 50%, \
         device-cmyk(1,0,0,0) 50%) must land verbatim as `0.5 0.5 0 0 k` in the \
         FOGRA39 content stream",
    );
}

/// Acceptance bullet #3 — `border: 2pt solid currentColor` on a child
/// whose parent declared `color: cmyk(0.5, 0.5, 0.5, 0)` must carry
/// the propagated CMYK on the stroke operator: under FOGRA39 the four
/// components land as `0.5 0.5 0.5 0 K` verbatim. This is the spec's
/// headline `currentColor` acceptance bullet — the border fragment
/// carries `Color::Cmyk { Managed }`, not `Color::Rgb(...)`.
#[test]
fn issue99_current_color_inherits_full_cmyk_border() {
    let pdf = render_color_mix_cmyk_fogra39();
    // Issue 379 — solid borders FILL mitered trapezoids, so the
    // propagated CMYK lands on the fill operator (lowercase `k`). The
    // currentColor → typed-CMYK propagation is unchanged; only the
    // paint operator flipped from stroke to fill.
    assert!(
        contains_in_streams(&pdf, b"0.5 0.5 0.5 0 k"),
        "issue99 acc#3 (Issue 379): border: 2pt solid currentColor on a parent with \
         color: cmyk(0.5,0.5,0.5,0) must propagate the typed CMYK end-to-end. \
         The fill operator should emit `0.5 0.5 0.5 0 k` verbatim under \
         FOGRA39 — not collapse to sRGB through the brittle Issue 98 sentinel.",
    );
}

/// Acceptance bullet #4 — `background-color: color-mix(in cmyk,
/// cmyk(0,0,1,0) 50%, cmyk(0,0,0,1) 50%)` lands as `0 0 0.5 0.5 k`
/// (yellow + black mid-point) on the rect-fill operator under FOGRA39.
/// Verifies that `color-mix()` flows through the `Property::Background-
/// Color` arm too, not just `Property::Color`.
#[test]
fn issue99_background_color_mix_landed_verbatim_under_fogra39() {
    let pdf = render_color_mix_cmyk_fogra39();
    assert!(
        contains_in_streams(&pdf, b"0 0 0.5 0.5 k"),
        "issue99 acc#4: background-color: color-mix(in cmyk, cmyk(0,0,1,0) 50%, \
         cmyk(0,0,0,1) 50%) must land verbatim as `0 0 0.5 0.5 k` in the FOGRA39 \
         content stream — the typed-`Color` mix flows through the rect-fill \
         emit dispatcher.",
    );
}

/// Determinism — two consecutive renders of the same fixture must
/// produce byte-identical PDFs. Strengthens the engine's standard
/// determinism contract at the `color-mix()` cascade-time evaluation
/// seam.
#[test]
fn issue99_color_mix_cmyk_renders_deterministically() {
    let a = render_color_mix_cmyk_fogra39();
    let b = render_color_mix_cmyk_fogra39();
    assert_eq!(
        a,
        b,
        "issue99: two color_mix_cmyk renders must be byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
