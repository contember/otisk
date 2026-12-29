//! Issue 477 — an engine `RenderError` must not drop the diagnostics the
//! render raised before it failed.
//!
//! [`otisk::RenderResult`] has always carried `bytes` **and** `diagnostics`,
//! so a successful render told the caller everything it saw. A failing one
//! told it nothing: the accumulator was a pipeline local that only the
//! success arm read, so a document whose properties were unknown, whose
//! `@font-face` could not be resolved, and which *then* hit a resource limit
//! came back as a bare [`otisk::RenderError`] — the diagnostics were
//! discarded at exactly the moment they explain the failure.
//!
//! [`otisk::Engine::render_with_failure_diagnostics`] is the additive fix,
//! shaped after the Issue 297 `render_page_rgba_with_diagnostics` precedent:
//! a sibling entry point returning [`otisk::FailedRender`], with
//! [`otisk::Engine::render`] retained as a thin wrapper that discards the
//! list. **No [`otisk::RenderError`] variant grew a payload** — they are
//! tuple variants that callers pattern-match — so nothing that matches on
//! one had to change.
//!
//! What these tests pin:
//!
//! 1. a failure reports what the render had already raised;
//! 2. the wrapper and the sibling agree on the **success** arm, bytes
//!    included — the zero-emitted-byte-delta half of the acceptance;
//! 3. …and on the **failure** arm, same variant, same message;
//! 4. a failure that genuinely raised nothing yet reports an empty list,
//!    which is an answer rather than a gap.

use otisk::diag::DiagCode;
use otisk::{Engine, FailedRender, RenderError, RenderResult, ResourceLimits};

/// A stylesheet declaring a property the engine does not know, which the
/// cascade reports as `W0003 UnknownProperty` — a real diagnostic from a
/// stage that runs *before* any of the failures below.
const DIAGNOSTIC_CSS: &str = "p { frobnicate: 3px; font-size: 11pt; }";

const HTML: &str = "<html><body><p>Sazba, řádkování a dělení slov.</p></body></html>";

/// Build an engine whose renders fail at the `max_pages` guard.
///
/// The guard sits *after* the cascade (so `W0003` is already in the
/// accumulator) and *before* page assembly, which makes it the cheapest
/// deterministic "raise, then fail" fixture in the pipeline. `max_pages = 0`
/// cannot be satisfied by any document, so this never depends on layout
/// behaviour, wall-clock timing, or the filesystem.
fn failing_engine() -> Engine {
    Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_pages: 0,
            ..ResourceLimits::default()
        })
        .build()
        .expect("engine builds")
}

fn ok_engine() -> Engine {
    Engine::builder().build().expect("engine builds")
}

/// `Result::expect_err` needs `T: Debug`, and [`RenderResult`] deliberately
/// has none (a `Debug` on a `Vec<u8>` of PDF bytes is nobody's friend, and
/// adding one would itself be a public-API change this issue does not want).
/// These two do the same job without touching the surface.
fn expect_failure(result: Result<RenderResult, FailedRender>) -> FailedRender {
    match result {
        Ok(_) => panic!("this fixture must fail, and it rendered instead"),
        Err(failure) => failure,
    }
}

fn expect_error(result: Result<RenderResult, RenderError>) -> RenderError {
    match result {
        Ok(_) => panic!("this fixture must fail, and it rendered instead"),
        Err(error) => error,
    }
}

/// The stable numeric codes of a diagnostic list. `DiagCode` is not `Ord`,
/// so key the set on `DiagCode::code` exactly as the Issue 297 test does.
fn code_set(diagnostics: &[otisk::Diagnostic]) -> std::collections::BTreeSet<u32> {
    diagnostics.iter().map(|d| d.code.code()).collect()
}

/// ACCEPTANCE (477): a render that raises a diagnostic and then fails with a
/// `RenderError` reports **both**.
///
/// This is the whole issue in one assertion. Pre-477 `render` was the only
/// entry point and its `Err` arm was a bare `RenderError`, so the `W0003`
/// below existed, was collected, and was destroyed by the `?` that returned
/// the resource-limit failure.
#[test]
fn issue477_a_render_error_carries_the_diagnostics_it_raised() {
    let failure =
        expect_failure(failing_engine().render_with_failure_diagnostics(HTML, DIAGNOSTIC_CSS));

    assert!(
        matches!(failure.error, RenderError::ResourceLimit(_)),
        "the failure itself is unchanged — 477 changes what a failure \
         REPORTS, never which renders fail: {:?}",
        failure.error,
    );
    assert!(
        failure
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::UnknownProperty),
        "the W0003 the cascade raised before the guard fired must survive \
         the error arm; got {:?}",
        code_set(&failure.diagnostics),
    );
}

