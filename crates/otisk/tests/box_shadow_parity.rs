//! `box-shadow` as CSS Backgrounds 3 §7.1 draws it, the same in the raster
//! preview and in the PDF.
//!
//! The shadow is its shape (the border box moved by the offset, grown by
//! the spread, with matching radii) blurred by a Gaussian with
//! σ = blur / 2, in the shadow colour including its alpha; an outer
//! shadow is not drawn inside the border box, an inset one only inside
//! the padding box. Far from corners a straight edge then has the closed
//! form `coverage = Φ(d / σ)`, which these tests hold both backends to,
//! pixel by pixel, on a white page.
//!
//! The PDF half reads the PDF back with pdfium (`visual_regression`
//! feature); without pdfium it is skipped with a warning, the preview half
//! still runs:
//!
//! ```sh
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib \
//!   cargo test -p otisk --features raster-preview,visual_regression \
//!   --test box_shadow_parity -- --nocapture
//! ```
#![cfg(feature = "raster-preview")]

use otisk::Engine;

/// One device pixel per CSS pixel.
const SCALE: f32 = 4.0 / 3.0;

struct Raster {
    width: u32,
    rgba: Vec<u8>,
}

impl Raster {
    fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
    fn grey(&self, x: u32, y: u32) -> f32 {
        let p = self.px(x, y);
        (f32::from(p[0]) + f32::from(p[1]) + f32::from(p[2])) / 3.0
    }
}

fn preview(html: &str) -> Raster {
    preview_page(html, 0)
}

fn preview_page(html: &str, index: usize) -> Raster {
    let page = Engine::builder()
        .build()
        .expect("engine")
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", index, SCALE, u64::MAX)
        .expect("preview")
        .page;
    Raster {
        width: page.width_px,
        rgba: page.rgba,
    }
}

