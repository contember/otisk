//! Issue 123 — end-to-end CMYK for cascaded `<body>` `color` into
//! margin-box default.
//!
//! Phase 5 Issue 98 widened the margin-box emit to consume a typed
//! [`otisk::style::css::value::Color`] for the body-default colour, but
//! the pipeline still hard-coded that sentinel to sRGB(0,0,0). Authors
//! who declared `body { color: cmyk(0.7, 0, 0.3, 0.1) }` got pure black
//! page numbers / headers / footers because the cascaded `<body>`
//! `ComputedStyle.color` was not threaded down into the margin-box
//! emit.
//!
//! Issue 123 closes that thread: the pipeline now resolves the `<body>`
//! element's `ComputedStyle.color` after the cascade pass and passes it
//! verbatim into [`otisk::page::emit_margin_boxes`]. The body-default
//! fallback (sRGB(0,0,0)) survives for documents with no `<body>`
//! element (fragment-only inputs) or whose `<body>` has no explicit
//! `color`, so the WASM-parity baseline + every visual-regression
//! golden stay byte-identical (none of the 52 baseline fixtures set
//! `body { color: cmyk(...) }`).
//!
//! Acceptance: `body { color: cmyk(0.7, 0, 0.3, 0.1) }` rendered under
//! FOGRA39 with an `@page { @top-center { content: counter(page) } }`
//! rule lands `0.7 0 0.3 0.1 k` (lowercase `k` = fill — margin-box text
//! is a fill operation) in the inflated content stream.

use otisk::{ColorProfile, Engine};

/// HTML shared by every render below. A single short body — the margin-
/// box rule injects `counter(page)` at the top-center; we only care
/// about the emitted page-counter glyph's fill colour.
const HTML: &str = "<body><p>Document body.</p></body>";

/// Render `HTML` with the supplied CSS under the given `ColorProfile`.
fn render_with_profile(css: &str, profile: ColorProfile) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 123 margin-box render must succeed")
        .bytes
}

/// Decompress the per-page content streams inside `pdf` and return one
/// concatenated byte stream. Mirrors the helper in
/// `tests/issue_121_footnote_border_top_cmyk.rs` and
/// `tests/issue_122_table_collapse_cmyk.rs` — the PDF emitter wraps
/// content streams in `/Filter /FlateDecode`, so a naïve byte-grep on
/// the file would miss the author-declared CMYK operands.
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

/// Acceptance bullet — `body { color: cmyk(0.7, 0, 0.3, 0.1) }` with an
/// `@page { @top-center { content: counter(page) } }` rule, rendered
/// under FOGRA39, must carry the literal `0.7 0 0.3 0.1 k` (lowercase
/// `k` = fill; margin-box text is a fill operation) in the inflated
/// content stream. The four declared components survive end-to-end —
/// no sRGB round-trip drift through `to_rgb_fallback`. This is the
/// verbatim acceptance bullet from the Issue 123 brief.
#[test]
fn issue_123_body_color_cmyk_threads_to_margin_box_default() {
    let css = "body { color: cmyk(0.7, 0, 0.3, 0.1); }\n\
               @page { @top-center { content: counter(page); } }";
    let pdf = render_with_profile(css, ColorProfile::Fogra39);
    assert!(
        contains_in_streams(&pdf, b"0.7 0 0.3 0.1 k"),
        "Issue 123 acceptance: `body {{ color: cmyk(0.7, 0, 0.3, 0.1) }}` \
         must thread through to the `@top-center {{ content: counter(page) }}` \
         margin-box emit and land verbatim as `0.7 0 0.3 0.1 k` (lowercase \
         `k` = fill) in the content stream under FOGRA39. PDF size: {} \
         bytes.",
        pdf.len(),
    );
}

/// Regression guard — a document that declares no explicit `body
/// { color }` must produce the same content stream it did before
/// Issue 123 (UA-default sRGB black). We don't need to compare against
/// a stored byte snapshot here: the WASM-parity gate (52 fixtures
/// byte-identical) covers the cross-platform reproducibility, while
/// this guard pins the behaviour at the *engine* layer. We assert
/// (a) the render succeeds, (b) the inflated content stream carries
/// no `k` (lowercase = CMYK fill) operator anywhere (the UA-default
/// path uses sRGB `rg` fill or the engine's text-default path; a stray
/// `k` would mean the Issue 123 fallback accidentally widened to CMYK
/// for an RGB document), and (c) two consecutive renders are byte-
/// identical (the determinism gate the WASM-parity SHA-256 keys off).
#[test]
fn issue_123_default_black_body_unchanged() {
    // No `body { color: ... }` declared — the UA-default sRGB black
    // path must keep the pre-Issue-123 disposition.
    let css = "@page { @top-center { content: counter(page); } }";
    let a = render_with_profile(css, ColorProfile::SrgbOnly);
    let b = render_with_profile(css, ColorProfile::SrgbOnly);
    assert!(!a.is_empty(), "render must produce non-empty PDF");
    assert_eq!(
        a,
        b,
        "Issue 123 regression guard: two default-black-body renders must \
         be byte-identical ({} vs {} bytes); the body-color fallback \
         must not introduce f32-sensitive drift on the legacy path.",
        a.len(),
        b.len(),
    );
    // The default-black margin-box text must emit via the sRGB fill
    // path. A stray ` k\n` token (lowercase = CMYK fill) would only
    // appear if the fallback wrongly widened to CMYK.
    let inflated = extract_inflated_content_streams(&a);
    let saw_cmyk_fill = inflated.windows(b" k\n".len()).any(|w| w == b" k\n");
    assert!(
        !saw_cmyk_fill,
        "Issue 123 regression guard: a document without an explicit \
         `body {{ color }}` must NOT emit any CMYK `k` (lowercase = \
         fill) operator on the margin-box default path. PDF size: {} \
         bytes.",
        a.len(),
    );
}

/// Determinism — two consecutive renders of the same CMYK-body
/// document with a margin-box page counter produce byte-identical
/// PDFs. Pins the Issue 123 thread against any f32-sensitive code
/// that might creep into the body-color lookup or the margin-box
/// emit seam.
#[test]
fn issue_123_body_color_cmyk_renders_deterministically() {
    let css = "body { color: cmyk(0.7, 0, 0.3, 0.1); }\n\
               @page { @top-center { content: counter(page); } }";
    let a = render_with_profile(css, ColorProfile::Fogra39);
    let b = render_with_profile(css, ColorProfile::Fogra39);
    assert_eq!(
        a,
        b,
        "Issue 123: two CMYK-body margin-box renders must be byte-identical \
         ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}
