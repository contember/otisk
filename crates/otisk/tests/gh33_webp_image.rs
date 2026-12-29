//! GH #33 — WebP is a supported raster input, and a raster the engine
//! *cannot* decode is never silent.
//!
//! The issue reported a WebP `<img>` producing a page **byte-identical to
//! one with no image at all** — no broken-image box, no warning, nothing to
//! tell "the photo is missing" from "there is no photo". The reporter had to
//! run a controlled experiment against a blank-page control to discover it.
//! This file is that experiment, kept.
//!
//! Two independent halves, matching the two halves of the fix:
//!
//! 1. **WebP decodes.** `crates/otisk-image` enables the `image` crate's
//!    `webp` codec, so lossy (VP8), lossless (VP8L), alpha and animated
//!    sources all reach the page. Every test here asserts against a
//!    blank-page control the way the issue's repro does, so "rendered
//!    nothing" cannot pass as green.
//! 2. **An undecodable image still warns.** `W0011 ImageLoadFailed` fires
//!    for bytes the codec sniff rejects and for bytes it accepts but cannot
//!    decode — the regression that lets the *next* unsupported format be
//!    found in seconds rather than by controlled experiment.
//!
//! ## Fixture provenance
//!
//! The three committed `tests/fixtures/visual/assets/webp_*.webp` files are
//! synthetic — flat colour geometry generated for this test, not third-party
//! imagery, so nothing here adds a licensing obligation. They are small on
//! purpose (38–140 bytes). Reproduce them with Pillow + libwebp's `cwebp`:
//!
//! ```text
//! # webp_quadrants.webp — 32×32, four solid quadrants, LOSSY (VP8).
//! python3 -c "
//! from PIL import Image
//! im = Image.new('RGB', (32, 32)); px = im.load()
//! for y in range(32):
//!     for x in range(32):
//!         px[x, y] = ((204,0,0) if y < 16 and x < 16 else
//!                     (0,153,0) if y < 16 else
//!                     (0,0,204) if x < 16 else (255,255,255))
//! im.save('quadrants.png')"
//! cwebp -q 90 quadrants.png -o webp_quadrants.webp
//!
//! # webp_alpha.webp — 8×8, left half opaque magenta / right half clear,
//! # LOSSLESS (VP8L) with an alpha plane.
//! cwebp -lossless -exact alpha.png -o webp_alpha.webp
//!
//! # webp_animated.webp — 8×8, two frames: red then blue.
//! python3 -c "
//! from PIL import Image
//! Image.new('RGB',(8,8),(204,0,0)).save('webp_animated.webp', save_all=True,
//!     append_images=[Image.new('RGB',(8,8),(0,0,204))], duration=200,
//!     loop=0, lossless=True)"
//! ```
//!
//! Lossy and animated WebP cannot be *synthesised* in a Rust test the way the
//! PNG/JPEG unit fixtures in `otisk-image` are: `image-webp` ships a lossless
//! encoder only. That is precisely why they are committed bytes here — the
//! two modes a CMS media library actually emits are the two the engine could
//! not have covered any other way.

use otisk::{DiagCode, Engine, InMemoryResolver};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A 100×100pt page with no margin, a white ground, and an `<img>` filling
/// it — the geometry the issue's repro used, so a comparison against the
/// blank-page control means the same thing here as it did there.
#[cfg(feature = "raster-preview")]
const CSS: &str = "@page { size: 100pt 100pt; margin: 0 } \
                   body { margin: 0; background: #fff } \
                   img { width: 100pt; height: 100pt }";

fn asset(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/assets")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()))
}

fn engine_serving(url: &str, bytes: Vec<u8>) -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add(url, bytes);
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds")
}

/// One rasterised page: the RGBA buffer plus the diagnostics the render
/// raised, which is the pair this issue is about.
#[cfg(feature = "raster-preview")]
struct Rendered {
    rgba: Vec<u8>,
    width: u32,
    diagnostics: Vec<otisk::Diagnostic>,
}

#[cfg(feature = "raster-preview")]
impl Rendered {
    /// The pixel at `(x, y)` in device space.
    fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    fn has(&self, code: DiagCode) -> bool {
        self.diagnostics.iter().any(|d| d.code == code)
    }
}

