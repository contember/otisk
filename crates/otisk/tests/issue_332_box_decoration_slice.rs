//! Issue 332 — `box-decoration-break: slice` at fragmentation
//! (css-break-3 §3.4).
//!
//! Pre-332, a decorated block crossing a page break emitted its FULL-
//! height background rect + border once on the origin page (painting
//! ~300pt past the content area on the probe document) and the
//! continuation page got nothing. The page assembler now slices both
//! per page: one background `RectFragment` per page, one
//! `BorderFragment` per page with the interior break edges suppressed
//! (top edge first-fragment-only, bottom edge last-fragment-only,
//! side rails everywhere), and the PDF emitter strokes the partially-
//! visible rounded fragments as OPEN paths so no border line appears
//! at the page seam.
//!
//! The fragment-level geometry is pinned by unit tests in
//! `otisk-page` (`assemble::issue_332_decoration_slice_tests` + the
//! probe-document pipeline tests in `otisk_page::tests`); this file
//! pins the END-TO-END byte stream: the sliced fixture's distinctive
//! fill / stroke colour operators must appear exactly once per page,
//! and a single-page control must keep the pre-332 single-fragment
//! emit (the slicing path only activates for page-crossing rects).
//!
//! `render` inflates the content streams, so operator bytes are plain
//! bytes in its output and subslice scans find them.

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

/// Render `(html, css)` through the default engine, with every stream
/// inflated (see `support/pdf_streams.rs`).
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    pdf_streams::inflate_streams(&engine.render(html, css).expect("render must succeed").bytes)
}

/// Count non-overlapping occurrences of `needle` in `haystack`.
fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    assert!(!needle.is_empty());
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

/// The fixture card's `background-color: rgb(225, 235, 252)` as the
/// emitted non-stroking colour operator.
const CARD_FILL_OP: &[u8] = b"0.88235295 0.92156863 0.9882353 rg";
/// The fixture card's `border: 3pt solid rgb(31, 71, 136)` as the
/// emitted stroking colour operator.
const CARD_STROKE_OP: &[u8] = b"0.12156863 0.2784314 0.53333336 RG";

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

/// The `box_decoration_slice` fixture (1000pt bordered + filled +
/// rounded block on default A4) must produce TWO pages, and both the
/// background fill and the border stroke must be emitted once per
/// page — pre-332 each appeared exactly once in the whole document
/// (full-height, origin page only) and the continuation page carried
/// neither.
#[test]
fn issue_332_sliced_block_decorates_both_pages() {
    let html = read(&fixture("box_decoration_slice.html"));
    let css = read(&fixture("box_decoration_slice.css"));
    let bytes = render(&html, &css);

    // Two `/Type /Page` leaves + one `/Type /Pages` tree node.
    let page_objects = count_occurrences(&bytes, b"/Type /Page");
    assert_eq!(
        page_objects, 3,
        "fixture must paginate to exactly 2 pages (2 /Page + 1 /Pages), \
         found {page_objects} `/Type /Page` markers"
    );

    let fills = count_occurrences(&bytes, CARD_FILL_OP);
    assert_eq!(
        fills, 2,
        "background must be sliced into one fill per page, got {fills}"
    );
    let strokes = count_occurrences(&bytes, CARD_STROKE_OP);
    assert_eq!(
        strokes, 2,
        "border must be sliced into one fragment per page, got {strokes}"
    );
}

/// Control — the same card at a single-page height keeps the pre-332
/// single-fragment emit: exactly one fill + one stroke. The slicing
/// path must only activate for page-crossing rects (this is the
/// byte-identity guarantee for every existing single-page fixture).
#[test]
fn issue_332_single_page_block_keeps_single_fragment_emit() {
    let html = read(&fixture("box_decoration_slice.html"));
    let css = read(&fixture("box_decoration_slice.css"));
    // Shrink the card so it fits page 1 comfortably.
    let css = css.replace("height: 1000pt;", "height: 300pt;");
    assert!(css.contains("height: 300pt;"), "control rewrite must apply");
    let bytes = render(&html, &css);

    let page_objects = count_occurrences(&bytes, b"/Type /Page");
    assert_eq!(
        page_objects, 2,
        "control must fit on one page (1 /Page + 1 /Pages), \
         found {page_objects} `/Type /Page` markers"
    );
    assert_eq!(
        count_occurrences(&bytes, CARD_FILL_OP),
        1,
        "single-page card must emit exactly one background fill"
    );
    assert_eq!(
        count_occurrences(&bytes, CARD_STROKE_OP),
        1,
        "single-page card must emit exactly one border fragment"
    );
}
