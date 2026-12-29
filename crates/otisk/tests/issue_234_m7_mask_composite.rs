//! Issue 234 (M7) — multi-layer mask stacks and all four
//! `mask-composite` operators, asserted as *composited coverage* and as
//! emitted bytes.
//!
//! ## What the addendum settled, and why it decides the construction
//!
//! The masking plan's 2026-09-13 addendum (§A1, §A4, §A5) measured all
//! four operators across mupdf, Ghostscript **and pdfium**:
//!
//! | operator | construction | measured error |
//! |---|---|---|
//! | `add` | `/BM /Screen` inside the luminosity group | ≤ 1.7/255 |
//! | `exclude` | `/BM /Exclusion` inside the luminosity group | ≤ 1.7/255 |
//! | `intersect` | the boundary layer painted under a **nested** luminosity soft mask over the below-stack | ≤ 1.7/255 |
//! | `subtract` | the same, plus an inverting `/TR` | ≤ 1.7/255 |
//!
//! Two things it ruled *out*, and both are asserted here as negatives:
//!
//! * **`/BM /Multiply` is not `intersect`.** No separable blend function
//!   can be, once a layer is partially transparent; measured off by up to
//!   255/255, and pdfium disagrees with the two RIPs about it by 192/255.
//!   The engine must never emit it inside a mask group.
//! * **`/S /Alpha` makes `/BM` inoperative**, so every operator would
//!   silently degrade to `add`. Every layer's coverage is collapsed to an
//!   opaque gray in one `/S /Luminosity` group instead.
//!
//! ## What "composited coverage" is measured against
//!
//! `otisk_image::composite_coverage` is the one definition of the four
//! operators in the engine, pinned against the closed form in its own
//! crate's unit tests. Here:
//!
//! * the **preview** path is measured on real pixels for every operator
//!   over the spike's own `(d, s)` grid;
//! * the **PDF** path is measured on real pixels too, through pdfium —
//!   the renderer that makes this repo's goldens — in
//!   [`the_pdf_path_composites_every_operator_to_its_closed_form`], which
//!   degrades to a skip where pdfium is absent;
//! * and the two are asserted to agree patch for patch.

use otisk::asset::{AssetResolver, FetchError};
use otisk::image::MaskComposite;
use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

// ---------------------------------------------------------------------
// Fixture plumbing
// ---------------------------------------------------------------------

/// Minimal RGB8 PNG encoder — one IDAT, filter type 0 per row.
fn png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    fn chunk(tag: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut crc_input = tag.to_vec();
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        out
    }
    let row_len = width as usize * 3;
    let mut raw = Vec::with_capacity((row_len + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgb[y * row_len..(y + 1) * row_len]);
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&chunk(b"IDAT", &otisk::pdf::deflate::encode(&raw)));
    out.extend_from_slice(&chunk(b"IEND", &[]));
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Serves `g<v>.png` as a 1×1 opaque gray of value `v`, for any `v`.
///
/// A 1×1 source stretched over the box by `mask-size: 100% 100%` gives a
/// patch of exactly one coverage value, which is what makes a rendered
/// pixel readable as a mask value. Under `mask-mode: luminance` the
/// Rec.709 coefficients sum to 1, so a neutral sample's coverage *is* its
/// own byte.
struct GrayResolver;

impl AssetResolver for GrayResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let v: u8 = url
            .strip_prefix("g")
            .and_then(|r| r.strip_suffix(".png"))
            .and_then(|n| n.parse().ok())
            .ok_or(FetchError::NotFound)?;
        Ok(png_rgb(1, 1, &[v, v, v]))
    }
}

fn engine() -> Engine {
    Engine::builder()
        .with_asset_resolver(Box::new(GrayResolver))
        .build()
        .expect("engine builds")
}

#[cfg(feature = "raster-preview")]
/// The spike's own grid (masking plan §A4.1): `d` is the accumulated
/// coverage of the layer below, `s` the upper layer's own coverage.
const D_GRID: [u8; 5] = [0, 64, 128, 191, 255];
#[cfg(feature = "raster-preview")]
const S_GRID: [u8; 4] = [64, 128, 191, 255];

#[cfg(feature = "raster-preview")]
/// The 20 `(d, s)` patches, in the order they are stacked down the page.
fn patches() -> Vec<(u8, u8)> {
    let mut out = Vec::with_capacity(20);
    for d in D_GRID {
        for s in S_GRID {
            out.push((d, s));
        }
    }
    out
}

#[cfg(feature = "raster-preview")]
/// The closed form CSS Masking 1 §4.5 defines, computed in floating point
/// straight from the spec text rather than through the engine's own
/// integer function — so this file's oracle is the specification and not
/// the implementation.
fn closed_form(op: MaskComposite, d: u8, s: u8) -> f32 {
    let (d, s) = (f32::from(d) / 255.0, f32::from(s) / 255.0);
    255.0
        * match op {
            MaskComposite::Add => s + d - s * d,
            MaskComposite::Subtract => s * (1.0 - d),
            MaskComposite::Intersect => s * d,
            MaskComposite::Exclude => s + d - 2.0 * s * d,
        }
}

