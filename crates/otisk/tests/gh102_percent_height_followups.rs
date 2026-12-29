//! GH issue #102: percentage heights of replaced elements that still
//! ignored a definite containing block after #101.
//!
//! CSS 2.1 §10.5: a percentage height resolves against the containing
//! block's height when that height is definite, and computes to `auto`
//! only when it is not. Each case paints a magenta (or cyan) box on a
//! 1:1 raster (scale 4/3 maps one CSS px onto one device pixel) and
//! compares its bounding box with what Chrome lays out for the same
//! markup.
#![cfg(feature = "raster-preview")]

use otisk::Engine;

/// A `viewBox`-only inline `<svg>` with `height="100%"`: with a definite
/// containing block height it is that tall and as wide (1:1 ratio);
/// without one it fills the line width instead.
const SVG_100: &str = r##"<svg height="100%" viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10" fill="#f0f"/></svg>"##;

/// A 1 x 1 magenta PNG: intrinsic ratio 1:1.
const PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z/AfAAQAAf8iCjrwAAAAAElFTkSuQmCC";

const CSS: &str = "@page{size:200px 300px;margin:0}html,body{margin:0;padding:0;background:#fff;font:10px/10px sans-serif}";

fn bbox(html: &str, hit: fn(&[u8]) -> bool) -> Option<(u32, u32, u32, u32)> {
    let engine = Engine::builder().build().expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, 4.0 / 3.0, u64::MAX)
        .expect("render")
        .page;
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..page.height_px {
        for x in 0..page.width_px {
            let i = ((y * page.width_px + x) * 4) as usize;
            if hit(&page.rgba[i..i + 4]) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x0 != u32::MAX).then_some((x0, y0, x1, y1))
}

fn magenta(p: &[u8]) -> bool {
    p[0] > 200 && p[1] < 60 && p[2] > 200
}

fn cyan(p: &[u8]) -> bool {
    p[0] < 60 && p[1] > 200 && p[2] > 200
}

/// A paragraph narrowed by a float re-shapes its lines at the narrowed
/// width, and pagination reserves the extra height that adds. That
/// re-shape has to size the `<svg>` against the paragraph's 40 px
/// height like the painted lines do; sizing it from the narrowed line
/// width instead made it 150 px tall and pushed the cyan sibling down
/// to y = 160. Chrome: the sibling starts at 40.
#[test]
fn float_narrowed_paragraph_keeps_the_percent_height_basis() {
    let html = format!(
        r##"<div style="float:left;width:50px;height:50px;background:#0f0"></div><p style="height:40px;margin:0">text text {SVG_100}</p><div style="height:10px;background:#0ff"></div>"##
    );
    assert_eq!(bbox(&html, cyan), Some((0, 40, 200, 50)));
}

/// A replaced element beside a block sibling sits in an anonymous block
/// wrapper. CSS 2.1 §9.2.1.1 skips that wrapper when resolving
/// percentages, so `height: 50%` resolves against the 200 px parent:
/// 100 x 100 at y = 40 (Chrome). The wrapper's own `auto` height used to
/// make the percentage compute to `auto` (the svg filled the 120 px line,
/// the 1 px PNG stayed 1 px).
#[test]
fn anonymous_block_wrapper_is_skipped_for_the_percent_basis() {
    let parent = |content: &str| {
        format!(
            r#"<div style="position:absolute;left:20px;top:20px;width:120px;height:200px"><p style="margin:0;height:20px">x</p>{content}</div>"#
        )
    };
    let svg_50 = SVG_100.replace("100%", "50%");
    let png_50 = format!(r#"<img src="{PNG_DATA_URI}" style="height:50%">"#);
    let expected = Some((20, 40, 120, 140));
    assert_eq!(bbox(&parent(&svg_50), magenta), expected);
    assert_eq!(bbox(&parent(&png_50), magenta), expected);
}

/// An inline-block with an explicit height is the containing block of
/// its interior, so a `height: 100%` replaced element inside it is that
/// tall, and its ratio makes it as wide: 80 x 80 (Chrome). The interior
/// used to be measured without a basis (the svg filled the available
/// line width, the 1 px PNG stayed 1 px). Only the size is compared:
/// the line's baseline placement puts the box one pixel higher than
/// Chrome either way.
#[test]
fn inline_block_height_is_the_interior_percent_basis() {
    let size = |content: &str| {
        let html = format!(
            r#"<div style="position:absolute;left:20px;top:20px;width:120px"><span style="display:inline-block;height:80px">{content}</span></div>"#
        );
        bbox(&html, magenta).map(|(x0, y0, x1, y1)| (x0, x1 - x0, y1 - y0))
    };
    let png_100 = format!(r#"<img src="{PNG_DATA_URI}" style="height:100%">"#);
    assert_eq!(size(SVG_100), Some((20, 80, 80)));
    assert_eq!(size(&png_100), Some((20, 80, 80)));
}

/// `height: 0` is a definite height, so a `height="100%"` inline `<svg>`
/// in it is 0 tall and, by its ratio, 0 wide: nothing is painted
/// (Chrome). The zero used to be read as "indefinite", and the svg
/// filled the 120 px line instead. The 40 px parent is the control that
/// the same markup does paint against a non-zero basis.
#[test]
fn zero_height_parent_is_a_definite_percent_basis() {
    let parent = |height: &str| {
        format!(
            r#"<div style="position:absolute;left:20px;top:20px;width:120px;height:{height}">{SVG_100}</div>"#
        )
    };
    assert_eq!(bbox(&parent("0"), magenta), None);
    assert_eq!(
        bbox(&parent("40px"), magenta).map(|(x0, y0, x1, y1)| (x1 - x0, y1 - y0)),
        Some((40, 40))
    );
}
