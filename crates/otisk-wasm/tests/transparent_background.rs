//! `OtiskEngine.setTransparentBackground`: the handle's raster pages come
//! back with real alpha instead of on white paper.
#![cfg(all(feature = "bindgen", feature = "raster-preview"))]

use otisk_wasm::OtiskEngine;

const CSS: &str = "@page{size:60px 60px;margin:0}html,body{margin:0}";
const HTML: &str =
    r#"<div style="position:absolute;left:0;top:0;width:30px;height:30px;background:#00f"></div>"#;

fn alpha_at(engine: &OtiskEngine, x: u32, y: u32) -> u8 {
    let page = engine
        .render_page_rgba_bounded(HTML, CSS, None, 0, 4.0 / 3.0, Some(4.0e8))
        .unwrap_or_else(|_| panic!("render"));
    let rgba = page.rgba();
    rgba[((y * page.width() + x) * 4 + 3) as usize]
}

#[test]
fn white_paper_by_default() {
    let engine = OtiskEngine::new(None);
    assert_eq!(alpha_at(&engine, 50, 50), 255);
}

#[test]
fn transparent_when_asked_and_back_again() {
    let mut engine = OtiskEngine::new(None);
    engine.set_transparent_background(true);
    assert_eq!(alpha_at(&engine, 50, 50), 0, "unpainted pixel");
    assert_eq!(alpha_at(&engine, 10, 10), 255, "painted pixel");
    let plain = engine
        .render_page_rgba(HTML, CSS, None, 0, 4.0 / 3.0)
        .unwrap_or_else(|_| panic!("render"));
    assert_eq!(
        plain.rgba()[((50 * plain.width() + 50) * 4 + 3) as usize],
        0
    );
    engine.set_transparent_background(false);
    assert_eq!(alpha_at(&engine, 50, 50), 255);
}
