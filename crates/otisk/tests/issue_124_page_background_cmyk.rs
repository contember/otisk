//! Issue 124 — end-to-end CMYK for `@page { background-color }`.
//!
//! Phase 5 Issue 97 widened the body-content `background-color`
//! carrier (`ComputedStyle.background_color` → `Option<Color>`) and
//! routed the rect fill through `set_fill_for_intent_color` so author-
//! declared `cmyk(...)` survives end-to-end without an sRGB round-trip.
//! The `@page { background-color }` parser surface (Issue 90 — deviation
//! 55.2) was out of Issue 97's scope: `ParsedPageRule.background_color`
//! kept the Phase-3 sRGB `Rgb` type and absorbed the typed shorthand
//! colour via `.to_rgb_fallback()` at the parse seam.
//!
//! Issue 124 widens that seam: the typed colour survives verbatim into
//! the page-background emit. The emit path keys off the variant —
//! `Color::Rgb` keeps the pre-Issue-124 hand-rolled `r g b rg` byte
//! sequence at the historical 6-fractional-digit float formatting (so
//! the `bleed_per_side` WASM-parity fixture and every other RGB-author
//! `@page { background-color }` source stays byte-identical), and
//! `Color::Cmyk` / `Color::Named` / `Color::Spot` route through the
//! Issue 97 rect-fill dispatcher
//! (`crate::pdf::content::set_fill_for_intent_color`). Acceptance: a
//! page declared `@page { background-color: cmyk(0.1, 0, 0.05, 0) }`
//! under FOGRA39 emits `0.1 0 0.05 0 k` in the content stream
//! (lowercase `k` = fill).
//!
//! Sibling tests: the parse-time invariant
//! (`issue_124_at_page_background_cmyk_parses_to_typed_color`) lives
//! in `crates/otisk/src/style/css/tests.rs`.

use otisk::{ColorProfile, Engine};

/// HTML body shared by every render below. A bare `<p>` so the layout
/// produces one page; the `@page { background-color: ... }` declaration
/// drives the prepend.
const HTML: &str = "<body><p>Page-background CMYK fixture.</p></body>";

/// Render `HTML` under the given `ColorProfile` with the supplied CSS.
fn render_with_profile(css: &str, profile: ColorProfile) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 124 page-background render must succeed")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (Issue 96), `tests/cmyk_background.rs` (Issue 97), and
/// `tests/issue_121_footnote_border_top_cmyk.rs` (Issue 121) — the PDF
/// emitter wraps content streams in `/Filter /FlateDecode`, so a naïve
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

/// Acceptance bullet — `@page { background-color: cmyk(0.1, 0, 0.05, 0) }`
/// rendered under FOGRA39 must carry the literal `0.1 0 0.05 0 k` in
/// the content stream (lowercase `k` = fill). The four declared
/// components survive end-to-end — no sRGB round-trip drift. This is
/// the verbatim acceptance bullet from the Issue 124 brief.
#[test]
fn issue_124_at_page_background_cmyk_under_fogra39_emits_k_operator() {
    let css = "@page { background-color: cmyk(0.1, 0, 0.05, 0); }";
    let pdf = render_with_profile(css, ColorProfile::Fogra39);
    assert!(
        contains_in_streams(&pdf, b"0.1 0 0.05 0 k"),
        "Issue 124: `@page {{ background-color: cmyk(0.1, 0, 0.05, 0) }}` \
         under FOGRA39 must land verbatim as `0.1 0 0.05 0 k` (lowercase \
         `k` = fill) in the content stream. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Regression guard — an `@page { background-color: #f0f0f0 }` rule
/// under the default sRGB intent must keep the pre-Issue-124 hand-rolled
/// `r g b rg` prepend at the historical 6-fractional-digit float
/// formatting. The `bleed_per_side` WASM-parity fixture (the only
/// fixture in the corpus that exercises `@page { background-color }`)
/// keys off this contract; if the variant-keyed dispatch accidentally
/// routed `Color::Rgb` through `pdf_writer::Content` (`ryu`-formatted
/// floats, trailing zeros stripped) the wasm-parity SHA-256 would
/// shift. Two cross-cutting assertions:
///
///   * The rendered PDF MUST contain the literal byte substring
///     `0.941176 0.941176 0.941176 rg` (the pre-Issue-124 fixed-width
///     emit format for `#f0f0f0 == rgb(240, 240, 240)`).
///   * The rendered PDF MUST NOT contain a `k` (CMYK fill) operator in
///     its inflated content stream — sRGB intent should never route an
///     RGB page-background through the CMYK dispatcher.
#[test]
fn issue_124_at_page_background_rgb_unchanged() {
    let css = "@page { background-color: #f0f0f0; }";
    let pdf = render_with_profile(css, ColorProfile::SrgbOnly);
    // Pre-Issue-124 byte sequence — `240 / 255 = 0.9411764706...` and
    // the legacy emit formats every channel at 6 fractional digits.
    assert!(
        contains_in_streams(&pdf, b"0.941176 0.941176 0.941176 rg"),
        "Issue 124 regression guard: `@page {{ background-color: #f0f0f0 }}` \
         must preserve the pre-Issue-124 hand-rolled `r g b rg` emit at \
         6-fractional-digit float formatting (the `bleed_per_side` WASM-\
         parity fixture relies on this). PDF size: {} bytes.",
        pdf.len(),
    );
    // Negative — no CMYK `k` operator anywhere in the inflated content
    // streams (the page-background prepend is the only colour-fill
    // source in this fixture).
    let inflated = extract_inflated_content_streams(&pdf);
    let saw_fill_k = inflated.windows(b" k\n".len()).any(|w| w == b" k\n");
    assert!(
        !saw_fill_k,
        "Issue 124 regression guard: RGB `@page {{ background-color }}` \
         under sRGB intent must NOT emit any CMYK `k` operator. PDF \
         size: {} bytes.",
        pdf.len(),
    );
}

/// Determinism — two consecutive renders of the same CMYK-styled
/// `@page { background-color }` produce byte-identical PDFs. Pins the
/// Issue 124 widening against any f32-sensitive code that might creep
/// into the parse / resolve / emit seam.
#[test]
fn issue_124_at_page_background_cmyk_renders_deterministically() {
    let css = "@page { background-color: cmyk(0.1, 0, 0.05, 0); }";
    let a = render_with_profile(css, ColorProfile::Fogra39);
    let b = render_with_profile(css, ColorProfile::Fogra39);
    assert_eq!(
        a,
        b,
        "Issue 124: two CMYK `@page {{ background-color }}` renders must be \
         byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