#[cfg(feature = "raster-preview")]
fn render(engine: &Engine, html: &str) -> Rendered {
    let preview = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, 1.0, u64::MAX)
        .expect("page renders");
    Rendered {
        rgba: preview.page.rgba,
        width: preview.page.width_px,
        diagnostics: preview.diagnostics,
    }
}

/// The control: the same page with no image on it at all. The issue's whole
/// point is that a failed WebP was indistinguishable from this.
#[cfg(feature = "raster-preview")]
fn blank_control() -> Vec<u8> {
    let engine = Engine::builder().build().expect("engine builds");
    engine
        .render_page_rgba_bounded_with_failure_diagnostics(r"<div></div>", CSS, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("blank page renders")
        .rgba
}

/// Assert two channels are within `tol` — lossy VP8 is a quantising codec,
/// so an exact match is the wrong assertion for `webp_quadrants.webp`.
#[cfg(feature = "raster-preview")]
fn near(got: [u8; 4], want: [u8; 3], tol: i32, what: &str) {
    for (i, &w) in want.iter().enumerate() {
        let delta = i32::from(got[i]) - i32::from(w);
        assert!(
            delta.abs() <= tol,
            "{what}: channel {i} is {}, expected {w} (±{tol}); full pixel {got:?}",
            got[i]
        );
    }
    assert_eq!(got[3], 255, "{what}: page pixels are opaque");
}

// ---------------------------------------------------------------------------
// Half 1 — WebP renders
// ---------------------------------------------------------------------------

/// The issue's experiment, inverted into a gate: a lossy WebP `<img>` must
/// **not** produce the blank-page control, and the pixels it does produce
/// must be the source photo's.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_lossy_webp_img_renders_the_photo_not_a_blank_page() {
    let engine = engine_serving("photo", asset("webp_quadrants.webp"));
    let page = render(&engine, r#"<img src="photo">"#);

    assert_ne!(
        page.rgba,
        blank_control(),
        "a WebP <img> rendered a page identical to the blank-page control — \
         this is GH #33 exactly"
    );
    assert!(
        !page.has(DiagCode::ImageLoadFailed),
        "a supported format must not warn: {:?}",
        page.diagnostics
    );

    // The source is four solid quadrants scaled to fill a 100×100pt page,
    // so each quadrant's centre lands at (25,25) / (75,25) / (25,75) /
    // (75,75). Tolerance 6/255 covers VP8's quantisation of a flat fill.
    near(page.px(25, 25), [204, 0, 0], 6, "top-left quadrant");
    near(page.px(75, 25), [0, 153, 0], 6, "top-right quadrant");
    near(page.px(25, 75), [0, 0, 204], 6, "bottom-left quadrant");
    near(page.px(75, 75), [255, 255, 255], 6, "bottom-right quadrant");
}

/// Lossless WebP with an `ALPH` plane: the transparent half must composite
/// against the page ground rather than paint black, which is what a decoder
/// that dropped the alpha channel would produce.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_lossless_webp_alpha_composites_against_the_page() {
    let engine = engine_serving("photo", asset("webp_alpha.webp"));
    let page = render(&engine, r#"<img src="photo">"#);

    assert_ne!(page.rgba, blank_control(), "alpha WebP rendered nothing");
    // VP8L is lossless, so the opaque half is exact.
    near(page.px(25, 50), [204, 0, 153], 1, "opaque half");
    near(
        page.px(75, 50),
        [255, 255, 255],
        1,
        "transparent half shows paper",
    );
}

/// An animated WebP is not undefined territory: it decodes to its **first
/// frame**. A page is one instant, `image-webp`'s still-image entry point
/// returns frame 0, and this pins that rather than leaving it to chance.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_animated_webp_decodes_to_its_first_frame() {
    let engine = engine_serving("photo", asset("webp_animated.webp"));
    let page = render(&engine, r#"<img src="photo">"#);

    assert_ne!(page.rgba, blank_control(), "animated WebP rendered nothing");
    assert!(
        !page.has(DiagCode::ImageLoadFailed),
        "an animated WebP is accepted, not refused: {:?}",
        page.diagnostics
    );
    // Frame 0 is solid red; frame 1 is solid blue. Anything blue here means
    // we composited a later frame.
    near(
        page.px(50, 50),
        [204, 0, 0],
        2,
        "frame 0 (red), not frame 1 (blue)",
    );
}

/// WebP reaches every surface the other raster codecs do — not just `<img>`.
/// `background-image`, `content: url()` and `data:` URIs share
/// `fetch_and_register_image`, and this pins that they share it *including*
/// the new codec branch.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_webp_is_accepted_on_every_image_surface() {
    let bytes = asset("webp_quadrants.webp");
    let blank = blank_control();

    // 1. background-image.
    let engine = engine_serving("photo", bytes.clone());
    let bg = engine
        .render_page_rgba_bounded_with_failure_diagnostics(
            r#"<div class="b"></div>"#,
            "@page { size: 100pt 100pt; margin: 0 } body { margin: 0; background: #fff } \
             .b { width: 100pt; height: 100pt; background-image: url(photo); \
                  background-size: 100pt 100pt }",
            0,
            1.0,
            u64::MAX,
        )
        .expect("renders");
    assert_ne!(
        bg.page.rgba, blank,
        "background-image: url(*.webp) rendered nothing"
    );
    assert!(
        !bg.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageLoadFailed),
        "background-image WebP warned: {:?}",
        bg.diagnostics
    );

    // 2. content: url() on a pseudo-element.
    let engine = engine_serving("photo", bytes.clone());
    let content = engine
        .render_page_rgba_bounded_with_failure_diagnostics(
            r#"<div class="c"></div>"#,
            "@page { size: 100pt 100pt; margin: 0 } body { margin: 0; background: #fff } \
             .c::before { content: url(photo) }",
            0,
            1.0,
            u64::MAX,
        )
        .expect("renders");
    assert_ne!(
        content.page.rgba, blank,
        "content: url(*.webp) rendered nothing"
    );
    assert!(
        !content
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageLoadFailed),
        "content: url() WebP warned: {:?}",
        content.diagnostics
    );

    // 3. `data:` URI — the CMS-inlined case, which never touches a resolver.
    let engine = Engine::builder().build().expect("engine builds");
    let b64 = base64_encode(&bytes);
    let html = format!(r#"<img src="data:image/webp;base64,{b64}">"#);
    let data_url = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, CSS, 0, 1.0, u64::MAX)
        .expect("renders");
    assert_ne!(
        data_url.page.rgba, blank,
        "data:image/webp rendered nothing"
    );
    assert!(
        !data_url
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageLoadFailed),
        "data: WebP warned: {:?}",
        data_url.diagnostics
    );
}

