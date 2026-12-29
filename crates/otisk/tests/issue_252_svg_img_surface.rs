//! Issue 252 (Phase 8) — integration test: an `<img src="*.svg">`
//! element no longer surfaces `E0011 ImageLoadFailed` at the
//! diagnostic boundary. SVG bytes flow through the new
//! `crate::image::decode_svg` codec entry, produce a
//! `DocumentImage::Svg` carrier, and the box-tree builder records the
//! `<img>` element instead of dropping it.
//!
//! This pins the spec's acceptance bullet:
//!   > `<img src="*.svg">` no longer surfaces `E0011 ImageLoadFailed`;
//!   > produces a `Box::Image` with `SvgDocument` carrier
//!
//! Issue 262 (Phase 9) update: the `W0022 SvgCmykColorDropped`
//! placeholder is no longer fired indiscriminately for every SVG.
//! It now fires ONLY when the parallel-XML CMYK / spot recovery pass
//! (`crate::svg::cmyk_recovery::analyze_svg`) detected non-sRGB
//! declarations it could not honour. SVGs without such declarations
//! — including the `VALID_SVG` fixture below — are now silent on
//! the W0022 surface. The test was widened in commit-XXX to cover
//! both cases.

use otisk::{AssetResolver, DiagCode, Engine, FetchError, InMemoryResolver};

const VALID_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="#3366cc"/>
</svg>"##;

const MALFORMED_SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg'>not closed";

fn html_with_svg(src_url: &str) -> String {
    format!(
        "<!DOCTYPE html><html><body><p>Hello.</p><img src=\"{src_url}\" alt=\"\"/></body></html>",
    )
}

fn make_resolver_with_svg(url: &str, bytes: &'static [u8]) -> InMemoryResolver {
    let mut r = InMemoryResolver::new();
    r.add(url, bytes.to_vec());
    r
}

#[test]
fn issue_252_img_src_svg_does_not_surface_e0011() {
    let url = "logo.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, VALID_SVG);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");

    // The acceptance criterion: zero E0011 diagnostics emitted.
    for diag in &out.diagnostics {
        assert_ne!(
            diag.code,
            DiagCode::ImageLoadFailed,
            "Issue 252 must not emit E0011 ImageLoadFailed for a well-formed \
             SVG `<img src>`; got: {diag}",
        );
    }
    // Issue 262 update: W0022 no longer fires for SVGs with only sRGB
    // colour declarations. `VALID_SVG` uses `#3366cc` (sRGB) so the
    // recovery plan is empty and no W0022 is emitted.
    let saw_placeholder = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(
        !saw_placeholder,
        "Issue 262: pure-sRGB SVG must NOT emit W0022 (no carrier widening); \
         diagnostics: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
    // Sanity: the render still produces non-empty PDF bytes (i.e. the
    // SVG carrier doesn't pollute the emit path).
    assert!(!out.bytes.is_empty(), "PDF bytes must be non-empty");
}

/// Issue 262 (Phase 9) — an SVG whose `fill` uses a malformed
/// `device-cmyk(...)` declaration surfaces a W0022 diagnostic with
/// the URL in the `url` arg, since the parallel-XML walk counts the
/// failure as unrecoverable. Well-formed `device-cmyk()` is silent
/// (the rewrite succeeds end-to-end; see
/// `tests/issue_262_svg_cmyk_recovery.rs`).
#[test]
fn issue_262_malformed_device_cmyk_surfaces_w0022() {
    let svg: &[u8] =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
        <rect x="0" y="0" width="48" height="48" fill="device-cmyk()"/>
    </svg>"##;
    let url = "broken.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, svg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let w0022 = out
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(
        w0022.is_some(),
        "malformed device-cmyk() must surface W0022; diagnostics: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

#[test]
fn issue_252_img_src_malformed_svg_surfaces_e0020_not_e0011() {
    let url = "bad.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, MALFORMED_SVG);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");

    let saw_e0011 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::ImageLoadFailed);
    assert!(
        !saw_e0011,
        "malformed SVG must NOT surface E0011 (raster path); got E0011 \
         among: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
    let saw_e0020 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgParseError);
    assert!(
        saw_e0020,
        "malformed SVG must surface E0020 SvgParseError; got: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

#[test]
fn issue_252_img_src_unfetchable_url_keeps_e0011() {
    // Pre-Issue-252 raster path: a URL the resolver can't satisfy
    // continues to surface E0011 (the resolver fetch error fires
    // BEFORE the codec dispatch, so the SVG path is never entered).
    struct AlwaysFail;
    impl AssetResolver for AlwaysFail {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotFound)
        }
    }
    let html = html_with_svg("missing.svg");
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(AlwaysFail))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let saw_e0011 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::ImageLoadFailed);
    assert!(
        saw_e0011,
        "resolver-fetch failures must still surface E0011 (codec dispatch is downstream); \
         got: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}
