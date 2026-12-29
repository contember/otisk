//! GH issue #101: `height: 100%` on an inline `<svg>` or an `<img>`
//! ignored a definite parent height and took its height from the
//! resolved width times the intrinsic aspect ratio instead.
//!
//! CSS 2.1 §10.5: a percentage height resolves against the containing
//! block's height when that height is definite (an explicit `height`, or
//! per CSS Flexbox 1 §9.8 a definite flex item main size). Only when the
//! containing block height is indefinite does the percentage compute to
//! `auto`, which for a replaced element with a ratio means
//! `width / ratio`.
//!
//! Each case paints a magenta replaced element into a 120 px wide parent
//! and measures the magenta bounding box on a 1:1 raster (scale 4/3 maps
//! one CSS px onto one device pixel).
#![cfg(feature = "raster-preview")]

use otisk::Engine;

const SVG_INLINE: &str = r##"<svg width="100%" height="100%" viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10" fill="#f0f"/></svg>"##;

/// The same SVG as a data URI (base64 of `SVG_INLINE` with an xmlns).
const SVG_DATA_URI: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxMCAxMCIgcHJlc2VydmVBc3BlY3RSYXRpbz0ibm9uZSI+PHJlY3Qgd2lkdGg9IjEwIiBoZWlnaHQ9IjEwIiBmaWxsPSIjZjBmIi8+PC9zdmc+";

/// A 1 x 1 magenta PNG: intrinsic ratio 1:1, like the SVG.
const PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z/AfAAQAAf8iCjrwAAAAAElFTkSuQmCC";

const CSS: &str = "@page{size:200px 300px;margin:0}html,body{margin:0;padding:0;background:#fff}";