/// The PDF path takes the same decode, so a WebP must reach the emitted
/// bytes as a `/DeviceRGB` image XObject — the same carrier a PNG produces,
/// since PDF has no WebP filter to pass through to.
#[test]
fn gh33_webp_reaches_the_pdf_as_a_devicergb_xobject() {
    let engine = engine_serving("photo", asset("webp_quadrants.webp"));
    let result = engine
        .render(
            r#"<img src="photo" width="100" height="100">"#,
            "body{margin:0}",
        )
        .expect("PDF renders");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageLoadFailed),
        "WebP must not warn on the PDF path: {:?}",
        result.diagnostics
    );
    let contains = |needle: &[u8]| result.bytes.windows(needle.len()).any(|w| w == needle);
    assert!(contains(b"/Subtype /Image"), "no image XObject in the PDF");
    // Same carrier a PNG produces: a flate-compressed 8-bit sample plane
    // tagged with the document's pooled sRGB `/ICCBased` colour space. PDF
    // has no WebP filter to pass through to, so there is nothing else it
    // could honestly be.
    assert!(
        contains(b"/BitsPerComponent 8") && contains(b"/FlateDecode"),
        "WebP must embed as a flate-compressed 8-bit sample plane"
    );
    assert!(
        contains(b"/ICCBased"),
        "the XObject must carry a colour space"
    );

    // Determinism: the same bytes twice produce the same PDF. WebP decode is
    // integer-only, so this is a real guarantee, not luck — see the
    // `webp_photo` fixture in `wasm_parity.rs` for the native↔WASM half.
    let again = engine_serving("photo", asset("webp_quadrants.webp"))
        .render(
            r#"<img src="photo" width="100" height="100">"#,
            "body{margin:0}",
        )
        .expect("PDF renders");
    assert_eq!(
        result.bytes, again.bytes,
        "WebP render is not deterministic"
    );
}

