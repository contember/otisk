//! GH #35 — the raster preview reports what it dropped.
//!
//! `OtiskEngine.renderPageRgba` returned `{ width, height, rgba }` and
//! nothing else: the render collected diagnostics and the binding threw
//! them away, so the browser preview — the one surface whose job is to
//! tell an author what the print artifact will look like — could not
//! tell them what it failed to draw. The engine had already solved this
//! a layer down (`Engine::render_page_rgba_with_diagnostics`, Issue
//! 297); the binding called the discarding wrapper instead.
//!
//! These tests pin the fix at the **WASM-facing** boundary, which is
//! where it was missing. That the *engine* raises `W0011` / `W0004` for
//! this input is already covered in `crates/otisk/src/pipeline_tests.rs`
//! (`issue_454_no_resolver_at_all_still_raises_font_and_image_diagnostics`);
//! what is new here is that the list survives the crossing into
//! `RasterResult`.
//!
//! ## Why a plain `#[test]` and not `wasm_bindgen_test`
//!
//! `otisk-wasm` builds for the host as an `rlib` (see its `[lib]`
//! `crate-type`), and `#[wasm_bindgen]` leaves the annotated items as
//! ordinary Rust functions and methods there. Every call below stays on
//! the success path and passes `None` for the `assets` argument, so no
//! `JsValue` is ever constructed — a `JsValue` operation outside wasm
//! would panic. That keeps the gate in `cargo test`, with no browser and
//! no `wasm-pack`.

// The whole file exercises the raster-preview bindgen surface. Under any
// other feature configuration (`parity_export`, or `bindgen` alone) the
// items under test do not exist, so the file compiles to nothing.
#![cfg(all(feature = "bindgen", feature = "raster-preview"))]

use otisk_wasm::{render_page_rgba, OtiskEngine, RasterResult};

/// A document that fails two different ways, neither of them fatally:
/// an `@font-face` rule whose `src` cannot be fetched (`W0004`
/// `FontNotFound`) and an `<img>` whose bytes never arrive (`W0011`
/// `ImageLoadFailed`). Rendered with no asset resolver, which is what a
/// browser host that forgot to wire one up actually does.
const DIRTY_CSS: &str = r#"
    @font-face { font-family: "Brand Face"; font-weight: 400; src: url("brand-regular.ttf"); }
    body { font-family: "Brand Face"; }
"#;
const DIRTY_HTML: &str = r#"<p>Invoice</p><img src="assets/qr.png" width="80" height="80">"#;

/// Nothing to complain about: no external assets, no unknown properties.
const CLEAN_HTML: &str = "<p>Hello</p>";
const CLEAN_CSS: &str = "p { color: black; }";

/// Every rendered page still has to be a page — the diagnostics ride
/// *alongside* the pixels, they do not replace them.
fn assert_pixels_intact(result: &RasterResult) {
    assert!(result.width() > 0, "device width must be positive");
    assert!(result.height() > 0, "device height must be positive");
    assert_eq!(
        result.rgba().len(),
        4 * result.width() as usize * result.height() as usize,
        "rgba buffer must be 4 bytes per device pixel",
    );
}

/// The free export: a document that drops a font and an image reports
/// both codes.
#[test]
fn free_render_page_rgba_carries_the_diagnostics_the_render_raised() {
    let result = render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0)
        .expect("a dropped font and a dropped image are non-fatal");
    assert_pixels_intact(&result);

    let codes: Vec<String> = result.diagnostics().iter().map(|d| d.code()).collect();
    assert!(
        codes.iter().any(|c| c == "W0011"),
        "an undecodable <img> must reach JS as W0011; got {codes:?}",
    );
    assert!(
        codes.iter().any(|c| c == "W0004"),
        "an unresolvable @font-face must reach JS as W0004; got {codes:?}",
    );
}

/// The handle method — the export the issue was filed against.
#[test]
fn engine_handle_render_page_rgba_carries_the_diagnostics_too() {
    let engine = OtiskEngine::new(Some(20.0));
    let result = engine
        .render_page_rgba(DIRTY_HTML, DIRTY_CSS, None, 0, 1.0)
        .expect("a dropped font and a dropped image are non-fatal");
    assert_pixels_intact(&result);

    let codes: Vec<String> = result.diagnostics().iter().map(|d| d.code()).collect();
    assert!(
        codes.iter().any(|c| c == "W0011"),
        "an undecodable <img> must reach JS as W0011; got {codes:?}",
    );
    assert!(
        codes.iter().any(|c| c == "W0004"),
        "an unresolvable @font-face must reach JS as W0004; got {codes:?}",
    );
}