/// Φ, the standard normal CDF (Abramowitz & Stegun 7.1.26 erf, |ε| < 2e-7).
fn phi(z: f32) -> f32 {
    let x = (z / std::f32::consts::SQRT_2).abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_7 + t * (1.421_413_8 + t * (-1.453_152 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-x * x).exp();
    0.5 * (1.0 + if z < 0.0 { -erf } else { erf })
}

/// Grey of a pixel at signed distance `d` (px, positive = inside the
/// shadow shape) from a straight shadow edge, on white.
fn expected_grey(d: f32, sigma: f32, alpha: f32) -> f32 {
    255.0 * (1.0 - alpha * phi(d / sigma))
}

/// The case from the bug report: a 160 × 110 px box at (30, 40), radius
/// 16 px, `box-shadow: 0 12px 20px rgba(0, 0, 0, 0.35)`, σ = 10 px.
const REPORT: &str = r#"<!doctype html><html><head><style>
@page { size: 220px 220px; margin: 0 }
html, body { margin: 0; background: #ffffff }
.box { position: absolute; left: 30px; top: 40px; width: 160px; height: 110px;
  border-radius: 16px; background: #2aea5b; box-shadow: 0 12px 20px rgba(0, 0, 0, 0.35); }
</style></head><body><div class="box"></div></body></html>"#;

/// `(x, y, expected grey)` along column 110 below the box (shadow edge at
/// y = 162) and row 100 left of it (edge at x = 30).
fn report_samples() -> Vec<(u32, u32, f32)> {
    let mut v = Vec::new();
    for y in [150_u32, 155, 162, 170, 181, 192, 200] {
        let d = 162.0 - (y as f32 + 0.5);
        v.push((110, y, expected_grey(d, 10.0, 0.35)));
    }
    for x in [29_u32, 25, 20, 15, 10, 2] {
        let d = (x as f32 + 0.5) - 30.0;
        v.push((x, 100, expected_grey(d, 10.0, 0.35)));
    }
    v
}

#[test]
fn preview_shadow_follows_the_gaussian() {
    let r = preview(REPORT);
    for (x, y, want) in report_samples() {
        let got = r.grey(x, y);
        assert!((got - want).abs() <= 4.0, "({x}, {y}): {got} vs CSS {want}");
    }
}

/// No hard edge: the fade below the box is smooth all the way out.
#[test]
fn preview_shadow_has_no_hard_edge() {
    let r = preview(REPORT);
    let col: Vec<f32> = (150..215).map(|y| r.grey(110, y)).collect();
    for pair in col.windows(2) {
        assert!(pair[1] >= pair[0] - 0.5, "fade not monotone: {col:?}");
        assert!(pair[1] - pair[0] <= 4.0, "step in the fade: {col:?}");
    }
    assert!(col.last().copied().unwrap_or(0.0) > 254.0);
}

/// The halo follows the rounded corner instead of filling a square:
/// pixel (12, 180), off the shadow shape's bottom-left corner, was 241
/// with the square halo; CSS leaves it white.
#[test]
fn preview_shadow_is_rounded() {
    let r = preview(REPORT);
    let corner = r.grey(12, 180);
    assert!(corner > 252.0, "corner {corner}");
}

/// Inset, spread, `color-mix()`, and the cut under a translucent box.
const CASES: &str = r#"<!doctype html><html><head><style>
@page { size: 400px 300px; margin: 0 }
html, body { margin: 0; background: #ffffff }
div { position: absolute; width: 100px; height: 100px; }
#inset { left: 20px; top: 20px; background: #ffffff; box-shadow: inset 0 0 0 10px #000000; }
#inset-blur { left: 150px; top: 20px; background: #ffffff; box-shadow: inset 0 0 20px rgba(0, 0, 0, 0.5); }
#mix { left: 280px; top: 20px; background: #ffffff; box-shadow: 0 0 0 10px color-mix(in srgb, #ff0000 50%, transparent); }
#cut { left: 20px; top: 170px; background: rgba(0, 0, 255, 0.2); box-shadow: 0 0 0 10px #000000; }
#spread { left: 170px; top: 170px; border-radius: 20px; background: #ffffff; box-shadow: 0 0 0 10px #000000; }
</style></head><body>
<div id="inset"></div><div id="inset-blur"></div><div id="mix"></div><div id="cut"></div><div id="spread"></div>
</body></html>"#;

/// `(x, y, expected grey)` along row 70 inside `#inset-blur` (box at
/// x = 150, `inset 0 0 20px rgba(0, 0, 0, .5)`, σ = 10 px): the hole is
/// the padding box itself, so at depth d the shadow is 1 − Φ(d / σ).
fn inset_blur_samples() -> Vec<(u32, u32, f32)> {
    [150_u32, 152, 155, 160, 165, 170, 180]
        .into_iter()
        .map(|x| {
            let d = x as f32 + 0.5 - 150.0;
            (x, 70, expected_grey(-d, 10.0, 0.5))
        })
        .collect()
}

#[test]
fn preview_inset_blur_follows_the_gaussian() {
    let r = preview(CASES);
    for (x, y, want) in inset_blur_samples() {
        let got = r.grey(x, y);
        assert!((got - want).abs() <= 4.0, "({x}, {y}): {got} vs CSS {want}");
    }
}

#[test]
fn preview_draws_inset_spread_mix_and_the_cut() {
    let r = preview(CASES);
    // Sharp inset ring: 10 px of black inside the padding box, white in.
    assert!(r.grey(25, 70) < 5.0, "inset ring");
    assert!(r.grey(70, 70) > 250.0, "inset hole");
    assert!(r.grey(15, 70) > 250.0, "nothing outside the box");
    // Blurred inset: dark at the padding edge, fading inwards.
    let edge = r.grey(151, 70);
    let mid = r.grey(200, 70);
    assert!(
        edge < 200.0 && mid > 250.0 && edge < r.grey(165, 70),
        "{edge} {mid}"
    );
    // `color-mix(in srgb, red 50%, transparent)` is red at half alpha.
    let p = r.px(275, 70);
    assert!(
        p[0] > 250 && (120..=136).contains(&p[1]) && (120..=136).contains(&p[2]),
        "{p:?}"
    );
    // The outer shadow is not drawn inside the border box: under the
    // translucent box the page shows through, tinted only by the box.
    let under = r.px(70, 220);
    assert!(
        under[0] > 195 && under[2] > 250,
        "shadow under the box: {under:?}"
    );
    assert!(r.grey(15, 220) < 5.0, "the spread ring itself");
    // Spread grows the radius: the ring's outer corner is rounded.
    assert!(r.grey(161, 161) > 250.0, "corner of the spread ring");
    assert!(r.grey(165, 220) < 5.0, "side of the spread ring");
}

/// An inset shadow sits inside the padding box: inside the border, with
/// the border's width taken off the corner radii.
const INSET_BORDER: &str = r#"<!doctype html><html><head><style>
@page { size: 200px 200px; margin: 0 }
html, body { margin: 0; background: #ffffff }
div { position: absolute; left: 20px; top: 20px; width: 100px; height: 100px;
  border: 10px solid #808080; border-radius: 40px; background: #ffffff;
  box-shadow: inset 0 0 0 10px #000000; }
</style></head><body><div></div></body></html>"#;

fn inset_border_square() -> String {
    INSET_BORDER.replace("border-radius: 40px; ", "")
}

#[test]
fn preview_inset_shadow_is_inside_the_border() {
    // Square corners first: row 80 has the border at 20..30, the ring at
    // 30..40, white from 40. (The rounded variant's border is drawn about
    // half its width outwards, by the border painter, which this test
    // does not cover.)
    let sq = preview(&inset_border_square());
    assert!(
        (sq.grey(25, 80) - 128.0).abs() < 4.0,
        "border {}",
        sq.grey(25, 80)
    );
    assert!(sq.grey(35, 80) < 5.0, "ring {}", sq.grey(35, 80));
    assert!(sq.grey(45, 80) > 250.0, "hole {}", sq.grey(45, 80));
    let r = preview(INSET_BORDER);
    assert!(r.grey(35, 80) < 5.0, "ring {}", r.grey(35, 80));
    assert!(r.grey(45, 80) > 250.0, "hole {}", r.grey(45, 80));
    // Padding-box corner radius 30 px, centred at (60, 60): its ring
    // follows the curve, so the point 5 px inside it on the diagonal is
    // black and the point 15 px inside it is white.
    let on = 60.0 - 25.0 * std::f32::consts::FRAC_1_SQRT_2;
    let off = 60.0 - 15.0 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(r.grey(on as u32, on as u32) < 40.0, "ring at the corner");
    assert!(r.grey(off as u32, off as u32) > 240.0, "hole at the corner");
}

/// `opacity` and the shadow colour's alpha multiply (`0.5 × 0.5`), and
/// `opacity: 0` hides the shadow.
const OPACITY: &str = r#"<!doctype html><html><head><style>
@page { size: 300px 150px; margin: 0 }
html, body { margin: 0; background: #ffffff }
div { position: absolute; top: 30px; width: 60px; height: 60px; box-shadow: 0 0 0 30px rgba(0, 0, 0, 0.5); }
#half { left: 30px; opacity: 0.5 }
#none { left: 180px; opacity: 0 }
</style></head><body><div id="half"></div><div id="none"></div></body></html>"#;

#[test]
fn preview_shadow_alpha_multiplies_opacity() {
    let r = preview(OPACITY);
    let ring = r.grey(15, 60);
    assert!((ring - 191.0).abs() <= 3.0, "ring {ring}");
    assert!(
        r.grey(165, 60) > 254.0,
        "opacity: 0 ring {}",
        r.grey(165, 60)
    );
}

/// The cut box moves with the page margins: on a first page with a wider
/// left margin the box's own area stays clear of its outer shadow.
const PAGE_MARGIN: &str = r#"<!doctype html><html><head><style>
@page { size: 300px 200px; margin: 20px }
@page :first { margin-left: 120px }
html, body { margin: 0; background: #ffffff }
div { width: 100px; height: 100px; box-shadow: 0 0 0 10px #000000; }
</style></head><body><div></div></body></html>"#;

#[test]
fn preview_shadow_cut_follows_page_margins() {
    let r = preview(PAGE_MARGIN);
    assert!(r.grey(115, 70) < 5.0, "ring {}", r.grey(115, 70));
    assert!(r.grey(170, 70) > 250.0, "box {}", r.grey(170, 70));
}

/// An inset shadow stays on its box's page when its offset moves the hole
/// above the page top.
const INSET_PAGE: &str = r#"<!doctype html><html><head><style>
@page { size: 200px 200px; margin: 0 }
html, body { margin: 0; background: #ffffff }
div { width: 100px; height: 100px; }
#second { break-before: page; box-shadow: inset 0 -10px 0 #000000; }
</style></head><body><div></div><div id="second"></div></body></html>"#;

#[test]
fn preview_inset_shadow_stays_on_its_page() {
    let first = preview_page(INSET_PAGE, 0);
    assert!(first.grey(50, 195) > 250.0, "nothing on page 1");
    let second = preview_page(INSET_PAGE, 1);
    // The hole moved up 10 px: a 10 px ring along the bottom.
    assert!(second.grey(50, 95) < 5.0, "ring {}", second.grey(50, 95));
    assert!(second.grey(50, 50) > 250.0, "hole {}", second.grey(50, 50));
}

/// Hostile lengths: an inset blur far wider than its box (or past the
/// `f32` range of any page) renders, fast and small, in both backends; an
/// outer one too large to rasterise is reported as W0031.
#[test]
fn huge_shadow_blurs_stay_bounded() {
    for decl in [
        "inset 0 0 3000pt #000",
        "inset 0 0 1e30pt #000",
        "0 0 1e30pt #000",
        "0 0 0 1e30pt #000",
    ] {
        let html = format!(
            "<!doctype html><html><head><style>@page {{ size: 200pt 200pt; margin: 0 }} \
             div {{ width: 100pt; height: 100pt; box-shadow: {decl}; }}</style></head>\
             <body><div></div></body></html>"
        );
        let start = std::time::Instant::now();
        let _ = preview(&html);
        let pdf = Engine::builder()
            .build()
            .expect("engine")
            .render(&html, "")
            .expect("pdf");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "{decl}: {:?}",
            start.elapsed()
        );
        let w0031 = pdf
            .diagnostics
            .iter()
            .any(|d| d.code == otisk::DiagCode::ShadowRasterLimitExceeded);
        assert_eq!(w0031, decl == "0 0 1e30pt #000", "{decl}: W0031 {w0031}");
    }
}

#[cfg(feature = "visual_regression")]
mod pdf {
    use super::*;
    use pdfium_render::prelude::*;

    fn pdf_raster(pdfium: &Pdfium, html: &str) -> Raster {
        pdf_raster_page(pdfium, html, 0)
    }

    fn pdf_raster_page(pdfium: &Pdfium, html: &str, index: u16) -> Raster {
        let pdf = Engine::builder()
            .build()
            .expect("engine")
            .render(html, "")
            .expect("pdf")
            .bytes;
        let doc = pdfium.load_pdf_from_byte_slice(&pdf, None).expect("load");
        let image = doc
            .pages()
            .get(i32::from(index))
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
    fn pdf_shadow_matches_css_and_the_preview() {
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
        let (pdf, ours) = (pdf_raster(&pdfium, REPORT), preview(REPORT));
        for (x, y, want) in report_samples() {
            let (got, prev) = (pdf.grey(x, y), ours.grey(x, y));
            assert!(
                (got - want).abs() <= 5.0,
                "PDF ({x}, {y}): {got} vs CSS {want}"
            );
            assert!(
                (got - prev).abs() <= 5.0,
                "PDF ({x}, {y}): {got} vs preview {prev}"
            );
        }
        let (pdf, ours) = (pdf_raster(&pdfium, CASES), preview(CASES));
        for (x, y, want) in inset_blur_samples() {
            let got = pdf.grey(x, y);
            assert!(
                (got - want).abs() <= 5.0,
                "PDF inset ({x}, {y}): {got} vs CSS {want}"
            );
        }
        for (x, y) in [
            (25, 70),
            (70, 70),
            (151, 70),
            (165, 70),
            (200, 70),
            (275, 70),
            (70, 220),
            (15, 220),
            (161, 161),
            (165, 220),
        ] {
            let (a, b) = (pdf.px(x, y), ours.px(x, y));
            for k in 0..3 {
                assert!(
                    (i32::from(a[k]) - i32::from(b[k])).abs() <= 8,
                    "({x}, {y}): PDF {a:?} vs preview {b:?}"
                );
            }
        }
        // Border, opacity, page margins and the page an inset shadow
        // lands on: the PDF draws them as the preview does.
        let square = inset_border_square();
        type Case<'a> = (&'a str, u16, &'a [(u32, u32)]);
        let cases: [Case; 6] = [
            (&square, 0, &[(25, 80), (35, 80), (45, 80)]),
            (INSET_BORDER, 0, &[(35, 80), (45, 80), (42, 42), (49, 49)]),
            (OPACITY, 0, &[(15, 60), (165, 60)]),
            (PAGE_MARGIN, 0, &[(115, 70), (170, 70)]),
            (INSET_PAGE, 0, &[(50, 195)]),
            (INSET_PAGE, 1, &[(50, 95), (50, 50)]),
        ];
        for (html, page, probes) in cases {
            let pdf = pdf_raster_page(&pdfium, html, page);
            let ours = preview_page(html, usize::from(page));
            for &(x, y) in probes {
                let (a, b) = (pdf.grey(x, y), ours.grey(x, y));
                assert!(
                    (a - b).abs() <= 8.0,
                    "page {page} ({x}, {y}): PDF {a} vs preview {b}"
                );
            }
        }
    }
}