/// ACCEPTANCE (477): `Engine::render` and the sibling agree on the **success**
/// arm — same bytes, same diagnostics.
///
/// The bytes half is the zero-emitted-byte-delta criterion, pinned at the
/// narrowest place it can be pinned: one document, both entry points, one
/// comparison. It holds by construction (`render` delegates to the sibling
/// and drops `FailedRender::error`'s companion list), and this is what keeps
/// it true if anyone ever un-delegates it.
#[test]
fn issue477_the_wrapper_and_the_sibling_agree_on_the_success_arm() {
    let RenderResult {
        bytes: wrapper_bytes,
        diagnostics: wrapper_diagnostics,
    } = ok_engine().render(HTML, DIAGNOSTIC_CSS).expect("renders");
    let RenderResult {
        bytes: sibling_bytes,
        diagnostics: sibling_diagnostics,
    } = ok_engine()
        .render_with_failure_diagnostics(HTML, DIAGNOSTIC_CSS)
        .expect("renders");

    assert_eq!(
        wrapper_bytes, sibling_bytes,
        "the two entry points must emit byte-identical PDFs — they are the \
         same render",
    );
    assert!(
        wrapper_bytes.starts_with(b"%PDF-"),
        "and it is a real PDF, not two identically empty buffers",
    );
    assert_eq!(
        code_set(&wrapper_diagnostics),
        code_set(&sibling_diagnostics),
        "…and report the same diagnostics on the success arm",
    );
    assert!(
        code_set(&wrapper_diagnostics).contains(&DiagCode::UnknownProperty.code()),
        "the fixture must actually raise something, or this proves nothing",
    );
}

/// ACCEPTANCE (477): the wrapper and the sibling agree on the **failure**
/// arm — same variant, same message.
///
/// `RenderError` carries prose per variant, so "same error" is asserted on
/// both halves: the variant a caller branches on, and the `Display` text it
/// logs. If the sibling ever grew its own error path, one of the two moves.
#[test]
fn issue477_the_wrapper_and_the_sibling_agree_on_the_failure_arm() {
    let wrapper = expect_error(failing_engine().render(HTML, DIAGNOSTIC_CSS));
    let sibling =
        expect_failure(failing_engine().render_with_failure_diagnostics(HTML, DIAGNOSTIC_CSS));

    assert_eq!(
        std::mem::discriminant(&wrapper),
        std::mem::discriminant(&sibling.error),
        "same variant: {wrapper:?} vs {:?}",
        sibling.error,
    );
    assert_eq!(
        wrapper.to_string(),
        sibling.error.to_string(),
        "…and the same message",
    );
    // `Display` on the failure is the error's own text verbatim, so an
    // embedder that only logs `{err}` sees exactly what it saw before.
    assert_eq!(sibling.to_string(), sibling.error.to_string());
    // And the documented conversion is the wrapper's definition.
    let discarded: RenderError = RenderError::from(sibling);
    assert_eq!(discarded.to_string(), wrapper.to_string());
}

/// A failure that raised nothing yet reports an empty list — an answer, not a
/// gap.
///
/// The DOM-depth guard runs immediately after `parse_html`, before the
/// cascade and before font loading, so there is genuinely nothing to report.
/// Pinning it stops the empty case from being read as a regression later.
#[test]
fn issue477_a_failure_that_raised_nothing_reports_an_empty_list() {
    // 1200 > MAX_DOM_DEPTH (1024).
    let deep = format!("{}{}", "<div>".repeat(1200), "</div>".repeat(1200));
    let failure: FailedRender =
        expect_failure(ok_engine().render_with_failure_diagnostics(&deep, DIAGNOSTIC_CSS));

    assert!(
        matches!(failure.error, RenderError::ResourceLimit(_)),
        "{:?}",
        failure.error,
    );
    assert!(
        failure.diagnostics.is_empty(),
        "the guard runs before the cascade, so nothing had been raised: {:?}",
        code_set(&failure.diagnostics),
    );
}
