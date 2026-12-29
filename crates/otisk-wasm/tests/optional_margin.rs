//! `margin_mm` is optional. `None` (JS `null` / `undefined`) leaves
//! the page margins to the document's `@page` rule and then the engine
//! default; a number overrides `@page`, as on the server and in the CLI.
//!
//! A 100pt page with `@page { margin: 20pt }` and a red block at the top of
//! the body: the first red row says where the content area starts.

#![cfg(all(feature = "bindgen", feature = "raster-preview"))]

use otisk_wasm::{page_count, render_page_rgba, OtiskEngine, RasterResult};

const HTML: &str = r#"<div class="b"></div>"#;
const CSS: &str = "@page { size: 100pt 100pt; margin: 20pt } body { margin: 0 } \
                   .b { height: 10pt; background: #ff0000 }";

/// The first pixel row (at scale 1, one row per point) containing red.
fn first_red_row(result: &RasterResult) -> Option<u32> {
    let (w, h, px) = (result.width(), result.height(), result.rgba());
    (0..h).find(|&y| {
        (0..w).any(|x| {
            let i = ((y * w + x) * 4) as usize;
            px[i] > 200 && px[i + 1] < 60 && px[i + 2] < 60
        })
    })
}

#[test]
fn no_margin_argument_leaves_the_margins_to_page() {
    let result = render_page_rgba(HTML, CSS, None, None, None, 0, 1.0).expect("render");
    assert_eq!(
        first_red_row(&result),
        Some(20),
        "@page margin: 20pt applies"
    );
}

#[test]
fn a_margin_argument_overrides_page() {
    let result = render_page_rgba(HTML, CSS, Some(0.0), None, None, 0, 1.0).expect("render");
    assert_eq!(
        first_red_row(&result),
        Some(0),
        "margin_mm: 0 overrides @page"
    );
}

#[test]
fn the_handle_follows_the_same_rule() {
    let unset = OtiskEngine::new(None)
        .render_page_rgba(HTML, CSS, None, 0, 1.0)
        .expect("render");
    assert_eq!(first_red_row(&unset), Some(20));
    let zero = OtiskEngine::new(Some(0.0))
        .render_page_rgba(HTML, CSS, None, 0, 1.0)
        .expect("render");
    assert_eq!(first_red_row(&zero), Some(0));
}

#[test]
fn page_count_takes_the_same_optional_margin() {
    assert_eq!(page_count(HTML, CSS, None, None, None).expect("count"), 1);
}