// ---------------------------------------------------------------------------
// Half 2 — silence is the defect, so pin the noise
// ---------------------------------------------------------------------------

/// The regression that matters most: an image the engine cannot decode
/// **must** produce `W0011 ImageLoadFailed`, and the warning must name the
/// `src` the author wrote so the failing asset is identifiable.
///
/// Three shapes, because they fail in three different places:
///
/// * an unsupported *container* (GIF) — rejected by the codec sniff;
/// * a WebP container over garbage — accepted by the sniff, rejected by the
///   codec, the case a format-whitelist check alone would miss;
/// * a file that is not an image at all.
///
/// A fetch failure is deliberately not among them: that path already warned
/// before this issue, and the reporter's point was that a *decode* failure
/// did not.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_undecodable_image_always_warns_with_w0011() {
    let mut corrupt_webp = asset("webp_quadrants.webp");
    for b in corrupt_webp.iter_mut().skip(20) {
        *b = 0xAB;
    }

    let cases: [(&str, Vec<u8>); 3] = [
        // GIF89a header + a stub logical-screen descriptor.
        (
            "unsupported container (GIF)",
            b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec(),
        ),
        ("WebP container over garbage", corrupt_webp),
        ("not an image at all", b"just some text, honestly".to_vec()),
    ];

    for (what, bytes) in cases {
        let engine = engine_serving("broken.img", bytes);
        let page = render(&engine, r#"<img src="broken.img">"#);
        assert!(
            page.has(DiagCode::ImageLoadFailed),
            "{what}: an undecodable image rendered silently — got {:?}",
            page.diagnostics
        );
        let warned = page
            .diagnostics
            .iter()
            .find(|d| d.code == DiagCode::ImageLoadFailed)
            .expect("checked above");
        assert!(
            warned.message.contains("broken.img"),
            "{what}: W0011 must name the src the author wrote; got {:?}",
            warned.message
        );
    }
}

/// The same guarantee on the PDF path, so a caller that never touches the
/// raster preview is not left in the silence the issue described.
#[test]
fn gh33_undecodable_image_warns_on_the_pdf_path_too() {
    let engine = engine_serving("broken.tif", b"II\x2a\x00\x08\x00\x00\x00".to_vec());
    let result = engine
        .render(r#"<img src="broken.tif">"#, "body{margin:0}")
        .expect("render completes despite the bad image");
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageLoadFailed),
        "TIFF is still unsupported and must say so: {:?}",
        result.diagnostics
    );
}

/// The diagnostic's prose names the formats that *do* decode. A consumer who
/// hits `W0011` should learn what to convert to from the warning itself, not
/// from a controlled experiment.
#[test]
#[cfg(feature = "raster-preview")]
fn gh33_w0011_names_the_supported_formats() {
    let engine = engine_serving("broken.avif", b"\0\0\0\x20ftypavif".to_vec());
    let page = render(&engine, r#"<img src="broken.avif">"#);
    let warned = page
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::ImageLoadFailed)
        .expect("AVIF is unsupported and must warn");
    for format in ["PNG", "JPEG", "WebP", "SVG"] {
        assert!(
            warned.message.contains(format),
            "W0011 must name {format} among the supported formats; got {:?}",
            warned.message
        );
    }
}

// ---------------------------------------------------------------------------

/// Minimal RFC 4648 base64 — the `data:` case needs one encoder and the
/// crate has no base64 dependency to borrow.
#[cfg(feature = "raster-preview")]
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 0x3F] as char);
        out.push(ALPHABET[(n >> 12) as usize & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 0x3F] as char
        } else {
            '='
        });
    }
    out
}
