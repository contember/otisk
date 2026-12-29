//! GH issue #99: `auto` margins on flex items must absorb free space.
//!
//! Flexbox §8.1: positive free space on the main axis is distributed to
//! `auto` margins before `justify-content`, and on the cross axis an
//! `auto` margin absorbs the leftover space before `align-self`. The
//! bridge used to hand taffy a zero length for every `auto` margin, so
//! `margin-top: auto` in a column container (the canonical "push the
//! last item to the bottom" idiom) did nothing.
//!
//! Every case renders a 300x200 CSS px page at scale 4/3 so one raster
//! pixel is one CSS px, then samples pixel centres: blue is the flex
//! container, green is the item carrying the `auto` margin.
#![cfg(feature = "raster-preview")]

use otisk::Engine;

const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

struct Page {
    width: u32,
    rgba: Vec<u8>,
}

impl Page {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

fn render(html: &str, css: &str) -> Page {
    let engine = Engine::builder().build().expect("engine");
    let css = format!(
        "@page {{ size: 300px 200px; margin: 0 }} body {{ margin: 0 }} \
         .page {{ position: relative; width: 300px; height: 200px; background: #fff }} \
         .c {{ background: #00f }} .x {{ background: #f00 }} .f {{ background: #0f0 }} {css}"
    );
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, &css, 0, 4.0 / 3.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("render");
    assert_eq!(page.width_px, 300);
    assert_eq!(page.height_px, 200);
    Page {
        width: page.width_px,
        rgba: page.rgba,
    }
}

const TWO_ITEMS: &str =
    r#"<div class="page"><div class="c"><div class="x"></div><div class="f"></div></div></div>"#;
const ONE_ITEM: &str = r#"<div class="page"><div class="c"><div class="f"></div></div></div>"#;

/// The issue's repro: `margin-top: auto` on the last item of a column
/// container pushes it flush to the container's bottom edge.
#[test]
fn column_margin_top_auto_pushes_item_to_end() {
    let page = render(
        TWO_ITEMS,
        ".c { display: flex; flex-direction: column; width: 100px; height: 150px } \
         .x { height: 20px } .f { height: 20px; margin-top: auto }",
    );
    // Expected `.f` at (0,130)-(100,150).
    assert_eq!(page.at(50, 140), GREEN, ".f must sit at the bottom");
    assert_eq!(page.at(50, 131), GREEN);
    assert_eq!(page.at(50, 148), GREEN);
    assert_eq!(page.at(50, 30), BLUE, "free space must sit above .f");
    assert_eq!(page.at(50, 128), BLUE);
}

/// Column container, `margin-bottom: auto` on the first item: the
/// second item is pushed to the end.
#[test]
fn column_margin_bottom_auto_pushes_next_item_to_end() {
    let page = render(
        TWO_ITEMS,
        ".c { display: flex; flex-direction: column; width: 100px; height: 150px } \
         .x { height: 20px; margin-bottom: auto } .f { height: 20px }",
    );
    assert_eq!(page.at(50, 140), GREEN);
    assert_eq!(page.at(50, 30), BLUE);
}

/// Row container, `margin-left: auto` right-aligns the item on the main
/// axis.
#[test]
fn row_margin_left_auto_pushes_item_to_end() {
    let page = render(
        TWO_ITEMS,
        ".c { display: flex; width: 200px; height: 50px } \
         .x { width: 20px } .f { width: 20px; margin-left: auto }",
    );
    // Expected `.f` at (180,0)-(200,50).
    assert_eq!(page.at(190, 25), GREEN);
    assert_eq!(page.at(181, 25), GREEN);
    assert_eq!(page.at(30, 25), BLUE);
    assert_eq!(page.at(178, 25), BLUE);
}

/// Row container, `margin-right: auto` on the first item pushes the
/// second item to the end.
#[test]
fn row_margin_right_auto_pushes_next_item_to_end() {
    let page = render(
        TWO_ITEMS,
        ".c { display: flex; width: 200px; height: 50px } \
         .x { width: 20px; margin-right: auto } .f { width: 20px }",
    );
    assert_eq!(page.at(190, 25), GREEN);
    assert_eq!(page.at(30, 25), BLUE);
}

/// Cross axis: `margin-left: auto` in a column container pushes the
/// item to the right edge.
#[test]
fn column_cross_axis_margin_left_auto_pushes_item_right() {
    let page = render(
        ONE_ITEM,
        ".c { display: flex; flex-direction: column; width: 100px; height: 150px } \
         .f { width: 20px; height: 20px; margin-left: auto }",
    );
    // Expected `.f` at (80,0)-(100,20).
    assert_eq!(page.at(90, 10), GREEN);
    assert_eq!(page.at(70, 10), BLUE);
}

/// Cross axis: `margin-top: auto` in a row container pushes the item to
/// the bottom edge.
#[test]
fn row_cross_axis_margin_top_auto_pushes_item_down() {
    let page = render(
        ONE_ITEM,
        ".c { display: flex; width: 200px; height: 100px } \
         .f { width: 20px; height: 20px; margin-top: auto }",
    );
    // Expected `.f` at (0,80)-(20,100).
    assert_eq!(page.at(10, 90), GREEN);
    assert_eq!(page.at(10, 70), BLUE);
}

/// `margin: auto` centres the item on both axes of a row container.
#[test]
fn row_margin_auto_centres_on_both_axes() {
    let page = render(
        ONE_ITEM,
        ".c { display: flex; width: 200px; height: 100px } \
         .f { width: 20px; height: 20px; margin: auto }",
    );
    // Expected `.f` at (90,40)-(110,60).
    assert_eq!(page.at(100, 50), GREEN);
    assert_eq!(page.at(91, 41), GREEN);
    assert_eq!(page.at(108, 58), GREEN);
    assert_eq!(page.at(10, 10), BLUE);
    assert_eq!(page.at(100, 30), BLUE);
    assert_eq!(page.at(80, 50), BLUE);
}

/// `margin-block: auto` (logical) centres vertically in a row container.
#[test]
fn row_margin_block_auto_centres_vertically() {
    let page = render(
        ONE_ITEM,
        ".c { display: flex; width: 200px; height: 100px } \
         .f { width: 20px; height: 20px; margin-block: auto }",
    );
    assert_eq!(page.at(10, 50), GREEN);
    assert_eq!(page.at(10, 30), BLUE);
}

/// An `auto` cross-axis margin suppresses `align-self: stretch`, so the
/// item is sized by its content and its height is not definite (Flexbox
/// §8.1, §9.4 step 11). A `height: 100%` child computes to `auto` (here
/// 0), and the item is 30 px tall at the bottom of the container. Before
/// the fix the item counted as stretched, the child resolved to 30 px,
/// and the item rendered 60 px tall.
#[test]
fn row_cross_axis_margin_top_auto_item_is_not_a_definite_parent() {
    let page = render(
        ONE_ITEM
            .replace(
                r#"<div class="f"></div>"#,
                r#"<div class="f-wrap"><div class="f"></div><div class="pct"></div></div>"#,
            )
            .as_str(),
        ".c { display: flex; width: 200px; height: 100px } \
         .f-wrap { width: 20px; margin-top: auto } \
         .f { height: 30px } .pct { height: 100%; background: #f0f }",
    );
    // Expected `.f` at (0,70)-(20,100) and no magenta anywhere.
    assert_eq!(page.at(10, 75), GREEN);
    assert_eq!(page.at(10, 95), GREEN);
    assert_eq!(page.at(10, 55), BLUE);
}
