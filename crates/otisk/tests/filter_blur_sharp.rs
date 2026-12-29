//! `filter: blur()` in a build without a raster backend (no
//! `raster-preview`): PDF cannot blur, so the element is drawn sharp,
//! from its form XObject, and reported as `W0042`.
//!
//! ```sh
//! cargo test -p otisk --test filter_blur_sharp
//! ```
#![cfg(not(feature = "raster-preview"))]

use otisk::{DiagCode, Engine};

#[test]
fn blur_without_a_raster_backend_is_sharp_and_reported() {
    let html = "<!doctype html><html><head><style>@page { size: 200pt 200pt; margin: 0 } \
                div { width: 100pt; height: 100pt; background: #000; filter: blur(4pt); }\
                </style></head><body><div></div></body></html>";
    let out = Engine::builder()
        .build()
        .expect("engine")
        .render(html, "")
        .expect("pdf");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FilterBlurNotRasterised),
        "W0042 expected"
    );
    // Drawn from the group's form, with no blurred image to reference.
    let pdf = String::from_utf8_lossy(&out.bytes);
    assert!(pdf.contains("/BG0"), "the group's form is placed");
    assert!(!pdf.contains("/FX0"), "no rasterised image");
}