fn op_keyword(op: MaskComposite) -> &'static str {
    match op {
        MaskComposite::Add => "add",
        MaskComposite::Subtract => "subtract",
        MaskComposite::Intersect => "intersect",
        MaskComposite::Exclude => "exclude",
    }
}

#[cfg(feature = "raster-preview")]
/// Page geometry of the measurement sheet, in points.
const PATCH_W: f32 = 100.0;
#[cfg(feature = "raster-preview")]
const PATCH_H: f32 = 10.0;
#[cfg(feature = "raster-preview")]
const PAGE_W: f32 = 120.0;

#[cfg(feature = "raster-preview")]
/// A one-page measurement sheet for one operator.
///
/// Each of the 20 patches is a black block under a **two-layer** mask
/// whose lower layer has coverage `d` and whose upper layer has coverage
/// `s`. The upper layer carries the operator under test and the lower one
/// carries `add` — `mask-composite: <op>, add`, cycled per CSS Masking 1
/// §3.10, with the *first* list entry belonging to the *top* layer. Giving
/// both layers the operator would make `intersect` composite the bottom
/// layer against transparent black and erase the whole patch, which
/// measures nothing.
///
/// A 21st, unmasked patch supplies the "full coverage" reference, and the
/// 20 pt column to the right of every patch supplies the "no coverage"
/// one; reading the two out of the same sheet is what makes the
/// measurement independent of how the RIP renders `#000` under the
/// output intent.
fn sheet(op: MaskComposite) -> (String, String) {
    let rows = patches();
    let page_h = (rows.len() + 1) as f32 * PATCH_H;
    let mut css = format!(
        "@page {{ size: {PAGE_W}pt {page_h}pt; margin: 0 }} \
         body {{ margin: 0 }} \
         div {{ width: {PATCH_W}pt; height: {PATCH_H}pt; background: #000 }} "
    );
    let keyword = op_keyword(op);
    for (idx, (d, s)) in rows.iter().enumerate() {
        css.push_str(&format!(
            ".p{idx} {{ mask-image: url(g{s}.png), url(g{d}.png); \
             mask-mode: luminance; mask-repeat: no-repeat; \
             mask-size: 100% 100%; mask-composite: {keyword}, add; }} "
        ));
    }
    let mut html = String::from("<!doctype html><html><body>");
    for idx in 0..rows.len() {
        html.push_str(&format!("<div class=\"p{idx}\"></div>"));
    }
    // The unmasked reference row.
    html.push_str("<div></div></body></html>");
    (html, css)
}

#[cfg(feature = "raster-preview")]
/// Turn a sampled ink level into a mask value on the 0..=255 scale, given
/// the sheet's own paper and full-ink references.
fn coverage_from(sample: f32, paper: f32, ink: f32) -> f32 {
    255.0 * (paper - sample) / (paper - ink)
}

// ---------------------------------------------------------------------
// The emitted construction, per operator
// ---------------------------------------------------------------------

fn render_two_layer(op: MaskComposite) -> Vec<u8> {
    let keyword = op_keyword(op);
    let css = format!(
        "@page {{ size: 120pt 40pt; margin: 0 }} body {{ margin: 0 }} \
         div {{ width: 100pt; height: 20pt; background: #000; \
         mask-image: url(g255.png), url(g128.png); mask-mode: luminance; \
         mask-repeat: no-repeat; mask-size: 100% 100%; \
         mask-composite: {keyword}, add; }}"
    );
    engine()
        .render("<!doctype html><html><body><div></div></body></html>", &css)
        .expect("render succeeds")
        .bytes
}

/// `pdf` as text, with its streams inflated so content-stream operators
/// are searchable alongside the object dictionaries.
fn text(pdf: &[u8]) -> String {
    String::from_utf8_lossy(&pdf_streams::inflate_streams(pdf)).into_owned()
}

/// How many `/S /Luminosity` occurrences a two-layer stack under `op`
/// emits. Used as a *relative* baseline: the un-nested operators are the
/// reference and `intersect` / `subtract` must add exactly one.
fn luminosity_groups(op: MaskComposite) -> usize {
    text(&render_two_layer(op))
        .matches("/S /Luminosity")
        .count()
}

