//! Issue 480 — the raster branch must not drop the diagnostics its failures
//! raised.
//!
//! [`otisk::RasterPreview`] has carried `diagnostics` since Issue 297, so a
//! successful preview told the caller everything the render saw. A failing
//! one told it nothing, in **all three** [`otisk::RasterError`] arms — even
//! though the information provably existed at the moment each was raised:
//! `PageOutOfRange` reports the document's real page count, which is only
//! knowable *after* layout ran; `TooManyPixels` reports dimensions measured
//! off the laid-out page; and `Render` wraps precisely the error type Issue
//! 477 taught to carry them. The list was computed, held, and then dropped.
//!
//! [`otisk::Engine::render_page_rgba_bounded_with_failure_diagnostics`] is
//! the additive fix, shaped after Issue 477's
//! `render_with_failure_diagnostics` (itself shaped after Issue 297's
//! `render_page_rgba_with_diagnostics`): a sibling entry point returning
//! [`otisk::FailedRaster`], with [`otisk::Engine::render_page_rgba_bounded`]
//! retained as a thin wrapper that discards the list.
//!
//! **No [`otisk::RasterError`] variant grew a payload**, and that is a
//! stricter requirement here than it was on `RenderError`: the enum is not
//! `#[non_exhaustive]` (so a new *variant* would break too) and two of its
//! three variants are struct variants that callers destructure exhaustively.
//! Nothing that matches on one had to change.
//!
//! Gated behind the `raster-preview` Cargo feature, like the entry point
//! itself. Run with:
//!
//! ```sh
//! cargo test -p otisk --features raster-preview \
//!   --test issue_480_raster_failure_diagnostics
//! ```
//!
//! Since 3.2 `render_page_rgba_bounded_with_failure_diagnostics` is the
//! engine's one raster entry point and `render_page_rgba_bounded` is
//! deprecated; the wrapper-agreement tests below pin that the deprecated
//! wrapper still behaves exactly as before.
//!
//! What these tests pin:
//!
//! 1. each of the three error arms reports what the render had raised;
//! 2. the wrapper and the sibling agree on the **success** arm, pixels
//!    included — the zero-emitted-byte-delta half of the acceptance;
//! 3. …and on the **failure** arm, same variant, same fields, same message;
//! 4. a failure that genuinely raised nothing yet reports an empty list,
//!    which is an answer rather than a gap.

#![cfg(feature = "raster-preview")]

use otisk::diag::DiagCode;
use otisk::{Engine, FailedRaster, RasterError, RasterPreview, ResourceLimits};

/// A stylesheet declaring a property the engine does not know, which the
/// cascade reports as `W0003 UnknownProperty` — a real diagnostic from a
/// stage that runs *before* every failure below.
const DIAGNOSTIC_CSS: &str = "p { frobnicate: 3px; font-size: 11pt; }";

const HTML: &str = "<html><body><p>Sazba, řádkování a dělení slov.</p></body></html>";

fn ok_engine() -> Engine {
    Engine::builder().build().expect("engine builds")
}

/// An engine whose renders fail at the `max_pages` guard, which sits *after*
/// the cascade (so `W0003` is already in the accumulator) and inside the
/// layout front-end the raster path shares with the PDF path — which is what
/// makes it the `RasterError::Render` fixture. `max_pages = 0` cannot be
/// satisfied by any document, so this depends on neither layout behaviour nor
/// the wall clock.
fn failing_engine() -> Engine {
    Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_pages: 0,
            ..ResourceLimits::default()
        })
        .build()
        .expect("engine builds")
}

/// `Result::expect_err` needs `T: Debug`, and [`RasterPreview`] deliberately
/// has none (it holds a raw RGBA buffer). These do the same job without
/// touching the public surface.
fn expect_failure(result: Result<RasterPreview, FailedRaster>) -> FailedRaster {
    match result {
        Ok(_) => panic!("this fixture must fail, and it rendered instead"),
        Err(failure) => failure,
    }
}

fn expect_error(result: Result<RasterPreview, RasterError>) -> RasterError {
    match result {
        Ok(_) => panic!("this fixture must fail, and it rendered instead"),
        Err(error) => error,
    }
}

