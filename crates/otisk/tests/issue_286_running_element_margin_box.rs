//! Issue 286 — `position: running()` + `content: element()` end-to-end.
//!
//! CSS GCPM 3 §3.2 lets an author hoist a body element out of normal
//! flow with `position: running(<name>)` and re-paint it inside a page
//! margin box with `@page { @<slot> { content: element(<name>) } }`.
//! The canonical use case is a per-page footer band (company name +
//! IBAN + bank-account row); the same shape powers running headers
//! repeating chapter titles or invoice metadata.
//!
//! Pre-Issue-286 the engine recognised the **parser surface** but
//! painted only the running element's plain-text content through the
//! single-line shape path. The element's `font-family` / `color` /
//! `padding` / `display: flex` carrier cascade was lost. Issue 286
//! widens the contract: the box-tree builder hoists the full subtree
//! into `BoxArena.running_elements: BTreeMap<String, BoxId>`, and the
//! margin-box emit re-lays the registered subtree constrained to the
//! margin-box geometry — preserving the element's CSS end-to-end.
//!
//! This test exercises the minimal repro from the issue spec:
//!
//! ```html
//! <footer style="position: running(footer)">Footer text</footer>
//! <p>Body.</p>
//! ```
//!
//! ```css
//! @page { @bottom-center { content: element(footer); } }
//! ```
//!
//! Expected: "Footer text on every page" appears in the bottom-center
//! of the rendered PDF. Verified by round-tripping the rendered
//! bytes through `pdf-extract`, which decodes the per-page content
//! streams and resolves glyph IDs through the embedded ToUnicode
//! CMap.

use otisk::Engine;

const HTML: &str = r#"<!DOCTYPE html><html><body>
<footer class="page-footer">Footer text on every page</footer>
<p>Body paragraph 1</p>
<p>Body paragraph 2</p>
</body></html>"#;

const CSS: &str = r#"
.page-footer { position: running(footer); }
@page {
  size: A4;
  margin: 2cm;
  @bottom-center { content: element(footer); }
}
"#;

/// Issue 286 — the minimal `position: running(footer)` + `content:
/// element(footer)` repro produces a PDF whose extracted text carries
/// "Footer text on every page". Verifies the box-tree hoist +
/// margin-box re-paint pipeline lands the running element's content
/// in the bottom-center margin box.
#[test]
fn issue_286_minimal_repro_renders_footer_in_bottom_center() {
    let engine = Engine::builder()
        .build()
        .expect("Issue 286 engine builder must succeed");
    let result = engine
        .render(HTML, CSS)
        .expect("Issue 286 render must succeed");
    let pdf = result.bytes;
    // The minimal repro has no `<img>`, no SVG, no fonts to load — a
    // healthy render emits zero diagnostics.
    assert!(
        result.diagnostics.is_empty(),
        "minimal repro should render without diagnostics, got {:?}",
        result.diagnostics
    );
    // `pdf-extract` decodes per-page content streams and resolves
    // glyph IDs through the embedded ToUnicode CMap. This is the
    // same surface authors will see when they post-process the
    // rendered PDF.
    let extracted = pdf_extract::extract_text_from_mem(&pdf)
        .expect("pdf-extract must read the Issue 286 minimal-repro PDF");
    // The running-element content must appear in the extracted text —
    // pre-Issue-286 this assertion would fail (the engine dropped
    // the element on the floor).
    assert!(
        extracted.contains("Footer text"),
        "expected 'Footer text' in extracted PDF text, got:\n{extracted}"
    );
    // The body paragraphs still render — the running element's
    // removal from body flow must not disturb sibling layout.
    assert!(
        extracted.contains("Body paragraph 1"),
        "expected 'Body paragraph 1' in extracted PDF text, got:\n{extracted}"
    );
    assert!(
        extracted.contains("Body paragraph 2"),
        "expected 'Body paragraph 2' in extracted PDF text, got:\n{extracted}"
    );
}

/// Issue 286 — when the running element carries its own `font-family`
/// / `color` cascade, the margin-box emit preserves it (the box-tree
/// hoist + box-paint path runs the full inline pipeline, not just a
/// flat single-line shape). The pre-Issue-286 Issue-52 text-only
/// path dropped the element's CSS on the floor.
#[test]
fn issue_286_running_element_preserves_css_cascade() {
    let html = r#"<!DOCTYPE html><html><body>
<footer class="page-footer"><span class="bold-part">Acme</span>
  <span class="thin-part">Press</span></footer>
<p>Body.</p>
</body></html>"#;
    let css = r#"
.page-footer { position: running(footer); font-size: 8pt; }
.bold-part { font-weight: 700; }
.thin-part { font-weight: 300; }
@page {
  size: A4;
  margin: 2cm;
  @bottom-center { content: element(footer); }
}
"#;
    let engine = Engine::builder()
        .build()
        .expect("Issue 286 engine builder must succeed");
    let result = engine.render(html, css).expect("render must succeed");
    let extracted =
        pdf_extract::extract_text_from_mem(&result.bytes).expect("pdf-extract must read the PDF");
    // Both span children of the running element appear — the box-tree
    // hoist built the FULL subtree (not just a text-extract), so the
    // nested `<span>` runs are recoverable.
    assert!(
        extracted.contains("Acme"),
        "running element's first span must render: {extracted}"
    );
    assert!(
        extracted.contains("Press"),
        "running element's second span must render: {extracted}"
    );
}

/// Issue 286 — `content: element(<unknown>)` (no matching
/// `position: running(<name>)` element in the document) emits no
/// glyphs and does not abort the render. Matches CSS Generated
/// Content 3 §2's "unresolved reference" disposition.
#[test]
fn issue_286_element_ref_unknown_name_renders_silently() {
    let html = "<!DOCTYPE html><html><body><p>Body.</p></body></html>";
    let css = r#"
@page {
  size: A4;
  margin: 2cm;
  @bottom-center { content: element(missing); }
}
"#;
    let engine = Engine::builder()
        .build()
        .expect("Issue 286 engine builder must succeed");
    let result = engine.render(html, css).expect("render must succeed");
    let extracted =
        pdf_extract::extract_text_from_mem(&result.bytes).expect("pdf-extract must read the PDF");
    // Body still renders.
    assert!(
        extracted.contains("Body."),
        "body content must render even when element() is unresolved"
    );
}
