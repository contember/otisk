//! GH issue #46 — `img { display: block; margin: 0 auto }` does not centre.
//!
//! The canonical spelling for centring an image leaves it flush left:
//! `auto_margin::corrected_left` gated the CSS 2.1 §10.3.3 auto-margin
//! pass on `Box::Block`, so it never ran for a replaced box. §10.3.4
//! routes block-level *replaced* elements through those very same margin
//! rules, so the gate was one variant too narrow.
//!
//! `crates/otisk-layout/src/tests.rs` (the `gh46_*` tests) pins the
//! layout-tier rects; this file pins what actually reaches the page —
//! the `cm` x-translation in front of the image XObject's `Do` — in the
//! same shape as `gh31_text_align_replaced.rs` does for the inline half.

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG (8-bit, non-interlaced) — the same minimal payload
/// `gh31_text_align_replaced.rs` uses. CSS sizes the box in every case
/// below except the auto-width one, which leans on its 1:1 intrinsic
/// ratio.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

const HTML: &str = r#"<div class="d"><img src="tiny.png"></div>"#;

/// A 100pt page with no margins, a 100pt block, and the `<img>` inside
/// it carrying `decls`. Every fixture below is `display: block` — that
/// is what makes the image block-level replaced content and hands it to
/// §10.3.4.
fn css(decls: &str) -> String {
    format!(
        "@page {{ size: 100pt 40pt; margin: 0 }} \
         body {{ margin: 0; background: #fff }} \
         img {{ display: block; {decls} }} \
         .d {{ width: 100pt }}"
    )
}

fn engine() -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed")
}

/// Decompress the `/FlateDecode` content streams in `pdf` (skipping
/// image XObjects) and return them concatenated. Mirrors the helper in
/// `gh31_text_align_replaced.rs`.
fn inflated_content_streams(pdf: &[u8]) -> String {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        let dict_start = (0..abs_stream)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict_str = String::from_utf8_lossy(&pdf[dict_start..abs_stream]).into_owned();
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&d);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pull the `e` (x-translation) operand of the `cm` matrix that
/// immediately precedes the page's `/IM0 Do` invocation — i.e. where the
/// image was actually painted. The emitter writes one
/// `q <a> <b> <c> <d> <e> <f> cm /IM0 Do Q` group per placement, so
/// scanning back from `/IM0 Do` to the nearest `cm` is unambiguous.
fn image_translate_x(pdf: &[u8]) -> f32 {
    let stream = inflated_content_streams(pdf);
    let do_at = stream
        .find("/IM0 Do")
        .unwrap_or_else(|| panic!("no image XObject invocation in:\n{stream}"));
    let cm_at = stream[..do_at]
        .rfind(" cm")
        .expect("an image invocation is preceded by its placement matrix");
    let operands: Vec<&str> = stream[..cm_at].split_whitespace().collect();
    // `a b c d e f cm` — `e` is the fifth of the six, i.e. the
    // second-to-last token before `cm`.
    operands[operands.len() - 2]
        .parse::<f32>()
        .expect("the cm x-translation is a number")
}

fn painted_at(engine: &Engine, decls: &str) -> f32 {
    let pdf = engine
        .render(HTML, &css(decls))
        .unwrap_or_else(|e| panic!("gh46 fixture ({decls}) must render: {e:?}"))
        .bytes;
    image_translate_x(&pdf)
}

/// The reporter's case. A 20pt block-level image in a 100pt block with
/// `margin: 0 auto` is painted at (100 − 20) / 2 = 40pt. Pre-fix: 0.
#[test]
fn gh46_pdf_centres_a_block_level_image() {
    let engine = engine();
    assert!(
        (painted_at(&engine, "width: 20pt; height: 20pt; margin: 0 auto") - 40.0).abs() < 0.01,
        "GH #46: `margin: 0 auto` must centre the image at 40pt",
    );
}

/// One `auto` margin gives that side the whole remainder: `margin-left:
/// auto` right-aligns (80pt), `margin-right: auto` leaves the image at
/// its specified `margin-left` (0pt — the already-correct case).
#[test]
fn gh46_pdf_one_auto_margin_aligns_to_that_side() {
    let engine = engine();
    assert!(
        (painted_at(
            &engine,
            "width: 20pt; height: 20pt; margin-left: auto; margin-right: 0"
        ) - 80.0)
            .abs()
            < 0.01,
        "GH #46: `margin-left: auto` alone must right-align at 100 − 20 = 80pt",
    );
    assert!(
        painted_at(
            &engine,
            "width: 20pt; height: 20pt; margin-left: 0; margin-right: auto"
        )
        .abs()
            < 0.01,
        "GH #46: `margin-right: auto` alone must leave the image flush left",
    );
}