/// `add` composites inside one group with `/BM /Screen` — no nesting, no
/// second form XObject.
///
/// Screen is `s + d - s*d`, which is CSS's `add` **exactly, for every
/// layer alpha** (masking plan §A1.2: the group's `alpha_r` cancels out of
/// PDF's compositing formula for this blend function).
#[test]
fn add_composites_with_bm_screen_in_one_group() {
    let hay = text(&render_two_layer(MaskComposite::Add));
    assert!(
        hay.contains("/BM_Screen"),
        "the `add` layer must set /BM_Screen"
    );
    assert!(
        hay.contains("/BM /Screen"),
        "the mask group's own ExtGState must carry /BM /Screen",
    );
    assert!(!hay.contains("/TR"), "`add` needs no transfer function",);
}

/// `exclude` composites inside one group with `/BM /Exclusion`.
#[test]
fn exclude_composites_with_bm_exclusion_in_one_group() {
    let hay = text(&render_two_layer(MaskComposite::Exclude));
    assert!(
        hay.contains("/BM_Exclusion"),
        "the `exclude` layer must set /BM_Exclusion"
    );
    assert!(hay.contains("/BM /Exclusion"));
    assert!(!hay.contains("/TR"));
}

/// `intersect` is a **nested** luminosity soft mask over the below-stack,
/// and specifically NOT `/BM /Multiply`.
///
/// The nested form gives `alpha_r * C_r = a_s * G_s * d = s * d`
/// regardless of the source's own alpha, which is what makes it immune to
/// the partial-alpha error `/BM /Multiply` carries (up to 255/255) and to
/// the 192/255 pdfium-vs-RIP disagreement about that construction.
#[test]
fn intersect_nests_a_luminosity_soft_mask_and_never_multiplies() {
    let hay = text(&render_two_layer(MaskComposite::Intersect));
    assert!(
        !hay.contains("/BM /Multiply"),
        "`/BM /Multiply` is not `intersect` — see the module docstring",
    );
    // Exactly one luminosity group more than the un-nested `add` case.
    // (The baseline is two occurrences, not one: the page's `/Resources`
    // and the masked content group's own both carry the `/SMask`
    // ExtGState that names the outer mask form.)
    assert_eq!(
        hay.matches("/S /Luminosity").count(),
        luminosity_groups(MaskComposite::Add) + 1,
        "`intersect` must nest exactly one further luminosity soft mask",
    );
    assert!(
        hay.contains("/MSKS0_1"),
        "the nested soft mask must be installed by the segment's own ExtGState",
    );
    assert!(
        !hay.contains("/TR"),
        "without a transfer function the nested construction is exactly `s*d`",
    );
    assert!(
        !hay.contains("/S /Alpha"),
        "every mask group is a luminosity group",
    );
}

/// `subtract` is the same nesting plus an inverting `/TR`, and that
/// function is **Type 2** — `C0 [1] C1 [0] N 1`.
///
/// The plan body's §1.5 said an inverting transfer function needs a
/// Type-0 sampled or Type-4 PostScript function. It does not: `1 - x` is
/// an exponential interpolation between 1 and 0 with exponent 1, measured
/// working in all three renderers and gate-clean under both conformance
/// lanes (§A4.2). veraPDF's `[6.2.5/1] PDExtGState containsTR == false`
/// does not fire because the key is on the `/SMask` sub-dictionary, not on
/// the ExtGState.
#[test]
fn subtract_nests_the_same_mask_under_a_type_2_inverting_transfer() {
    let hay = text(&render_two_layer(MaskComposite::Subtract));
    assert!(!hay.contains("/BM /Multiply"));
    assert_eq!(
        hay.matches("/S /Luminosity").count(),
        luminosity_groups(MaskComposite::Add) + 1,
    );
    assert!(
        hay.contains("/TR "),
        "`subtract` must install a transfer function on the nested soft mask",
    );
    let expected = "/FunctionType 2\n  /Domain [0 1]\n  /Range [0 1]\n  \
                    /C0 [1]\n  /C1 [0]\n  /N 1";
    assert!(
        hay.contains(expected),
        "the inverting `/TR` must be exactly `y = 1 - x` as a Type-2 \
         exponential function; emitted objects:\n{}",
        hay.split("/FunctionType").nth(1).map_or_else(
            || "<no function object at all>".to_owned(),
            |s| format!("/FunctionType{}", &s[..s.len().min(200)])
        ),
    );
}

/// The one shared `/TR` object serves every `subtract` boundary in the
/// document, and a document with no `subtract` has none at all.
#[test]
fn the_inverting_transfer_is_one_object_per_document() {
    let css = "@page { size: 120pt 60pt; margin: 0 } body { margin: 0 } \
               div { width: 100pt; height: 20pt; background: #000; \
               mask-image: url(g255.png), url(g128.png); mask-mode: luminance; \
               mask-repeat: no-repeat; mask-size: 100% 100%; \
               mask-composite: subtract, add; }";
    let pdf = engine()
        .render(
            "<!doctype html><html><body><div></div><div></div></body></html>",
            css,
        )
        .expect("render succeeds")
        .bytes;
    assert_eq!(
        text(&pdf).matches("/FunctionType 2").count(),
        1,
        "two `subtract` masks must share one inverting transfer function",
    );
    assert_eq!(
        text(&render_two_layer(MaskComposite::Add))
            .matches("/FunctionType 2")
            .count(),
        0,
        "a document with no `subtract` must not emit one at all",
    );
}

