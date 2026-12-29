//! Issue 340 — `caption-side: bottom` must not drop the caption.
//!
//! Pre-340 the `Bottom` arm of the table caption pre-pass
//! (`otisk-layout/src/table.rs`) returned `None` and nothing
//! downstream ever placed the caption — its content silently vanished
//! from the PDF (data loss). Issue 340 threads the caption placement
//! through `TableLayout` for BOTH `caption-side` values: `bottom`
//! stacks the caption after the row grid and pagination keeps it with
//! the table's final row fragment.
//!
//! These end-to-end pins drive the full `Engine::render` pipeline and
//! verify the acceptance bullet "no content loss in any caption
//! configuration" at the extraction level (`pdf-extract`, the same
//! oracle the visual-regression corpus uses):
//!
//! 1. the committed `table_caption_bottom` fixture extracts the
//!    caption text verbatim (presence check — the data-loss pin);
//! 2. a `caption-side: top` control keeps extracting its caption
//!    (regression pin for the unchanged path);
//! 3. a table fragmented across pages keeps its bottom caption in the
//!    extraction output (pagination does not re-lose the caption);
//! 4. byte determinism for the bottom-caption render.

use std::path::PathBuf;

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

/// Render the committed `table_caption_bottom` visual fixture.
fn render_caption_bottom_fixture() -> Vec<u8> {
    let html = read(&fixture("table_caption_bottom.html"));
    let css = read(&fixture("table_caption_bottom.css"));
    render(&html, &css)
}

// -----------------------------------------------------------------------------
// 1. Bottom caption present in text extraction (the data-loss pin).
// -----------------------------------------------------------------------------

/// The caption phrase of the `table_caption_bottom` fixture must
/// survive into `pdf-extract` output. Pre-340 this fails: the caption
/// was dropped at layout time and ZERO caption glyphs reached the PDF.
#[test]
fn issue_340_bottom_caption_text_present_in_extraction() {
    let pdf = render_caption_bottom_fixture();
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("stated below the grid"),
        "Issue 340: the bottom caption's text must be extractable from the \
         PDF (data loss). Extracted text:\n{normalized}",
    );
    // The grid's own content must be intact too — the caption is
    // ADDED below the rows, not swapped in for them.
    for needle in ["Quarter", "Revenue", "Margin", "Q4", "180"] {
        assert!(
            normalized.contains(needle),
            "table cell text {needle:?} must remain extractable. \
             Extracted text:\n{normalized}",
        );
    }
}

// -----------------------------------------------------------------------------
// 2. Top-caption control — the unchanged path keeps working.
// -----------------------------------------------------------------------------

/// `caption-side: top` regression pin at the extraction level: the
/// caption text keeps extracting after the Issue 340 rework of the
/// caption pre-pass (the top path must be byte-identical pre/post).
#[test]
fn issue_340_top_caption_extraction_regression() {
    let html = "<table>\
                  <caption>Caption above the grid</caption>\
                  <tr><td>alpha</td><td>beta</td></tr>\
                </table>";
    let css = "table { border-spacing: 4pt; } caption { font-weight: bold; }";
    let pdf = render(html, css);
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("Caption above the grid"),
        "top caption must keep extracting. Extracted text:\n{normalized}",
    );
    assert!(
        normalized.contains("alpha") && normalized.contains("beta"),
        "cell text must keep extracting. Extracted text:\n{normalized}",
    );
}

// -----------------------------------------------------------------------------
// 3. Fragmented table — the bottom caption survives pagination.
// -----------------------------------------------------------------------------

/// A table tall enough to fragment across pages keeps its bottom
/// caption: the caption follows the FINAL row fragment (the
/// `compute_row_break_offsets` band rule moves "last row + caption"
/// to a fresh page together) and its text remains extractable.
#[test]
fn issue_340_fragmented_table_keeps_bottom_caption_extractable() {
    // ~288pt rows (12pt x line-height 24) overflow the A4 content
    // strip, forcing a row-boundary break before the final row.
    let html = "<table>\
                  <caption>Caption after the final fragment</caption>\
                  <tr><td>row one</td></tr>\
                  <tr><td>row two</td></tr>\
                  <tr><td>row three</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; caption-side: bottom; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 24.0; }";
    let pdf = render(html, css);
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("Caption after the final fragment"),
        "Issue 340: a fragmented table must not lose its bottom caption. \
         Extracted text:\n{normalized}",
    );
    for needle in ["row one", "row two", "row three"] {
        assert!(
            normalized.contains(needle),
            "row text {needle:?} must remain extractable. \
             Extracted text:\n{normalized}",
        );
    }
}

// -----------------------------------------------------------------------------
// 4. Determinism — byte-equal renders.
// -----------------------------------------------------------------------------

/// Two renders of the bottom-caption fixture must be byte-identical
/// (workspace determinism policy; the caption path adds no
/// non-deterministic state).
#[test]
fn issue_340_bottom_caption_render_is_deterministic() {
    let a = render_caption_bottom_fixture();
    let b = render_caption_bottom_fixture();
    assert_eq!(a, b, "byte-equal input must produce byte-equal PDFs");
}
