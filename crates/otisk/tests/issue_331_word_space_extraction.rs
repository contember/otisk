//! Issue 331 — word boundaries must survive PDF text extraction: the
//! engine emits the font's real (zero-ink) U+0020 space glyph into
//! every inter-word gap, so extractors recover genuine spaces via the
//! ToUnicode CMap instead of guessing from `Tm` x-jumps. Reader gap
//! heuristics fail worst on justified text with stretched glue — the
//! Prince 16 parity audit's Czech-book production risk #2.
//!
//! Pinned here:
//!
//! 1. content-stream level — one space-glyph `Tj` per intra-line word
//!    gap (counted on a controlled single-line paragraph), plus the
//!    ToUnicode `bfchar` entry mapping the space GID to `<0020>`;
//! 2. negative controls — no space glyph between adjacent inline
//!    elements without source whitespace, and no space at line ends
//!    (the `Tm` y-jump is the boundary there; composes with Issue
//!    330's hyphenated line ends, which also get NO space);
//! 3. extraction level — `pdf-extract` (the CI oracle's crate) and
//!    poppler `pdftotext` (degrade-to-skip) both reproduce the
//!    `text_align_justify` fixture's source word sequence EXACTLY —
//!    no run-together words, no spurious splits.

use std::path::PathBuf;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

use otisk::Engine;

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------

/// Path to a fixture file under `tests/fixtures/visual/`.
fn fixture(name: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(name);
    p
}

fn read(path: &PathBuf) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

/// Render `(html, css)` through the default engine.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    engine.render(html, css).expect("render must succeed").bytes
}

/// Render the `text_align_justify` visual fixture (justified 220pt
/// measure, no hyphenation, no ligature-prone words).
fn render_justified_fixture() -> Vec<u8> {
    let html = read(&fixture("text_align_justify.html"));
    let css = read(&fixture("text_align_justify.css"));
    render(&html, &css)
}

/// Tokenise the fixture HTML's *visible* body text into the source
/// word sequence: strip the `<head>` block, HTML comments and tags,
/// then split on whitespace. Mirrors what extraction must reproduce.
fn fixture_word_sequence(html: &str) -> Vec<String> {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    // Strip <head>…</head> (the <title> never reaches the page).
    let body = match (lower.find("<head"), lower.find("</head>")) {
        (Some(a), Some(b)) if b > a => format!("{}{}", &html[..a], &html[a..][b - a + 7..]),
        _ => html.to_string(),
    };
    // Strip comments and tags with a bare scanner (the fixtures are
    // under our control; no CDATA / script edge cases).
    let mut chars = body.chars().peekable();
    let mut in_tag = false;
    while let Some(c) = chars.next() {
        if in_tag {
            if c == '>' {
                in_tag = false;
                out.push(' ');
            }
        } else if c == '<' {
            in_tag = true;
        } else {
            out.push(c);
        }
        let _ = &mut chars;
    }
    out.split_whitespace().map(str::to_owned).collect()
}

/// Every inflated stream payload that looks like a page content stream
/// (contains a `BT` text-object opener).
fn content_stream_segments(pdf: &[u8]) -> Vec<Vec<u8>> {
    pdf_streams::zlib_streams(pdf)
        .into_iter()
        .map(|(_, inflated)| inflated)
        .filter(|seg| seg.windows(3).any(|w| w == b"BT\n"))
        .collect()
}

/// Count lines across all content streams whose final token is `op`
/// (same convention as `otisk-pdf`'s content tests — operators close
/// each line).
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

/// `which`-lite: walk `$PATH` for the `pdftotext` binary. Returns
/// `None` (test degrades to skip) on machines without poppler — the
/// CI policy for external tools.
fn pdftotext_binary() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in ["pdftotext", "pdftotext.exe"] {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

// -----------------------------------------------------------------------------
// 1. Content-stream level
// -----------------------------------------------------------------------------

/// A single-line three-word paragraph shows EXACTLY one glyph per
/// source letter plus one space glyph per word gap: `alpha beta gamma`
/// = 14 letters + 2 gaps = 16 `Tj` show operations. Pre-Issue-331 the
/// same render produced 14 (the gaps advanced the pen with no glyph).
#[test]
fn single_line_paragraph_shows_one_space_glyph_per_word_gap() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>alpha beta gamma</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let tj = op_count(&pdf, "Tj");
    assert_eq!(
        tj, 16,
        "issue 331: `alpha beta gamma` must show 14 letter glyphs + 2 \
         inter-word space glyphs = 16 Tj ops; got {tj}"
    );
}

