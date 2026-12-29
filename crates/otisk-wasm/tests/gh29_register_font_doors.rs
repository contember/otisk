//! GH #29 — the two font-registration doors on the WASM handle, and the
//! different moment each one tells you a face is unusable.
//!
//! GH #29 was filed because `registerFont` reported **nothing**: a WOFF
//! or a WOFF2 — the file a web project actually has, since it is what a
//! font service delivers and what `@font-face` wants — was stored
//! unparsed, `fontCount()` went up, and the render quietly drew the
//! bundled Noto Sans. The only evidence was the wrong typeface in the
//! output, which is where the reporter found it.
//!
//! Both of those containers are *used* now — WOFF 1.0 since GH #29,
//! WOFF 2.0 since GH #62 — so the input that stands in for "bytes this
//! engine cannot draw with" here is a `wOF2` signature over a payload
//! no decoder can read. The doors' behaviour is what is under test, not
//! the format.
//!
//! "Report it" turned out to be two different requests, and they are
//! answered by two different doors rather than by one door changing:
//!
//! * `registerFont` keeps the signature and the contract it shipped
//!   with — it takes the bytes, stores them, and returns. The report is
//!   the render's `W0004 FontNotFound`, which since GH #35 reaches a JS
//!   caller through `RasterResult.diagnostics`. Storing rather than
//!   dropping is what gives the render something to diagnose.
//! * `tryRegisterFont` is the loud door, for a host that wants to fail
//!   its own provisioning instead of previewing in the fallback.
//!
//! That split mirrors `EngineBuilder::with_font` / `try_with_font` on
//! the native side, where GH #29 already landed it this way, and it
//! keeps the published `@otisk/preview` surface purely additive.
//!
//! ## What is tested where
//!
//! Here: the half that needs a **render** — bytes `registerFont`
//! accepted, and the `W0004` the render raises about them. The refusal
//! arm of `tryRegisterFont` ends in a `JsValue`, and `JsValue::from_str`
//! **aborts the process** outside wasm, so it is only reachable through
//! the private `JsValue`-free inner function and is unit-tested in
//! `src/lib.rs` (`gh29_register_font_tests`).

// The fixture renders, so it needs the raster-preview surface; under any
// other feature configuration the items under test do not exist.
#![cfg(all(feature = "bindgen", feature = "raster-preview"))]

use otisk_wasm::{OtiskEngine, RasterResult};

/// The bundled Hebrew face. Hebrew is deliberate: no bundled *Latin*
/// face covers these codepoints, so a page that asks for `Brand` and
/// gets the fallback is a page that renders differently — the evidence
/// the issue itself used.
fn hebrew_ttf() -> Vec<u8> {
    otisk::text::HEBREW_FONT_BYTES.to_vec()
}

/// The same face as a WOFF 2.0 container, `glyf` and `hmtx` both
/// transformed — what a font service actually ships (GH #62).
fn hebrew_woff2() -> Vec<u8> {
    otisk::text::test_woff2::encode_woff2(
        &hebrew_ttf(),
        otisk::text::test_woff2::Woff2Options::fully_transformed(),
    )
}

/// A `wOF2` signature over a payload no decoder can read.
///
/// GH #62 taught the engine the format, so this — not a well-formed
/// WOFF2 — is now the "bytes this engine cannot draw with" the doors
/// have to report. The behaviour under test is unchanged; only the
/// fixture that provokes it moved.
fn broken_woff2() -> Vec<u8> {
    otisk::text::test_woff::malformed_woff2_bytes(&hebrew_ttf())
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

fn document() -> String {
    format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:Brand;font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    )
}

/// Render `document()` on a handle carrying `font` under `Brand`,
/// through the **open** door.
///
/// `None` for the resolver argument keeps the call on its success arm,
/// so no `JsValue` is ever constructed and the test is runnable by a
/// plain `cargo test` on the host.
fn render_registering(font: Option<Vec<u8>>) -> RasterResult {
    let mut engine = OtiskEngine::new(Some(20.0));
    if let Some(bytes) = font {
        engine.register_font("Brand", bytes);
    }
    engine
        .render_page_rgba(&document(), "", None, 0, 1.0)
        .unwrap_or_else(|_| panic!("an unusable font is non-fatal — the render still succeeds"))
}

fn codes(result: &RasterResult) -> Vec<String> {
    result.diagnostics().iter().map(|d| d.code()).collect()
}

/// The signature, pinned. `registerFont` takes bytes this engine cannot
/// draw with and **returns** — it does not throw, and it does not drop
/// them.
///
/// This is the contract the export shipped with and the one
/// `EngineBuilder::with_font` keeps natively. It is pinned here as well
/// as in the unit suite because it is the whole reason this surface is
/// an addition rather than a change: a published export that starts
/// throwing breaks every existing caller.
#[test]
fn gh29_register_font_accepts_unusable_bytes_without_throwing() {
    let mut engine = OtiskEngine::new(Some(20.0));
    engine.register_font("Brand", broken_woff2());
    assert_eq!(
        engine.font_count(),
        1,
        "the bytes are kept, not dropped — the render is what reports them",
    );
}

