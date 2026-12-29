//! CSS `filter: blur()` (Filter Effects 1 §12.1): the element's composited
//! content blurred by a Gaussian whose σ is the given length, the same in
//! the raster preview (which blurs the element's layer) and in the PDF
//! (which places that layer, rasterised, as an image with a soft mask).
//!
//! A black square far from its corners has the closed form
//! `coverage = Φ(d / σ)` at depth `d` inside its edge; both backends are
//! held to it, and to each other.
//!
//! ```sh
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib \
//!   cargo test -p otisk --features raster-preview,visual_regression \
//!   --test filter_blur -- --nocapture
//! ```
#![cfg(feature = "raster-preview")]

use otisk::{DiagCode, Engine};

/// One device pixel per CSS pixel.
const SCALE: f32 = 4.0 / 3.0;

struct Raster {
    width: u32,
    rgba: Vec<u8>,
}

impl Raster {
    fn grey(&self, x: u32, y: u32) -> f32 {
        let i = ((y * self.width + x) * 4) as usize;
        (f32::from(self.rgba[i]) + f32::from(self.rgba[i + 1]) + f32::from(self.rgba[i + 2])) / 3.0
    }
}

fn preview(html: &str) -> Raster {
    let page = Engine::builder()
        .build()
        .expect("engine")
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, SCALE, u64::MAX)
        .expect("preview")
        .page;
    Raster {
        width: page.width_px,
        rgba: page.rgba,
    }
}

