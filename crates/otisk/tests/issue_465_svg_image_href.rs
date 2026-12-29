//! Issue 465 (= GH #18) — SVG `<image href="url">` resolves through the
//! engine's asset resolver.
//!
//! The reporter's diagnosis was "resolver-supplied raster bytes never
//! paint". Measured per carrier, it was narrower and more specific: two of
//! the three carriers already worked, and the broken one is the carrier
//! their compiler emits for *every* image — which is why they saw a total
//! blackout.
//!
//! Root cause: `usvg::Options::image_href_resolver` was never set, so
//! usvg's default applied — the `data:` arm decodes in-process (their
//! working control), while the string arm resolves against
//! `resources_dir`, which the engine leaves unset and which means nothing
//! under WASM anyway. The engine's `AssetResolver` was never consulted and
//! nothing was reported.

use otisk::{AssetResolver, Engine, FetchError, InMemoryResolver};

fn red_png() -> Vec<u8> {
    let mut img = image::RgbaImage::new(2, 2);
    for p in img.pixels_mut() {
        *p = image::Rgba([255, 0, 0, 255]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encodes");
    out.into_inner()
}

#[cfg(feature = "raster-preview")]
fn red_px(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
        .count()
}

#[cfg(feature = "raster-preview")]
fn ink(html: &str, resolver: InMemoryResolver) -> usize {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    red_px(&page.rgba)
}

#[cfg(feature = "raster-preview")]
fn seeded() -> InMemoryResolver {
    let mut r = InMemoryResolver::new();
    r.add("/seed/x.png", red_png());
    r
}

/// All three carriers must paint a resolver-served image.
///
/// The `<img>` and `background-image` rows are not new coverage — they
/// already worked, and they are here so a future change cannot quietly
/// regress them while "fixing" the third. The `<svg><image href>` row is
/// the bug: it measured **0** painted pixels.
#[cfg(feature = "raster-preview")]
#[test]
fn issue465_all_three_carriers_paint_through_the_resolver() {
    // ~100 CSS px square = 75 x 75 device px = 5625 px of ink.
    const MIN: usize = 4000;

    let img = ink(
        r#"<!doctype html><html><body>
          <img src="/seed/x.png" style="width:100px;height:100px">
        </body></html>"#,
        seeded(),
    );
    assert!(img > MIN, "<img src> via resolver must paint (got {img})");

    let bg = ink(
        r#"<!doctype html><html><body>
          <div style="position:absolute;left:0;top:0;width:100px;height:100px;background-image:url('/seed/x.png');background-size:100px 100px"></div>
        </body></html>"#,
        seeded(),
    );
    assert!(
        bg > MIN,
        "background-image via resolver must paint (got {bg})"
    );

    let svg = ink(
        r#"<!doctype html><html><body>
          <div style="position:absolute;left:0;top:0;width:100px;height:100px">
            <svg width="100" height="100" viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg"><image href="/seed/x.png" width="100" height="100"/></svg>
          </div>
        </body></html>"#,
        seeded(),
    );
    assert!(
        svg > MIN,
        "SVG <image href> via resolver must paint (got {svg}) — this is GH#18",
    );
}

/// The `data:` href arm is usvg's own and must stay untouched — it is
/// the path the reporter used as their working control, and every
/// existing data-URI fixture depends on it byte-for-byte.
#[cfg(feature = "raster-preview")]
#[test]
fn issue465_data_uri_href_still_paints() {
    let html = r##"<!doctype html><html><body>
          <div style="position:absolute;left:0;top:0;width:100px;height:100px">
            <svg width="100" height="100" viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg"><image href="data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20viewBox%3D%220%200%2010%2010%22%3E%3Crect%20width%3D%2210%22%20height%3D%2210%22%20fill%3D%22%23FF0000%22%2F%3E%3C%2Fsvg%3E" width="100" height="100"/></svg>
          </div>
        </body></html>"##;
    let painted = ink(html, seeded());
    assert!(
        painted > 4000,
        "data: href must still paint (got {painted})"
    );
}

/// A resolver that refuses everything must produce a **diagnostic**, not
/// a silent blank region. usvg's own behaviour is to drop the `<image>`
/// without a word, which is exactly how this bug reached a user.
#[test]
fn issue465_refused_href_is_reported_not_silent() {
    struct DenyAll;
    impl AssetResolver for DenyAll {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotFound)
        }
    }
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(DenyAll))
        .build()
        .expect("engine builds");
    let html = r#"<!doctype html><html><body>
      <svg width="100" height="100" xmlns="http://www.w3.org/2000/svg"><image href="/missing.png" width="100" height="100"/></svg>
    </body></html>"#;
    let out = engine.render(html, "").expect("render must not abort");
    assert!(
        out.diagnostics.iter().any(|d| {
            let s = format!("{d:?}");
            s.contains("missing.png")
        }),
        "an unresolvable <image href> must surface a diagnostic; got {:?}",
        out.diagnostics,
    );
}

/// A document with no external `<image>` reference must be untouched by
/// this change — the no-resolver and data-URI paths keep their bytes.
#[test]
fn issue465_documents_without_external_hrefs_are_byte_identical() {
    let html = r##"<!doctype html><html><body>
      <svg width="100" height="100" viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg"><circle cx="50" cy="50" r="40" fill="#FF0000"/></svg>
    </body></html>"##;
    let a = Engine::builder().build().unwrap().render(html, "").unwrap();
    let b = Engine::builder()
        .with_asset_resolver(Box::new(seeded_native()))
        .build()
        .unwrap()
        .render(html, "")
        .unwrap();
    assert_eq!(
        a.bytes, b.bytes,
        "an SVG with no external href must render identically with or without a resolver",
    );
}

fn seeded_native() -> InMemoryResolver {
    let mut r = InMemoryResolver::new();
    r.add("/seed/x.png", red_png());
    r
}
