//! Issue 125 — end-to-end CMYK for the `background` shorthand
//! (Phase 6 follow-up to Issue 97 — closes the `BackgroundShorthand.color`
//! sRGB collapse).
//!
//! Phase 5 Issue 97 widened the body-content `background-color` carrier
//! (`ComputedStyle.background_color` → `Option<Color>`) and routed the
//! rect fill through `set_fill_for_intent_color` so author-declared
//! `cmyk(...)` survives end-to-end without an sRGB round-trip — but only
//! through the **longhand** `background-color: cmyk(...)` form. The
//! `background:` **shorthand** parser still stored
//! `BackgroundShorthand.color: Option<Rgb>` and wrapped into
//! `Color::Rgb` at the cascade-apply seam, so authors using the
//! shorthand form lost CMYK fidelity.
//!
//! Issue 125 widens the shorthand parser to `Option<Color>` and drops
//! the cascade-apply wrap, so the typed variant survives the parser →
//! cascade → PDF emit pipeline verbatim. Acceptance: a `<div>` styled
//! with `background: cmyk(0.2, 0.3, 0, 0)` (shorthand) under FOGRA39
//! emits `0.2 0.3 0 0 k` in the content stream (lowercase `k` = fill).
//!
//! sRGB shorthand inputs (`background: rgb(...)`, `background: #fff`)
//! still land as `Color::Rgb` byte-for-byte through the pipeline so
//! every existing WASM-parity / visual-regression fixture stays
//! byte-identical. The regression guard below pins this contract.
//!
//! Sibling tests: the parse-time + compute-time invariants
//! (`issue_125_background_shorthand_cmyk_parses_to_typed_color` and
//! `issue_125_background_shorthand_cmyk_cascades_to_computed_color`)
//! live in `crates/otisk/src/style/css/tests.rs`.

use otisk::{ColorProfile, Engine};

/// HTML body shared by every render below. A single styled `<div>` with
/// explicit dimensions so the rect-fill emit fires.
const HTML: &str = "<body><div class=\"swatch\">Shorthand-CMYK swatch.</div></body>";

/// Render `HTML` under the given `ColorProfile` with the supplied CSS.
fn render_with_profile(css: &str, profile: ColorProfile) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 125 background-shorthand render must succeed")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (Issue 96), `tests/cmyk_background.rs` (Issue 97), and
/// `tests/issue_124_page_background_cmyk.rs` (Issue 124) — the PDF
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

/// Acceptance bullet — `<div style="background: cmyk(0.2, 0.3, 0, 0)">`
/// (shorthand form) rendered under FOGRA39 must carry the literal
/// `0.2 0.3 0 0 k` in the content stream (lowercase `k` = fill). The
/// four declared components survive end-to-end through the shorthand
/// parser surface (Issue 125), the cascade-apply seam, and the
/// `set_fill_for_intent_color` rect-fill dispatcher (Issue 97). This is
/// the verbatim acceptance bullet from the Issue 125 brief.
#[test]
fn issue_125_background_shorthand_cmyk_under_fogra39_emits_k_operator() {
    // `width` + `height` keep the rect non-degenerate so the fill
    // emission fires; the shorthand colour token is the only thing
    // under test.
    let css = ".swatch { width: 200pt; height: 80pt; background: cmyk(0.2, 0.3, 0, 0); }";
    let pdf = render_with_profile(css, ColorProfile::Fogra39);
    assert!(
        contains_in_streams(&pdf, b"0.2 0.3 0 0 k"),
        "Issue 125: `background: cmyk(0.2, 0.3, 0, 0)` (shorthand) under \
         FOGRA39 must land verbatim as `0.2 0.3 0 0 k` (lowercase `k` = \
         fill) in the content stream. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Regression guard — a `background: #ffffff` (shorthand) under the
/// default sRGB intent must keep the pre-Issue-125 `Color::Rgb` carrier
/// shape end-to-end. The WASM-parity corpus + visual-regression fixtures
/// (`table_spanning`, `table_thead_tfoot`, `table_collapse`) all key off
/// this — `background: rgb(...)` and `background: #fff` shorthand forms
/// must keep their `Color::Rgb` representation byte-for-byte so the
/// downstream rect-fill emit stays byte-identical. The test renders a
/// `.swatch` with `background: rgb(248, 248, 248)` (the exact value used
/// in `table_spanning.css`) and asserts no CMYK `k` fill operator leaks
/// into the inflated content stream — sRGB intent must never route an
/// RGB shorthand-declared background through the CMYK dispatcher.
#[test]
fn issue_125_background_shorthand_rgb_unchanged() {
    let css = ".swatch { width: 200pt; height: 80pt; background: rgb(248, 248, 248); }";
    let pdf = render_with_profile(css, ColorProfile::SrgbOnly);
    // Negative — no CMYK `k` operator anywhere in the inflated content
    // streams. The page-background prepend (if any) plus the rect fill
    // are the only colour-fill sources in this fixture; a leaked `k`
    // would indicate the variant-keyed dispatch incorrectly routed an
    // `Color::Rgb` shorthand colour through the CMYK rect-fill helper.
    let inflated = extract_inflated_content_streams(&pdf);
    let saw_fill_k = inflated.windows(b" k\n".len()).any(|w| w == b" k\n");
    assert!(
        !saw_fill_k,
        "Issue 125 regression guard: RGB `background: rgb(...)` \
         (shorthand) under sRGB intent must NOT emit any CMYK `k` \
         operator. PDF size: {} bytes.",
        pdf.len(),
    );
    // Positive — two consecutive renders under the same intent are
    // byte-identical (determinism gate). Pins the Issue 125 widening
    // against any f32-sensitive code that might creep into the parse /
    // resolve / emit seam.
    let pdf_again = render_with_profile(css, ColorProfile::SrgbOnly);
    assert_eq!(
        pdf,
        pdf_again,
        "Issue 125 regression guard: two consecutive renders of the \
         sRGB shorthand `background: rgb(...)` must be byte-identical \
         ({} vs {} bytes)",
        pdf.len(),
        pdf_again.len(),
    );
}
