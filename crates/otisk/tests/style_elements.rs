//! A render reads the document's `<style>` elements, then the `css`
//! argument. Checked on the raster preview, which shares the cascade with
//! the PDF path: each case paints a block and samples its colour.
//!
//! `<link rel="stylesheet">` is not fetched and raises `W0040`.

#![cfg(feature = "raster-preview")]

use otisk::asset::InMemoryResolver;
use otisk::diag::DiagCode;
use otisk::{Engine, RasterPreview};

const BASE: &str = "@page { size: 100pt 100pt; margin: 0 } body { margin: 0 }";

fn render(engine: &Engine, html: &str, css: &str) -> RasterPreview {
    engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 1.0, u64::MAX)
        .expect("render succeeds")
}

/// RGB of the pixel at (10, 10), inside the 100pt test block.
fn sample(preview: &RasterPreview) -> [u8; 3] {
    let page = &preview.page;
    let i = ((10 * page.width_px + 10) * 4) as usize;
    [page.rgba[i], page.rgba[i + 1], page.rgba[i + 2]]
}

fn is_red(rgb: [u8; 3]) -> bool {
    rgb[0] > 200 && rgb[1] < 60 && rgb[2] < 60
}

fn is_blue(rgb: [u8; 3]) -> bool {
    rgb[0] < 60 && rgb[1] < 60 && rgb[2] > 200
}

fn is_white(rgb: [u8; 3]) -> bool {
    rgb.iter().all(|c| *c > 240)
}

