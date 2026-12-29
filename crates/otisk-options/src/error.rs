//! Top-level error type for the rendering pipeline.
//!
//! Per `SPECIFICATION.md` §4.6 the engine uses an error-code system as the
//! primary identifier and English messaging as the universal fallback. The
//! variants here are the coarse-grained categories surfaced to callers;
//! fine-grained codes (`E0042` etc.) and locale bundles land in Issue 26.

use thiserror::Error;

/// Fatal error returned from `crate::Engine::render` and
/// `crate::EngineBuilder::build`.
///
/// Marked `#[non_exhaustive]`: new variants may be added in minor releases as
/// the pipeline grows (e.g. ICC profile errors when CMYK support lands). Match
/// with a `_` arm to stay forward-compatible.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum RenderError {
    /// HTML or CSS parsing failed.
    #[error("parse error: {0}")]
    Parse(String),

    /// Layout could not be resolved (iteration cap, unsatisfiable constraint,
    /// etc.). See `SPECIFICATION.md` §3.8 on the layout iteration cap.
    #[error("layout error: {0}")]
    Layout(String),

    /// Font loading or shaping failed (missing face, malformed font data,
    /// unsupported feature).
    #[error("font error: {0}")]
    Font(String),

    /// PDF emit / serialization failed, or PDF/X-4 preflight rejected the
    /// document.
    #[error("pdf error: {0}")]
    Pdf(String),

    /// A configured [`crate::options::ResourceLimits`] was exceeded (page count,
    /// memory, render time). See `SPECIFICATION.md` §3.8.
    #[error("resource limit exceeded: {0}")]
    ResourceLimit(String),

    /// Issue 104 — engine-side self-preflight at
    /// `crate::pdf::PreflightLevel::Fail` flagged one or more
    /// PDF/X-4 §6 rule violations. The string payload is the
    /// `crate::pdf::PreflightReport::to_json` of the failing
    /// report (JSON so IDE / CLI consumers can parse it).
    #[error("preflight failed: {0}")]
    Preflight(String),

    /// GH #174 — a layout report was refused before or while it was built
    /// because it would be too large: the query names more ids than
    /// `otisk::LayoutQuery::MAX_IDS`, or the report would list more lines
    /// than `otisk::LayoutQuery::MAX_REPORTED_LINES`. A caller's request,
    /// not an engine fault: asking for fewer (or fewer nested) ids
    /// succeeds.
    #[error("layout report too large: {0}")]
    LayoutReportTooLarge(String),
}