/// A stack of one costs nothing: the mask group is exactly the shape M3
/// and M4 emitted — one plane named `/MSKP0`, a `/Resources` dict holding
/// only `/XObject`, no `/ExtGState`, no second form, no `/TR`.
///
/// This is the structural half of the byte-identity claim; the other half
/// is the whole-file SHA-256 recorded in the commit message, taken by
/// rendering the same declaration against the M4 tree.
#[test]
fn a_stack_of_one_emits_the_pre_m7_mask_group_verbatim() {
    let css = "@page { size: 120pt 40pt; margin: 0 } body { margin: 0 } \
               div { width: 100pt; height: 20pt; background: #000; \
               mask-image: url(g128.png); mask-mode: luminance; \
               mask-repeat: no-repeat; mask-size: 100% 100%; }";
    let pdf = engine()
        .render("<!doctype html><html><body><div></div></body></html>", css)
        .expect("render succeeds")
        .bytes;
    let hay = text(&pdf);
    assert_eq!(
        hay.matches("/S /Luminosity").count(),
        luminosity_groups(MaskComposite::Add),
        "a one-layer stack must emit no group a two-layer `add` does not",
    );
    assert_eq!(
        hay.matches("/MSKP0").count(),
        2,
        "one plane, named and used"
    );
    assert!(!hay.contains("/MSKP0_"), "no second plane");
    assert!(!hay.contains("/MSKS"), "no nested soft-mask ExtGState");
    assert!(!hay.contains("/FunctionType 2"), "no transfer function");
    assert!(!hay.contains("/BM_Screen"), "no blend-mode ExtGState");
    // And every operator on a *one-layer* stack is the same file, because
    // three of the four reduce to the layer itself against the empty
    // accumulation below it.
    for op in [
        MaskComposite::Add,
        MaskComposite::Subtract,
        MaskComposite::Exclude,
    ] {
        let one = format!(
            "@page {{ size: 120pt 40pt; margin: 0 }} body {{ margin: 0 }} \
             div {{ width: 100pt; height: 20pt; background: #000; \
             mask-image: url(g128.png); mask-mode: luminance; \
             mask-repeat: no-repeat; mask-size: 100% 100%; \
             mask-composite: {}; }}",
            op_keyword(op)
        );
        let other = engine()
            .render("<!doctype html><html><body><div></div></body></html>", &one)
            .expect("render succeeds")
            .bytes;
        assert_eq!(
            other,
            pdf,
            "`mask-composite: {}` on a one-layer stack must be the same file \
             as the initial value",
            op_keyword(op),
        );
    }
}

/// `mask-composite: intersect` on the **bottom** layer erases the mask,
/// because CSS puts transparent black below the bottom of every stack and
/// `s * 0` is nothing. The group paints no plane and its `/BC [0]`
/// backdrop is the whole answer.
#[test]
fn intersect_on_the_bottom_layer_leaves_an_empty_group() {
    let css = "@page { size: 120pt 40pt; margin: 0 } body { margin: 0 } \
               div { width: 100pt; height: 20pt; background: #000; \
               mask-image: url(g255.png); mask-mode: luminance; \
               mask-repeat: no-repeat; mask-size: 100% 100%; \
               mask-composite: intersect; }";
    let pdf = engine()
        .render("<!doctype html><html><body><div></div></body></html>", css)
        .expect("render succeeds")
        .bytes;
    let hay = text(&pdf);
    assert!(hay.contains("/S /Luminosity"), "the mask still exists");
    assert!(
        !hay.contains("/MSKP0 Do"),
        "…and paints nothing into it, so its luminosity is the /BC [0] backdrop",
    );
    // The preview agrees: nothing of the element survives.
    #[cfg(feature = "raster-preview")]
    {
        let page = engine()
            .render_page_rgba_bounded_with_failure_diagnostics(
                "<!doctype html><html><body><div></div></body></html>",
                css,
                0,
                2.0,
                u64::MAX,
            )
            .map(|preview| preview.page)
            .expect("preview renders");
        let w = page.width_px as usize;
        let px = (10_usize * w + 100) * 4;
        assert!(
            page.rgba[px] > 250,
            "a bottom-layer `intersect` must leave paper, not ink (got {})",
            page.rgba[px],
        );
    }
}

// ---------------------------------------------------------------------
// Composited coverage — the preview
// ---------------------------------------------------------------------