/// The free function and the handle are two doors onto one render, so
/// they must report the same list for the same document. A difference
/// here would be the fix landing on one export and not the other —
/// which is the shape of the bug this issue is about.
#[test]
fn the_free_export_and_the_handle_report_the_same_codes() {
    let free =
        render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0).expect("render");
    let handle = OtiskEngine::new(Some(20.0))
        .render_page_rgba(DIRTY_HTML, DIRTY_CSS, None, 0, 1.0)
        .expect("render");

    let free_codes: Vec<String> = free.diagnostics().iter().map(|d| d.code()).collect();
    let handle_codes: Vec<String> = handle.diagnostics().iter().map(|d| d.code()).collect();
    assert_eq!(
        free_codes, handle_codes,
        "the two raster entry points must not disagree about one document",
    );
}

/// The JS-facing shape itself: a stable `Wxxxx` slug a host can branch
/// on, a lower-case severity matching `otisk-server`'s JSON, and a
/// non-empty message. If `code` ever became prose, every consumer's
/// `switch` would break silently.
#[test]
fn the_js_shape_is_a_stable_code_a_severity_and_a_message() {
    let result =
        render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0).expect("render");
    let diagnostics = result.diagnostics();
    assert!(
        !diagnostics.is_empty(),
        "this document raises at least W0004 and W0011",
    );

    for d in &diagnostics {
        let code = d.code();
        let mut chars = code.chars();
        assert!(
            matches!(chars.next(), Some('W' | 'E')),
            "code must be the canonical slug, got {code:?}",
        );
        assert!(
            chars.clone().count() == 4 && chars.all(|c| c.is_ascii_digit()),
            "code must be a 4-digit slug, got {code:?}",
        );
        assert!(
            matches!(d.severity().as_str(), "error" | "warning" | "info"),
            "severity must match the server's lower-case vocabulary, got {:?}",
            d.severity(),
        );
        assert!(!d.message().is_empty(), "{code} must carry a message");
        // A span is optional by design — a font fetch failure references
        // the resolver, not a stylesheet line — but line and column are
        // either both present or both absent.
        assert_eq!(
            d.line().is_some(),
            d.column().is_some(),
            "{code}: line and column come from one span",
        );
    }
}

/// Empty is still an ordinary answer. The fix must not manufacture
/// diagnostics for a clean document — otherwise a host that surfaces the
/// list gets a permanent false warning.
#[test]
fn a_clean_document_reports_no_diagnostics() {
    let result =
        render_page_rgba(CLEAN_HTML, CLEAN_CSS, Some(20.0), None, None, 0, 1.0).expect("render");
    assert_pixels_intact(&result);
    let codes: Vec<String> = result.diagnostics().iter().map(|d| d.code()).collect();
    assert!(
        codes.is_empty(),
        "a document with nothing wrong must raise nothing; got {codes:?}",
    );
}

/// The pixels are the same ones the pre-fix path produced: routing
/// through the diagnostics-carrying entry point changes what is *also*
/// returned, never what is drawn. The deprecated `Engine::render_page_rgba`
/// is the discarding wrapper around the very same call, so comparing the
/// two buffers is the direct statement of that, and pins that the
/// deprecated wrapper still draws the same page.
#[test]
#[allow(deprecated)]
fn routing_through_the_diagnostics_entry_point_does_not_move_a_pixel() {
    let via_binding =
        render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0).expect("render");
    let via_engine = otisk::Engine::builder()
        .with_margins_mm(20.0)
        .with_asset_resolver(Box::new(otisk::InMemoryResolver::new()))
        .build()
        .expect("builder")
        .render_page_rgba(DIRTY_HTML, DIRTY_CSS, 0, 1.0)
        .expect("render");

    assert_eq!(via_binding.width(), via_engine.width_px);
    assert_eq!(via_binding.height(), via_engine.height_px);
    assert_eq!(
        via_binding.rgba(),
        via_engine.rgba,
        "the raster bytes must be identical to the discarding path's",
    );
}
