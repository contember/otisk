//! GH #98: an absolutely positioned flex (or grid) container must be
//! placed by its insets and keep its used height, exactly like an
//! absolutely positioned block. CSS Positioned Layout 3 section 3:
//! absolute positioning applies regardless of the inner display type.
#![cfg(feature = "raster-preview")]

use otisk::page::raster::RasterPage;
use otisk::Engine;

const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 128, 0];
const RED: [u8; 3] = [255, 0, 0];

/// Render at scale 4/3 so one CSS px is exactly one device pixel
/// (pages are sized in pt, and 1px = 0.75pt).
fn render(html: &str, css: &str) -> RasterPage {
    let engine = Engine::builder().build().expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 4.0 / 3.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("render");
    assert_eq!((page.width_px, page.height_px), (300, 200));
    page
}

/// Bounding box `(x0, y0, x1, y1)` (exclusive end) of pixels with `rgb`.
fn bbox(page: &RasterPage, rgb: [u8; 3]) -> Option<(u32, u32, u32, u32)> {
    let mut out: Option<(u32, u32, u32, u32)> = None;
    for y in 0..page.height_px {
        for x in 0..page.width_px {
            let i = ((y * page.width_px + x) * 4) as usize;
            if page.rgba[i..i + 3] == rgb {
                out = Some(match out {
                    None => (x, y, x + 1, y + 1),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x + 1), d.max(y + 1)),
                });
            }
        }
    }
    out
}

const BASE: &str = "@page { size: 300px 200px; margin: 0 } body { margin: 0 }\
    .page { position: relative; width: 300px; height: 200px; background: #fff }\
    .x { height: 20px; background: #f00 }";

fn single(display: &str, position: &str) -> RasterPage {
    let css = format!(
        "{BASE} .c {{ position: {position}; left: 50px; top: 40px; width: 100px; \
         height: 120px; {display}; background: #00f }}"
    );
    render(
        "<div class=\"page\"><div class=\"c\"><div class=\"x\"></div></div></div>",
        &css,
    )
}

#[test]
fn abspos_container_honours_insets_and_height_for_every_display() {
    for (display, child_painted) in [
        ("display: block", true),
        ("display: flex; flex-direction: column", true),
        // Row flex: the empty child shrinks to zero width.
        ("display: flex", false),
        // Only the container is asserted for grid: an empty grid item
        // paints nothing even in a static grid, which is unrelated to
        // absolute positioning.
        ("display: grid", false),
    ] {
        let page = single(display, "absolute");
        let red = bbox(&page, RED);
        let blue = bbox(&page, BLUE);
        if !child_painted {
            assert_eq!(blue, Some((50, 40, 150, 160)), "{display}: container box");
        } else {
            // The red child covers the top 20px of `.c`; blue the rest.
            assert_eq!(red, Some((50, 40, 150, 60)), "{display}: child box");
            assert_eq!(blue, Some((50, 60, 150, 160)), "{display}: container box");
        }
    }
}

#[test]
fn fixed_flex_container_honours_insets_and_height() {
    let page = single("display: flex; flex-direction: column", "fixed");
    assert_eq!(bbox(&page, RED), Some((50, 40, 150, 60)));
    assert_eq!(bbox(&page, BLUE), Some((50, 60, 150, 160)));
}

#[test]
fn abspos_flex_siblings_do_not_stack() {
    let css = format!(
        "{BASE} .a, .b {{ position: absolute; top: 20px; width: 60px; height: 150px; display: flex }}\
         .a {{ left: 20px; background: #00f }} .b {{ left: 150px; background: #008000 }}"
    );
    let page = render(
        "<div class=\"page\"><div class=\"a\"></div><div class=\"b\"></div></div>",
        &css,
    );
    assert_eq!(bbox(&page, BLUE), Some((20, 20, 80, 170)), "first sibling");
    assert_eq!(
        bbox(&page, GREEN),
        Some((150, 20, 210, 170)),
        "second sibling"
    );
}