/// The stable numeric codes of a diagnostic list. `DiagCode` is not `Ord`,
/// so key the set on `DiagCode::code` exactly as the Issue 297 and 477 tests
/// do.
fn code_set(diagnostics: &[otisk::Diagnostic]) -> std::collections::BTreeSet<u32> {
    diagnostics.iter().map(|d| d.code.code()).collect()
}

fn raised_unknown_property(diagnostics: &[otisk::Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|d| d.code == DiagCode::UnknownProperty)
}

/// ACCEPTANCE (480), arm 1: `PageOutOfRange` carries what the render raised.
///
/// The sharpest illustration of the defect, because this refusal *cannot* be
/// raised before layout — `pages` is the document's real page count, so by
/// the time this fires the whole front-end has run and every diagnostic it
/// raises is in hand. Pre-480 all of it died with the error value.
#[test]
fn issue480_a_page_out_of_range_carries_the_diagnostics_it_raised() {
    let failure = expect_failure(
        ok_engine().render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            DIAGNOSTIC_CSS,
            999,
            1.0,
            u64::MAX,
        ),
    );

    match failure.error {
        RasterError::PageOutOfRange { requested, pages } => {
            assert_eq!(requested, 999);
            assert!(pages >= 1, "the refusal still carries the real page count");
        }
        other => panic!("expected PageOutOfRange, got {other:?}"),
    }
    assert!(
        raised_unknown_property(&failure.diagnostics),
        "the W0003 the cascade raised before the index was checked must \
         survive the error arm; got {:?}",
        code_set(&failure.diagnostics),
    );
}

/// ACCEPTANCE (480), arm 2: `TooManyPixels` carries them too.
///
/// Same argument: the dimensions in the refusal are measured off the
/// laid-out page, so the front-end has necessarily run.
#[test]
fn issue480_a_too_many_pixels_refusal_carries_the_diagnostics_it_raised() {
    let failure = expect_failure(
        ok_engine().render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            DIAGNOSTIC_CSS,
            0,
            1.0,
            1,
        ),
    );

    match failure.error {
        RasterError::TooManyPixels {
            width_px,
            height_px,
            max_pixels,
        } => {
            assert_eq!(max_pixels, 1);
            assert!(
                u64::from(width_px) * u64::from(height_px) > 1,
                "the refusal still reports the extent it would have allocated",
            );
        }
        other => panic!("expected TooManyPixels, got {other:?}"),
    }
    assert!(
        raised_unknown_property(&failure.diagnostics),
        "got {:?}",
        code_set(&failure.diagnostics),
    );
}

/// ACCEPTANCE (480), arm 3: `Render(RenderError)` — the arm that wraps the
/// type Issue 477 already taught to carry diagnostics.
///
/// The seam was already cut: the shared layout front-end writes into the
/// accumulator, and the `max_pages` guard fires from inside it. All this arm
/// needed was for the vec to live one frame above the `?`.
#[test]
fn issue480_a_raster_side_render_error_carries_the_diagnostics_it_raised() {
    let failure = expect_failure(
        failing_engine().render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            DIAGNOSTIC_CSS,
            0,
            1.0,
            u64::MAX,
        ),
    );

    assert!(
        matches!(
            failure.error,
            RasterError::Render(otisk::RenderError::ResourceLimit(_))
        ),
        "the failure itself is unchanged — 480 changes what a failure \
         REPORTS, never which renders fail: {:?}",
        failure.error,
    );
    assert!(
        raised_unknown_property(&failure.diagnostics),
        "got {:?}",
        code_set(&failure.diagnostics),
    );
}