/// Φ, the standard normal CDF (Abramowitz & Stegun 7.1.26 erf).
fn phi(z: f32) -> f32 {
    let x = (z / std::f32::consts::SQRT_2).abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_7 + t * (1.421_413_8 + t * (-1.453_152 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-x * x).exp();
    0.5 * (1.0 + if z < 0.0 { -erf } else { erf })
}

/// A 120 × 120 px black square at (60, 60), `filter: blur(10px)`.
const SQUARE: &str = r#"<!doctype html><html><head><style>
@page { size: 240px 240px; margin: 0 }
html, body { margin: 0; background: #ffffff }
div { position: absolute; left: 60px; top: 60px; width: 120px; height: 120px;
  background: #000000; filter: blur(10px); }
</style></head><body><div></div></body></html>"#;

/// The same square as the child of a blurred element: the blur applies
/// to the subtree, so the square follows the same closed form.
const CHILD: &str = r#"<!doctype html><html><head><style>
@page { size: 240px 240px; margin: 0 }
html, body { margin: 0; background: #ffffff }
#outer { position: absolute; left: 0; top: 0; width: 240px; height: 240px; filter: blur(10px); }
#outer div { position: absolute; left: 60px; top: 60px; width: 120px; height: 120px; background: #000000; }
</style></head><body><div id="outer"><div></div></div></body></html>"#;

/// The square blurred by 8px inside an element blurred by 6px: two
/// Gaussians in a row are one with σ = √(6² + 8²) = 10.
const NESTED: &str = r#"<!doctype html><html><head><style>
@page { size: 240px 240px; margin: 0 }
html, body { margin: 0; background: #ffffff }
#outer { position: absolute; left: 0; top: 0; width: 240px; height: 240px; filter: blur(6px); }
#outer div { position: absolute; left: 60px; top: 60px; width: 120px; height: 120px; background: #000000; filter: blur(8px); }
</style></head><body><div id="outer"><div></div></div></body></html>"#;

/// `(x, y, expected grey)` along row 120 across the square's left edge
/// (x = 60), from outside to inside: grey = 255 · (1 − Φ(d / σ)), σ = 10.
fn samples() -> Vec<(u32, u32, f32)> {
    [32_u32, 40, 48, 55, 59, 60, 65, 72, 80, 88]
        .into_iter()
        .map(|x| {
            let d = x as f32 + 0.5 - 60.0;
            (x, 120, 255.0 * (1.0 - phi(d / 10.0)))
        })
        .collect()
}

/// A blurred rounded card with a child, inside `opacity`, and a blurred
/// element with `mix-blend-mode`, side by side: what the PDF places must
/// look like what the preview composites.
#[cfg(feature = "visual_regression")]
const MIXED: &str = r#"<!doctype html><html><head><style>
@page { size: 320px 160px; margin: 0 }
html, body { margin: 0; background: #ffffff }
#fade { position: absolute; left: 20px; top: 20px; opacity: 0.5; }
#card { width: 100px; height: 100px; border-radius: 20px; background: #2050d0; filter: blur(6px); }
#card div { margin: 30px; width: 40px; height: 40px; background: #e02020; }
#blend { position: absolute; left: 180px; top: 20px; width: 100px; height: 100px;
  background: #20a040; mix-blend-mode: multiply; filter: blur(3px) blur(4px); }
</style></head><body>
<div id="fade"><div id="card"><div></div></div></div><div id="blend"></div>
</body></html>"#;

#[cfg(feature = "visual_regression")]
const MIXED_PROBES: [(u32, u32); 8] = [
    (70, 70),
    (22, 70),
    (14, 14),
    (124, 70),
    (230, 70),
    (182, 70),
    (174, 70),
    (290, 140),
];

#[test]
fn preview_blur_follows_the_gaussian() {
    for (name, html) in [("square", SQUARE), ("child", CHILD), ("nested", NESTED)] {
        let r = preview(html);
        for (x, y, want) in samples() {
            let got = r.grey(x, y);
            assert!(
                (got - want).abs() <= 4.0,
                "{name} ({x}, {y}): {got} vs CSS {want}"
            );
        }
    }
    let r = preview(SQUARE);
    // The centre stays black; the halo is gone 3σ out.
    assert!(r.grey(120, 120) < 2.0);
    assert!(r.grey(28, 120) > 253.0);
}

/// A blurred element too large for the PDF image cap (over 4096 px even
/// at 1 px/pt) is drawn sharp there, with `W0042`; anything smaller is
/// not reported.
#[test]
fn too_large_a_blur_is_reported() {
    let html = |w: u32| {
        format!(
            "<!doctype html><html><head><style>@page {{ size: 400px 300px; margin: 0 }} \
             div {{ width: {w}px; height: 100px; background: #000; filter: blur(4px); }}\
             </style></head><body><div></div></body></html>"
        )
    };
    let engine = Engine::builder().build().expect("engine");
    let w0042 = |w: u32| {
        engine
            .render(&html(w), "")
            .expect("pdf")
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FilterBlurNotRasterised)
    };
    assert!(!w0042(300));
    assert!(w0042(6000));
}

#[cfg(feature = "visual_regression")]
mod pdf {
    use super::*;
    use pdfium_render::prelude::*;

    fn pdf_raster(pdfium: &Pdfium, html: &str) -> Raster {
        let pdf = Engine::builder()
            .build()
            .expect("engine")
            .render(html, "")
            .expect("pdf")
            .bytes;
        let doc = pdfium.load_pdf_from_byte_slice(&pdf, None).expect("load");
        let image = doc
            .pages()
            .get(0)
            .expect("page")
            .render_with_config(&PdfRenderConfig::new().scale_page_by_factor(SCALE))
            .expect("render")
            .as_image()
            .expect("image")
            .into_rgba8();
        Raster {
            width: image.width(),
            rgba: image.into_raw(),
        }
    }

    /// One test: pdfium binds once per process.
    #[test]
    fn pdf_blur_matches_css_and_the_preview() {
        let pdfium =
            match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
                .or_else(|_| Pdfium::bind_to_system_library())
                .map(Pdfium::new)
            {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("pdfium unavailable ({e:?}); skipping the PDF half");
                    return;
                }
            };
        for (name, html) in [("square", SQUARE), ("child", CHILD), ("nested", NESTED)] {
            let (pdf, ours) = (pdf_raster(&pdfium, html), preview(html));
            for (x, y, want) in samples() {
                let (got, prev) = (pdf.grey(x, y), ours.grey(x, y));
                assert!(
                    (got - want).abs() <= 5.0,
                    "{name} PDF ({x}, {y}): {got} vs CSS {want}"
                );
                assert!(
                    (got - prev).abs() <= 5.0,
                    "{name} PDF ({x}, {y}): {got} vs preview {prev}"
                );
            }
        }
        let (pdf, ours) = (pdf_raster(&pdfium, MIXED), preview(MIXED));
        for (x, y) in MIXED_PROBES {
            let (got, prev) = (pdf.grey(x, y), ours.grey(x, y));
            assert!(
                (got - prev).abs() <= 6.0,
                "mixed ({x}, {y}): PDF {got} vs preview {prev}"
            );
        }
    }
}
