//! Issue 54 — round-trip verification of the PDF outline tree.
//!
//! Renders a small document with three `<h1>` + five `<h2>`
//! headings, then loads the resulting PDF with `pdfium-render` and
//! asserts that the outline tree carries:
//!
//! 1. Exactly **3** top-level entries (one per `<h1>`).
//! 2. Exactly **5** second-level entries (one per `<h2>`), split
//!    across the three top-level parents per the source order.
//! 3. The `no-bookmark` opt-out: an additional `<h1
//!    class="no-bookmark">` would NOT appear in the tree. We assert
//!    this side-by-side with the positive case so a future
//!    regression that drops the opt-out is caught.
//!
//! The test is gated behind the `visual_regression` Cargo feature
//! so a default `cargo test` doesn't require a local `libpdfium`.
//! CI runs it on the same matrix as `tests/visual_regression.rs`.
//!
//! To run locally on macOS arm64:
//!
//! ```text
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test -p otisk \
//!     --features visual_regression --locked --test outline_round_trip -- --nocapture
//! ```

#![cfg(feature = "visual_regression")]

use otisk::{AssetResolver, Engine, InMemoryResolver};
use pdfium_render::prelude::*;

/// Three `<h1>` ("One", "Two", "Three") + five `<h2>` mixed in
/// per the spec — 1.1 / 1.2 under "One", 2.1 under "Two",
/// 3.1 / 3.2 under "Three" — plus one opt-out `<h1>` with
/// `class="no-bookmark"`.
const HTML: &str = "\
<!doctype html><html><body>\
<h1>One</h1>\
<h2>1.1</h2>\
<h2>1.2</h2>\
<h1>Two</h1>\
<h2>2.1</h2>\
<h1>Three</h1>\
<h2>3.1</h2>\
<h2>3.2</h2>\
<h1 class=\"no-bookmark\">Hidden</h1>\
</body></html>";

const CSS: &str = "body { font-size: 14pt; }";

#[test]
fn outline_tree_round_trip_through_pdfium() {
    // 1. Render.
    let resolver: Box<dyn AssetResolver> = Box::new(InMemoryResolver::new());
    let engine = Engine::builder()
        .with_asset_resolver(resolver)
        .build()
        .expect("default builder must succeed");
    let pdf_bytes = engine.render(HTML, CSS).expect("render must succeed").bytes;
    assert!(pdf_bytes.starts_with(b"%PDF-1.7"));

    // 2. Bind pdfium and load the rendered PDF.
    //
    // libpdfium is only provisioned on the Linux visual/chrome-reference
    // job; the plain `test` matrix compiles this `visual_regression` test
    // via `--all-features` without setting pdfium up. Treat an unbindable
    // pdfium as a skip of the bookmark-tree walk rather than a failure —
    // the `%PDF-1.7` header assertion above has already run, and the walk
    // still executes in full on the pdfium-equipped Linux job.
    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(pdfium) => pdfium,
        Err(e) => {
            eprintln!("  skipping pdfium bookmark walk — pdfium not bindable: {e}");
            return;
        }
    };
    let document = pdfium
        .load_pdf_from_byte_slice(&pdf_bytes, None)
        .expect("pdfium must load the rendered PDF");

    // 3. Walk the bookmark tree. Pdfium-render's `bookmarks().root()`
    // returns the first direct child of the catalog's `/Outlines`
    // dictionary (i.e. the first top-level outline item), NOT the
    // dictionary itself. We walk the next_sibling chain off `root()`
    // to collect every top-level entry.
    let bookmarks = document.bookmarks();
    let first_top = bookmarks
        .root()
        .expect("PDF must carry an `/Outlines` root dictionary with at least one entry");

    // 3a. Collect every top-level entry by walking
    // `next_sibling()`.
    let mut top_chain: Vec<PdfBookmark<'_>> = vec![first_top];
    while let Some(next) = top_chain.last().and_then(PdfBookmark::next_sibling) {
        top_chain.push(next);
    }
    let top_titles: Vec<String> = top_chain.iter().filter_map(|b| b.title()).collect();
    eprintln!("outline_round_trip: top-level titles = {top_titles:?}");
    assert_eq!(
        top_titles,
        vec!["One".to_string(), "Two".to_string(), "Three".to_string()],
        "expected 3 top-level entries for the 3 `<h1>` (with `no-bookmark` opted out)",
    );

    // 3b. Second-level entries: collect all `<h2>` titles by
    // walking each top-level entry's direct children.
    let mut second_level: Vec<(String, Vec<String>)> = Vec::new();
    for top in &top_chain {
        let parent_title = top.title().unwrap_or_default();
        let children: Vec<String> = top
            .iter_direct_children()
            .filter_map(|b| b.title())
            .collect();
        second_level.push((parent_title, children));
    }
    eprintln!("outline_round_trip: second-level by parent = {second_level:?}");
    assert_eq!(second_level.len(), 3, "expected 3 top-level parents");
    assert_eq!(
        second_level[0].1,
        vec!["1.1".to_string(), "1.2".to_string()],
    );
    assert_eq!(second_level[1].1, vec!["2.1".to_string()]);
    assert_eq!(
        second_level[2].1,
        vec!["3.1".to_string(), "3.2".to_string()],
    );

    let total_second: usize = second_level.iter().map(|(_, v)| v.len()).sum();
    assert_eq!(total_second, 5, "expected exactly 5 `<h2>` entries");

    // 3c. The opt-out is honoured: `Hidden` must not appear
    // anywhere in the tree.
    let mut all_titles: Vec<String> = Vec::new();
    fn walk(b: &PdfBookmark<'_>, out: &mut Vec<String>) {
        if let Some(t) = b.title() {
            out.push(t);
        }
        for child in b.iter_direct_children() {
            walk(&child, out);
        }
    }
    for top in &top_chain {
        walk(top, &mut all_titles);
    }
    eprintln!("outline_round_trip: all titles in tree = {all_titles:?}");
    assert!(
        !all_titles.iter().any(|t| t == "Hidden"),
        "`no-bookmark` opt-out failed; tree contains `Hidden`: {all_titles:?}",
    );

    // 4. Summary line for the verifier to grep for.
    eprintln!(
        "summary: outline_round_trip top_level = {} second_level = {} total = {} opt_out_honoured = {}",
        top_titles.len(),
        total_second,
        all_titles.len(),
        !all_titles.iter().any(|t| t == "Hidden"),
    );
}
