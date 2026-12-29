//! Issue 330 — hyphenated line breaks must be searchable: the engine
//! wraps every *synthesized* break hyphen (K-P dictionary breaks,
//! Issue 45, and honoured author U+00AD soft hyphens, Issue 319) in a
//! `/Span << /ActualText <FEFF00AD> >> BDC … EMC` marked-content span
//! (PDF 32000-1 §14.9.4). ActualText-honouring extractors (Acrobat,
//! macOS Preview, poppler `pdftotext`) replace the visible `-` with
//! U+00AD SOFT HYPHEN, which search / copy-paste treats as a join —
//! the broken word re-forms.
//!
//! Why this is an integration test and not a re-enabled extraction
//! oracle: the CI oracle (`visual_regression.rs`) extracts via the
//! `pdf-extract` crate, which parses `BDC` only to push it onto a
//! marked-content stack — it never reads the `/ActualText` property
//! (verified against pdf-extract 0.9.0 `src/lib.rs`). The
//! `hyphenated_paragraph` fixture therefore keeps its oracle opt-out,
//! and this file pins the behaviour directly:
//!
//! 1. content-stream level — exactly one `/ActualText <FEFF00AD>` span
//!    per break hyphen, author-typed hyphens NOT wrapped (control);
//! 2. extraction level — `pdftotext` (poppler) re-joins the
//!    hyphenated words; degrade-to-skip when poppler is not installed,
//!    per the CI policy for external tools.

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

/// Render the `hyphenated_paragraph` visual fixture — `lang="en-us"`,
/// `hyphens: auto`, a 200pt column and three compound words wide
/// enough that K-P must break them mid-word.
fn render_hyphenated_fixture() -> Vec<u8> {
    let html = read(&fixture("hyphenated_paragraph.html"));
    let css = read(&fixture("hyphenated_paragraph.css"));
    render(&html, &css)
}