/// §10.3.4 defers the used width to §10.3.2, so `width: auto` on a
/// replaced box resolves to the intrinsic size — or, with one axis
/// definite, to the *intrinsic ratio* applied to it — rather than
/// filling the containing block the way a non-replaced block does.
/// There is therefore a real remainder for two `auto` margins to split.
///
/// The PNG is 1×1, so `height: 20pt` with no `width` gives a 20pt used
/// width through the 1:1 ratio, and the image centres at
/// (100 − 20) / 2 = 40pt. The pure-intrinsic case, where neither axis
/// is specified, is pinned at the layout tier instead
/// (`otisk-layout`'s `gh46_auto_width_block_image_centres_on_its_intrinsic_width`),
/// where a fixture PNG with a non-trivial intrinsic size is cheap.
#[test]
fn gh46_pdf_centres_an_auto_width_image_on_its_intrinsic_ratio() {
    let engine = engine();
    assert!(
        (painted_at(&engine, "height: 20pt; margin: 0 auto") - 40.0).abs() < 0.01,
        "GH #46: an auto-width block image centres on its ratio-derived 20pt width",
    );
}

/// The over-constrained case (§10.3.3's last rule, reached through the
/// same `(false, false)` arm a `Box::Block` takes). Under `direction:
/// ltr` the used `margin-right` is ignored and the box sits at
/// `content-left + margin-left`; under `rtl` `margin-left` is ignored
/// and the right edge is pinned at `content-right − margin-right`.
#[test]
fn gh46_pdf_over_constrained_follows_direction() {
    let engine = engine();
    assert!(
        (painted_at(
            &engine,
            "width: 20pt; height: 20pt; margin-left: 10pt; margin-right: 999pt"
        ) - 10.0)
            .abs()
            < 0.01,
        "GH #46: over-constrained ltr honours margin-left and ignores margin-right",
    );
    assert!(
        (painted_at(
            &engine,
            "direction: rtl; width: 20pt; height: 20pt; \
             margin-left: 999pt; margin-right: 10pt"
        ) - 70.0)
            .abs()
            < 0.01,
        "GH #46: over-constrained rtl pins the right edge at 100 − 20 − 10 = 70pt",
    );
}

/// `auto` absorbs the same remainder in either writing direction, so
/// `direction: rtl` must not regress the centred / one-auto results.
#[test]
fn gh46_pdf_rtl_does_not_change_the_auto_margin_result() {
    let engine = engine();
    assert!(
        (painted_at(
            &engine,
            "direction: rtl; width: 20pt; height: 20pt; margin: 0 auto"
        ) - 40.0)
            .abs()
            < 0.01,
        "GH #46: both-auto still centres under rtl",
    );
    assert!(
        (painted_at(
            &engine,
            "direction: rtl; width: 20pt; height: 20pt; \
             margin-left: auto; margin-right: 0"
        ) - 80.0)
            .abs()
            < 0.01,
        "GH #46: left-auto still right-aligns under rtl",
    );
}

/// The negative control: at the initial `display: inline` an `<img>` is
/// inline-level, its `auto` margins compute to zero (§10.3.2), and
/// §10.3.4 does not apply. `text_align_replaced` (GH #31) owns that
/// half, and this fix must not reach into it.
#[test]
fn gh46_pdf_leaves_an_inline_level_image_alone() {
    let engine = engine();
    let inline_css = "@page { size: 100pt 40pt; margin: 0 } \
                      body { margin: 0; background: #fff } \
                      img { width: 20pt; height: 20pt; margin: 0 auto } \
                      .d { width: 100pt }";
    let pdf = engine
        .render(HTML, inline_css)
        .expect("gh46 inline fixture must render")
        .bytes;
    assert!(
        image_translate_x(&pdf).abs() < 0.01,
        "GH #46: an inline-level image keeps its zero auto margins",
    );
}

/// Raster path — the surface the reporter looked at. The fix lands in
/// the shared `LayoutTree`, so the preview backend must move the image
/// too: `margin: 0 auto` (centre) and `margin-right: auto` (flush left)
/// cannot paint the same pixels.
#[cfg(feature = "raster-preview")]
#[test]
fn gh46_raster_preview_centres_the_block_image() {
    let engine = engine();
    let pixels = |decls: &str| -> Vec<u8> {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(HTML, &css(decls), 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("gh46 raster ({decls}) must render: {e:?}"))
            .rgba
    };
    let centred = pixels("width: 20pt; height: 20pt; margin: 0 auto");
    let flush_left = pixels("width: 20pt; height: 20pt; margin-left: 0; margin-right: auto");
    let right = pixels("width: 20pt; height: 20pt; margin-left: auto; margin-right: 0");
    assert_ne!(
        centred, flush_left,
        "centre must not paint like left (GH #46)"
    );
    assert_ne!(right, centred, "right must not paint like centre (GH #46)");
    assert_ne!(right, flush_left, "right must not paint like left (GH #46)");
}
