//! Issue 329 — auto-generated TOC + `target-counter` folios, end-to-end.
//!
//! Renders a controlled multi-page document whose chapters are forced
//! onto known pages, then extracts the PDF text and asserts the
//! auto-generated table of contents shows each chapter's title (pulled
//! once from the heading — no duplication) followed by the resolved
//! folio (the page the chapter landed on).

use otisk::Engine;

/// `break-before: page` on every chapter heading puts the TOC on page 1
/// and chapters on pages 2, 3, 4 — so the resolved folios are a
/// deterministic 2 / 3 / 4 regardless of font metrics.
const HTML: &str = r#"
<body>
  <section otisk-toc-list><h2>Contents</h2></section>
  <h1 otisk-toc>Alpha Chapter Heading</h1>
  <p>Body of the alpha chapter.</p>
  <h1 otisk-toc>Beta Chapter Heading</h1>
  <p>Body of the beta chapter.</p>
  <h1 otisk-toc>Gamma Chapter Heading</h1>
  <p>Body of the gamma chapter.</p>
</body>
"#;

const CSS: &str = "h1 { break-before: page; }";

fn render() -> Vec<u8> {
    Engine::builder()
        .build()
        .expect("engine build")
        .render(HTML, CSS)
        .expect("render")
        .bytes
}

#[test]
fn toc_titles_are_not_duplicated_in_source_but_appear_twice_rendered() {
    let pdf = render();
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("extract text");
    // Each title appears twice: once in the auto-TOC entry, once as the
    // body heading. (The source HTML types each title exactly once.)
    for title in [
        "Alpha Chapter Heading",
        "Beta Chapter Heading",
        "Gamma Chapter Heading",
    ] {
        let n = text.matches(title).count();
        assert_eq!(
            n, 2,
            "{title:?} should appear twice (TOC + heading), got {n}"
        );
    }
}

#[test]
fn folios_resolve_to_the_chapter_landing_pages() {
    let pdf = render();
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("extract text");
    // The TOC entry renders each title immediately followed by the
    // resolved folio. `break-before: page` lands Alpha on page 2, Beta
    // on 3, Gamma on 4 — and the auto-folio matches.
    for (title, folio) in [
        ("Alpha Chapter Heading 2", 2),
        ("Beta Chapter Heading 3", 3),
        ("Gamma Chapter Heading 4", 4),
    ] {
        assert!(
            text.contains(title),
            "TOC entry should read {title:?} (title + resolved folio {folio}); \
             extracted text was:\n{text}",
        );
    }
}
