//! Issue 234 (M2) — a CSS mask source is fetched, and a mask source that
//! cannot be fetched is never silent.
//!
//! Before M2 nothing in the engine looked at `mask_image` at all
//! (`register_background_image_urls` walked `background` and stopped), so
//! **no mask URL was ever requested from the asset resolver**. Nothing to
//! mask with, however good the emit path — which is why the plan makes
//! this the piece the banner case (M3) cannot exist without.
//!
//! Asserted the way GH #33 asserts for `<img>`: **through the resolver**.
//! A recording resolver is the only place that can tell "the engine asked
//! for the mask and the bytes arrived" from "the engine never asked", and
//! those two are exactly what a golden-pixel or byte-identity test cannot
//! distinguish while nothing paints the mask yet.
//!
//! The failure half matters as much as the success half. A mask that
//! fails *open* prints the artwork the author asked to cut away, and this
//! repo's recurring defect class (GH #29 / #33 / #63, `W0035`) is the
//! asset that goes missing in silence. A mask source therefore takes the
//! **same** `W0011 ImageLoadFailed` path an `<img>` takes — the existing
//! diagnostic, not a new one, so a missing asset reads identically
//! wherever it was referenced from.

use otisk::asset::{AssetResolver, FetchError};
use otisk::{DiagCode, Engine};
use std::sync::{Arc, Mutex};

/// A 100×100pt page with one masked block, so the only thing that can
/// make the engine touch the resolver is the mask declaration.
const CSS_PREFIX: &str = "@page { size: 100pt 100pt; margin: 0 } \
                          body { margin: 0 } \
                          div { width: 80pt; height: 40pt; background: #333 }";

const HTML: &str = "<!doctype html><html><body><div>banner</div></body></html>";

/// An [`AssetResolver`] that records every URL it is asked for, then
/// serves whatever was registered under it.
#[derive(Default)]
struct RecordingResolver {
    asked: Arc<Mutex<Vec<String>>>,
    served: Vec<(String, Vec<u8>)>,
}

impl RecordingResolver {
    fn serving(url: &str, bytes: Vec<u8>) -> Self {
        Self {
            asked: Arc::default(),
            served: vec![(url.to_owned(), bytes)],
        }
    }

    fn log(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.asked)
    }
}

impl AssetResolver for RecordingResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.asked
            .lock()
            .expect("no other thread panicked holding the log")
            .push(url.to_owned());
        self.served
            .iter()
            .find(|(known, _)| known == url)
            .map(|(_, bytes)| bytes.clone())
            .ok_or(FetchError::NotFound)
    }
}

/// A real 8×8 PNG from the visual-fixture assets — a decodable mask
/// source, so the registration path runs to completion instead of
/// stopping at the codec.
fn png_bytes() -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/assets/logo.png");
    std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()))
}

fn render_with(resolver: RecordingResolver, css: &str) -> (Vec<String>, Vec<otisk::Diagnostic>) {
    let log = resolver.log();
    let out = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds")
        .render(HTML, &format!("{CSS_PREFIX} {css}"))
        .expect("a mask the engine cannot paint is a warning, not an error");
    let asked = log.lock().expect("log not poisoned").clone();
    (asked, out.diagnostics)
}

fn codes(diagnostics: &[otisk::Diagnostic], code: DiagCode) -> usize {
    diagnostics.iter().filter(|d| d.code == code).count()
}

// ---------------------------------------------------------------------------
// The mask source is fetched
// ---------------------------------------------------------------------------

/// The defect, inverted into a gate: a `mask-image: url(...)` must reach
/// the asset resolver. Pre-M2 `asked` came back **empty**.
#[test]
fn issue234_m2_a_mask_url_is_fetched_through_the_resolver() {
    let (asked, diagnostics) = render_with(
        RecordingResolver::serving("banner-mask.png", png_bytes()),
        "div { mask-image: url(banner-mask.png); }",
    );
    assert!(
        asked.iter().any(|u| u == "banner-mask.png"),
        "the mask source was never requested from the resolver; got {asked:?}",
    );
    assert_eq!(
        codes(&diagnostics, DiagCode::ImageLoadFailed),
        0,
        "a mask source that fetched and decoded must not warn: {diagnostics:?}",
    );
}