/// Negative control — adjacent inline elements WITHOUT source
/// whitespace must not grow a space glyph: `<span>foo</span><span>bar\
/// </span>` shows exactly 6 letter glyphs.
#[test]
fn no_space_glyph_between_adjacent_inline_elements() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p><span>foo</span><span>bar</span></p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let tj = op_count(&pdf, "Tj");
    assert_eq!(
        tj, 6,
        "issue 331: no source whitespace → no synthesized space glyph; \
         expected 6 Tj ops for `foobar`, got {tj}"
    );
}

/// Negative control — a trailing source space consumed by a forced
/// line break emits NO space glyph (the Tm y-jump is the boundary):
/// `one <br>two` shows exactly 6 letter glyphs on two lines.
#[test]
fn trailing_space_before_br_emits_no_space_glyph() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>one <br>two</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let tj = op_count(&pdf, "Tj");
    assert_eq!(
        tj, 6,
        "issue 331: the space before <br> trails its line — no space \
         glyph; expected 6 Tj ops, got {tj}"
    );
}

/// The subset font's ToUnicode CMap carries a `bfchar` entry mapping
/// the (remapped) space GID to `<0020>` — the load-bearing half of
/// the extraction story (the space glyph would otherwise extract as
/// U+FFFD and the word boundary would still be lost).
#[test]
fn to_unicode_cmap_maps_the_space_gid_to_u0020() {
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>alpha beta gamma</p>\n</body>\n</html>",
        "body { font-size: 12pt; }",
    );
    let needle = b"> <0020>";
    let found = pdf_streams::inflate_streams(&pdf)
        .windows(needle.len())
        .any(|w| w == needle);
    assert!(
        found,
        "issue 331: the ToUnicode CMap must contain a bfchar entry \
         `<GGGG> <0020>` for the synthesized space glyph"
    );
}

/// Issue 330 compose — the space glyph must NOT carry the break-hyphen
/// `/ActualText` marked-content wrap: a hyphen-free justified render
/// emits zero `BDC` operators.
#[test]
fn space_glyphs_carry_no_actualtext_span() {
    let pdf = render_justified_fixture();
    let needle = b"/ActualText";
    let found = pdf_streams::inflate_streams(&pdf)
        .windows(needle.len())
        .any(|w| w == needle);
    assert!(
        !found,
        "issue 331: the hyphen-free justified fixture must not emit \
         any /ActualText span — space glyphs are plain shows"
    );
}

// -----------------------------------------------------------------------------
// 2. Extraction level — pdf-extract (the CI oracle's crate)
// -----------------------------------------------------------------------------

/// Acceptance — `pdf-extract` on the justified fixture reproduces the
/// source word sequence EXACTLY: same tokens, same order, no
/// run-together words, no spurious splits.
#[test]
fn pdf_extract_reproduces_the_exact_source_word_sequence() {
    let html = read(&fixture("text_align_justify.html"));
    let expected = fixture_word_sequence(&html);
    assert!(
        expected.len() > 40,
        "fixture sanity: expected a substantial word sequence, got {}",
        expected.len()
    );

    let pdf = render_justified_fixture();
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    let extracted: Vec<String> = text.split_whitespace().map(str::to_owned).collect();

    assert_eq!(
        extracted, expected,
        "issue 331: the extracted word sequence must equal the source \
         word sequence exactly (run-together words / spurious splits \
         break copy-paste and search)"
    );
}

// -----------------------------------------------------------------------------
// 3. Extraction level — pdftotext (poppler), degrade-to-skip
// -----------------------------------------------------------------------------

/// Acceptance — poppler `pdftotext` reproduces the same exact word
/// sequence. Skips when poppler is not installed, per the CI policy
/// for external tools.
#[test]
fn pdftotext_reproduces_the_exact_source_word_sequence() {
    let Some(pdftotext) = pdftotext_binary() else {
        eprintln!(
            "SKIP  pdftotext not found on PATH — install poppler \
             (`brew install poppler` on macOS) to run the Issue 331 \
             extraction acceptance locally."
        );
        return;
    };

    let html = read(&fixture("text_align_justify.html"));
    let expected = fixture_word_sequence(&html);

    let pdf = render_justified_fixture();
    let dir = std::env::temp_dir().join(format!(
        "otisk-issue-331-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let pdf_path = dir.join("text_align_justify.pdf");
    let txt_path = dir.join("text_align_justify.txt");
    std::fs::write(&pdf_path, &pdf).expect("write PDF");

    let status = std::process::Command::new(&pdftotext)
        .arg(&pdf_path)
        .arg(&txt_path)
        .status()
        .expect("spawn pdftotext");
    assert!(status.success(), "pdftotext exited with {status}");

    let text = std::fs::read_to_string(&txt_path).expect("read pdftotext output");
    let extracted: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        extracted, expected,
        "issue 331: poppler must recover the exact source word sequence"
    );
}