#[cfg(feature = "raster-preview")]
/// Sample the preview sheet for one operator and return one measured mask
/// value per `(d, s)` patch.
fn preview_coverage(op: MaskComposite) -> Vec<f32> {
    let (html, css) = sheet(op);
    let page = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 2.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("preview renders");
    let w = page.width_px as usize;
    let at = |x: usize, y: usize| -> f32 {
        let mut acc = 0.0;
        for dy in 0..4 {
            for dx in 0..4 {
                let i = ((y + dy) * w + x + dx) * 4;
                acc += f32::from(page.rgba[i]);
            }
        }
        acc / 16.0
    };
    let rows = patches();
    // Paper: the 20 pt column right of the patches. Ink: the unmasked
    // 21st row.
    let paper = at(214, 6);
    let ink = at(96, rows.len() * 20 + 8);
    rows.iter()
        .enumerate()
        .map(|(idx, _)| coverage_from(at(96, idx * 20 + 8), paper, ink))
        .collect()
}

/// Every operator, measured on preview pixels, against the closed form.
///
/// Not "a mask exists": each of the 20 patches per operator is a distinct
/// `(d, s)` pair off the spike's grid and each is checked individually, so
/// a preview that folded the stack in the wrong order, dropped a layer, or
/// swapped `intersect` for `subtract` fails on specific rows.
#[cfg(feature = "raster-preview")]
#[test]
fn the_preview_composites_every_operator_to_its_closed_form() {
    for op in [
        MaskComposite::Add,
        MaskComposite::Subtract,
        MaskComposite::Intersect,
        MaskComposite::Exclude,
    ] {
        let measured = preview_coverage(op);
        let mut worst = 0.0_f32;
        for ((d, s), got) in patches().into_iter().zip(&measured) {
            let want = closed_form(op, d, s);
            let err = (got - want).abs();
            worst = worst.max(err);
            assert!(
                err <= 3.0,
                "{:?} at d={d} s={s}: preview measured {got:.1}, closed form {want:.1}",
                op,
            );
        }
        eprintln!(
            "preview {:?}: max |measured - closed form| = {worst:.2}/255",
            op
        );
    }
}

/// The preview's fold and the shared operator function are the same
/// arithmetic — no second implementation hiding in `otisk_page::raster`.
#[cfg(feature = "raster-preview")]
#[test]
fn the_preview_agrees_with_the_shared_operator_function() {
    for op in [
        MaskComposite::Add,
        MaskComposite::Subtract,
        MaskComposite::Intersect,
        MaskComposite::Exclude,
    ] {
        for ((d, s), got) in patches().into_iter().zip(preview_coverage(op)) {
            let shared = f32::from(otisk::image::composite_coverage(op, d, s));
            assert!(
                (got - shared).abs() <= 2.0,
                "{op:?} at d={d} s={s}: preview {got:.1}, \
                 `composite_coverage` {shared}",
            );
        }
    }
}

// ---------------------------------------------------------------------
// Composited coverage — the PDF, through pdfium
// ---------------------------------------------------------------------

/// Every operator, measured on the **PDF** through pdfium — the renderer
/// that makes this repo's goldens — against the closed form, and against
/// the preview patch for patch.
///
/// pdfium is the oracle that matters here rather than a convenience:
/// masking plan §A5 measured it disagreeing with mupdf and Ghostscript by
/// up to 192/255 on the construction the plan body proposed for
/// `intersect`, so a construction that satisfies pdfium *and* matches the
/// closed form is the evidence that the emitted file means the same thing
/// to the golden renderer and to a RIP.
///
/// Degrades to a skip where pdfium is not on the library path, per the
/// repo's convention for external-tool gates.
#[cfg(all(feature = "visual_regression", feature = "raster-preview"))]
#[test]
fn the_pdf_path_composites_every_operator_to_its_closed_form() {
    use pdfium_render::prelude::*;

    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIP  pdfium not bound ({e:?}); PDF-side coverage unmeasured");
            return;
        }
    };
    let rows = patches();
    for op in [
        MaskComposite::Add,
        MaskComposite::Subtract,
        MaskComposite::Intersect,
        MaskComposite::Exclude,
    ] {
        let (html, css) = sheet(op);
        let bytes = engine().render(&html, &css).expect("render succeeds").bytes;
        let doc = pdfium
            .load_pdf_from_byte_slice(&bytes, None)
            .expect("pdfium loads the sheet");
        let config = PdfRenderConfig::new().scale_page_by_factor(2.0);
        let page = doc.pages().first().expect("one page");
        let image = page
            .render_with_config(&config)
            .expect("pdfium renders")
            .as_image()
            .expect("pdfium bitmap to image")
            .into_rgba8();
        let at = |x: u32, y: u32| -> f32 {
            let mut acc = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    acc += f32::from(image.get_pixel(x + dx, y + dy).0[0]);
                }
            }
            acc / 16.0
        };
        let paper = at(214, 6);
        let ink = at(96, rows.len() as u32 * 20 + 8);
        let preview = preview_coverage(op);
        let mut worst = 0.0_f32;
        let mut worst_vs_preview = 0.0_f32;
        for (idx, (d, s)) in rows.iter().enumerate() {
            let got = coverage_from(at(96, idx as u32 * 20 + 8), paper, ink);
            let want = closed_form(op, *d, *s);
            worst = worst.max((got - want).abs());
            worst_vs_preview = worst_vs_preview.max((got - preview[idx]).abs());
            assert!(
                (got - want).abs() <= 3.0,
                "{op:?} at d={d} s={s}: pdfium measured {got:.1}, \
                 closed form {want:.1}",
            );
            assert!(
                (got - preview[idx]).abs() <= 3.0,
                "{op:?} at d={d} s={s}: PDF {got:.1} vs preview {:.1} — the \
                 two backends must not disagree",
                preview[idx],
            );
        }
        eprintln!(
            "pdfium {op:?}: max |measured - closed form| = {worst:.2}/255, \
             max |PDF - preview| = {worst_vs_preview:.2}/255",
        );
    }
}