/// Every layer of a multi-layer mask is fetched, not just the top one —
/// the case the plan's M2 acceptance names, and the one a loop that read
/// only the first list entry would pass.
#[test]
fn issue234_m2_every_mask_layer_url_is_fetched() {
    let mut resolver = RecordingResolver::serving("a.png", png_bytes());
    resolver.served.push(("b.png".to_owned(), png_bytes()));
    resolver.served.push(("c.png".to_owned(), png_bytes()));
    let (asked, diagnostics) = render_with(
        resolver,
        "div { mask-image: url(a.png), url(b.png), url(c.png); mask-size: cover; }",
    );
    for url in ["a.png", "b.png", "c.png"] {
        assert!(
            asked.iter().any(|u| u == url),
            "layer `{url}` was never fetched; got {asked:?}",
        );
    }
    assert_eq!(codes(&diagnostics, DiagCode::ImageLoadFailed), 0);
}

/// A mask that reuses an `<img>`'s artwork is fetched **once**: mask
/// registration goes through the same dedup cache `<img>` and
/// `background-image` share, so the document carries one image entry, not
/// two.
#[test]
fn issue234_m2_a_mask_sharing_an_img_url_is_fetched_once() {
    let resolver = RecordingResolver::serving("shared.png", png_bytes());
    let log = resolver.log();
    let out = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds")
        .render(
            "<!doctype html><html><body><img src=\"shared.png\">\
             <div>banner</div></body></html>",
            &format!("{CSS_PREFIX} div {{ mask-image: url(shared.png); }}"),
        )
        .expect("renders");
    let asked = log.lock().expect("log not poisoned").clone();
    assert_eq!(
        asked.iter().filter(|u| *u == "shared.png").count(),
        1,
        "the mask must hit the `<img>` dedup cache, not re-fetch; got {asked:?}",
    );
    assert_eq!(codes(&out.diagnostics, DiagCode::ImageLoadFailed), 0);
}

// ---------------------------------------------------------------------------
// A mask source that fails is loud
// ---------------------------------------------------------------------------

/// A mask source the resolver cannot satisfy raises `W0011
/// ImageLoadFailed` — the existing diagnostic an `<img>` failure uses,
/// deliberately not a new code, so the author reads one message for one
/// kind of problem.
///
/// And the render still succeeds: a missing mask degrades to an unmasked
/// element. Since Issue 234 (M4) that is the *only* thing said about it —
/// this declaration is a shape the engine paints, so `W0037` has nothing
/// to report and the one code names the one problem. `--strict` is the
/// knob that refuses to ship it.
#[test]
fn issue234_m2_an_unfetchable_mask_source_raises_w0011() {
    let (asked, diagnostics) = render_with(
        RecordingResolver::default(),
        "div { mask-image: url(missing-mask.png); }",
    );
    assert!(
        asked.iter().any(|u| u == "missing-mask.png"),
        "it must have been *tried*; got {asked:?}",
    );
    assert_eq!(
        codes(&diagnostics, DiagCode::ImageLoadFailed),
        1,
        "a mask source that never arrived must not vanish in silence: {diagnostics:?}",
    );
    // Issue 234 (M4) — and `W0011` is the *only* thing said about it.
    // `mask-image: url(missing-mask.png)` at the initial `mask-mode` is
    // now a shape the engine paints (`match-source` over a raster source
    // resolves to alpha), so `W0037` correctly stays silent: the mask was
    // not dropped for being unpaintable, its asset never arrived. Two
    // codes for one missing file, each pointing at a different fix, is
    // how a build log stops being read — see `Mask::painted_layer`'s
    // closing paragraph, which has said this since M3.
    assert_eq!(
        codes(&diagnostics, DiagCode::MaskDeclarationIgnored),
        0,
        "a mask that failed to *load* is a W0011, not also a W0037: {diagnostics:?}",
    );
    assert_eq!(
        DiagCode::ImageLoadFailed.to_string(),
        "W0011",
        "the code the author greps for",
    );
}