/// …and the render is where the caller finds out. A broken WOFF2
/// registered through the open door raises `W0004 FontNotFound`, which
/// GH #35 put on `RasterResult.diagnostics`, so this reaches a JS
/// host.
///
/// The render still succeeds and still falls back — a missing font is
/// not a reason to refuse to produce a page — but it no longer does so
/// in silence, which is the whole of GH #29 for this door.
#[test]
fn gh29_a_broken_woff2_registered_through_the_open_door_is_diagnosed_by_the_render() {
    let out = render_registering(Some(broken_woff2()));
    assert!(
        codes(&out).iter().any(|c| c == "W0004"),
        "a registered broken WOFF2 must raise W0004 on the render; got {:?}",
        codes(&out),
    );
    // The pixels are the fallback's, exactly as before — the change is
    // the diagnostic, not the raster.
    assert_eq!(
        out.rgba(),
        render_registering(None).rgba(),
        "an unusable face must fall back, pixel for pixel, to the bundled one",
    );
}

/// The control, without which the assertion above proves nothing: a face
/// the engine *can* use raises no font diagnostic and visibly changes
/// the page. "Report what you cannot draw with" must not have become
/// "report everything", and registration must still actually register.
#[test]
fn gh29_a_usable_face_registered_through_the_open_door_is_used_and_silent() {
    let with = render_registering(Some(hebrew_ttf()));
    assert!(
        !codes(&with).iter().any(|c| c == "W0004"),
        "a face the engine can draw with must raise no font diagnostic; got {:?}",
        codes(&with),
    );
    assert_ne!(
        with.rgba(),
        render_registering(None).rgba(),
        "a registered TTF must change the pixels — otherwise it was never used",
    );
}

/// GH #62 — both JS doors take a `.woff2` and **use** it: the pixels
/// are the ones the same face draws as a raw `.ttf`, and no `W0004` is
/// raised.
///
/// "Accepts" would be the weaker claim, and one that held before GH #29
/// too — `registerFont` accepted everything. What is asserted here is
/// that the face reached the raster.
#[test]
fn gh62_both_js_doors_use_a_woff2() {
    let from_ttf = render_registering(Some(hebrew_ttf()));

    // The open door.
    let open = render_registering(Some(hebrew_woff2()));
    assert!(
        !codes(&open).iter().any(|c| c == "W0004"),
        "registerFont must raise no font diagnostic for a WOFF2; got {:?}",
        codes(&open),
    );
    assert_eq!(
        open.rgba(),
        from_ttf.rgba(),
        "registerFont must draw with the face inside the WOFF2",
    );
    assert_ne!(
        open.rgba(),
        render_registering(None).rgba(),
        "the WOFF2 face must be used, not fallen back from",
    );

    // The checked door: it must accept, and the acceptance must mean
    // the render uses the face.
    let mut checked = OtiskEngine::new(Some(20.0));
    checked
        .try_register_font("Brand", hebrew_woff2())
        .unwrap_or_else(|_| panic!("tryRegisterFont must accept a WOFF2"));
    assert_eq!(
        checked.font_count(),
        1,
        "a WOFF2 accepted at the checked door is a face the render will use, \
         so fontCount() counts it",
    );
    let via_checked = checked
        .render_page_rgba(&document(), "", None, 0, 1.0)
        .unwrap_or_else(|_| panic!("render"));
    assert_eq!(
        via_checked.rgba(),
        from_ttf.rgba(),
        "tryRegisterFont must draw with the face inside the WOFF2",
    );
}

/// The loud door's success arm, from the public API rather than the
/// private inner function: `tryRegisterFont` registers a usable face and
/// leaves the handle exactly as `registerFont` would have.
///
/// Its *refusal* arm cannot be reached from here — it builds a `JsValue`
/// and `JsValue::from_str` aborts outside wasm — so it is unit-tested
/// against the inner function in `src/lib.rs`.
#[test]
fn gh29_the_checked_door_registers_a_usable_face() {
    let mut checked = OtiskEngine::new(Some(20.0));
    checked
        .try_register_font("Brand", hebrew_ttf())
        .unwrap_or_else(|_| panic!("a plain TTF must pass the checked door"));
    assert_eq!(checked.font_count(), 1);

    let via_checked = checked
        .render_page_rgba(&document(), "", None, 0, 1.0)
        .unwrap_or_else(|_| panic!("render"));
    assert_eq!(
        via_checked.rgba(),
        render_registering(Some(hebrew_ttf())).rgba(),
        "the two doors must register the same face — the only difference \
         between them is the check in front of the store",
    );
}
