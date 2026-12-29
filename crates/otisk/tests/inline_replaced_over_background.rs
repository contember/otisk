//! An inline replaced element (`<svg>`, `<img>`) paints over the
//! background of the inline-level box it sits in (CSS 2.1 Appendix E:
//! the background and border of an inline box come before its content).
//!
//! The checks read the order of operators in the page content stream:
//! the background's fill colour has to come before the `Do` that paints
//! the replaced element.

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG; CSS sizes the box, all it has to do is decode.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

const SVG: &str = r##"<svg width="20" height="20" viewBox="0 0 20 20"><rect width="20" height="20" fill="#ff0000"/></svg>"##;

/// The only pure blue on the page is the background under test.
const CSS: &str = "@page { size: 200pt 100pt; margin: 0 } \
    body { margin: 0; font-size: 10pt } \
    img { width: 20pt; height: 20pt } \
    .block { display: inline-block; background: #0000ff; padding: 4pt } \
    .span { background: #0000ff }";

/// The decompressed `/FlateDecode` streams of `pdf` other than images.
fn inflated_streams(pdf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while let Some(rel) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") {
        let at = cursor + rel;
        let dict_start = (0..at)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict = String::from_utf8_lossy(&pdf[dict_start..at]).into_owned();
        let start = at + b"stream\n".len();
        let Some(len) = pdf[start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        if dict.contains("/FlateDecode") && !dict.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..start + len]) {
                out.push(String::from_utf8_lossy(&d).into_owned());
            }
        }
        cursor = start + len + b"\nendstream".len();
    }
    out
}

/// Panics unless the blue background is filled before the replaced
/// element is painted.
fn assert_background_first(case: &str, html: &str) {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    let pdf = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed")
        .render(html, CSS)
        .unwrap_or_else(|e| panic!("{case} must render: {e:?}"))
        .bytes;
    let streams = inflated_streams(&pdf);
    let page = streams
        .iter()
        .find(|s| s.contains(" Do"))
        .unwrap_or_else(|| panic!("{case}: no replaced element is painted: {streams:#?}"));
    let fill = page
        .find("0 0 1 rg")
        .unwrap_or_else(|| panic!("{case}: no blue background in:\n{page}"));
    let content = page.find(" Do").expect("found above");
    assert!(
        fill < content,
        "{case}: the background is painted over the replaced element:\n{page}"
    );
}

#[test]
fn inline_svg_paints_over_the_background_of_its_inline_block() {
    assert_background_first(
        "svg in an inline-block",
        &format!(r#"<p>a <span class="block">{SVG}</span> b</p>"#),
    );
}

#[test]
fn inline_image_paints_over_the_background_of_its_inline_block() {
    assert_background_first(
        "img in an inline-block",
        r#"<p>a <span class="block"><img src="tiny.png"></span> b</p>"#,
    );
}

#[test]
fn inline_svg_paints_over_the_background_of_its_span() {
    assert_background_first(
        "svg between the words of a span",
        &format!(r#"<p><span class="span">a {SVG} b</span></p>"#),
    );
}

/// The background of an auto-width float is as wide as its content, the
/// margins of an inline-block in it included, not as wide as the page.
#[test]
fn float_background_is_as_wide_as_the_inline_block_in_it() {
    let width = |margin: &str| {
        let css = format!(
            "@page {{ size: 200pt 100pt; margin: 0 }} body {{ margin: 0; font-size: 10pt }} \
             div {{ float: left; background: #0000ff }} \
             span {{ display: inline-block; width: 30pt; {margin} }}"
        );
        let pdf = Engine::builder()
            .build()
            .expect("default engine builder must succeed")
            .render("<div><span>badge</span></div><p>beside</p>", &css)
            .expect("the float must render")
            .bytes;
        let streams = inflated_streams(&pdf);
        let page = streams
            .iter()
            .find(|s| s.contains("0 0 1 rg"))
            .expect("a blue background");
        let rect = page.split("0 0 1 rg").nth(1).expect("found above");
        rect.split_whitespace()
            .nth(2)
            .and_then(|w| w.parse::<f32>().ok())
            .expect("x y width height re")
    };
    assert!((width("") - 30.0).abs() < 0.1, "{}", width(""));
    let with = width("margin: 0 6pt");
    assert!((with - 42.0).abs() < 0.1, "{with}");
}

/// A block inside a table cell is painted by its own walk.
#[test]
fn inline_svg_paints_over_the_background_inside_a_table_cell() {
    assert_background_first(
        "svg in an inline-block in a cell",
        &format!(
            r#"<table><tr><td><p>x</p><p>a <span class="block">{SVG}</span> b</p></td></tr></table>"#
        ),
    );
    assert_background_first(
        "svg between the words of a span in a cell",
        &format!(
            r#"<table><tr><td><p>x</p><p><span class="span">a {SVG} b</span></p></td></tr></table>"#
        ),
    );
}
