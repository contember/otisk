//! Issue 355 — `<wbr>` zero-width break opportunity (WHATWG: `wbr {
//! content: "\200B" }`), plus the Prince 12 parity scope addition:
//! U+2060 WORD JOINER (+ legacy U+FEFF ZWNBSP) as the zero-width
//! NON-breaking inverse.
//!
//! Pinned here at the PDF level (the layout-level pins live in
//! `otisk-layout/src/inline_tests.rs`):
//!
//! 1. content-stream level — an unbroken `<wbr>` adds NO show
//!    operation (`foo<wbr>bar` = exactly the 6 letter `Tj`s of the
//!    Issue 331 adjacent-inline control);
//! 2. extraction level — the synthesized U+200B never reaches the
//!    ToUnicode CMap: extraction of the unbroken pair yields
//!    `foobar` with no U+200B, and a `<wbr>` break renders no hyphen
//!    (unlike the Issue 319 / 330 soft-hyphen path);
//! 3. scope addition — U+2060 / U+FEFF are likewise absent from
//!    extraction (zero-width, zero-artifact non-breaking markers).

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Render `(html, css)` through the default engine.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    engine.render(html, css).expect("render must succeed").bytes
}

/// Every inflated stream payload that looks like a page content stream
/// (contains a `BT` text-object opener). Mirror of the Issue 331 suite's
/// helper.
fn content_stream_segments(pdf: &[u8]) -> Vec<Vec<u8>> {
    pdf_streams::zlib_streams(pdf)
        .into_iter()
        .map(|(_, inflated)| inflated)
        .filter(|seg| seg.windows(3).any(|w| w == b"BT\n"))
        .collect()
}

/// Count lines across all content streams whose final token is `op`.
fn op_count(pdf: &[u8], op: &str) -> usize {
    let op_bytes = op.as_bytes();
    let mut count = 0usize;
    for seg in content_stream_segments(pdf) {
        for line in seg.split(|b| *b == b'\n') {
            let mut end = line.len();
            while end > 0 && matches!(line[end - 1], b' ' | b'\t' | b'\r') {
                end -= 1;
            }
            let trimmed = &line[..end];
            if trimmed.len() < op_bytes.len() {
                continue;
            }
            if &trimmed[trimmed.len() - op_bytes.len()..] != op_bytes {
                continue;
            }
            let before = trimmed.len() - op_bytes.len();
            if before == 0 || trimmed[before - 1] == b' ' {
                count += 1;
            }
        }
    }
    count
}

/// An unbroken `<wbr>` is a zero-artifact no-op at the content-stream
/// level: `foo<wbr>bar` shows exactly the 6 letter glyphs — same count
/// as Issue 331's adjacent-inline control (`<span>foo</span><span>bar\
/// </span>`), proving no stray glyph or space was synthesized for the
/// element.
#[test]
fn unbroken_wbr_adds_no_show_operation() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>foo<wbr>bar</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let tj = op_count(&pdf, "Tj");
    assert_eq!(
        tj, 6,
        "issue 355: `foo<wbr>bar` unbroken must show exactly 6 letter \
         glyphs (no stray glyph for the zero-width marker); got {tj}"
    );
}

/// Extraction of the unbroken pair recovers `foobar` — the synthesized
/// U+200B never reaches the ToUnicode CMap (pre-355, a literal U+200B
/// survived into extraction).
#[test]
fn extraction_of_unbroken_wbr_contains_no_zwsp() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>foo<wbr>bar</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    assert!(
        !text.contains('\u{200B}'),
        "issue 355: extraction must contain no U+200B"
    );
    assert!(
        text.contains("foobar"),
        "issue 355: the unbroken pair must extract as one word; got {text:?}"
    );
}

/// A `<wbr>` break renders no hyphen and leaks no U+200B: both halves
/// extract intact and hyphen-free (the break itself surfaces as the
/// line boundary, exactly like a `<br>`).
#[test]
fn broken_wbr_renders_no_hyphen_and_no_zwsp() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n\
         <p>superlongprefixaaaa<wbr>superlongsuffixbbbb</p>\n</body>\n</html>",
        "p { font-size: 12pt; width: 80pt; }",
    );
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    assert!(
        !text.contains('\u{200B}'),
        "issue 355: extraction must contain no U+200B after a break"
    );
    assert!(
        !text.contains('-'),
        "issue 355: a <wbr> break must render NO hyphen (unlike U+00AD); \
         got {text:?}"
    );
    assert!(
        text.contains("superlongprefixaaaa") && text.contains("superlongsuffixbbbb"),
        "issue 355: both halves must extract intact; got {text:?}"
    );
}

/// Scope addition (Prince 12 parity) — U+2060 WORD JOINER and legacy
/// U+FEFF ZWNBSP are zero-artifact too: extraction carries neither
/// codepoint and the joined words survive intact.
#[test]
fn extraction_contains_no_word_joiner() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n\
         <p>alpha\u{2060} beta\u{FEFF} gamma</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    assert!(
        !text.contains('\u{2060}') && !text.contains('\u{FEFF}'),
        "issue 355: extraction must contain no U+2060 / U+FEFF"
    );
    for word in ["alpha", "beta", "gamma"] {
        assert!(
            text.contains(word),
            "issue 355: `{word}` must survive extraction; got {text:?}"
        );
    }
}
