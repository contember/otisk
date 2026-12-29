//! GH #49 — the bounded raster export, and the exports it must not have
//! disturbed.
//!
//! GH #35 put `diagnostics` on every render that **returns**. A render
//! that **fails** still reported nothing but a string, even though the
//! engine has answered `Result<RasterPreview, FailedRaster>` since Issue
//! 480 — the binding called neither that entry point nor the bounded
//! wrapper, and had no bounded door at all. `render_page_rgba_bounded` /
//! `OtiskEngine#renderPageRgbaBounded` are that door.
//!
//! The additive shape is the point. Handing a JS caller a list alongside
//! a failure means throwing a structured object where a bare string has
//! always been thrown, which breaks every existing `catch` in the
//! published `@otisk/preview` package. So the failure arm moved to a new
//! export and the shipped ones were left exactly as they were — the
//! same move GH #29 made with `try_with_font` on the native side and
//! with `tryRegisterFont` on this one.
//!
//! ## What is tested where
//!
//! The failure arm itself is a unit test (`gh49_bounded_raster_tests` in
//! `src/lib.rs`): it ends in a `JsValue`, and `JsValue::from_str`
//! **aborts the process** outside wasm, so only the private,
//! `JsValue`-free inner function is reachable from a `cargo test` — the
//! same split GH #29 made for `try_register_font_inner`. What is reachable
//! from here is the public success arm, and the source-level evidence
//! that the pre-existing throw is untouched.

// The whole file exercises the raster-preview bindgen surface; under any
// other feature configuration the items under test do not exist.
#![cfg(all(feature = "bindgen", feature = "raster-preview"))]

use otisk_wasm::{render_page_rgba, render_page_rgba_bounded, OtiskEngine, RasterResult};

/// The GH #35 fixture — an `@font-face` that never resolves (`W0004`)
/// and an `<img>` whose bytes never arrive (`W0011`), rendered with no
/// asset resolver, which is what a host that forgot to wire one up
/// actually does.
const DIRTY_CSS: &str = r#"
    @font-face { font-family: "Brand Face"; font-weight: 400; src: url("brand-regular.ttf"); }
    body { font-family: "Brand Face"; }
"#;
const DIRTY_HTML: &str = r#"<p>Invoice</p><img src="assets/qr.png" width="80" height="80">"#;

/// A budget no page-sized raster can exceed, so these calls stay on the
/// success arm and never construct a `JsValue`.
const ROOMY: Option<f64> = Some(4.0e8);

fn codes(result: &RasterResult) -> Vec<String> {
    result.diagnostics().iter().map(|d| d.code()).collect()
}

/// The new free export answers the same `RasterResult` the plain one
/// does — same pixels, same diagnostics — when the budget fits. A
/// bounded call is the same render with a ceiling, not a second
/// rasteriser.
#[test]
fn the_bounded_export_returns_the_page_the_plain_export_returns() {
    let bounded =
        render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0, ROOMY)
            .unwrap_or_else(|_| panic!("a page-sized raster fits a 400-megapixel budget"));
    let plain = render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0)
        .unwrap_or_else(|_| panic!("the plain door renders this fixture"));

    assert_eq!(bounded.width(), plain.width());
    assert_eq!(bounded.height(), plain.height());
    assert_eq!(bounded.rgba(), plain.rgba(), "a budget must not repaint");
    assert_eq!(codes(&bounded), codes(&plain));
    assert!(
        codes(&bounded).iter().any(|c| c == "W0004"),
        "the success arm still reports what it dropped; got {:?}",
        codes(&bounded),
    );
}

/// The handle's bounded method is the same render as the free one, so
/// the two cannot report different things about one document — the
/// divergence GH #35 was filed about.
#[test]
fn the_handle_and_the_free_export_agree() {
    let free =
        render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0, ROOMY)
            .unwrap_or_else(|_| panic!("render"));
    let handle = OtiskEngine::new(Some(20.0))
        .render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, None, 0, 1.0, ROOMY)
        .unwrap_or_else(|_| panic!("render"));

    assert_eq!(free.width(), handle.width());
    assert_eq!(free.height(), handle.height());
    assert_eq!(free.rgba(), handle.rgba());
    assert_eq!(codes(&free), codes(&handle));
    assert_eq!(free.page_count(), handle.page_count());
}

/// An absent budget is the opt-out, spelled the way JS spells an absent
/// argument. It must render, not refuse.
#[test]
fn an_absent_budget_renders() {
    let result =
        render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0, None)
            .unwrap_or_else(|_| panic!("null max_pixels means no area budget"));
    assert!(result.width() > 0 && result.height() > 0);
}

/// GH #49's other addition: the page count rides on the success arm too,
/// off the same layout that produced the page. Every door populates it,
/// for the reason every door populates `diagnostics` — one shared
/// `RasterResult` type whose field is filled by some doors and not
/// others is indistinguishable, at the call site, from a document that
/// has nothing to report.
#[test]
fn every_door_reports_the_page_count() {
    let plain = render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0)
        .unwrap_or_else(|_| panic!("render"));
    let bounded =
        render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0, ROOMY)
            .unwrap_or_else(|_| panic!("render"));
    let handle = OtiskEngine::new(Some(20.0))
        .render_page_rgba(DIRTY_HTML, DIRTY_CSS, None, 0, 1.0)
        .unwrap_or_else(|_| panic!("render"));
    let handle_bounded = OtiskEngine::new(Some(20.0))
        .render_page_rgba_bounded(DIRTY_HTML, DIRTY_CSS, None, 0, 1.0, ROOMY)
        .unwrap_or_else(|_| panic!("render"));

    for (door, result) in [
        ("render_page_rgba", &plain),
        ("render_page_rgba_bounded", &bounded),
        ("renderPageRgba", &handle),
        ("renderPageRgbaBounded", &handle_bounded),
    ] {
        assert_eq!(
            result.page_count(),
            1,
            "{door} must report the page count of the document it laid out",
        );
    }
}

