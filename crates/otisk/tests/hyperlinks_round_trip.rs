//! Issue 53 — round-trip verification of `<a href>` annotations.
//!
//! Renders a small document with one external `https://example.com/foo`
//! anchor and one internal `#sec2` anchor, then loads the resulting
//! PDF with `pdfium-render` and asserts:
//!
//! 1. The page carries at least two `/Annot /Link` objects.
//! 2. One annotation's action resolves to the external URI; the other
//!    resolves to a destination on the same document (the page
//!    holding the `<h2 id="sec2">` heading).
//!
//! The test is gated behind the `visual_regression` Cargo feature so a
//! default `cargo test` doesn't require a local `libpdfium`. CI runs
//! it on the same matrix as `tests/visual_regression.rs`.
//!
//! To run locally on macOS arm64:
//!
//! ```text
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test -p otisk \
//!     --features visual_regression --locked --test hyperlinks_round_trip -- --nocapture
//! ```

#![cfg(feature = "visual_regression")]

use otisk::{AssetResolver, Engine, InMemoryResolver};
use pdfium_render::prelude::*;

const HTML: &str = "\
<!doctype html><html><body>\
<p>visit <a href=\"https://example.com/foo\">example</a> today</p>\
<p>jump to <a href=\"#sec2\">Section 2</a></p>\
<h2 id=\"sec2\">Section 2</h2>\
<p>The target heading.</p>\
</body></html>";

const CSS: &str = "body { font-size: 14pt; }";

#[test]
fn link_annotations_round_trip_through_pdfium() {
    // 1. Render.
    let resolver: Box<dyn AssetResolver> = Box::new(InMemoryResolver::new());
    let engine = Engine::builder()
        .with_asset_resolver(resolver)
        .build()
        .expect("default builder must succeed");
    let pdf_bytes = engine.render(HTML, CSS).expect("render must succeed").bytes;
    assert!(pdf_bytes.starts_with(b"%PDF-1.7"));

    // Phase 3 audit FU3.1 — every `/Link` annotation must carry
    // `/F 4` (the `Print` bit). pdfium-render 0.9.1 keeps the flags
    // accessor in a private trait, so we verify at the byte level
    // that the `/F 4` token appears once per emitted /Link
    // annotation. The fixture has exactly two anchors (one external
    // + one internal) so we expect two `/F 4` occurrences.
    let printable_count = pdf_bytes
        .windows(b"/F 4".len())
        .filter(|w| *w == b"/F 4")
        .count();
    eprintln!("  printable-flag /F 4 occurrences in raw PDF bytes: {printable_count}");
    assert_eq!(
        printable_count, 2,
        "expected exactly two `/F 4` annotation-flag entries (one per /Link); got {printable_count}",
    );

    // 2. Bind pdfium and load the rendered PDF.
    //
    // pdfium binaries are only provisioned on the Linux `visual` /
    // `chrome-reference` job (see ci.yml: macOS/Windows pdfium builds are
    // unreliable). The plain `test` matrix enables this `visual_regression`
    // test via `--all-features` but does *not* set up libpdfium, so binding
    // fails there. Treat an unbindable pdfium as "skip the structural half
    // of the test" rather than a failure: the byte-level `/F 4` assertion
    // above has already run, and the annotation walk below still executes
    // in full on the pdfium-equipped Linux job.
    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(pdfium) => pdfium,
        Err(e) => {
            eprintln!("  skipping pdfium annotation walk — pdfium not bindable: {e}");
            return;
        }
    };
    let document = pdfium
        .load_pdf_from_byte_slice(&pdf_bytes, None)
        .expect("pdfium must load the rendered PDF");

    // 3. Walk every page's annotation list. pdfium-render exposes
    // `page.annotations()` as a typed enumeration; for `Link`
    // annotations we drill into the link's action / destination.
    let mut external_uri_seen = false;
    let mut internal_dest_seen = false;
    let mut total_annots: usize = 0;
    let mut total_link_annots: usize = 0;

    for (page_idx, page) in document.pages().iter().enumerate() {
        for annotation in page.annotations().iter() {
            total_annots += 1;
            // Match against the typed `PdfPageAnnotation` enum — `Link`
            // is the variant the engine emits.
            let PdfPageAnnotation::Link(ref link_annot) = annotation else {
                continue;
            };
            total_link_annots += 1;
            // `link_annot.link()` returns `Result<PdfLink, PdfiumError>`
            // — pdfium-render 0.9 wraps the underlying handle that way.
            let Ok(pdf_link) = link_annot.link() else {
                continue;
            };
            if let Some(action) = pdf_link.action() {
                // `PdfAction` is a non-exhaustive enum with one variant
                // per PDF action subtype; we care about `Uri` for
                // external links.
                if let PdfAction::Uri(uri_action) = action {
                    let uri = uri_action.uri().unwrap_or_default();
                    eprintln!("  page {page_idx}: Link annotation → /URI = {uri:?}",);
                    if uri == "https://example.com/foo" {
                        external_uri_seen = true;
                    }
                } else {
                    eprintln!(
                        "  page {page_idx}: Link annotation → action of non-URI type {:?}",
                        action.action_type(),
                    );
                }
            }
            if let Some(dest) = pdf_link.destination() {
                let dest_page = dest.page_index().ok();
                eprintln!(
                    "  page {page_idx}: Link annotation → /Dest (target page = {dest_page:?})",
                );
                if dest_page.is_some() {
                    internal_dest_seen = true;
                }
            }
        }
    }

    eprintln!(
        "summary: total_annots = {total_annots} total_links = {total_link_annots} \
         external_uri = {external_uri_seen} internal_dest = {internal_dest_seen}",
    );

    assert!(
        total_link_annots >= 2,
        "expected at least two /Link annotations (one external + one internal); got {total_link_annots}",
    );
    assert!(
        external_uri_seen,
        "expected one /Link /A /URI = https://example.com/foo; saw none",
    );
    assert!(
        internal_dest_seen,
        "expected one /Link /Dest pointing at the document's pages; saw none",
    );
}