/// Two boundaries in one stack — nesting depth **two**, which the
/// masking plan's addendum explicitly lists as unmeasured (§A4.3, "one
/// level is the case that matters; deeply nested stacks were not measured
/// beyond one level").
///
/// Three layers, bottom-up `c` (`add`), `b` (`subtract`), `a`
/// (`intersect`), so the composited coverage is `a * b * (1 - c)`. Each
/// of the two boundaries splits the layer list, so the file carries three
/// luminosity groups where a boundary-free stack carries one — and the
/// `subtract` one carries the inverting `/TR` while the `intersect` one
/// does not.
///
/// Measured on pixels through pdfium alongside the preview, exactly as
/// the single-boundary grid above; degrades to a skip without pdfium.
#[cfg(all(feature = "visual_regression", feature = "raster-preview"))]
#[test]
fn two_nested_boundaries_in_one_stack_composite_to_the_closed_form() {
    use pdfium_render::prelude::*;

    // (c, b, a) — bottom, middle, top.
    const ROWS: [(u8, u8, u8); 6] = [
        (0, 255, 255),
        (64, 255, 255),
        (128, 191, 255),
        (191, 128, 191),
        (255, 255, 255),
        (128, 128, 128),
    ];
    let page_h = (ROWS.len() + 1) as f32 * PATCH_H;
    let mut css = format!(
        "@page {{ size: {PAGE_W}pt {page_h}pt; margin: 0 }} \
         body {{ margin: 0 }} \
         div {{ width: {PATCH_W}pt; height: {PATCH_H}pt; background: #000 }} "
    );
    for (idx, (c, b, a)) in ROWS.iter().enumerate() {
        css.push_str(&format!(
            ".p{idx} {{ mask-image: url(g{a}.png), url(g{b}.png), url(g{c}.png); \
             mask-mode: luminance; mask-repeat: no-repeat; mask-size: 100% 100%; \
             mask-composite: intersect, subtract, add; }} "
        ));
    }
    let mut html = String::from("<!doctype html><html><body>");
    for idx in 0..ROWS.len() {
        html.push_str(&format!("<div class=\"p{idx}\"></div>"));
    }
    html.push_str("<div></div></body></html>");

    let bytes = engine().render(&html, &css).expect("render succeeds").bytes;

    // Structure is asserted on a *one-patch* document: the sheet above
    // carries six masks, and a page's ExtGState pool is repeated into
    // every content group's own `/Resources`, so a global `/S
    // /Luminosity` count over it measures the pool's fan-out rather than
    // the nesting.
    let one = engine()
        .render(
            "<!doctype html><html><body><div></div></body></html>",
            "@page { size: 120pt 40pt; margin: 0 } body { margin: 0 } \
             div { width: 100pt; height: 20pt; background: #000; \
             mask-image: url(g255.png), url(g191.png), url(g128.png); \
             mask-mode: luminance; mask-repeat: no-repeat; mask-size: 100% 100%; \
             mask-composite: intersect, subtract, add; }",
        )
        .expect("render succeeds")
        .bytes;
    let hay = text(&one);
    assert_eq!(
        hay.matches("/S /Luminosity").count(),
        luminosity_groups(MaskComposite::Add) + 2,
        "two boundaries must nest two further luminosity groups",
    );
    assert!(
        hay.contains("/MSKS0_1") && hay.contains("/MSKS0_2") && !hay.contains("/MSKS0_3"),
        "exactly two nested soft-mask graphics states, one per boundary",
    );
    assert_eq!(
        hay.matches("/MSKP0_1").count() + hay.matches("/MSKP0_2").count(),
        4,
        "three layers means three planes, two of them suffixed — each \
         appearing in its own segment's `/Resources` and again in that \
         segment's content stream",
    );
    assert_eq!(
        text(&bytes).matches("/FunctionType 2").count(),
        1,
        "only the `subtract` boundaries take the inverting transfer, and \
         they share one function object across all six masks",
    );

    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIP  pdfium not bound ({e:?}); depth-two coverage unmeasured");
            return;
        }
    };
    let doc = pdfium
        .load_pdf_from_byte_slice(&bytes, None)
        .expect("pdfium loads the sheet");
    let image = doc
        .pages()
        .first()
        .expect("one page")
        .render_with_config(&PdfRenderConfig::new().scale_page_by_factor(2.0))
        .expect("pdfium renders")
        .as_image()
        .expect("pdfium bitmap to image")
        .into_rgba8();
    let at = |x: u32, y: u32| -> f32 {
        let mut acc = 0.0;
        for dy in 0..4 {
            for dx in 0..4 {
                acc += f32::from(image.get_pixel(x + dx, y + dy).0[0]);
            }
        }
        acc / 16.0
    };
    let paper = at(214, 6);
    let ink = at(96, ROWS.len() as u32 * 20 + 8);
    let preview = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 2.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("preview renders");
    let pw = preview.width_px as usize;
    let preview_at = |x: usize, y: usize| -> f32 {
        let mut acc = 0.0;
        for dy in 0..4 {
            for dx in 0..4 {
                acc += f32::from(preview.rgba[((y + dy) * pw + x + dx) * 4]);
            }
        }
        acc / 16.0
    };
    let preview_paper = preview_at(214, 6);
    let preview_ink = preview_at(96, ROWS.len() * 20 + 8);
    let mut worst = 0.0_f32;
    for (idx, (c, b, a)) in ROWS.iter().enumerate() {
        let (cf, bf, af) = (
            f32::from(*c) / 255.0,
            f32::from(*b) / 255.0,
            f32::from(*a) / 255.0,
        );
        let want = 255.0 * af * bf * (1.0 - cf);
        let got = coverage_from(at(96, idx as u32 * 20 + 8), paper, ink);
        let prev = coverage_from(preview_at(96, idx * 20 + 8), preview_paper, preview_ink);
        worst = worst.max((got - want).abs());
        assert!(
            (got - want).abs() <= 3.0,
            "depth-two at c={c} b={b} a={a}: pdfium measured {got:.1}, \
             closed form {want:.1}",
        );
        assert!(
            (got - prev).abs() <= 3.0,
            "depth-two at c={c} b={b} a={a}: PDF {got:.1} vs preview {prev:.1}",
        );
    }
    eprintln!("pdfium depth-two: max |measured - closed form| = {worst:.2}/255");
}

