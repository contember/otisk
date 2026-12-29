//! Issue 234 (M5) — the last three CSS Masking 1 source kinds: a CSS
//! gradient, an external SVG used as an image, and a same-document
//! `url(#m)` naming an SVG `<mask>` element.
//!
//! With these the family is source-complete: every `mask-image` value the
//! engine has a model for now produces coverage, and the only shape left
//! raising `W0037 MaskDeclarationIgnored` on the *source* axis is an
//! `<image>` production there is no model for at all.
//!
//! ## What these tests assert, and why it is the plane and not a pixel
//!
//! Each source kind is asserted on the **coverage it actually paints** —
//! the decompressed `/DeviceGray` samples of the mask group's plane —
//! not on the presence of an `/SMask`. A mask that emits the right
//! dictionary over the wrong plane is the failure mode this lane keeps
//! finding, and it looks perfect in a pixel gate at 144 dpi.
//!
//! Two structural facts fall out of the plan's addendum and are pinned
//! here because they are what makes the two backends agree:
//!
//! * **The gradient is rasterised into the coverage plane, not emitted as
//!   a `/DeviceGray` shading.** The plan's §9 M5 proposed the shading; its
//!   own addendum argues against it. `mask-mode: match-source` on a
//!   gradient resolves to **alpha** (§A3), and a PDF shading carries no
//!   alpha; the preview has no sweep shader, so a `conic-gradient()` mask
//!   would be exact in print and a radial approximation on screen; and
//!   §A1.4 / §A5's rule is that the collapse to coverage happens in one
//!   engine function, not once in the RIP and once in tiny-skia.
//! * **An SVG is rendered and then collapsed**, for the same reason: a
//!   Form XObject spliced into the luminosity group would hand the
//!   luminance formula to the RIP, which cannot read alpha at all.
//!
//! The `url(#m)` rows are the ones M4 explicitly could not do. M4 gave
//! `used_mask_mode` an `svg_mask_type` parameter and passed `None` from
//! every call site; this file pins that the real `usvg::MaskType` now
//! arrives, in both flavours, and that an explicitly declared `mask-mode`
//! still overrides it.

use otisk::asset::{AssetResolver, FetchError};
use otisk::{DiagCode, Engine};

/// A 200×120 pt page holding one 100×60 pt block. 100 pt at the mask
/// plane's 300 dpi is 417 px and 60 pt is 250 px — the numbers the
/// density assertions below quote.
const CSS_BASE: &str = "@page { size: 200pt 120pt; margin: 0 } \
                        body { margin: 0 } \
                        div { width: 100pt; height: 60pt; background: #000 }";

const HTML: &str = "<!doctype html><html><body><div>banner</div></body></html>";

/// A 4×1 user-unit SVG: the left half painted 50 % gray at full opacity,
/// the right half not painted at all.
///
/// The three coverage answers it can give are all different, which is the
/// point — luminance reads 128 on the left, alpha reads 255, and both
/// read 0 on the right. A test that used black-on-transparent could not
/// tell an alpha read from a luminance one.
const SHAPE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="1" viewBox="0 0 4 1"><rect x="0" y="0" width="2" height="1" fill="#808080"/></svg>"##;

struct SvgResolver;

impl AssetResolver for SvgResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if url == "shape.svg" {
            Ok(SHAPE_SVG.as_bytes().to_vec())
        } else {
            Err(FetchError::NotFound)
        }
    }
}

fn render_html(html: &str, css_extra: &str) -> (Vec<u8>, Vec<otisk::Diagnostic>) {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(SvgResolver))
        .build()
        .expect("engine builds");
    let out = engine
        .render(html, &format!("{CSS_BASE} div {{ {css_extra} }}"))
        .expect("render succeeds");
    (out.bytes, out.diagnostics)
}

fn render(css_extra: &str) -> (Vec<u8>, Vec<otisk::Diagnostic>) {
    render_html(HTML, css_extra)
}

fn find_bytes(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len())
        .position(|w| w == needle.as_bytes())
}

/// The decompressed samples of the soft mask's `/DeviceGray` coverage
/// plane, with its pixel dimensions.
fn coverage_plane(pdf: &[u8]) -> (u32, u32, Vec<u8>) {
    let at = find_bytes(pdf, "/ColorSpace /DeviceGray")
        .expect("the emitted PDF must carry a /DeviceGray coverage plane");
    let head = String::from_utf8_lossy(&pdf[at.saturating_sub(120)..at]).into_owned();
    let number = |key: &str| -> u32 {
        let k = head
            .rfind(key)
            .unwrap_or_else(|| panic!("{key} in {head:?}"));
        head[k + key.len()..]
            .split_whitespace()
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{key} value in {head:?}"))
    };
    let start = at + find_bytes(&pdf[at..], "stream\n").expect("a stream follows") + 7;
    let end = start + find_bytes(&pdf[start..], "\nendstream").expect("endstream");
    let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..end]).expect("inflate");
    (number("/Width "), number("/Height "), bytes)
}

