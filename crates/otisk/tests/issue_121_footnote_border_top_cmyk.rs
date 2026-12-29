//! Issue 121 — end-to-end CMYK for `@footnote { border-top }`.
//!
//! Phase 5 Issue 98 widened `BorderShorthand.color` to typed
//! [`otisk::style::css::value::Color`] and routed element borders
//! through `set_stroke_for_intent_color` so author-declared
//! `cmyk(...)` lands as `K` (uppercase = stroke) under a CMYK output
//! intent. The `@footnote` parser surface (Issue 91 — deviation 56.4)
//! was out of Issue 98's scope: `ResolvedFootnoteAreaStyle.border_top_color`
//! kept the Phase-3 sRGB `Rgb` type and absorbed the typed shorthand
//! colour via `.to_rgb_fallback()` at the resolve seam.
//!
//! Issue 121 widens that seam: the typed colour survives verbatim into
//! the footnote area emit. The emit path keys off the variant —
//! `Color::Rgb` keeps the pre-Issue-121 filled-rectangle path (so the
//! WASM-parity baseline and visual-regression goldens stay byte-
//! identical, since the engine's UA default + every pre-121 fixture
//! lands on this branch), and `Color::Cmyk` / `Color::Named` /
//! `Color::Spot` route through a `Fragment::Border` whose top edge
//! dispatches the declared colour to the paint operator. Acceptance: a
//! footnote rule declared `1pt solid cmyk(0, 0, 0, 0.6)` under FOGRA39
//! emits `0 0 0 0.6 k` in the content stream (Issue 379 — solid borders
//! fill mitered trapezoids, so the colour lands on the lowercase fill
//! operator rather than the uppercase stroke operator).
//!
//! Sibling tests: the parse-time invariant
//! (`issue_121_footnote_border_top_cmyk_parses_to_typed_color`) lives
//! in `crates/otisk/src/style/css/tests.rs`.

use otisk::{ColorProfile, Engine};

/// HTML body shared by every render below. One `.fn` span with
/// `float: footnote` forces the footnote-area emit (Issue 56 path);
/// the `@page { @footnote { border-top: ... } }` declaration drives
/// the rule's colour through `ResolvedFootnoteAreaStyle`.
const HTML: &str = "<body><p>Anchor<span class=\"fn\">Body content.</span></p></body>";

/// Render `HTML` under the given `ColorProfile` with the supplied CSS.
fn render_with_profile(css: &str, profile: ColorProfile) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 121 footnote render must succeed")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in `tests/cmyk_text.rs`
/// (Issue 96) and `tests/cmyk_border_shadow.rs` (Issue 98) — the PDF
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

/// Acceptance bullet — `@footnote { border-top: 1pt solid cmyk(0, 0, 0,
/// 0.6) }` rendered under FOGRA39 must carry the literal `0 0 0 0.6 K`
/// in the content stream (uppercase `K` = stroke). The four declared
/// components survive end-to-end — no sRGB round-trip drift. This is
/// the verbatim acceptance bullet from the Issue 121 brief.
#[test]
fn issue_121_footnote_border_top_cmyk_under_fogra39_emits_k_operator() {
    let css = ".fn { float: footnote; }\n\
               @page { @footnote { border-top: 1pt solid cmyk(0, 0, 0, 0.6); } }";
    let pdf = render_with_profile(css, ColorProfile::Fogra39);
    // Issue 379 — the solid `border-top` fills one mitered trapezoid,
    // so the verbatim CMYK lands on the fill operator (lowercase `k`).
    assert!(
        contains_in_streams(&pdf, b"0 0 0 0.6 k"),
        "Issue 121 (Issue 379): `@footnote {{ border-top: 1pt solid cmyk(0,0,0,0.6) }}` \
         under FOGRA39 must land verbatim as `0 0 0 0.6 k` (lowercase `k` \
         = fill) in the content stream. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Regression guard — the sRGB-default path (no `@footnote` block in
/// the stylesheet) must stay on the pre-Issue-121 filled-rect emit, so
/// the WASM-parity baseline + the two visual-regression goldens
/// (`footnotes` + `footnotes_continued`) keep their byte-identical /
/// pixel-identical disposition. A CSS that declares ONLY `.fn { float:
/// footnote; }` produces the engine's UA default rule (0.5pt black);
/// after Issue 121 widened `border_top_color` to typed `Color`, the
/// default constructor wraps the byte triple in `Color::Rgb` so the
/// variant-keyed emit branch hits the legacy filled-rect path. We
/// assert no `K` stroke operator AND a non-zero PDF size — the
/// stronger byte-identity assertion lives in the WASM-parity gate.
#[test]
fn issue_121_footnote_border_top_rgb_under_srgb_unchanged() {
    let css = ".fn { float: footnote; }";
    let pdf = render_with_profile(css, ColorProfile::SrgbOnly);
    assert!(!pdf.is_empty(), "render must produce non-empty PDF");
    // The default 0.5pt-black rule emits via the filled-rect path
    // (`re f` operators); a stroke `K` would only appear if a CMYK
    // colour drove the rule. Author CSS declares no border colour and
    // there's no other element border in the fixture HTML — so any
    // uppercase ` K` token in the content streams would signal that
    // the Issue 121 widening accidentally routed the default RGB path
    // through the stroke dispatcher.
    let inflated = extract_inflated_content_streams(&pdf);
    let saw_stroke_k = inflated.windows(b" K\n".len()).any(|w| w == b" K\n");
    assert!(
        !saw_stroke_k,
        "Issue 121 regression guard: the default footnote-rule (no \
         `@footnote {{ border-top }}` declared) must keep the legacy \
         filled-rect emit path, so the inflated content stream must \
         carry no stroke `K` operator. PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Determinism — two consecutive renders of the same CMYK-styled
/// `@footnote { border-top }` produce byte-identical PDFs. Pins the
/// Issue 121 widening against any f32-sensitive code that might creep
/// into the resolve / emit seam.
#[test]
fn issue_121_footnote_border_top_cmyk_renders_deterministically() {
    let css = ".fn { float: footnote; }\n\
               @page { @footnote { border-top: 1pt solid cmyk(0, 0, 0, 0.6); } }";
    let a = render_with_profile(css, ColorProfile::Fogra39);
    let b = render_with_profile(css, ColorProfile::Fogra39);
    assert_eq!(
        a,
        b,
        "Issue 121: two CMYK footnote-border renders must be byte-identical \
         ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
