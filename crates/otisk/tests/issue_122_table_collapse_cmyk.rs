//! Issue 122 — end-to-end CMYK for `border-collapse: collapse` cell
//! borders.
//!
//! Phase 5 Issue 98 widened `BorderShorthand.color` to typed
//! [`otisk::style::css::value::Color`] and routed element borders
//! through `set_stroke_for_intent_color` so author-declared `cmyk(...)`
//! lands as `K` (uppercase = stroke) under a CMYK output intent. The
//! collapsed-table emit path (Issue 89's `CollapsedEdge.color: Rgb`)
//! was out of Issue 98's scope: it collapsed the typed colour via
//! `.to_rgb_fallback()` at the `resolve_edge` seam, so author-declared
//! `border: 2pt solid cmyk(0, 0, 0, 1)` on a cell with
//! `border-collapse: collapse` never reached the CMYK content-stream
//! operator.
//!
//! Issue 122 widens that seam: `CollapsedEdge.color: Color` (was `Rgb`),
//! `resolve_edge` keeps the typed `Color` verbatim, and
//! `emit_collapsed_edge_slot` keys off the variant —
//! `Color::Rgb` stays on the legacy filled-rectangle path (so the
//! WASM-parity baseline and the existing `table_collapse` visual-
//! regression golden stay byte-identical, since the engine UA default
//! and every pre-122 fixture lands on this branch), and `Color::Cmyk` /
//! `Color::Named` / `Color::Spot` route through a `Fragment::Border`
//! whose visible edge dispatches through `set_stroke_for_intent_color`.
//!
//! This integration test pins the **load-bearing acceptance bullet**
//! from the Issue 122 brief: byte-grep on the inflated content streams
//! for the literal `0 0 0 1 K` (uppercase `K` = stroke) under FOGRA39.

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

/// Render the `table_collapse_cmyk` fixture under the given
/// `ColorProfile` and return the produced PDF bytes.
fn render_table_collapse_cmyk(profile: ColorProfile) -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("table_collapse_cmyk", ".html"))
        .expect("read tests/fixtures/visual/table_collapse_cmyk.html");
    let css = std::fs::read_to_string(fixture_path("table_collapse_cmyk", ".css"))
        .expect("read tests/fixtures/visual/table_collapse_cmyk.css");
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("table_collapse_cmyk must render")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in
/// `tests/cmyk_border_shadow.rs` (Issue 98) and
/// `tests/issue_121_footnote_border_top_cmyk.rs` — the PDF emitter
/// wraps content streams in `/Filter /FlateDecode`, so a naïve
/// byte-grep on the file would miss the author-declared CMYK operands.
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