/// ACCEPTANCE (480): the wrapper and the sibling agree on the **success**
/// arm — same pixels, same page count, same diagnostics.
///
/// The pixel half is the zero-emitted-byte-delta criterion pinned at the
/// narrowest place it can be pinned. It holds by construction (the wrapper
/// delegates to the sibling and takes `FailedRaster::error`), and this is
/// what keeps it true if anyone ever un-delegates it.
#[test]
#[allow(deprecated)]
fn issue480_the_wrapper_and_the_sibling_agree_on_the_success_arm() {
    let wrapper = ok_engine()
        .render_page_rgba_bounded(HTML, DIAGNOSTIC_CSS, 0, 1.0, u64::MAX)
        .expect("renders");
    let sibling = ok_engine()
        .render_page_rgba_bounded_with_failure_diagnostics(HTML, DIAGNOSTIC_CSS, 0, 1.0, u64::MAX)
        .expect("renders");

    assert_eq!(wrapper.page.width_px, sibling.page.width_px);
    assert_eq!(wrapper.page.height_px, sibling.page.height_px);
    assert_eq!(
        wrapper.page.rgba, sibling.page.rgba,
        "the two entry points must produce identical pixels — they are the \
         same render",
    );
    assert!(
        !wrapper.page.rgba.is_empty(),
        "and it is a real bitmap, not two identically empty buffers",
    );
    assert_eq!(wrapper.page_count, sibling.page_count);
    assert_eq!(
        code_set(&wrapper.diagnostics),
        code_set(&sibling.diagnostics),
        "…and report the same diagnostics on the success arm",
    );
    assert!(
        raised_unknown_property(&wrapper.diagnostics),
        "the fixture must actually raise something, or this proves nothing",
    );
}

/// ACCEPTANCE (480): the wrapper and the sibling agree on the **failure**
/// arm — same variant, same fields, same message.
///
/// Asserted on all three arms, because `RasterError`'s whole purpose is that
/// a host branches on which one it got. `Display` is checked too, since two
/// of the variants format their fields into the message.
#[test]
#[allow(deprecated)]
fn issue480_the_wrapper_and_the_sibling_agree_on_the_failure_arm() {
    let cases: [(Engine, usize, u64); 3] = [
        (ok_engine(), 999, u64::MAX),
        (ok_engine(), 0, 1),
        (failing_engine(), 0, u64::MAX),
    ];

    for (engine, page_index, max_pixels) in cases {
        let wrapper = expect_error(engine.render_page_rgba_bounded(
            HTML,
            DIAGNOSTIC_CSS,
            page_index,
            1.0,
            max_pixels,
        ));
        let sibling = expect_failure(engine.render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            DIAGNOSTIC_CSS,
            page_index,
            1.0,
            max_pixels,
        ));

        assert_eq!(
            std::mem::discriminant(&wrapper),
            std::mem::discriminant(&sibling.error),
            "same variant: {wrapper:?} vs {:?}",
            sibling.error,
        );
        assert_eq!(
            wrapper.to_string(),
            sibling.error.to_string(),
            "…and the same message, fields included",
        );
        // `Display` on the failure is the error's own text verbatim, so an
        // embedder that only logs `{err}` sees exactly what it saw before.
        assert_eq!(sibling.to_string(), sibling.error.to_string());
        // And the documented conversion is the wrapper's definition.
        let discarded: RasterError = RasterError::from(sibling);
        assert_eq!(discarded.to_string(), wrapper.to_string());
    }
}

/// A failure that raised nothing yet reports an empty list — an answer, not a
/// gap.
///
/// The DOM-depth guard runs immediately after `parse_html`, before the
/// cascade and before font loading, so there is genuinely nothing to report.
/// Pinning it stops the empty case from being read as a regression later.
#[test]
fn issue480_a_raster_failure_that_raised_nothing_reports_an_empty_list() {
    // 1200 > MAX_DOM_DEPTH (1024).
    let deep = format!("{}{}", "<div>".repeat(1200), "</div>".repeat(1200));
    let failure = expect_failure(
        ok_engine().render_page_rgba_bounded_with_failure_diagnostics(
            &deep,
            DIAGNOSTIC_CSS,
            0,
            1.0,
            u64::MAX,
        ),
    );

    assert!(
        matches!(
            failure.error,
            RasterError::Render(otisk::RenderError::ResourceLimit(_))
        ),
        "{:?}",
        failure.error,
    );
    assert!(
        failure.diagnostics.is_empty(),
        "the guard runs before the cascade, so nothing had been raised: {:?}",
        code_set(&failure.diagnostics),
    );
}