/// Count non-overlapping occurrences of `needle` in `pdf` with its
/// streams inflated, so content-stream operators are counted too.
fn count_occurrences(pdf: &[u8], needle: &[u8]) -> usize {
    assert!(!needle.is_empty());
    let haystack = pdf_streams::inflate_streams(pdf);
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

/// The full serialized span opener: tag, inline property dict with the
/// UTF-16BE soft hyphen, and the `BDC` operator. `pdf-writer` emits
/// this exact multi-line shape deterministically (hex string — no
/// escaping ambiguity):
///
/// ```text
/// /Span <<
///   /ActualText <FEFF00AD>
/// >> BDC
/// ```
const SPAN_OPENER: &[u8] = b"/Span <<\n  /ActualText <FEFF00AD>\n>> BDC\n";

// -----------------------------------------------------------------------------
// 1. Content-stream level
// -----------------------------------------------------------------------------

/// Acceptance — a render with forced hyphenated breaks carries exactly
/// one `/Span << /ActualText <FEFF00AD> >> BDC … EMC` per break
/// hyphen: span-opener, `BDC` and `EMC` counts all agree and are ≥ 1.
#[test]
fn hyphenated_render_wraps_each_break_hyphen_in_actualtext_span() {
    let pdf = render_hyphenated_fixture();

    let spans = count_occurrences(&pdf, SPAN_OPENER);
    assert!(
        spans >= 1,
        "issue 330: the hyphenated_paragraph fixture must produce at \
         least one break hyphen wrapped in {:?}; found none in the PDF",
        String::from_utf8_lossy(SPAN_OPENER),
    );

    // Every BDC in the engine's output is an Issue 330 soft-hyphen
    // span (the engine emits no other marked content), and every BDC
    // has a matching EMC — the q/Q + BT/ET nesting stays balanced.
    let bdc = count_occurrences(&pdf, b">> BDC\n");
    let emc = count_occurrences(&pdf, b"\nEMC\n");
    assert_eq!(
        spans, bdc,
        "issue 330: every BDC must be a soft-hyphen /ActualText span \
         (spans={spans} BDC={bdc})"
    );
    assert_eq!(
        spans, emc,
        "issue 330: every span must close with EMC (spans={spans} EMC={emc})"
    );
}

/// Control — author-typed hyphens (the same `-` U+002D glyph, typed in
/// the source text) are NOT wrapped. A paragraph with literal hyphens
/// and no `hyphens: auto` / no soft hyphens must emit zero marked-
/// content operators — byte-compatible with the pre-Issue-330 stream.
#[test]
fn author_typed_hyphens_are_not_wrapped() {
    let pdf = render(
        r#"<!DOCTYPE html>
<html lang="en-us">
<body>
<p>A well-known state-of-the-art copy-editing workflow.</p>
</body>
</html>"#,
        "body { font-size: 14pt; }",
    );
    assert_eq!(
        count_occurrences(&pdf, b"/ActualText"),
        0,
        "issue 330 control: author-typed hyphens must NOT carry an \
         /ActualText span"
    );
    assert_eq!(
        count_occurrences(&pdf, b">> BDC\n"),
        0,
        "issue 330 control: no marked-content sequence may open for a \
         hyphen-free-break render"
    );
}

/// Issue 319 path — an author U+00AD soft hyphen that *becomes* a
/// line-end hyphen gets the same ActualText treatment as a dictionary
/// break (the line-placement loop emits both through the same tagged
/// hyphen template).
#[test]
fn author_soft_hyphen_break_carries_actualtext_span() {
    // No `lang`, no `hyphens: auto` — the only legal mid-word break is
    // the author's U+00AD inside the long word; the 110pt column makes
    // the unbroken word infeasible so K-P must take it.
    let pdf = render(
        "<!DOCTYPE html>\n<html>\n<body>\n<p>Donaudampf\u{00AD}schifffahrtsgesellschaft</p>\n</body>\n</html>",
        "body { font-size: 14pt; } p { width: 110pt; }",
    );
    let spans = count_occurrences(&pdf, SPAN_OPENER);
    assert!(
        spans >= 1,
        "issue 330: an author U+00AD soft hyphen chosen as the line \
         break must render its hyphen inside an /ActualText span \
         (Issue 319 path); found none"
    );
}

// -----------------------------------------------------------------------------
// 2. Extraction level — pdftotext (poppler), degrade-to-skip
// -----------------------------------------------------------------------------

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

/// Acceptance — a hyphenated long word is found by a `pdftotext`-based
/// search of the joined form. Poppler honours `/ActualText`, so the
/// visible line-end `-` extracts as U+00AD SOFT HYPHEN; a search
/// normalisation that strips soft hyphens (exactly what every search
/// stack does with U+00AD) re-forms the original word. Skips when
/// poppler is not installed.
#[test]
fn pdftotext_search_finds_hyphenated_words_joined() {
    let Some(pdftotext) = pdftotext_binary() else {
        eprintln!(
            "SKIP  pdftotext not found on PATH — install poppler \
             (`brew install poppler` on macOS) to run the Issue 330 \
             extraction acceptance locally."
        );
        return;
    };

    let pdf = render_hyphenated_fixture();
    let dir = std::env::temp_dir().join(format!(
        "otisk-issue-330-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let pdf_path = dir.join("hyphenated_paragraph.pdf");
    let txt_path = dir.join("hyphenated_paragraph.txt");
    std::fs::write(&pdf_path, &pdf).expect("write PDF");

    let status = std::process::Command::new(&pdftotext)
        .arg("-enc")
        .arg("UTF-8")
        .arg(&pdf_path)
        .arg(&txt_path)
        .status()
        .expect("spawn pdftotext");
    assert!(status.success(), "pdftotext failed on the engine PDF");
    let extracted = std::fs::read_to_string(&txt_path).expect("read pdftotext output");
    let _ = std::fs::remove_dir_all(&dir);

    // Search normalisation: U+00AD never participates in matching —
    // strip it (and a line break right after it, which is how the
    // hyphenation point manifests in page-layout extraction order).
    let joined = extracted.replace("\u{00AD}\n", "").replace('\u{00AD}', "");

    for word in [
        "pneumonoultramicroscopicsilicovolcanoconiosis",
        "floccinaucinihilipilification",
    ] {
        assert!(
            joined.contains(word),
            "issue 330: pdftotext + soft-hyphen-stripping search must \
             re-form {word:?}; normalised extraction:\n{joined}"
        );
    }
    // The visible line-end hyphen must NOT extract as a literal `-`
    // glued into the word — that was the pre-Issue-330 failure mode.
    assert!(
        !joined.contains("pneumonoultramicroscopi-"),
        "issue 330: the break hyphen extracted as a literal U+002D — \
         /ActualText was not honoured or not emitted; extraction:\n{joined}"
    );
}
