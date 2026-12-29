//! GH #62 — `@font-face { src: url(*.woff2) }`, end to end.
//!
//! This is the road the market actually ships. A font service delivers
//! `.woff2` and usually nothing else; a build pipeline emits an
//! `@font-face` rule pointing at it; a design team's stylesheet is
//! written against that rule. Every other door in GH #62 —
//! `with_font`, `try_with_font`, `registerFont`, `tryRegisterFont`,
//! `with_font_dir` — is a way of provisioning a face *without* a
//! stylesheet. This one is the stylesheet.
//!
//! ## The experiment
//!
//! Two engines, one document, one CSS file, one asset URL. The **only**
//! difference is what the resolver returns for `brand.woff2`: the WOFF2
//! container in one, the raw sfnt it wraps in the other. Byte-identical
//! PDFs are then a statement about the container and nothing else — not
//! about the URL text, the `format()` hint, or the rule's shape, all of
//! which are held fixed.
//!
//! Byte-identity is the right bar rather than "it rendered": `otisk-pdf`
//! subsets the face and tags the subset with an FNV-1a digest over the
//! whole face byte-string, so a reconstruction that differed by one
//! byte would be a *different font* in the artifact — same glyphs, same
//! metrics, a different six-letter tag. That is precisely the drift a
//! print pipeline cannot see.
//!
//! The `format("woff2")` hint is in the CSS on purpose: the parser
//! ignores `format()` / `tech()` (see `otisk_style`'s `parse_one_src`),
//! and a test written without it would not notice if that ever changed.

use otisk::{DiagCode, Engine, InMemoryResolver};

/// The bundled Hebrew face. Hebrew is deliberate, exactly as in GH #29
/// and `gh62_woff2_container.rs`: no bundled *Latin* face covers these
/// codepoints, so ink on the page can only have come from the face the
/// `@font-face` rule loaded.
fn hebrew_ttf() -> Vec<u8> {
    otisk::text::HEBREW_FONT_BYTES.to_vec()
}

/// The same face as a WOFF 2.0 container, `glyf` and `hmtx` both
/// transformed — what a font service actually ships.
fn hebrew_woff2() -> Vec<u8> {
    otisk::text::test_woff2::encode_woff2(
        &hebrew_ttf(),
        otisk::text::test_woff2::Woff2Options::fully_transformed(),
    )
}

/// A `wOF2` signature over a payload no decoder can read — the control
/// that "we support WOFF2 now" did not become "we accept anything".
fn broken_woff2() -> Vec<u8> {
    otisk::text::test_woff::malformed_woff2_bytes(&hebrew_ttf())
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

/// The URL is the same in every arm, so the bytes behind it are the
/// only variable in the experiment.
const FONT_URL: &str = "brand.woff2";

const CSS: &str = concat!(
    "@font-face { font-family: Brand; font-style: normal; font-weight: 400; ",
    "src: url(\"brand.woff2\") format(\"woff2\"); }",
);

fn document() -> String {
    format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:Brand,serif;font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    )
}

/// Render the document with `CSS`, serving `font` at [`FONT_URL`].
///
/// `None` serves nothing, so the rule's single source fails to resolve
/// and the page falls back — the baseline every "the face was used"
/// claim is measured against.
fn render_serving(font: Option<Vec<u8>>) -> otisk::RenderResult {
    let mut resolver = InMemoryResolver::new();
    if let Some(bytes) = font {
        resolver.add(FONT_URL, bytes);
    }
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds")
        .render(&document(), CSS)
        .expect("an unresolvable @font-face is non-fatal — the render still succeeds")
}

fn raised_font_not_found(out: &otisk::RenderResult) -> bool {
    out.diagnostics
        .iter()
        .any(|d| d.code == DiagCode::FontNotFound)
}