// ---------------------------------------------------------------------
// Issue 234 (M5 x M7) — a stack whose layers do not share a source kind
// ---------------------------------------------------------------------

/// A uniform gradient of the neutral gray `v`.
///
/// Two identical stops, so the ramp is flat and the layer's coverage is a
/// single number the way a 1x1 PNG's is — which is what lets a mixed
/// stack be measured against the same closed form as a raster-only one.
fn flat_gradient(v: u8) -> String {
    format!("linear-gradient(#{v:02x}{v:02x}{v:02x}, #{v:02x}{v:02x}{v:02x})")
}

/// One patch's declarations: a flat **gradient** layer carrying `op` over
/// a **raster** layer carrying `add`.
///
/// Both layers declare `mask-mode: luminance` and both sources are
/// neutral grays, so each layer's coverage is its own byte and the two
/// are directly comparable. The only difference between them is where
/// the engine got the samples.
fn mixed_layers(op: MaskComposite, d: u8, s: u8) -> String {
    format!(
        "mask-image: {}, url(g{d}.png); mask-mode: luminance; \
         mask-repeat: no-repeat; mask-size: 100% 100%; \
         mask-composite: {}, add;",
        flat_gradient(s),
        op_keyword(op),
    )
}

/// Every `/DeviceGray` coverage plane in the file, as `(width, height)`.
fn plane_dimensions(pdf: &[u8]) -> Vec<(u32, u32)> {
    const KEY: &str = "/ColorSpace /DeviceGray";
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = pdf[from..]
        .windows(KEY.len())
        .position(|w| w == KEY.as_bytes())
    {
        let at = from + rel;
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
        out.push((number("/Width "), number("/Height ")));
        from = at + KEY.len();
    }
    out
}