/// Bytes that fetch but do not decode take the same path — the codec
/// boundary is not a second, quieter place for a mask to disappear.
#[test]
fn issue234_m2_an_undecodable_mask_source_raises_w0011() {
    let (_, diagnostics) = render_with(
        RecordingResolver::serving("broken.png", b"not an image at all".to_vec()),
        "div { mask-image: url(broken.png); }",
    );
    assert_eq!(
        codes(&diagnostics, DiagCode::ImageLoadFailed),
        1,
        "undecodable mask bytes must warn: {diagnostics:?}",
    );
}

// ---------------------------------------------------------------------------
// …and the references that are NOT assets stay out of the resolver
// ---------------------------------------------------------------------------

/// `mask-image: url(#shape)` names an SVG `<mask>` element in **this**
/// document, not an asset. Handing it to the resolver would manufacture a
/// `W0011` for a reference that is not missing at all — a false alarm is
/// how a true alarm gets filtered out of a build log.
#[test]
fn issue234_m2_a_same_document_fragment_is_not_an_asset_fetch() {
    let (asked, diagnostics) = render_with(
        RecordingResolver::default(),
        "div { mask-image: url(#shape); }",
    );
    assert!(
        !asked.iter().any(|u| u.contains("shape")),
        "a same-document fragment must never be fetched; got {asked:?}",
    );
    assert_eq!(
        codes(&diagnostics, DiagCode::ImageLoadFailed),
        0,
        "…and must raise no fetch failure: {diagnostics:?}",
    );
    // Issue 234 (M5) — and it is silent in the other direction too. The
    // fragment names no `<mask>` in this document, so per CSS Masking 1
    // the element is simply not masked; that is not a declaration the
    // engine dropped, so it is not a `W0037` either.
    assert_eq!(
        codes(&diagnostics, DiagCode::MaskDeclarationIgnored),
        0,
        "an unresolvable fragment is not-masked, not unsupported: {diagnostics:?}",
    );
}

/// An external SVG *with* a fragment is the opposite case: the file is a
/// real asset and is fetched; selecting the `<mask>` inside it is plan
/// issue M5's job.
#[test]
fn issue234_m2_an_external_svg_fragment_is_fetched() {
    let svg = std::fs::read(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/visual/assets/logo.svg"),
    )
    .expect("read logo.svg");
    let (asked, _) = render_with(
        RecordingResolver::serving("shapes.svg#m", svg),
        "div { mask-image: url(shapes.svg#m); }",
    );
    assert!(
        asked.iter().any(|u| u == "shapes.svg#m"),
        "an external file is an asset even with a fragment; got {asked:?}",
    );
}

/// A gradient mask source fetches nothing — it is evaluated, not loaded —
/// so a gradient-masked document must not touch the resolver at all.
///
/// Issue 234 (M5) changed the second half of this test. M2 asserted the
/// bytes did not move, because nothing painted a mask then; M5 paints
/// gradients, so the assertion is now that they **do** move. The
/// resolver-silence half is the part that was always about resources, and
/// it is unchanged.
#[test]
fn issue234_m2_a_gradient_mask_fetches_nothing_and_moves_no_bytes() {
    let resolver = RecordingResolver::default();
    let log = resolver.log();
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    let masked = engine
        .render(
            HTML,
            &format!("{CSS_PREFIX} div {{ mask-image: linear-gradient(black, white); }}"),
        )
        .expect("renders");
    let unmasked = engine.render(HTML, CSS_PREFIX).expect("renders");
    assert!(
        log.lock().expect("log not poisoned").is_empty(),
        "a gradient mask has nothing to fetch; got {:?}",
        log.lock().expect("log not poisoned"),
    );
    assert_ne!(
        masked.bytes, unmasked.bytes,
        "Issue 234 (M5) paints a gradient mask, so the bytes must move",
    );
}