fn img_svg() -> String {
    format!(r#"<img src="{SVG_DATA_URI}" style="display:block;width:100%;height:100%">"#)
}

fn img_png() -> String {
    format!(r#"<img src="{PNG_DATA_URI}" style="display:block;width:100%;height:100%">"#)
}

/// Bounding box `(x0, y0, x1, y1)` (exclusive end) of the magenta pixels.
fn magenta_bbox(html: &str) -> (u32, u32, u32, u32) {
    let engine = Engine::builder().build().expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, 4.0 / 3.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("render");
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..page.height_px {
        for x in 0..page.width_px {
            let i = ((y * page.width_px + x) * 4) as usize;
            let p = &page.rgba[i..i + 4];
            if p[0] > 200 && p[1] < 60 && p[2] > 200 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    assert!(x0 != u32::MAX, "no magenta painted for {html}");
    (x0, y0, x1, y1)
}

/// The issue's repro: a flex item with an explicit `height: 160px`.
fn flex_explicit(content: &str) -> String {
    format!(
        r#"<div style="position:absolute;left:20px;top:20px;width:120px;height:200px">
  <div style="display:flex;flex-direction:column;gap:10px;width:100%;height:100%">
    <div style="flex:0 0 auto;height:30px;background:#f00"></div>
    <div style="flex:0 0 auto;height:160px">{content}</div>
  </div>
</div>"#
    )
}

/// The flex item's main size comes from the flex algorithm
/// (`flex: 1 1 0; min-height: 0`), definite per CSS Flexbox 1 §9.8.
fn flex_grown(content: &str) -> String {
    format!(
        r#"<div style="position:absolute;left:20px;top:20px;width:120px;height:200px">
  <div style="display:flex;flex-direction:column;gap:10px;width:100%;height:100%">
    <div style="flex:0 0 auto;height:30px;background:#f00"></div>
    <div style="flex:1 1 0;min-height:0">{content}</div>
  </div>
</div>"#
    )
}

/// A plain block parent with an explicit height (CSS 2.1 §10.5).
fn block_explicit(content: &str) -> String {
    format!(
        r#"<div style="position:absolute;left:20px;top:60px;width:120px;height:160px">{content}</div>"#
    )
}

/// An in-flow block parent with an explicit height.
fn block_in_flow(content: &str) -> String {
    format!(r#"<div style="margin:60px 0 0 20px;width:120px;height:160px">{content}</div>"#)
}

const EXPECTED: (u32, u32, u32, u32) = (20, 60, 140, 220);

#[test]
fn inline_svg_in_flex_item_with_explicit_height() {
    assert_eq!(magenta_bbox(&flex_explicit(SVG_INLINE)), EXPECTED);
}

#[test]
fn inline_svg_in_flex_item_with_flex_derived_height() {
    assert_eq!(magenta_bbox(&flex_grown(SVG_INLINE)), EXPECTED);
}

#[test]
fn inline_svg_in_block_with_explicit_height() {
    assert_eq!(magenta_bbox(&block_explicit(SVG_INLINE)), EXPECTED);
    assert_eq!(magenta_bbox(&block_in_flow(SVG_INLINE)), EXPECTED);
}

#[test]
fn img_svg_data_uri_fills_definite_parent() {
    assert_eq!(magenta_bbox(&flex_explicit(&img_svg())), EXPECTED);
    assert_eq!(magenta_bbox(&flex_grown(&img_svg())), EXPECTED);
    assert_eq!(magenta_bbox(&block_explicit(&img_svg())), EXPECTED);
    assert_eq!(magenta_bbox(&block_in_flow(&img_svg())), EXPECTED);
}

#[test]
fn img_raster_fills_definite_parent() {
    assert_eq!(magenta_bbox(&flex_explicit(&img_png())), EXPECTED);
    assert_eq!(magenta_bbox(&flex_grown(&img_png())), EXPECTED);
    assert_eq!(magenta_bbox(&block_explicit(&img_png())), EXPECTED);
}

/// With an `auto`-height parent the percentage height computes to
/// `auto` (CSS 2.1 §10.5), so the 1:1 ratio derives a 120 px height.
#[test]
fn auto_height_parent_keeps_aspect_ratio_fallback() {
    let auto_parent = |content: &str| {
        format!(r#"<div style="position:absolute;left:20px;top:60px;width:120px">{content}</div>"#)
    };
    let ratio = (20, 60, 140, 180);
    assert_eq!(magenta_bbox(&auto_parent(SVG_INLINE)), ratio);
    assert_eq!(magenta_bbox(&auto_parent(&img_svg())), ratio);
    assert_eq!(magenta_bbox(&auto_parent(&img_png())), ratio);
}

/// A stretched item in a single-line row flex container with a definite
/// cross size has a definite height (CSS Flexbox 1 §9.8 item 1).
#[test]
fn stretched_row_flex_item_is_a_definite_parent() {
    let row = |content: &str| {
        format!(
            r#"<div style="position:absolute;left:20px;top:60px;width:120px;height:160px"><div style="display:flex;height:100%"><div style="flex:1 1 0;min-width:0">{content}</div></div></div>"#
        )
    };
    assert_eq!(magenta_bbox(&row(SVG_INLINE)), EXPECTED);
    assert_eq!(magenta_bbox(&row(&img_svg())), EXPECTED);
    assert_eq!(magenta_bbox(&row(&img_png())), EXPECTED);
}

/// A column flex container with an `auto` height gives its items no
/// definite height, so the percentage still computes to `auto`.
#[test]
fn auto_height_flex_container_keeps_aspect_ratio_fallback() {
    let column = |content: &str| {
        format!(
            r#"<div style="position:absolute;left:20px;top:60px;width:120px"><div style="display:flex;flex-direction:column"><div style="flex:0 0 auto">{content}</div></div></div>"#
        )
    };
    let ratio = (20, 60, 140, 180);
    assert_eq!(magenta_bbox(&column(SVG_INLINE)), ratio);
    assert_eq!(magenta_bbox(&column(&img_svg())), ratio);
    assert_eq!(magenta_bbox(&column(&img_png())), ratio);
}

/// Bounding box of the cyan (`#0ff`) pixels, `None` when there are none.
fn cyan_bbox(html: &str) -> Option<(u32, u32, u32, u32)> {
    let engine = Engine::builder().build().expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, 4.0 / 3.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("render");
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..page.height_px {
        for x in 0..page.width_px {
            let i = ((y * page.width_px + x) * 4) as usize;
            let p = &page.rgba[i..i + 4];
            if p[0] < 60 && p[1] > 200 && p[2] > 200 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x0 != u32::MAX).then_some((x0, y0, x1, y1))
}

/// The post-flex size is the definite size (CSS Flexbox 1 §9.8): once a
/// percentage child resolves against it, the item must not grow to fit
/// the larger content. The `flex: none` item is 40 px tall, its
/// `height: 50%` child is 20 px and overflows it, and the next sibling
/// still starts at 40 px. Before the fix the rebuild pass re-sized the
/// item to 60 px and pushed the sibling down.
#[test]
fn rebuild_keeps_the_flex_item_at_its_post_flex_size() {
    let html = r##"<div style="position:absolute;left:20px;top:20px;width:120px;height:200px">
  <div style="display:flex;flex-direction:column;width:100%;height:100%">
    <div style="flex:none"><div style="height:40px;background:#f00"></div><div style="height:50%;background:#f0f"></div></div>
    <div style="flex:none;height:10px;background:#0ff"></div>
  </div>
</div>"##;
    assert_eq!(cyan_bbox(html), Some((20, 60, 140, 70)));
}
