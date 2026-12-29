//! GH #199: a document laid out once and rasterised page by page
//! ([`otisk::Engine::raster_document_with_failure_diagnostics`]).
//!
//! The consumer is a social carousel: one template, six slides, one image per
//! slide. Painting every slide from one layout must give exactly the pixels a
//! single-page raster of that slide gives, and must say each page's size
//! before painting it, so a host can check a budget across all of them.
#![cfg(feature = "raster-preview")]

use otisk::{Engine, RasterError};

const MM: f32 = 72.0 / 25.4;

/// A landscape front and a portrait back, so every per-page answer differs.
const CARD_HTML: &str = r#"<div class="front">front</div><div class="back">back</div>"#;
const CARD_CSS: &str = "
    @page front { size: 85mm 55mm; margin: 0 }
    @page back { size: 55mm 85mm; margin: 0 }
    .front { page: front; background: #c00; height: 55mm }
    .back { page: back; background: #00c; height: 85mm }
";

#[test]
fn every_page_paints_the_pixels_a_single_page_raster_paints() {
    let engine = Engine::builder().build().expect("engine");
    let document = engine
        .raster_document_with_failure_diagnostics(CARD_HTML, CARD_CSS)
        .expect("layout");
    assert_eq!(document.page_count(), 2);
    for index in 0..document.page_count() {
        let page = document.render_page(index, 2.0, u64::MAX).expect("page");
        let single = engine
            .render_page_rgba_bounded_with_failure_diagnostics(
                CARD_HTML,
                CARD_CSS,
                index,
                2.0,
                u64::MAX,
            )
            .expect("single-page raster");
        assert_eq!(
            (page.width_px, page.height_px),
            (single.page.width_px, single.page.height_px),
            "page {index}: same size"
        );
        assert!(page.rgba == single.page.rgba, "page {index}: same pixels");
    }
}

#[test]
fn each_page_reports_its_own_size_before_it_is_painted() {
    let engine = Engine::builder().build().expect("engine");
    let document = engine
        .raster_document_with_failure_diagnostics(CARD_HTML, CARD_CSS)
        .expect("layout");
    for (index, (w_mm, h_mm)) in [(85.0_f32, 55.0_f32), (55.0, 85.0)].into_iter().enumerate() {
        let (w, h) = document.page_size_pt(index).expect("page exists");
        assert!(
            (w - w_mm * MM).abs() < 0.05 && (h - h_mm * MM).abs() < 0.05,
            "page {index}"
        );
        // The extent the host checks is the one the rasteriser allocates.
        let extent = document.device_extent(index, 1.5).expect("extent");
        let page = document.render_page(index, 1.5, u64::MAX).expect("page");
        assert_eq!(extent, (page.width_px, page.height_px), "page {index}");
    }
    assert_eq!(document.page_size_pt(2), None);
    assert_eq!(document.device_extent(2, 1.0), None);
}

#[test]
fn page_refusals_come_from_the_page_not_the_layout() {
    let engine = Engine::builder().build().expect("engine");
    let document = engine
        .raster_document_with_failure_diagnostics(CARD_HTML, CARD_CSS)
        .expect("layout");
    match document.render_page(2, 1.0, u64::MAX) {
        Err(RasterError::PageOutOfRange {
            requested: 2,
            pages: 2,
        }) => {}
        other => panic!("expected PageOutOfRange, got {:?}", other.err()),
    }
    match document.render_page(0, 1.0, 100) {
        Err(RasterError::TooManyPixels {
            max_pixels: 100, ..
        }) => {}
        other => panic!("expected TooManyPixels, got {:?}", other.err()),
    }
    // A refused page leaves the document usable.
    assert!(document.render_page(1, 1.0, u64::MAX).is_ok());
}