fn has_soft_mask(pdf: &[u8]) -> bool {
    find_bytes(pdf, "/S /Luminosity").is_some()
}

fn warns(diagnostics: &[otisk::Diagnostic]) -> usize {
    diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::MaskDeclarationIgnored)
        .count()
}

/// Sample the plane at a horizontal fraction of its middle row.
fn at_fraction(width: u32, height: u32, bytes: &[u8], fx: f32) -> u8 {
    let x = ((width as f32 - 1.0) * fx).round() as u32;
    let y = height / 2;
    bytes[(y * width + x) as usize]
}

// ---------------------------------------------------------------------
// 1. CSS gradients
// ---------------------------------------------------------------------

/// A `linear-gradient()` mask paints a coverage ramp, at 300 dpi.
///
/// The density is asserted directly rather than left to a pixel gate,
/// because the plan measured that a `visual_regression` fixture at
/// 144 dpi **cannot distinguish a 72 dpi mask plane from a 600 dpi one**
/// (§A2.2b): the trend is flat, so a too-coarse plane would look green
/// forever. 100 pt × 60 pt at 300 dpi is 417 × 250 px.
#[test]
fn a_linear_gradient_mask_paints_a_300_dpi_coverage_ramp() {
    let (pdf, diagnostics) = render(
        "mask-image: linear-gradient(to right, #000, #fff); \
                                     mask-mode: luminance;",
    );
    assert_eq!(warns(&diagnostics), 0, "a painted mask must not warn");
    assert!(has_soft_mask(&pdf), "a gradient mask must emit a soft mask");
    let (w, h, bytes) = coverage_plane(&pdf);
    assert_eq!(
        (w, h),
        (417, 250),
        "the plane must be the 100x60 pt tile at 300 dpi (masking plan §A2.4)",
    );
    assert_eq!(bytes.len(), (w * h) as usize);
    assert!(
        at_fraction(w, h, &bytes, 0.0) <= 2,
        "the black end of a luminance ramp must cut everything",
    );
    assert!(
        at_fraction(w, h, &bytes, 1.0) >= 253,
        "the white end must keep everything",
    );
    // Monotone across the row, and constant down the column: the two
    // properties that distinguish a gradient from a smear.
    let row: Vec<u8> = (0..w).map(|x| bytes[(h / 2 * w + x) as usize]).collect();
    assert!(
        row.windows(2).all(|p| p[1] >= p[0]),
        "a `to right` ramp must never decrease left-to-right",
    );
    assert_eq!(
        bytes[10],
        bytes[(200 * w + 10) as usize],
        "a `to right` ramp must be constant down a column",
    );
}

/// `mask-mode: match-source` on a gradient reads its **alpha**, not its
/// luminance — the counter-intuitive row of the §4 table, measured
/// against Chrome (plan §A3).
///
/// Both halves are asserted because either one alone passes for the wrong
/// implementation: an engine that read luminance would give the first
/// declaration a ramp (it has one) and the second a flat plane.
#[test]
fn match_source_on_a_gradient_reads_alpha_not_luminance() {
    // Opaque black to opaque white: a full *luminance* ramp and a
    // completely flat *alpha*. Under the initial `mask-mode` it must
    // cover uniformly — i.e. mask nothing.
    let (pdf, _) = render("mask-image: linear-gradient(to right, #000, #fff);");
    let (w, h, bytes) = coverage_plane(&pdf);
    assert!(
        bytes.iter().all(|v| *v == 255),
        "an opaque gradient under match-source is uniformly opaque coverage; \
         got {}..{}",
        bytes.iter().min().copied().unwrap_or(0),
        bytes.iter().max().copied().unwrap_or(0),
    );
    // Black to transparent black: no luminance ramp at all (both ends
    // are black), a full alpha ramp. Under the same initial mode it must
    // fade. (Spelled `rgba(0,0,0,0)` rather than `transparent`: the
    // engine's gradient parser does not accept the `transparent` keyword
    // as a stop colour, in `background-image` either, so such a
    // declaration falls through to `MaskSource::Unsupported` and fails
    // closed with `W0037` — which is at least the safe direction.)
    let (pdf, _) = render("mask-image: linear-gradient(to right, #000, rgba(0,0,0,0));");
    let (w2, h2, ramp) = coverage_plane(&pdf);
    assert_eq!((w, h), (w2, h2));
    assert!(
        at_fraction(w2, h2, &ramp, 0.0) >= 253 && at_fraction(w2, h2, &ramp, 1.0) <= 2,
        "the alpha ramp must run 255 -> 0 left to right",
    );
    // …and reading that same declaration as luminance cuts everything,
    // because premultiplied black stays black all the way along.
    let (pdf, _) =
        render("mask-image: linear-gradient(to right, #000, rgba(0,0,0,0)); mask-mode: luminance;");
    let (_, _, dark) = coverage_plane(&pdf);
    assert!(
        dark.iter().all(|v| *v == 0),
        "a black-to-transparent ramp has no luminance anywhere",
    );
}