fn block(style: &str) -> String {
    format!(r#"<html><head>{style}</head><body><div id="b" class="b"></div></body></html>"#)
}

fn engine() -> Engine {
    Engine::builder().build().expect("engine builds")
}

#[test]
fn a_style_element_applies() {
    let html = block("<style>.b { height: 50pt; background: #ff0000 }</style>");
    assert!(is_red(sample(&render(&engine(), &html, BASE))));
}

#[test]
fn the_css_argument_wins_a_tie_with_a_style_element() {
    let html = block("<style>.b { height: 50pt; background: #ff0000 }</style>");
    let css = format!("{BASE} .b {{ background: #0000ff }}");
    assert!(is_blue(sample(&render(&engine(), &html, &css))));
}

#[test]
fn specificity_still_beats_order() {
    // The `<style>` rule is more specific than the argument's, so it wins
    // although the argument comes later.
    let html = block("<style>#b { height: 50pt; background: #ff0000 }</style>");
    let css = format!("{BASE} .b {{ background: #0000ff }}");
    assert!(is_red(sample(&render(&engine(), &html, &css))));
}

#[test]
fn style_elements_apply_in_document_order() {
    let html = block(
        "<style>.b { height: 50pt; background: #0000ff }</style>\
         <style>.b { background: #ff0000 }</style>",
    );
    assert!(is_red(sample(&render(&engine(), &html, BASE))));
}

#[test]
fn the_media_attribute_is_honoured() {
    let print = block(r#"<style media="print">.b { height: 50pt; background: #ff0000 }</style>"#);
    assert!(is_red(sample(&render(&engine(), &print, BASE))));
    let screen = block(r#"<style media="screen">.b { height: 50pt; background: #ff0000 }</style>"#);
    assert!(is_white(sample(&render(&engine(), &screen, BASE))));
}

#[test]
fn a_style_element_of_another_type_is_skipped() {
    let html =
        block(r#"<style type="text/plain">.b { height: 50pt; background: #ff0000 }</style>"#);
    assert!(is_white(sample(&render(&engine(), &html, BASE))));
}

#[test]
fn a_style_element_inside_svg_stays_with_the_svg() {
    let html = r#"<html><body><div class="b"></div>
        <svg width="10" height="10"><style>.b { height: 50pt; background: #ff0000 }</style></svg>
        </body></html>"#;
    assert!(is_white(sample(&render(&engine(), html, BASE))));
}

#[test]
fn import_inside_a_style_element_goes_through_the_resolver() {
    let mut resolver = InMemoryResolver::new();
    resolver.add(
        "theme.css",
        b".b { height: 50pt; background: #ff0000 }".to_vec(),
    );
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    let html = block(r#"<style>@import url("theme.css");</style>"#);
    assert!(is_red(sample(&render(&engine, &html, BASE))));
}

#[test]
fn custom_properties_cross_between_style_and_the_argument() {
    let html = block("<style>:root { --brand: #ff0000 }</style>");
    let css = format!("{BASE} .b {{ height: 50pt; background: var(--brand) }}");
    assert!(is_red(sample(&render(&engine(), &html, &css))));
}

#[test]
fn a_stylesheet_link_is_not_loaded_and_says_so() {
    let mut resolver = InMemoryResolver::new();
    resolver.add(
        "linked.css",
        b".b { height: 50pt; background: #ff0000 }".to_vec(),
    );
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    let html = block(r#"<link rel="stylesheet" href="linked.css">"#);
    let preview = render(&engine, &html, BASE);
    assert!(is_white(sample(&preview)), "a linked sheet must not apply");
    let warnings: Vec<_> = preview
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::StylesheetLinkIgnored)
        .collect();
    assert_eq!(warnings.len(), 1, "one W0040 per stylesheet link");
    assert!(
        warnings[0].message.contains("linked.css"),
        "{}",
        warnings[0].message
    );
}

#[test]
fn other_links_raise_nothing() {
    let html = block(r#"<link rel="icon" href="favicon.png"><link rel="preload" href="x.css">"#);
    let preview = render(&engine(), &html, BASE);
    assert!(!preview
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::StylesheetLinkIgnored));
}

#[test]
fn a_style_element_in_the_body_does_not_print_its_text() {
    // Without the UA `display: none` the element's CSS text is laid out
    // as a line of page text, which would push the block below it off the
    // top edge.
    let html = r#"<html><body><style>.b { height: 50pt; background: #ff0000 }</style>
        <div class="b"></div></body></html>"#;
    assert!(is_red(sample(&render(&engine(), html, BASE))));
}

#[test]
fn a_comment_in_the_media_attribute_cannot_swallow_the_css_argument() {
    let html = block(r#"<style media="print /*">.b { height: 50pt }</style>"#);
    let css = format!("{BASE} .b {{ height: 50pt; background: #ff0000 }}");
    assert!(is_red(sample(&render(&engine(), &html, &css))));
}

#[test]
fn custom_properties_of_a_screen_only_block_do_not_leak_into_print() {
    let html = block(
        r#"<style>:root { --ink: #ff0000 }</style>
           <style media="screen">:root { --ink: #0000ff }</style>"#,
    );
    let css = format!("{BASE} .b {{ height: 50pt; background: var(--ink) }}");
    assert!(is_red(sample(&render(&engine(), &html, &css))));
}

#[test]
fn a_file_imported_by_a_style_element_and_by_css_is_included_once() {
    // Both import base.css. It is included once per render, at its first
    // position (the `<style>` block), so the block's own rule after the
    // import still overrides it.
    let mut resolver = InMemoryResolver::new();
    resolver.add(
        "base.css",
        b".b { height: 50pt; background: #0000ff }".to_vec(),
    );
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    let html = block(r#"<style>@import "base.css"; .b { background: #ff0000 }</style>"#);
    let css = format!("@import \"base.css\"; {BASE}");
    assert!(is_red(sample(&render(&engine, &html, &css))));
}

#[test]
fn many_sheets_importing_one_file_parse_it_once() {
    // A document cannot multiply the parse work of one large imported file
    // by repeating `<style>@import</style>`.
    use otisk::style::css::parse::parse_stylesheets_with_resolver;
    let mut resolver = InMemoryResolver::new();
    resolver.add("big.css", b".a { color: red } .b { color: blue }".to_vec());
    let sheets = vec![r#"@import "big.css";"#; 1000];
    let sheet = parse_stylesheets_with_resolver(&sheets, Some(&resolver));
    assert_eq!(sheet.rules.len(), 2);
}

#[test]
fn an_author_display_rule_cannot_print_a_style_element() {
    let html = r#"<html><body><style>.b { height: 50pt; background: #ff0000 }</style>
        <div class="b"></div></body></html>"#;
    let css = format!("{BASE} body > * {{ display: block }}");
    assert!(is_red(sample(&render(&engine(), html, &css))));
}

#[test]
fn links_a_browser_would_not_print_raise_nothing() {
    let html = block(
        r#"<link rel="stylesheet" href="screen.css" media="screen">
           <link rel="stylesheet" href="off.css" disabled>"#,
    );
    let preview = render(&engine(), &html, BASE);
    assert!(!preview
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::StylesheetLinkIgnored));
}

#[test]
fn an_alternate_stylesheet_raises_nothing_and_the_notice_is_info() {
    let alternate =
        block(r#"<link rel="alternate stylesheet" href="hc.css" title="High contrast">"#);
    let preview = render(&engine(), &alternate, BASE);
    assert!(!preview
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::StylesheetLinkIgnored));
    let linked = block(r#"<link rel="stylesheet" href="a.css">"#);
    let preview = render(&engine(), &linked, BASE);
    let notice = preview
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::StylesheetLinkIgnored)
        .expect("W0040");
    assert_eq!(
        notice.severity,
        otisk::diag::Severity::Info,
        "must not fail --strict"
    );
}

#[test]
fn an_unbalanced_media_attribute_cannot_swallow_the_css_argument() {
    let html = block(r#"<style media="print and (">.b { height: 50pt }</style>"#);
    let css = format!("{BASE} .b {{ height: 50pt; background: #ff0000 }}");
    assert!(is_red(sample(&render(&engine(), &html, &css))));
}

#[test]
fn author_css_cannot_import_a_style_element_by_url() {
    // A `<style>` block is a sheet of its own, not a URL. Nothing serves
    // a made-up scheme, so the screen-only block stays out of print.
    let html = block(r#"<style media="screen">.b { height: 50pt; background: #ff0000 }</style>"#);
    for url in ["otisk-style-element:0", "otisk-style-element:1"] {
        let css = format!("@import url(\"{url}\"); {BASE}");
        assert!(is_white(sample(&render(&engine(), &html, &css))), "{url}");
    }
}

#[test]
fn an_import_reached_twice_is_parsed_once() {
    // Each file imports the next one twice. A sheet already imported in
    // this sheet's tree is not parsed again, so 16 files give 16 rules,
    // not 2^16 - 1, and a document cannot make the parser do
    // exponential work.
    use otisk::style::css::parse::parse_stylesheets_with_resolver;
    let mut resolver = InMemoryResolver::new();
    for i in 0..16 {
        let next = format!("@import \"f{}.css\"; @import \"f{}.css\";", i + 1, i + 1);
        resolver.add(
            format!("f{i}.css"),
            format!(
                "{} .r{i} {{ color: red }}",
                if i < 15 { next.as_str() } else { "" }
            )
            .into_bytes(),
        );
    }
    let sheet = parse_stylesheets_with_resolver(&[r#"@import "f0.css";"#, ""], Some(&resolver));
    assert_eq!(sheet.rules.len(), 16);
}

#[test]
fn a_link_without_an_href_raises_nothing() {
    let html = block(r#"<link rel="stylesheet"><link rel="stylesheet" href=" ">"#);
    let preview = render(&engine(), &html, BASE);
    assert!(!preview
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::StylesheetLinkIgnored));
}

#[test]
fn stylesheet_link_notices_are_capped_and_stay_info() {
    let links: String = (0..60)
        .map(|i| format!(r#"<link rel="stylesheet" href="s{i}.css">"#))
        .collect();
    let preview = render(&engine(), &block(&links), BASE);
    let notices = preview
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::StylesheetLinkIgnored)
        .count();
    assert_eq!(notices, otisk::diag::PER_CODE_DIAGNOSTIC_CAP);
    let summary = preview
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::ResourceLimitExceeded)
        .expect("one summary past the cap");
    assert_eq!(
        summary.severity,
        otisk::diag::Severity::Info,
        "must not fail --strict"
    );
}