/// The gate: an `@font-face` served a `.woff2` produces the same PDF as
/// the same rule served the `.ttf` inside it.
#[test]
fn gh62_a_font_face_woff2_renders_byte_identically_to_the_same_face_as_sfnt() {
    let from_ttf = render_serving(Some(hebrew_ttf()));
    let from_woff2 = render_serving(Some(hebrew_woff2()));

    assert_eq!(
        from_woff2.bytes, from_ttf.bytes,
        "an @font-face WOFF2 must reconstruct to the very same face — identical PDF bytes",
    );
    assert!(
        !raised_font_not_found(&from_woff2),
        "a resolvable @font-face WOFF2 must raise no font diagnostic; got {:?}",
        from_woff2
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );

    // The control: the face is genuinely in the artifact, so the page
    // differs from the one where the rule resolved to nothing. Without
    // this the test above would be satisfied by two identical fallbacks.
    let unresolved = render_serving(None);
    assert!(
        raised_font_not_found(&unresolved),
        "the baseline must be a genuine fallback — otherwise it proves nothing",
    );
    assert_ne!(
        from_woff2.bytes, unresolved.bytes,
        "the WOFF2 face must be used, not fallen back from",
    );
}

/// Every transform an encoder may or may not apply reaches the same
/// artifact. A `.woff2` in the wild may store `glyf` untransformed
/// (transform version 3) and may or may not elide the side bearings;
/// none of that can be visible in the PDF.
#[test]
fn gh62_a_font_face_reaches_the_same_pdf_for_every_transform_variant() {
    let baseline = render_serving(Some(hebrew_ttf())).bytes;
    for (label, options) in [
        (
            "null transform",
            otisk::text::test_woff2::Woff2Options::null(),
        ),
        (
            "glyf transform",
            otisk::text::test_woff2::Woff2Options::transformed(),
        ),
        (
            "glyf + hmtx transform",
            otisk::text::test_woff2::Woff2Options::fully_transformed(),
        ),
    ] {
        let container = otisk::text::test_woff2::encode_woff2(&hebrew_ttf(), options);
        assert_eq!(
            render_serving(Some(container)).bytes,
            baseline,
            "{label}: an @font-face WOFF2 must reach the same PDF as the raw sfnt",
        );
    }
}

/// Supporting the format is not accepting anything that wears its
/// signature: a `.woff2` whose container cannot be reconstructed still
/// falls back, and still says so.
///
/// This road has no checked door — an `@font-face` rule cannot throw at
/// a caller — so `W0004` is the whole of the report, and it has to be
/// there.
#[test]
fn gh62_a_broken_font_face_woff2_still_falls_back_and_says_so() {
    let out = render_serving(Some(broken_woff2()));
    assert!(
        raised_font_not_found(&out),
        "a broken @font-face WOFF2 must raise W0004 FontNotFound; got {:?}",
        out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );
    assert_eq!(
        out.bytes,
        render_serving(None).bytes,
        "a face that cannot be reconstructed must fall back byte-for-byte, \
         exactly as an unresolvable source does",
    );
    // Nothing may still tell the caller to convert the file: the engine
    // reads WOFF2 now, and a message naming `woff2_decompress` would
    // send a host chasing the wrong fix.
    for d in &out.diagnostics {
        let text = format!("{d:?}");
        assert!(
            !text.contains("woff2_decompress"),
            "no diagnostic may still name the conversion workaround; got {text}",
        );
    }
}

/// The preview must tell the same story as the PDF. `@otisk/preview` is
/// the surface a design team looks at, and a face that is right in one
/// and wrong in the other is worse than a face that is wrong in both.
#[cfg(feature = "raster-preview")]
#[test]
fn gh62_the_font_face_preview_pixels_agree_with_the_pdf() {
    let raster = |font: Option<Vec<u8>>| {
        let mut resolver = InMemoryResolver::new();
        if let Some(bytes) = font {
            resolver.add(FONT_URL, bytes);
        }
        Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .build()
            .expect("engine builds")
            .render_page_rgba_bounded_with_failure_diagnostics(&document(), CSS, 0, 1.0, u64::MAX)
            .expect("raster render")
    };

    let unresolved = raster(None);
    let ttf = raster(Some(hebrew_ttf()));
    let woff2 = raster(Some(hebrew_woff2()));
    let broken = raster(Some(broken_woff2()));

    assert_ne!(
        ttf.page.rgba, unresolved.page.rgba,
        "the @font-face face must change the pixels — otherwise it was never used",
    );
    assert_eq!(
        woff2.page.rgba, ttf.page.rgba,
        "an @font-face WOFF2 must rasterise identically to the same face as a TTF",
    );
    assert_eq!(
        broken.page.rgba, unresolved.page.rgba,
        "a broken container must fall back in the preview too",
    );
    assert!(
        broken
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "the preview must raise W0004 for a broken @font-face WOFF2; got {:?}",
        broken
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
}