/// A gradient's coverage is interpolated **linearly in the collapsed
/// value**, which is exact under CSS's premultiplied stop interpolation.
///
/// `luma(r,g,b)·a` equals `luma` of the premultiplied channels, and both
/// the premultiplied channels and the alpha are linear in the ramp
/// parameter — so the midpoint of a 0→255 ramp is 128, not something the
/// interpolation space made up. Asserting the midpoint is what would
/// catch a straight-alpha interpolation or a linear-light detour.
#[test]
fn gradient_coverage_interpolates_linearly() {
    let (pdf, _) = render(
        "mask-image: linear-gradient(to right, #000, #fff); \
                           mask-mode: luminance;",
    );
    let (w, h, bytes) = coverage_plane(&pdf);
    let mid = at_fraction(w, h, &bytes, 0.5);
    assert!(
        (i32::from(mid) - 128).abs() <= 2,
        "the midpoint of a black->white luminance ramp must be ~128; got {mid}",
    );
}

/// A `radial-gradient()` mask cuts a disc, and a `conic-gradient()` mask
/// sweeps — both painted, neither warned about.
///
/// Conic is worth its own row: PDF has no angular shading type and the
/// raster preview has no sweep shader, so the *background* conic path is
/// exact in print and a documented radial approximation on screen.
/// Evaluating the sweep into one shared coverage plane is what makes a
/// conic **mask** agree between the backends — strictly better than the
/// background path manages, and the reason conic is painted here rather
/// than left failing closed.
#[test]
fn radial_and_conic_gradient_masks_paint_their_own_shape() {
    let (pdf, diagnostics) = render(
        "mask-image: radial-gradient(circle closest-side, #fff, #000); mask-mode: luminance;",
    );
    assert_eq!(warns(&diagnostics), 0);
    let (w, h, bytes) = coverage_plane(&pdf);
    let centre = bytes[(h / 2 * w + w / 2) as usize];
    let corner = bytes[0];
    assert!(
        centre >= 250 && corner <= 5,
        "a radial mask must keep the centre and cut the corner; got {centre} / {corner}",
    );

    let (pdf, diagnostics) =
        render("mask-image: conic-gradient(#fff 0turn, #000 1turn); mask-mode: luminance;");
    assert_eq!(warns(&diagnostics), 0, "a conic mask must not warn");
    let (w, _h, bytes) = coverage_plane(&pdf);
    // Just past 12 o'clock is the start of the sweep (coverage ~255);
    // just before it, the end (~0). Sampling either side of the seam is
    // what proves the parameter is an *angle* and not a radius.
    let cx = (w / 2) as usize;
    let just_after = bytes[(2 * w) as usize + cx + 20];
    let just_before = bytes[(2 * w) as usize + cx - 20];
    assert!(
        i32::from(just_after) > i32::from(just_before) + 100,
        "the conic sweep must jump across 12 o'clock; got {just_before} -> {just_after}",
    );
}

// ---------------------------------------------------------------------
// 2. An external SVG used as an image
// ---------------------------------------------------------------------