/// A stack whose layers have **different source kinds** is painted, not
/// warned about.
///
/// This is the one case neither M5 nor M7 could have written alone, and
/// it is exactly where a wrong union hides. M7's `Mask::painted_layers`
/// is all-or-nothing over the stack and its per-layer test was
/// `kind() == RasterImage`; M5 widened the source axis but only ever
/// asked the question of a single layer. Keep M7's stack rule with M5's
/// source rule applied anywhere but *per layer* and this declaration
/// stops painting — silently, behind a `W0037` claiming the whole
/// declaration was dropped.
#[test]
fn a_stack_mixing_source_kinds_paints_rather_than_warning() {
    let css = format!(
        "@page {{ size: 120pt 40pt; margin: 0 }} body {{ margin: 0 }} \
         div {{ width: 100pt; height: 20pt; background: #000; {} }}",
        mixed_layers(MaskComposite::Intersect, 191, 128),
    );
    let out = engine()
        .render("<!doctype html><html><body><div></div></body></html>", &css)
        .expect("render succeeds");
    assert_eq!(
        out.diagnostics
            .iter()
            .filter(|d| d.code == otisk::DiagCode::MaskDeclarationIgnored)
            .count(),
        0,
        "a stack whose layers have different source kinds is painted, so \
         W0037 must not claim it was dropped; got {:?}",
        out.diagnostics,
    );
    assert!(
        text(&out.bytes).contains("/S /Luminosity"),
        "…and it must actually emit the mask",
    );

    // Both planes are emitted, and their dimensions are the proof that
    // each layer resolved its source **on its own terms**: the raster
    // keeps M3's descriptor-not-a-plane contract, so its plane is the
    // 1x1 source itself, while the gradient has no pixels of its own and
    // is collapsed by the page assembler at the mask plane's 300 dpi —
    // 100 pt x 20 pt => 417 x 84 px. No single shared path could produce
    // both numbers.
    let mut dims = plane_dimensions(&out.bytes);
    dims.sort_unstable();
    assert_eq!(
        dims,
        vec![(1, 1), (417, 84)],
        "one plane per layer, each at its own source's density",
    );
}

#[cfg(feature = "raster-preview")]
/// The mixed rows: `d` is the **raster** bottom layer's coverage, `s` the
/// **gradient** top layer's.
const MIXED: [(u8, u8); 4] = [(64, 128), (128, 64), (191, 255), (255, 191)];

#[cfg(feature = "raster-preview")]
/// The mixed-source measurement sheet for one operator — the same shape
/// as [`sheet`], with every patch's upper layer a flat gradient instead
/// of a 1x1 PNG.
fn mixed_sheet(op: MaskComposite) -> (String, String) {
    let page_h = (MIXED.len() + 1) as f32 * PATCH_H;
    let mut css = format!(
        "@page {{ size: {PAGE_W}pt {page_h}pt; margin: 0 }} \
         body {{ margin: 0 }} \
         div {{ width: {PATCH_W}pt; height: {PATCH_H}pt; background: #000 }} "
    );
    for (idx, (d, s)) in MIXED.iter().enumerate() {
        css.push_str(&format!(".p{idx} {{ {} }} ", mixed_layers(op, *d, *s)));
    }
    let mut html = String::from("<!doctype html><html><body>");
    for idx in 0..MIXED.len() {
        html.push_str(&format!("<div class=\"p{idx}\"></div>"));
    }
    // The unmasked reference row.
    html.push_str("<div></div></body></html>");
    (html, css)
}

/// …and it composites to the same closed form a raster-only stack does.
///
/// Painting is not enough. The two layers reach the fold by different
/// routes — the raster as a registry index each backend collapses for
/// itself, the gradient as a plane the page assembler already collapsed
/// — and the fold has to see the same numbers from both. Every row is
/// checked against CSS Masking 1 §4.5's closed form, so a mixed stack
/// that folded the pre-collapsed plane in the wrong order, at the wrong
/// scale, or under the wrong operator fails on a specific row rather
/// than "looking masked".
#[cfg(feature = "raster-preview")]
#[test]
fn a_mixed_source_stack_composites_to_the_same_closed_form() {
    for op in [
        MaskComposite::Add,
        MaskComposite::Subtract,
        MaskComposite::Intersect,
        MaskComposite::Exclude,
    ] {
        let (html, css) = mixed_sheet(op);
        let page = engine()
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 2.0, u64::MAX)
            .map(|preview| preview.page)
            .expect("preview renders");
        let w = page.width_px as usize;
        let at = |x: usize, y: usize| -> f32 {
            let mut acc = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    acc += f32::from(page.rgba[((y + dy) * w + x + dx) * 4]);
                }
            }
            acc / 16.0
        };
        // Paper: the 20 pt column right of the patches. Ink: the unmasked
        // last row. Same references the raster-only sheet reads.
        let paper = at(214, 6);
        let ink = at(96, MIXED.len() * 20 + 8);
        for (idx, (d, s)) in MIXED.iter().enumerate() {
            let got = coverage_from(at(96, idx * 20 + 8), paper, ink);
            let want = closed_form(op, *d, *s);
            assert!(
                (got - want).abs() <= 3.0,
                "{op:?} over a gradient({s}) / raster({d}) stack: \
                 measured {got:.1}, closed form {want:.1}",
            );
        }
    }
}
