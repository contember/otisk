//! A raster preview page painted onto a transparent backdrop
//! (`EngineBuilder::with_raster_backdrop(Backdrop::Transparent)`).
//!
//! Without it a host that wants a page with alpha (a sticker, an overlay,
//! a template shown over a checkerboard) renders twice, on black and on
//! white, and recovers alpha from the difference. These tests pin the
//! one-render answer: unpainted pixels have alpha 0, opaque paint is
//! unchanged, translucent paint keeps its alpha as straight RGBA, and the
//! transparent page composited over white is the white-paper page.
#![cfg(feature = "raster-preview")]

use otisk::page::raster::Backdrop;
use otisk::Engine;

const CSS: &str = "@page{size:100px 100px;margin:0}html,body{margin:0}";

const HTML: &str = r#"<div style="position:absolute;left:10px;top:10px;width:30px;height:30px;background:#0000ff"></div>
<div style="position:absolute;left:50px;top:10px;width:30px;height:30px;background:rgba(255,0,0,0.5)"></div>
<div style="position:absolute;left:10px;top:50px;width:60px;font-size:20px;color:#000">Ag</div>"#;

fn render(backdrop: Backdrop, html: &str, css: &str) -> (u32, Vec<u8>) {
    let engine = Engine::builder()
        .with_raster_backdrop(backdrop)
        .build()
        .expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 4.0 / 3.0, u64::MAX)
        .expect("render")
        .page;
    (page.width_px, page.rgba)
}

fn px(page: &(u32, Vec<u8>), x: u32, y: u32) -> [u8; 4] {
    let i = ((y * page.0 + x) * 4) as usize;
    [page.1[i], page.1[i + 1], page.1[i + 2], page.1[i + 3]]
}

#[test]
fn default_backdrop_is_opaque_white_paper() {
    let page = render(Backdrop::default(), HTML, CSS);
    assert_eq!(px(&page, 95, 95), [255, 255, 255, 255]);
    assert!(page.1.chunks(4).all(|p| p[3] == 255), "paper is opaque");
}

#[test]
fn unpainted_pixels_are_transparent() {
    let page = render(Backdrop::Transparent, HTML, CSS);
    assert_eq!(px(&page, 95, 95)[3], 0, "unpainted corner");
    assert_eq!(px(&page, 45, 45)[3], 0, "between the boxes");
}

#[test]
fn opaque_paint_is_unchanged() {
    let page = render(Backdrop::Transparent, HTML, CSS);
    assert_eq!(px(&page, 25, 25), [0, 0, 255, 255]);
}

#[test]
fn translucent_paint_keeps_its_alpha_as_straight_rgba() {
    let page = render(Backdrop::Transparent, HTML, CSS);
    let [r, g, b, a] = px(&page, 65, 25);
    assert!((r, g, b) == (255, 0, 0), "straight colour, got {r} {g} {b}");
    assert!((127..=129).contains(&a), "background alpha 0.5, got {a}");
    // An anti-aliased glyph edge is partial coverage: some pixel of the
    // text has an alpha strictly between 0 and 255, at straight black.
    let partial = page
        .1
        .chunks(4)
        .any(|p| p[3] > 0 && p[3] < 255 && p[0] < 3 && p[1] < 3 && p[2] < 3);
    assert!(partial, "anti-aliased text edges keep partial alpha");
}

/// The transparent page over white is the paper page: the backdrop
/// changes nothing but what shows through.
#[test]
fn transparent_over_white_matches_paper() {
    let paper = render(Backdrop::Paper, HTML, CSS);
    let clear = render(Backdrop::Transparent, HTML, CSS);
    assert_eq!(paper.1.len(), clear.1.len());
    for (p, c) in paper.1.chunks(4).zip(clear.1.chunks(4)) {
        let a = f32::from(c[3]) / 255.0;
        for k in 0..3 {
            let over = f32::from(c[k]) * a + 255.0 * (1.0 - a);
            assert!(
                (over - f32::from(p[k])).abs() <= 2.0,
                "composited {over} vs paper {} (clear {c:?}, paper {p:?})",
                p[k]
            );
        }
    }
}

/// A background the document paints itself still paints: here a box that
/// covers the page.
#[test]
fn document_background_still_paints() {
    let html = format!(
        r#"<div style="position:absolute;left:0;top:0;width:100px;height:100px;background:#ff0"></div>{HTML}"#
    );
    let page = render(Backdrop::Transparent, &html, CSS);
    assert_eq!(px(&page, 95, 95), [255, 255, 0, 255]);
    assert_eq!(px(&page, 25, 25), [0, 0, 255, 255]);
}

/// A `RasterDocument` from the same engine paints on the same backdrop.
#[test]
fn raster_document_uses_the_engine_backdrop() {
    let engine = Engine::builder()
        .with_raster_backdrop(Backdrop::Transparent)
        .build()
        .expect("engine");
    let doc = engine
        .raster_document_with_failure_diagnostics(HTML, CSS)
        .expect("layout");
    let page = doc.render_page(0, 4.0 / 3.0, u64::MAX).expect("page");
    assert_eq!(page.rgba[(95 * page.width_px as usize + 95) * 4 + 3], 0);
}
