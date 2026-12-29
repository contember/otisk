//! Full-bleed artwork must cover the rounded raster viewport at fractional scales.
#![cfg(feature = "raster-preview")]

use otisk::Engine;

#[test]
fn fractional_viewports_have_no_paper_fringe() {
    let engine = Engine::builder().build().expect("engine");
    for (width, height) in [(1080, 1080), (1080, 1350), (1920, 1080), (3, 1080)] {
        for scale in [0.471_404_52, 0.396_402_36, 0.560_597_6, 1.25, 4.0 / 3.0] {
            for paint in [
                "background:#146b47",
                "background:linear-gradient(90deg,#146b47,#146b47)",
                "background-image:url('data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%222%22%20height=%222%22%3E%3Cpath%20fill=%22%23146b47%22%20d=%22M0%200H2V2H0Z%22/%3E%3C/svg%3E');background-size:100% 100%",
            ] {
                let css = format!(
                    "@page{{size:{width}px {height}px;margin:0}}html,body{{margin:0;padding:0}}\
                     .page{{width:{width}px;height:{height}px;overflow:hidden}}\
                     .fill{{width:100%;height:100%;{paint}}}"
                );
                let page = engine
                    .render_page_rgba_bounded_with_failure_diagnostics(
                        "<div class='page'><div class='fill'></div></div>",
                        &css,
                        0,
                        scale,
                        u64::MAX,
                    )
                    .map(|preview| preview.page)
                    .expect("render");
                assert_eq!(page.width_px, (width as f32 * 0.75 * scale).round() as u32);
                assert_eq!(page.height_px, (height as f32 * 0.75 * scale).round() as u32);
                for y in 0..page.height_px {
                    for x in 0..page.width_px {
                        if x != 0 && y != 0 && x != page.width_px - 1 && y != page.height_px - 1 { continue; }
                        let offset = ((y * page.width_px + x) * 4) as usize;
                        assert_eq!(&page.rgba[offset..offset + 4], &[20, 107, 71, 255],
                            "{width}x{height} scale={scale} {paint}, edge ({x},{y})");
                    }
                }
            }
        }
    }
}

#[test]
fn fractional_viewport_preserves_intentional_margins_and_internal_antialiasing() {
    let engine = Engine::builder().build().expect("engine");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(
            "<div></div>",
            "@page{size:1080px 1350px;margin:0}html,body{margin:0;padding:0}\
         div{position:absolute;left:10px;top:10px;width:1060px;height:1330px;background:#146b47}",
            0,
            0.471_404_52,
            u64::MAX,
        )
        .map(|preview| preview.page)
        .expect("render");
    let at = |x, y| {
        let i = ((y * page.width_px + x) * 4) as usize;
        &page.rgba[i..i + 4]
    };
    assert_eq!(at(0, 0), &[255, 255, 255, 255]);
    assert_eq!(
        at(page.width_px - 1, page.height_px - 1),
        &[255, 255, 255, 255]
    );
    assert_eq!(at(20, 20), &[20, 107, 71, 255]);
    assert!(
        page.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 20 && p[0] < 255),
        "internal fractional edges must retain antialiasing"
    );
}