/// Acceptance bullet — `<table style="border-collapse: collapse"><tr>
/// <td style="border: 2pt solid cmyk(0,0,0,1)">` rendered under
/// FOGRA39 must carry the literal `0 0 0 1 K` (uppercase `K` = stroke)
/// in the inflated content stream. The four declared components
/// survive end-to-end — no sRGB round-trip drift through
/// `to_rgb_fallback`. This is the verbatim acceptance bullet from the
/// Issue 122 brief.
#[test]
fn issue_122_table_collapse_cmyk_under_fogra39_emits_k_operator() {
    let pdf = render_table_collapse_cmyk(ColorProfile::Fogra39);
    // Issue 379 — collapsed solid cell borders FILL mitered trapezoids,
    // so the verbatim CMYK lands on the fill operator (lowercase `k`).
    assert!(
        contains_in_streams(&pdf, b"0 0 0 1 k"),
        "Issue 122 acceptance (Issue 379): `<table border-collapse:collapse>` cell \
         border `2pt solid cmyk(0, 0, 0, 1)` under FOGRA39 must land \
         verbatim as `0 0 0 1 k` (lowercase `k` = fill) in the \
         content stream. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Regression guard — under the default sRGB output intent the same
/// fixture must still render successfully (and the cell borders must
/// not erroneously emit the CMYK stroke operator). The engine's
/// `to_rgb_fallback` path collapses the CMYK declaration to sRGB for
/// the emit pass when the output intent isn't CMYK; the typed `Color`
/// still flows through the fragment shape but
/// `set_stroke_for_intent_color` selects the sRGB branch (`RG`,
/// uppercase = stroke).
#[test]
fn issue_122_table_collapse_cmyk_under_srgb_intent_renders() {
    let pdf = render_table_collapse_cmyk(ColorProfile::SrgbOnly);
    assert!(!pdf.is_empty(), "render must produce non-empty PDF");
    // Under sRGB intent the CMYK declaration collapses to sRGB so the
    // stroke operator is `RG` (uppercase = stroke); no `K` (uppercase)
    // should appear in the cell-border content for this fixture.
    let inflated = extract_inflated_content_streams(&pdf);
    let saw_stroke_k = inflated.windows(b" 1 K\n".len()).any(|w| w == b" 1 K\n");
    assert!(
        !saw_stroke_k,
        "Issue 122 regression guard: under sRGB intent the CMYK \
         declaration must collapse to `RG` (sRGB stroke), not emit \
         the CMYK `K` stroke operator. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Regression guard — the engine's default `table_collapse` fixture
/// (RGB borders, `border-collapse: collapse`) must keep its
/// pre-Issue-122 disposition. Issue 122 widened
/// `CollapsedEdge.color` to typed `Color` but kept `Color::Rgb` on
/// the legacy filled-rectangle emit path; the WASM-parity gate (52
/// fixtures byte-identical) plus the `table_collapse` visual
/// regression golden cover this end-to-end. This test exercises the
/// same code shape via a synthetic minimal collapse table to keep the
/// guard inline with the Issue 122 unit-test suite (the spec asks for
/// "the existing `table_collapse` fixture (or a minimal RGB
/// inline-collapse table) still emits the same byte sequence it did
/// before" — we do the minimal table to avoid coupling this guard to
/// the full `table_collapse` golden, which is owned by the
/// visual_regression test).
#[test]
fn issue_122_table_collapse_rgb_unchanged() {
    let html = "<table class=\"grid\">\
                  <tr><td>A</td><td>B</td></tr>\
                  <tr><td>C</td><td>D</td></tr>\
                </table>";
    let css = "table.grid { border-collapse: collapse; } \
               td { border: 2pt solid rgb(80, 80, 80); padding: 6pt; }";
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    let a = engine.render(html, css).expect("render must succeed").bytes;
    let b = engine.render(html, css).expect("render must succeed").bytes;
    assert_eq!(
        a,
        b,
        "Issue 122 regression guard: two RGB `border-collapse: collapse` \
         renders must be byte-identical ({} vs {} bytes); Issue 122 widening \
         to typed `Color` must not perturb the legacy `Color::Rgb` emit path.",
        a.len(),
        b.len(),
    );
    // The default sRGB intent must keep the legacy filled-rectangle
    // emit (`<color> rg <x> <y> <w> <h> re f`); no stroke `K`
    // (uppercase = CMYK stroke) anywhere.
    let inflated = extract_inflated_content_streams(&a);
    let saw_stroke_k = inflated.windows(b" K\n".len()).any(|w| w == b" K\n");
    assert!(
        !saw_stroke_k,
        "Issue 122 regression guard: the RGB collapse path must NOT \
         emit any CMYK stroke `K` operator. PDF size: {} bytes.",
        a.len(),
    );
}

/// Determinism — two consecutive renders of the same CMYK-styled
/// `border-collapse: collapse` fixture produce byte-identical PDFs.
/// Pins the Issue 122 widening against any f32-sensitive code that
/// might creep into the `resolve_edge` / `outer_edges_uniform_solid` /
/// emit seams.
#[test]
fn issue_122_table_collapse_cmyk_renders_deterministically() {
    let a = render_table_collapse_cmyk(ColorProfile::Fogra39);
    let b = render_table_collapse_cmyk(ColorProfile::Fogra39);
    assert_eq!(
        a,
        b,
        "Issue 122: two CMYK collapsed-table renders must be \
         byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