/// `mask-image: url(shape.svg)` paints, reading the rendered artwork's
/// **alpha** under the initial `mask-mode` and its luminance under an
/// explicit one.
///
/// M4 closed a hole here: M3 let an external `url(...)` through the
/// predicate on its URL scheme and then failed to build a plane for it,
/// so the element rendered unmasked with no diagnostic. M5 builds the
/// plane, and the two modes reading *different* values off the same file
/// is what shows the collapse is the shared one rather than whatever
/// resvg happened to leave in the buffer.
#[test]
fn an_svg_image_source_paints_its_alpha_and_its_luminance() {
    let geometry = "mask-repeat: no-repeat; mask-size: 100% 100%;";
    let (pdf, diagnostics) = render(&format!("mask-image: url(shape.svg); {geometry}"));
    assert_eq!(warns(&diagnostics), 0, "an SVG mask source must not warn");
    assert!(has_soft_mask(&pdf));
    let (w, h, bytes) = coverage_plane(&pdf);
    assert_eq!((w, h), (417, 250), "the SVG renders onto the 300 dpi tile");
    assert!(
        at_fraction(w, h, &bytes, 0.25) >= 250,
        "the painted half is fully opaque, so `match-source` reads 255",
    );
    assert!(
        at_fraction(w, h, &bytes, 0.75) <= 2,
        "the unpainted half has no alpha at all",
    );

    let (pdf, _) = render(&format!(
        "mask-image: url(shape.svg); mask-mode: luminance; {geometry}"
    ));
    let (w, h, bytes) = coverage_plane(&pdf);
    let left = at_fraction(w, h, &bytes, 0.25);
    assert!(
        (i32::from(left) - 128).abs() <= 3,
        "50% gray is luminance ~128, not 255; got {left}",
    );
    assert!(
        at_fraction(w, h, &bytes, 0.75) <= 2,
        "the unpainted half has no luminance either",
    );
}

// ---------------------------------------------------------------------
// 3. A same-document `url(#m)` SVG <mask> element
// ---------------------------------------------------------------------

/// A carrier that parks a `<mask>` in the document without rendering
/// anything, which is how the feature is actually authored.
fn carrier(mask_type: &str) -> String {
    format!(
        "<!doctype html><html><body>\
         <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\" \
              viewBox=\"0 0 4 1\">\
           <mask id=\"m\"{mask_type}>\
             <rect x=\"0\" y=\"0\" width=\"2\" height=\"1\" fill=\"#808080\"/>\
           </mask>\
         </svg>\
         <div>banner</div></body></html>"
    )
}

/// `mask-image: url(#m)` under `mask-mode: match-source` resolves the
/// channel from the **referenced element's own `mask-type`** — the one
/// row of the §4 table M4 could not fill.
///
/// M4 gave `used_mask_mode` its `svg_mask_type` parameter and passed
/// `None` from every call site, so this row answered "not resolvable
/// here". Both flavours are asserted because they read the *same* pixels
/// and must disagree about them: 50 % gray at full opacity is luminance
/// 128 and alpha 255.
#[test]
fn a_same_document_mask_element_resolves_its_own_mask_type() {
    // SVG's default is `mask-type: luminance`.
    let (pdf, diagnostics) = render_html(&carrier(""), "mask-image: url(#m);");
    assert_eq!(warns(&diagnostics), 0, "a `url(#m)` mask must not warn");
    assert!(has_soft_mask(&pdf), "…and must paint: {diagnostics:?}");
    let (w, h, bytes) = coverage_plane(&pdf);
    let left = at_fraction(w, h, &bytes, 0.25);
    assert!(
        (i32::from(left) - 128).abs() <= 3,
        "the default mask-type is luminance, so 50% gray reads ~128; got {left}",
    );

    // …and `mask-type="alpha"` on the same artwork reads 255.
    let (pdf, diagnostics) = render_html(&carrier(" mask-type=\"alpha\""), "mask-image: url(#m);");
    assert_eq!(warns(&diagnostics), 0);
    let (w, h, bytes) = coverage_plane(&pdf);
    assert!(
        at_fraction(w, h, &bytes, 0.25) >= 250,
        "`mask-type: alpha` on the same fully-opaque artwork reads 255",
    );
    assert!(
        at_fraction(w, h, &bytes, 0.75) <= 2,
        "…and the unpainted half is still cut away",
    );
}

/// An explicitly declared `mask-mode` overrides the referenced element's
/// `mask-type`, in **both** directions — measured against Chrome, plan
/// §A3.3. `mask-type` is consulted only under `match-source`.
#[test]
fn an_explicit_mask_mode_overrides_the_elements_mask_type() {
    // `mask-type: alpha` element, read as luminance because the CSS says
    // so: 128, not 255.
    let (pdf, _) = render_html(
        &carrier(" mask-type=\"alpha\""),
        "mask-image: url(#m); mask-mode: luminance;",
    );
    let (w, h, bytes) = coverage_plane(&pdf);
    let left = at_fraction(w, h, &bytes, 0.25);
    assert!(
        (i32::from(left) - 128).abs() <= 3,
        "`mask-mode: luminance` must win over `mask-type=alpha`; got {left}",
    );

    // …and the reverse: a luminance element read as alpha.
    let (pdf, _) = render_html(&carrier(""), "mask-image: url(#m); mask-mode: alpha;");
    let (w, h, bytes) = coverage_plane(&pdf);
    assert!(
        at_fraction(w, h, &bytes, 0.25) >= 250,
        "`mask-mode: alpha` must win over the default `mask-type: luminance`",
    );
}