// -----------------------------------------------------------------------------
// The non-breakage pin
// -----------------------------------------------------------------------------

/// The whole justification for adding a door instead of changing one is
/// that `renderPageRgba` keeps throwing what it always threw: a bare
/// string, which is what every `catch` in the published `@otisk/preview`
/// package is written against.
///
/// That claim cannot be executed here. The arm throws a `JsValue`, and
/// every `JsValue` operation **aborts the process** outside wasm; there
/// is no browser gate in this suite to run it in either (`wasm_parity` is
/// deliberately the one slow WASM gate). So it is pinned the way Issue
/// 483 pins the published bundle's export list — on the source, which is
/// where the property actually lives. The complementary type-level pin
/// (the exact argument shape and error type of both exports) is a unit
/// test in `src/lib.rs`, where `JsValue` can be named.
///
/// Read together they say: same arguments, same error type, error still
/// built with `JsValue::from_str` and never with the structured
/// `JsValue::from`, no mention of `RasterFailure` or `max_pixels`
/// anywhere in either body.
fn source() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// The text of one function, from its `pub fn` line to its closing brace
/// — `end` is the dedent that closes it (`"\n}\n"` for a free function,
/// `"\n    }\n"` for a method).
fn body(src: &str, start: &str, end: &str) -> String {
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("the source no longer contains {start:?}"));
    let rest = &src[from..];
    let to = rest
        .find(end)
        .unwrap_or_else(|| panic!("no closing {end:?} after {start:?}"));
    rest[..to].to_owned()
}

/// Every property the two shipped raster exports have to keep.
fn assert_still_throws_a_bare_string(door: &str, body: &str) {
    assert!(
        body.contains("-> Result<RasterResult, JsValue>"),
        "{door}: the return type is part of the JS contract",
    );
    assert!(
        body.contains(r#"JsValue::from_str(&format!("{e}"))"#),
        "{door}: the render failure must still be stringified",
    );
    assert!(
        !body.contains("JsValue::from("),
        "{door}: a structured throw here breaks every published `catch`",
    );
    assert!(
        !body.contains("RasterFailure"),
        "{door}: GH #49's failure object belongs to the new export only",
    );
    assert!(
        !body.contains("max_pixels"),
        "{door}: the budget belongs to the new export only",
    );
}

/// The free export, unchanged: seven arguments in the order they have
/// always been in, and a stringified throw. `margin_mm` is
/// `Option<f32>` (it shipped as `f32`) so JS may pass `null` / `undefined`; a call passing a
/// number is unaffected.
#[test]
fn the_free_render_page_rgba_still_throws_a_bare_string() {
    let src = source();
    let body = body(&src, "pub fn render_page_rgba(\n    html: &str,", "\n}\n");
    assert!(
        body.starts_with(
            "pub fn render_page_rgba(\n\
             \x20   html: &str,\n\
             \x20   css: &str,\n\
             \x20   margin_mm: Option<f32>,\n\
             \x20   assets: Option<JsValue>,\n\
             \x20   output_intent: Option<JsValue>,\n\
             \x20   page_index: usize,\n\
             \x20   scale: f32,\n\
             ) -> Result<RasterResult, JsValue> {",
        ),
        "the argument shape is the contract (`docs/versioning.md` §1.1); got:\n{body}",
    );
    assert_still_throws_a_bare_string("render_page_rgba", &body);
}

/// The handle method — the export GH #35 was filed against — unchanged
/// too.
#[test]
fn the_handle_render_page_rgba_still_throws_a_bare_string() {
    let src = source();
    let body = body(
        &src,
        "pub fn render_page_rgba(\n        &self,",
        "\n    }\n",
    );
    assert!(
        body.starts_with(
            "pub fn render_page_rgba(\n\
             \x20       &self,\n\
             \x20       html: &str,\n\
             \x20       css: &str,\n\
             \x20       assets: Option<JsValue>,\n\
             \x20       page_index: usize,\n\
             \x20       scale: f32,\n\
             \x20   ) -> Result<RasterResult, JsValue> {",
        ),
        "the argument shape is the contract (`docs/versioning.md` §1.1); got:\n{body}",
    );
    assert_still_throws_a_bare_string("OtiskEngine#renderPageRgba", &body);
}

/// …and the new one is the only place the structured throw appears, so
/// the pin above cannot pass by the failure object having quietly moved
/// somewhere else.
#[test]
fn the_bounded_export_is_the_only_structured_throw() {
    let src = source();
    let adapters = src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains(".map_err(JsValue::from)"))
        .count();
    assert_eq!(
        adapters, 2,
        "exactly two adapters convert a RasterFailure into a throw: the \
         free bounded export and the handle's",
    );
}