/// A `url(#m)` that names no `<mask>` in the document leaves the element
/// unmasked and says **nothing**.
///
/// CSS Masking 1 is explicit that an invalid mask reference means "not
/// masked" — it is not a declaration the engine dropped, so `W0037` would
/// be a false alarm, and a false alarm is how a true one gets filtered out
/// of a build log. It is not `W0011` either: nothing was fetched.
#[test]
fn an_unresolvable_fragment_is_unmasked_and_silent() {
    let (pdf, diagnostics) = render_html(&carrier(""), "mask-image: url(#nosuchmask);");
    assert!(
        !has_soft_mask(&pdf),
        "there is no such mask element, so nothing may be painted",
    );
    assert_eq!(
        warns(&diagnostics),
        0,
        "an unresolvable fragment is not-masked, not unsupported: {diagnostics:?}",
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.code == DiagCode::ImageLoadFailed)
            .count(),
        0,
        "…and nothing was fetched, so nothing failed to load: {diagnostics:?}",
    );
}

// ---------------------------------------------------------------------
// 4. What the construction still is, for every new source kind
// ---------------------------------------------------------------------

/// Every M5 source kind emits the same construction M3 settled on: an
/// `/S /Luminosity` group over an opaque-gray plane, never `/S /Alpha`.
///
/// The addendum's three independent reasons all still apply — `/BM`
/// cannot express `intersect` on partially transparent layers, `/BM` is a
/// no-op inside an alpha group, and pdfium (the renderer behind this
/// repo's goldens) disagrees with mupdf and Ghostscript by up to 192/255
/// on partial-alpha blending in a mask group. A new source kind that
/// reached for `/S /Alpha` because "the mode resolved to alpha" would
/// undo all three.
#[test]
fn every_new_source_kind_emits_a_luminosity_group_over_a_gray_plane() {
    let cases = [
        (
            "a gradient",
            "mask-image: linear-gradient(#000, #fff); mask-mode: luminance;".to_owned(),
            HTML.to_owned(),
        ),
        (
            "an SVG image",
            "mask-image: url(shape.svg); mask-size: 100% 100%;".to_owned(),
            HTML.to_owned(),
        ),
        (
            "a url(#m) mask element",
            "mask-image: url(#m);".to_owned(),
            carrier(""),
        ),
    ];
    for (what, css, html) in cases {
        let (pdf, _) = render_html(&html, &css);
        let hay = String::from_utf8_lossy(&pdf).into_owned();
        assert!(
            hay.contains("/S /Luminosity") && hay.contains("/BC [0]"),
            "{what} must be a luminosity group with a black backdrop",
        );
        assert!(
            !hay.contains("/S /Alpha"),
            "{what} must never emit an alpha soft mask",
        );
        assert!(
            hay.contains("/CS /DeviceGray"),
            "{what}'s group must blend in DeviceGray",
        );
        assert!(
            !hay.contains("/Interpolate"),
            "{what}'s plane must not opt into bilinear reconstruction",
        );
    }
}

/// The shapes M5 does **not** paint still fail closed.
///
/// After M5 nothing is left on the *source* axis except an `<image>`
/// production the engine has no model for — and M6 and M7 have since
/// emptied the other two axes as well: `mask-clip: no-clip` paints
/// (`issue_234_m6_mask_boxes.rs`), and so do multi-layer stacks under
/// every one of the four `mask-composite` operators
/// (`issue_234_m7_mask_composite.rs`). What is left is the permanent
/// pair, and both rows are the same `MaskSourceKind::NoImage` seen from
/// two sides: a source the engine cannot model, and a layer that
/// declares no source at all.
#[test]
fn what_m5_does_not_paint_still_raises_w0037() {
    const CASES: &[(&str, &str)] = &[
        (
            "an <image> function with no model — never paintable",
            "mask-image: image-set(\"m.png\" 1x);",
        ),
        (
            "a stack with a sourceless layer — nothing paints \"nothing\"",
            "mask-image: linear-gradient(#000, #fff), none;",
        ),
    ];
    for (why, css) in CASES {
        let (pdf, diagnostics) = render(css);
        assert_eq!(warns(&diagnostics), 1, "W0037 must still fire for {why}");
        assert!(
            !has_soft_mask(&pdf),
            "…and {why} must not be half-painted either",
        );
    }
}
