//! Public API of the otisk PDF/X-4 rendering crate.
//!
//! `otisk` turns an `(html, css)` pair into a deterministic PDF/X-4
//! byte buffer. It is designed for server-side rendering of templated
//! documents (invoices, statements, brochures) where the output must
//! be byte-reproducible, conformant to ISO 15930-7 (PDF/X-4), and free
//! of system-level side effects (no network, no filesystem, no system
//! fonts unless the caller opts in).
//!
//! # Quick start
//!
//! The canonical entry point is [`Engine::builder`]. Five lines suffice
//! to take a `(html, css)` pair to PDF bytes:
//!
//! ```rust
//! use otisk::Engine;
//!
//! let engine = Engine::builder().build().unwrap();
//! let result = engine.render("<p>Hello, PDF/X-4.</p>", "p { font-size: 12pt; }").unwrap();
//! assert!(result.bytes.starts_with(b"%PDF-"));
//! ```
//!
//! The default [`EngineBuilder`] configuration is safe for untrusted
//! input out of the box: no resolver is configured, so every
//! `@font-face` / `<img>` / `background-image` reference other than a
//! `data:` URL returns [`FetchError::NotFound`], and hard [`ResourceLimits`] (100 pages,
//! 200 MB, 30 s) bound any single render. See
//! [`docs/api-reference.md`](https://github.com/contember/otisk/blob/main/docs/api-reference.md)
//! for the long-form reference and [`docs/diagnostic-codes.md`](https://github.com/contember/otisk/blob/main/docs/diagnostic-codes.md)
//! for the diagnostic-code catalogue.
//!
//! # Cargo features
//!
//! | Feature              | Default | What it does                                                                                            |
//! |----------------------|:-------:|---------------------------------------------------------------------------------------------------------|
//! | (default)            | on      | The full RGB / CMYK render pipeline (`html`/`css` → PDF/X-4). No extra deps beyond the production set. |
//! | `compressed-objstm`  | off     | Enable the `lopdf`-backed `/ObjStm` + `/XRef` post-process pass via `EngineBuilder::with_compress_objstm` (method is itself feature-gated). Typical 20-40 % file-size reduction on text-heavy fixtures; off by default, so the default output does not depend on it. |
//! | `raster-preview`     | off     | Rasterise pages to RGBA8 (`Engine::render_page_rgba_bounded_with_failure_diagnostics`) for an on-screen preview. |
//! | `http`               | off     | Make the opt-in `HttpResolver` available. The engine still never fetches unless the caller passes it a resolver. |
//! | `visual_regression` | off     | Pull in `pdfium-render`, `image_hasher` and `image-compare` and unlock the gated `tests/visual_regression.rs` harness (golden PNG comparison). Test-only; never affects the production crate surface. |
//! | `wasm_parity`        | off     | Pull in `wasmtime` and unlock the gated `tests/wasm_parity.rs` harness: the test compiles `otisk-wasm` to `wasm32-unknown-unknown` and asserts byte-identical PDF output across native ↔ WASM. Test-only. |
//! | `verapdf`            | off     | Unlock the `tests/verapdf_preflight.rs` gate: shells out to a `verapdf` binary on `$PATH` and fails on any failed rule outside the documented PDF/A-4 vs PDF/X-4 allow-list. CI-only. |
//!
//! The companion `otisk-wasm` crate exposes a `wasm-bindgen` surface
//! (`render_pdf`) for browser hosts. Its `bindgen` feature ships the
//! JS-facing exports; the `parity_export` feature ships the raw
//! C-ABI entry points used by the WASM-parity harness.
//!
//! # Module layout
//!
//! The entry points are [`Engine`], [`EngineBuilder`], [`RenderResult`],
//! [`error::RenderError`], [`options::RenderOptions`],
//! [`options::ResourceLimits`], [`asset::AssetResolver`] and friends.
//! Each pipeline stage is its own `otisk-*` crate, re-exported here as a
//! module ([`dom`], [`style`], [`box_tree`], [`layout`], [`text`],
//! [`page`], [`pdf`], …); the private `pipeline` module runs them in
//! order for [`Engine::render`].
//!
//! # Determinism contract
//!
//! Identical input → byte-identical PDF output. The pipeline avoids
//! every non-deterministic source: dates come from a configured epoch
//! (defaults to a fixed value, *not* the system clock), file IDs are
//! FNV-1a hashes of the title, and every stream is compressed by one
//! encoder at one pinned level. The same property holds across native
//! and WASM targets (see `tests/wasm_parity.rs`).
//!
//! ```rust
//! use otisk::Engine;
//!
//! let engine = Engine::builder().build().unwrap();
//! let a = engine.render("<p>hi</p>", "").unwrap();
//! let b = engine.render("<p>hi</p>", "").unwrap();
//! assert_eq!(a.bytes, b.bytes, "deterministic: identical input ⇒ identical bytes");
//! ```

#![doc(html_root_url = "https://docs.rs/engine/0.99.0")]
// `missing_docs` is intentionally not enabled crate-wide.
//
// The load-bearing public surface ([`Engine`], [`EngineBuilder`],
// [`RenderOptions`], [`AssetResolver`], [`RenderError`], every
// [`Diagnostic`] code, [`PreflightLevel`] / [`PreflightReport`], every
// public module's `//!` header) carries rustdoc that is reviewed by hand
// and exercised by the doctests below. A crate-wide
// `#![warn(missing_docs)]` would also demand docs on the many
// internal-but-`pub` items in the re-exported crates, which are `pub`
// because they are consumed across our own crate boundaries, not because
// they are part of the stability promise (that boundary is
// `tests/public_api.snapshot`).
//
// The doctests in this file exercise the canonical
// `Engine::builder()...render(...)` path and the determinism contract.

// Asset resolution was peeled into the `otisk-asset` leaf crate (zero other
// otisk deps). Re-exported as `otisk::asset` so all `crate::asset::*`
// reference sites and the `pub use asset::{…}` surface resolve unchanged.
// The engine's `http` feature forwards to `otisk-asset/http`.
/// Issue 467 — the engine version this build reports.
///
/// **Why this is not `CARGO_PKG_VERSION`.** Releases are git-tag-driven:
/// a `v*` tag builds the Docker images and stamps the `@otisk/preview`
/// npm version from the tag. The `Cargo.toml` versions are not bumped per
/// release, so `CARGO_PKG_VERSION` reports a number that means nothing to
/// a consumer comparing against their npm pin. `OTISK_RELEASE_VERSION` is
/// injected at build time from the tag; when it is absent this is a
/// developer or CI build and the value says so rather than claiming a
/// release it is not.
///
/// This constant is the **single source of truth**: `/healthz` and the
/// WASM `engine_version()` export both read it, so the two halves cannot
/// drift from each other — which would recreate the very failure this
/// exists to detect.
///
/// **Caveat for local builds:** `option_env!` is read at compile time and
/// there is no build script asking cargo to watch the variable, so
/// exporting `OTISK_RELEASE_VERSION` will not by itself rebuild an
/// already-compiled crate. Release builds are always cold (a fresh
/// container, a fresh CI checkout) so this cannot affect them; to see it
/// locally, force a rebuild (`touch crates/otisk/src/lib.rs`).
pub const ENGINE_VERSION: &str = match option_env!("OTISK_RELEASE_VERSION") {
    // An EMPTY value counts as absent. A build path that passes the
    // variable through unconditionally (a Docker `ARG` defaulting to `""`,
    // a workflow expression yielding `''` off a tag) sets it to the empty
    // string rather than leaving it unset, and `option_env!` reports that
    // as `Some("")` — which would make the engine report no version at
    // all. Treating empty as absent means a build path cannot accidentally
    // erase the version by being tidy.
    Some(v) if !v.is_empty() => v,
    _ => concat!(env!("CARGO_PKG_VERSION"), "+dev"),
};

/// Issue 467 — the exact build identity, when one was injected.
///
/// A version string is not enough to assert parity: two builds of the
/// same tag, or two developer builds, share a version but not necessarily
/// bytes. `OTISK_BUILD_SHA` carries the commit; `"unknown"` when absent.
pub const ENGINE_BUILD: &str = match option_env!("OTISK_BUILD_SHA") {
    // Empty counts as absent — see [`ENGINE_VERSION`].
    Some(v) if !v.is_empty() => v,
    _ => "unknown",
};

pub use otisk_asset as asset;
// The box-tree builder (Document+StyleMap -> BoxArena: block/inline/flex/
// table FCs, anonymous-block wrapping, generated content, link targets,
// image/SVG fetch+decode, per-document fontdb projection) was peeled into
// the `otisk-box-tree` crate. It sits below layout/page/pdf and depends only
// on the lower tier (style/dom/asset/text/svg/image/color/diag).
// Re-exported as `otisk::box_tree` so all `crate::box_tree::{build, Box,
// BoxArena, BoxId, DocumentImage, LinkTarget, …}` reference sites in
// layout / page / pdf / svg_emit / pipeline resolve unchanged.
pub use otisk_box_tree as box_tree;
// The colour engine (the `<color>` value types, ICC transforms,
// CMYK/wide-gamut conversion, color-mix, spot inks) was peeled into the
// `otisk-color` crate. Re-exported as `otisk::color`. The stylesheet ->
// registry builders that consume parsed `@color-profile` / `@spot-color`
// rules can't live in that leaf crate, so they sit in `color_bridge`.
pub use otisk_color as color;
pub mod color_bridge;
// Diagnostics + localisation peeled into the `otisk-diag` leaf crate (zero
// other otisk deps; owns the Fluent bundles + locale assets).
// Re-exported as `otisk::diag` so all `crate::diag::*` sites and the
// `pub use diag::{…}` surface (incl. `Locale` used by `options`) resolve
// unchanged.
pub use otisk_diag as diag;
// The DOM arena was peeled into the `otisk-dom` leaf crate (it had zero
// other otisk dependencies, so changes elsewhere no longer recompile
// it). Re-exported as `otisk::dom` so the ~25 `crate::dom::{Document,
// NodeId, parse_html, …}` reference sites resolve unchanged.
pub use otisk_dom as dom;
// Engine config + error surface (RenderOptions, ColorProfile, PreflightLevel,
// RenderError) peeled into the `otisk-options` leaf crate so the pdf emitter +
// pipeline depend on the config types downward. Re-exported as
// `otisk::{error, options}` so all `crate::{error, options}::*` sites
// resolve unchanged.
pub use otisk_options::error;
// The image decode tier (codec dispatch, DecodedImage carrier, ICC
// sniffing, SVG handoff) was peeled into the `otisk-image` crate — its real
// deps are otisk-svg + otisk-deflate + image/usvg/fontdb, so it sits below the
// box tree. Re-exported as `otisk::image` so all `crate::image::{decode,
// decode_svg, DecodedImage, DecodeError, icc_detect::…}` reference sites
// in box_tree / svg_emit / pipeline resolve unchanged.
pub use otisk_image as image;
// The layout engine (block/inline FCs, Knuth-Plass line breaking, bidi,
// flex + table via taffy, abs-pos, margin collapse, multi-column, the
// rustybuzz inline measurer) was peeled into the `otisk-layout` crate. It
// produces the fragment types and depends only on the lower tier
// (style/box_tree/text/dom/color). Re-exported as `otisk::layout` so all
// `crate::layout::{fragment, inline, table, block, …}` reference sites in
// page / pdf / pipeline / svg_emit resolve unchanged.
pub use otisk_layout as layout;
pub use otisk_options::options;
// Pagination + page assembly (multi-page flow loop, fragment -> Page/
// Document assembly, @page geometry + margin boxes, page/target counters,
// optional tiny-skia raster preview) was peeled into the `otisk-page` crate.
// It sits below pdf, above layout. Re-exported as `otisk::page` so all
// `crate::page::{assemble, Document, Page, geometry, …}` reference sites in
// pdf / pipeline / svg_emit resolve unchanged.
pub use otisk_page as page;
// The PDF/X-4 emitter (content streams, font subsetting, ICC/OutputIntent,
// preflight, compressed object streams) + the SVG->PDF Form-XObject splice
// were peeled into the `otisk-pdf` crate (the two are one crate because they
// are mutually dependent). Re-exported as `otisk::{pdf, svg_emit}` so all
// `crate::pdf::*` / `crate::svg_emit::*` sites in pipeline resolve
// unchanged. This is the top of the rendering stack below the pipeline.
pub use otisk_pdf::pdf;
pub mod layout_report;
pub(crate) mod pipeline;
pub(crate) mod render_stack;
pub(crate) mod style_elements;
// The CSS engine (value/property AST, selector adapter, cascade, computed
// style) was peeled into the `otisk-style` crate — the largest single module,
// now over the gs-* leaf/value crates. Re-exported as `otisk::style` so
// the thousands of `crate::style::{ComputedStyle, css::…, …}` reference
// sites across layout / page / pdf / box_tree / text resolve unchanged.
pub use otisk_style as style;
// Issue 252 (Phase 8) — SVG decode bridge. The decode core (parse bytes
// -> font-resolved usvg::Tree carrier, the SvgCascade projection, is_svg
// sniff, CMYK/spot recovery) was peeled into the `otisk-svg` crate — its
// real deps are only otisk-style + usvg/fontdb/roxmltree, so it sits at the
// bottom of the rendering tier. Re-exported as `otisk::svg` so all
// `crate::svg::{SvgDocument, SvgCascade, decode, is_svg, ...}` reference
// sites across image / box_tree / svg_emit / pipeline resolve unchanged.
pub use otisk_svg as svg;
// The SVG → PDF emit tier (Form-XObject splice + cross-pipeline font subset
// dedup) lives in the `otisk-pdf` crate alongside the emitter it depends on;
// re-exported as `otisk::svg_emit`.
pub use otisk_pdf::svg_emit;
// The text engine (font faces + cached rustybuzz Face, FontProvider +
// FontCache, @font-face loading, hyphenation, vertical metrics, smart
// punctuation) was peeled into the `otisk-text` crate, which owns the bundled
// fonts + hyphenation dictionaries. Re-exported as `otisk::text` so all
// `crate::text::{FontFace, FontProvider, FontCache, DEFAULT_FONT_BYTES, …}`
// sites (and layout::inline's FontProvider re-export) resolve unchanged.
pub use otisk_text as text;

#[cfg(test)]
mod pipeline_tests;

#[cfg(feature = "http")]
pub use asset::HttpResolver;
pub use asset::{
    mime_hint, AssetCache, AssetResolver, FetchError, FilesystemResolver, InMemoryResolver,
    MimeHint, DEFAULT_MAX_ENTRIES,
};
pub use diag::{
    DiagCode, DiagSeverity, Diagnostic, Locale, LocaleBundle, Severity, SourceSpan, Surface,
};
pub use error::RenderError;
pub use layout_report::{
    BoxFragment, ElementLayout, ElementStatus, LayoutQuery, LayoutReason, LayoutRect, LayoutReport,
    LineBox, Overflow, ReportPage,
};
pub use options::{
    ColorProfile, ConformanceTarget, RenderOptions, ResourceLimits, SkippedFontFile,
    SkippedFontReason, UnusableFontDir,
};
pub use page::{Margins, Orientation, PageSize};
pub use pdf::{PreflightLevel, PreflightPageGeometry, PreflightReport};

/// GH #63 — how many refused paths [`EngineBuilder::with_font_dir`]'s
/// "nothing here was usable" report names before it summarises the rest
/// as "and N more".
///
/// The report has to be actionable — which file, and why — but a hostile
/// or merely enormous directory must not turn one diagnostic into a
/// megabyte of message. Ten is enough to recognise the pattern (all
/// truncated, all unreadable, one stray subdirectory) without being a
/// log dump; every refused file also gets its own uncapped `W0035`, so
/// nothing is lost by capping the summary.
///
/// The name says `ERROR` because until v2.3.0 the report *was* a
/// `RenderError::Font`. That case is now `W0036 FontDirNoFamilies`
/// (see [`EngineBuilder::with_font_dir`]) and the constant caps its
/// `{$detail}` slot instead. The name stayed: it is `pub`, it shipped in
/// v2.2.0, and renaming a `pub` item is a `docs/versioning.md` §2
/// breaking trigger — which is the same rule that sent the hard error
/// away. A rename belongs to a major, with a deprecated alias per §6.
pub const FONT_DIR_ERROR_PATH_CAP: usize = 10;

/// GH #63 — render the refused files for the "nothing here was usable"
/// report, capped at [`FONT_DIR_ERROR_PATH_CAP`] entries.
///
/// Each entry is `path: reason`, joined with `; `, in the sorted path
/// order the walk used — so the message is deterministic for a given
/// directory, which is what lets a test pin it.
fn describe_skipped(skipped: &[SkippedFontFile]) -> String {
    let mut parts: Vec<String> = skipped
        .iter()
        .take(FONT_DIR_ERROR_PATH_CAP)
        .map(|s| format!("{}: {}", s.path, s.reason.detail()))
        .collect();
    let rest = skipped.len().saturating_sub(FONT_DIR_ERROR_PATH_CAP);
    if rest > 0 {
        parts.push(format!("and {rest} more"));
    }
    parts.join("; ")
}

/// The compiled rendering engine.
///
/// An [`Engine`] is the immutable, ready-to-use result of running an
/// [`EngineBuilder`]. It owns the configured locale, color profile, resource
/// limits and asset resolver. [`Engine::render`] turns an `(html, css)` pair
/// into a PDF/X-4 byte buffer plus diagnostics;
/// [`Engine::render_with_failure_diagnostics`] does the same and keeps the
/// diagnostics when the render fails. With feature `raster-preview`,
/// [`Engine::render_page_rgba_bounded_with_failure_diagnostics`] turns one
/// page into an RGBA8 bitmap. The builder/engine split keeps the hot path
/// free of mutable configuration and lets multiple renders share the same
/// engine cheaply.
pub struct Engine {
    options: RenderOptions,
    /// Always populated after [`EngineBuilder::build`]; defaults to an
    /// empty [`InMemoryResolver`] when the caller did not supply one. The
    /// indirection is `Box<dyn AssetResolver>` so the engine can hold
    /// arbitrary resolver implementations behind a uniform vtable.
    asset_resolver: Box<dyn AssetResolver>,
    /// What a raster preview page is painted onto, set by
    /// [`EngineBuilder::with_raster_backdrop`]. White paper by default.
    #[cfg(feature = "raster-preview")]
    raster_backdrop: crate::page::raster::Backdrop,
}

impl Engine {
    /// Start configuring a new engine.
    ///
    /// Returns an [`EngineBuilder`] with default [`RenderOptions`]. Chain
    /// `with_*` methods on the builder and call [`EngineBuilder::build`] to
    /// produce an [`Engine`]. The returned builder is itself `#[must_use]`,
    /// so dropping it without calling `.build()` triggers a lint.
    pub fn builder() -> EngineBuilder {
        EngineBuilder::default()
    }

    /// Render an `(html, css)` pair to a PDF/X-4 byte buffer, and on failure
    /// keep the diagnostics the render had raised.
    ///
    /// On success returns a [`RenderResult`] containing the PDF bytes and the
    /// non-fatal diagnostics collected during the render (overflows, font
    /// fallback usage, preflight findings: see `SPECIFICATION.md` §4.6).
    ///
    /// On failure returns a [`FailedRender`]: the fatal [`RenderError`] in
    /// [`FailedRender::error`], and in [`FailedRender::diagnostics`] every
    /// diagnostic the render had raised before it died. Those are what say
    /// what the render was doing when it failed, so a document whose fonts
    /// fell back and whose boxes overflowed before PDF emit failed reports
    /// all of it. An empty list is an ordinary answer: a document that fails
    /// while parsing has raised nothing yet.
    ///
    /// The diagnostics travel beside the error rather than inside it because
    /// every [`RenderError`] variant is a tuple variant that callers
    /// pattern-match. A caller that only wants the error converts with
    /// `RenderError::from` (or `?` into a `RenderError`), which drops the
    /// list.
    ///
    /// With [`EngineBuilder::with_preflight`] at [`PreflightLevel::Warn`],
    /// failed preflight rules arrive as one `W0032 PreflightFindings`
    /// diagnostic; at [`PreflightLevel::Fail`] they fail the render with
    /// [`RenderError::Preflight`] carrying the report as JSON.
    ///
    /// # Errors
    ///
    /// Returns [`FailedRender`] for any fatal failure: HTML/CSS parse errors,
    /// layout failures, missing fonts, PDF emit errors, resource-limit
    /// breaches (§3.8), or a failed preflight at [`PreflightLevel::Fail`].
    /// [`RenderError`] is `#[non_exhaustive]`; new variants may be added in
    /// minor releases.
    pub fn render_with_failure_diagnostics(
        &self,
        html: &str,
        css: &str,
    ) -> Result<RenderResult, FailedRender> {
        pipeline::render_capturing_diagnostics(
            html,
            css,
            &self.options,
            self.asset_resolver.as_ref(),
        )
    }

    /// Render an `(html, css)` pair to a PDF/X-4 byte buffer.
    ///
    /// On success returns a [`RenderResult`] with the PDF bytes and the
    /// non-fatal diagnostics the render raised. This is the short form of
    /// [`Engine::render_with_failure_diagnostics`] for callers that only want
    /// the error when a render fails: same bytes, same diagnostics on
    /// success, same error variant and message on failure, with
    /// [`FailedRender::error`] taken and the failure's diagnostics dropped.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError`] under exactly the conditions
    /// [`Engine::render_with_failure_diagnostics`] returns [`FailedRender`].
    pub fn render(&self, html: &str, css: &str) -> Result<RenderResult, RenderError> {
        self.render_with_failure_diagnostics(html, css)
            .map_err(RenderError::from)
    }

    /// Render an `(html, css)` pair and return the PDF bytes together with
    /// the engine-side self-preflight report.
    ///
    /// At [`PreflightLevel::None`] the report is the empty default and the
    /// pass does not run. At `Warn` or `Fail` the pass runs and the report
    /// is populated; `Fail` additionally turns any failed rule into a
    /// [`RenderError::Preflight`]. The PDF bytes and diagnostics are those
    /// of [`Engine::render`].
    ///
    /// # Errors
    ///
    /// Returns [`RenderError`] under the same conditions as
    /// [`Engine::render`].
    #[deprecated(
        since = "3.2.0",
        note = "use Engine::render instead; failed preflight rules arrive as a W0032 diagnostic at PreflightLevel::Warn and as RenderError::Preflight (the report as JSON) at PreflightLevel::Fail"
    )]
    pub fn render_with_preflight(
        &self,
        html: &str,
        css: &str,
    ) -> Result<(RenderResult, PreflightReport), RenderError> {
        pipeline::render_with_preflight(html, css, &self.options, self.asset_resolver.as_ref())
    }

    /// Render one page of an `(html, css)` pair to an RGBA8 bitmap, without
    /// a pixel budget and without diagnostics.
    ///
    /// This is [`Engine::render_page_rgba_bounded_with_failure_diagnostics`]
    /// without a pixel budget, [`RasterPreview::page`] taken, and the failure
    /// flattened into a [`RenderError`]: an out-of-range `page_index` becomes
    /// [`RenderError::ResourceLimit`]. Without a budget there is no area
    /// check, so degenerate or over-cap dimensions are refused by the
    /// rasteriser, with its own message.
    ///
    /// Gated behind the `raster-preview` Cargo feature.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError`] for the same fatal failures as
    /// [`Engine::render`], plus
    /// [`RenderError::ResourceLimit`] when `page_index` is out of range or
    /// the requested device dimensions are degenerate or exceed the
    /// [`crate::page::raster::MAX_RASTER_DIM`] cap.
    #[cfg(feature = "raster-preview")]
    #[deprecated(
        since = "3.2.0",
        note = "use Engine::render_page_rgba_bounded_with_failure_diagnostics instead (pass u64::MAX for no pixel budget) and read RasterPreview::page"
    )]
    pub fn render_page_rgba(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
    ) -> Result<crate::page::raster::RasterPage, RenderError> {
        self.render_page_rgba_with_budget(html, css, page_index, scale, None)
            .map(|preview| preview.page)
            .map_err(unbounded_raster_error)
    }

    /// Like [`Engine::render_page_rgba`], but returns a [`RasterPreview`]
    /// pairing the page with the diagnostics a successful render raised.
    ///
    /// This is [`Engine::render_page_rgba_bounded_with_failure_diagnostics`]
    /// without a pixel budget and the failure flattened into a
    /// [`RenderError`], exactly as [`Engine::render_page_rgba`] does.
    ///
    /// Gated behind the `raster-preview` Cargo feature.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError`] under exactly the same conditions as
    /// [`Engine::render_page_rgba`].
    #[cfg(feature = "raster-preview")]
    #[deprecated(
        since = "3.2.0",
        note = "use Engine::render_page_rgba_bounded_with_failure_diagnostics instead (pass u64::MAX for no pixel budget)"
    )]
    pub fn render_page_rgba_with_diagnostics(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
    ) -> Result<RasterPreview, RenderError> {
        self.render_page_rgba_with_budget(html, css, page_index, scale, None)
            .map_err(unbounded_raster_error)
    }

    /// Like [`Engine::render_page_rgba_bounded_with_failure_diagnostics`],
    /// dropping the diagnostics a failed render raised.
    ///
    /// Gated behind the `raster-preview` Cargo feature.
    ///
    /// # Errors
    ///
    /// Returns [`RasterError`] under exactly the conditions
    /// [`Engine::render_page_rgba_bounded_with_failure_diagnostics`] returns
    /// [`FailedRaster`]; it is that value's [`FailedRaster::error`].
    #[cfg(feature = "raster-preview")]
    #[deprecated(
        since = "3.2.0",
        note = "use Engine::render_page_rgba_bounded_with_failure_diagnostics instead; its error is a FailedRaster whose `error` field is this RasterError"
    )]
    pub fn render_page_rgba_bounded(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
        max_pixels: u64,
    ) -> Result<RasterPreview, RasterError> {
        self.render_page_rgba_bounded_with_failure_diagnostics(
            html, css, page_index, scale, max_pixels,
        )
        .map_err(RasterError::from)
    }

    /// Render one page of an `(html, css)` pair to an RGBA8 bitmap. This is
    /// the engine's raster entry point.
    ///
    /// It reuses the **same** layout the PDF path produces (box tree →
    /// layout → per-page `Fragment` display list) and rasterises a single
    /// page with `tiny-skia` at `scale` pixels-per-point (`scale = dpi /
    /// 72`). Because layout is shared, the preview matches print geometry;
    /// only the rasteriser differs (tiny-skia here, the press RIP or pdfium
    /// there), so the fidelity bar is "same page, same layout" rather than
    /// pixel-exact parity.
    ///
    /// On success returns a [`RasterPreview`]: the page, the non-fatal
    /// diagnostics (the same codes the PDF path raises for the same
    /// document), and the document's page count off the same layout.
    ///
    /// `max_pixels` bounds `width_px × height_px` and is checked **before
    /// the pixmap is allocated**, so it is a real memory ceiling. The
    /// engine's own [`crate::page::raster::MAX_RASTER_DIM`] still applies
    /// per axis; this is the area bound a host needs on top of it, because
    /// 20 000 × 20 000 is within the per-axis cap and still 1.6 GB of RGBA.
    /// Pass `u64::MAX` for no area budget.
    ///
    /// `page_index` is 0-based. Gated behind the `raster-preview` Cargo
    /// feature.
    ///
    /// # Errors
    ///
    /// Returns [`FailedRaster`]: [`FailedRaster::error`] says what went
    /// wrong, and [`FailedRaster::diagnostics`] carries everything the
    /// render had raised before it did. The error is one of:
    ///
    /// - [`RasterError::PageOutOfRange`]: `page_index` is past the last
    ///   page, carrying the document's actual page count.
    /// - [`RasterError::TooManyPixels`]: the device dimensions at `scale`
    ///   exceed `max_pixels`, carrying both so the caller can report the
    ///   resolution it would have to ask for instead.
    /// - [`RasterError::Render`]: every other failure, exactly as
    ///   [`Engine::render`] would report it, or a
    ///   [`RenderError::ResourceLimit`] when the device dimensions are
    ///   degenerate or exceed the per-axis cap.
    #[cfg(feature = "raster-preview")]
    pub fn render_page_rgba_bounded_with_failure_diagnostics(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
        max_pixels: u64,
    ) -> Result<RasterPreview, FailedRaster> {
        self.render_page_rgba_with_budget(html, css, page_index, scale, Some(max_pixels))
    }

    /// The raster render behind every raster method. `max_pixels` is `None`
    /// for the deprecated unbudgeted methods: they skip the area check and
    /// leave degenerate or over-cap dimensions to `render_page`, whose
    /// message they have always reported. `Some` runs the budgeted checks
    /// first, with the budgeted path's own message.
    #[cfg(feature = "raster-preview")]
    fn render_page_rgba_with_budget(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
        max_pixels: Option<u64>,
    ) -> Result<RasterPreview, FailedRaster> {
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        match self.render_page_rgba_bounded_into(
            html,
            css,
            page_index,
            scale,
            max_pixels,
            &mut diagnostics,
        ) {
            Ok((page, page_count)) => Ok(RasterPreview {
                page,
                diagnostics,
                page_count,
            }),
            Err(error) => Err(FailedRaster { error, diagnostics }),
        }
    }

    /// The raster render itself, writing its diagnostics into a
    /// **caller-owned** accumulator so every error arm can still read them.
    #[cfg(feature = "raster-preview")]
    fn render_page_rgba_bounded_into(
        &self,
        html: &str,
        css: &str,
        page_index: usize,
        scale: f32,
        max_pixels: Option<u64>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<(crate::page::raster::RasterPage, usize), RasterError> {
        let document = self.raster_document_into(html, css, diagnostics)?;
        let page = document.render_page_with_budget(page_index, scale, max_pixels)?;
        Ok((page, document.page_count()))
    }

    /// Lay the `(html, css)` pair out **once** and return a
    /// [`RasterDocument`] that can rasterise any of its pages, at any scale,
    /// without laying the document out again (GH #199: one image per slide
    /// of a carousel).
    ///
    /// This is the layout half of
    /// [`Engine::render_page_rgba_bounded_with_failure_diagnostics`], split
    /// off so a caller that wants several pages pays for one layout instead
    /// of one per page. The pages it paints are the ones that method paints:
    /// same layout, same rasteriser, same pixels.
    ///
    /// Gated behind the `raster-preview` Cargo feature.
    ///
    /// # Errors
    ///
    /// [`FailedRaster`] whose error is always [`RasterError::Render`]: the
    /// fatal failures of [`Engine::render`] that happen up to layout. The
    /// page-specific refusals ([`RasterError::PageOutOfRange`],
    /// [`RasterError::TooManyPixels`]) come from
    /// [`RasterDocument::render_page`].
    #[cfg(feature = "raster-preview")]
    pub fn raster_document_with_failure_diagnostics(
        &self,
        html: &str,
        css: &str,
    ) -> Result<RasterDocument, FailedRaster> {
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        match self.raster_document_into(html, css, &mut diagnostics) {
            Ok(mut document) => {
                document.diagnostics = diagnostics;
                Ok(document)
            }
            Err(error) => Err(FailedRaster { error, diagnostics }),
        }
    }

    /// The layout behind [`Engine::raster_document_with_failure_diagnostics`],
    /// writing diagnostics into the caller's accumulator. The returned
    /// document's own `diagnostics` is left empty; the caller owns the list.
    #[cfg(feature = "raster-preview")]
    fn raster_document_into(
        &self,
        html: &str,
        css: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<RasterDocument, RasterError> {
        let artifacts = pipeline::build_raster_artifacts_into(
            html,
            css,
            &self.options,
            self.asset_resolver.as_ref(),
            diagnostics,
        )
        .map_err(RasterError::Render)?;
        Ok(RasterDocument {
            artifacts,
            diagnostics: Vec::new(),
            backdrop: self.raster_backdrop,
        })
    }

    /// Report how the `(html, css)` pair was laid out for the elements
    /// whose `id`s `query` names (GH #174): each element's box on every
    /// page it spans, the lines it set with their baselines, how far its
    /// content overflows its content box, and whether something of it is
    /// clipped.
    ///
    /// Runs the same pipeline as [`Engine::render`] up to the laid-out
    /// pages and writes no PDF, so the boxes are the ones the PDF of the
    /// same input paints, and the call is cheaper than a render. The report
    /// states facts; checking them against limits or a grid is the
    /// caller's. See [`LayoutReport`] for units and coordinates and
    /// [`LayoutReport::to_json`] for the JSON form.
    ///
    /// An id no element carries is reported as
    /// [`ElementStatus::NotFound`], not as an error. On failure the
    /// diagnostics the layout had raised travel with the error in
    /// [`FailedRender`], as on [`Engine::render_with_failure_diagnostics`].
    ///
    /// # Errors
    ///
    /// [`RenderError::LayoutReportTooLarge`] when the query names more than
    /// [`LayoutQuery::MAX_IDS`] ids or the report would list more than
    /// [`LayoutQuery::MAX_REPORTED_LINES`] lines, and otherwise the fatal
    /// failures of [`Engine::render`] that happen up to layout: parse
    /// errors, missing fonts, resource limits.
    pub fn layout_report_with_failure_diagnostics(
        &self,
        html: &str,
        css: &str,
        query: &LayoutQuery,
    ) -> Result<LayoutReport, FailedRender> {
        pipeline::build_layout_report(
            html,
            css,
            &self.options,
            self.asset_resolver.as_ref(),
            query,
        )
    }

    /// [`Engine::layout_report_with_failure_diagnostics`] with the failure's
    /// diagnostics dropped.
    ///
    /// # Errors
    ///
    /// Exactly the conditions
    /// [`Engine::layout_report_with_failure_diagnostics`] fails under; this
    /// is its [`FailedRender::error`].
    pub fn layout_report(
        &self,
        html: &str,
        css: &str,
        query: &LayoutQuery,
    ) -> Result<LayoutReport, RenderError> {
        self.layout_report_with_failure_diagnostics(html, css, query)
            .map_err(RenderError::from)
    }

    /// Number of pages the `(html, css)` pair lays out, for a raster
    /// preview's page navigation. Runs the layout half of the pipeline (no
    /// PDF emit, no rasterisation). A caller that rasterises a page anyway
    /// reads the same number off [`RasterPreview::page_count`] instead.
    ///
    /// Gated behind the `raster-preview` Cargo feature.
    ///
    /// # Errors
    ///
    /// Same fatal failures as [`Engine::render`].
    #[cfg(feature = "raster-preview")]
    pub fn page_count(&self, html: &str, css: &str) -> Result<usize, RenderError> {
        // This entry point answers a `usize`, so it has no diagnostics arm to
        // fill on either side; the accumulator is written and dropped.
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let artifacts = pipeline::build_raster_artifacts_into(
            html,
            css,
            &self.options,
            self.asset_resolver.as_ref(),
            &mut diagnostics,
        )?;
        Ok(artifacts.document.pages.len())
    }
}

/// Flatten a raster failure into the [`RenderError`] the unbudgeted raster
/// methods have always returned: an out-of-range page becomes a
/// [`RenderError::ResourceLimit`] carrying the same sentence
/// [`RasterError`]'s `Display` writes. `TooManyPixels` cannot occur at
/// `max_pixels = u64::MAX` and is flattened the same way.
#[cfg(feature = "raster-preview")]
fn unbounded_raster_error(failure: FailedRaster) -> RenderError {
    match failure.error {
        RasterError::Render(error) => error,
        other => RenderError::ResourceLimit(other.to_string()),
    }
}

/// The successful output of a render.
///
/// `bytes` is the serialized PDF/X-4 document. `diagnostics` carries
/// non-fatal warnings collected during parse, layout and emit —
/// overflowing boxes, font fallbacks, unknown CSS properties, preflight
/// findings. Each [`Diagnostic`] carries a stable code, severity,
/// optional source span and an already-localized message (Issue 26 /
/// `SPECIFICATION.md` §4.6). The locale is the one configured via
/// [`EngineBuilder::with_locale`] at build time.
pub struct RenderResult {
    /// Serialized PDF/X-4 document bytes.
    pub bytes: Vec<u8>,
    /// Non-fatal diagnostics collected during the render. May be empty.
    pub diagnostics: Vec<Diagnostic>,
}

/// The **failed** output of a render
/// ([`Engine::render_with_failure_diagnostics`]). This is the PDF path's
/// error type.
///
/// The mirror of [`RenderResult`]: `error` is the [`RenderError`] the render
/// died with, and `diagnostics` is everything it had already raised on the
/// way down. Font fallbacks, overflowing boxes, unresolvable
/// `@color-profile`s and `@font-face`s, preflight findings: the exact list
/// [`RenderResult::diagnostics`] would have carried had the render finished.
///
/// An empty list is a perfectly ordinary answer: a document that fails in
/// stage 1 has genuinely raised nothing yet.
///
/// The variants of [`RenderError`] are tuple variants that callers
/// pattern-match, so the diagnostics are carried *beside* the error rather
/// than inside it. `RenderError::from(failure)` (or `?` into a
/// `RenderError`) keeps the error and drops the list.
#[derive(Debug)]
pub struct FailedRender {
    /// The fatal error, exactly as [`Engine::render`] would have returned it.
    pub error: RenderError,
    /// Non-fatal diagnostics raised before the failure. May be empty.
    pub diagnostics: Vec<Diagnostic>,
}

impl std::fmt::Display for FailedRender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The error's own text, verbatim — a caller that only logs
        // `{failure}` sees precisely what it saw before, and reads the
        // diagnostics off the field when it wants them.
        std::fmt::Display::fmt(&self.error, f)
    }
}

impl std::error::Error for FailedRender {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<FailedRender> for RenderError {
    /// Discard the diagnostics and keep the error: the conversion
    /// [`Engine::render`] is defined by.
    fn from(failure: FailedRender) -> Self {
        failure.error
    }
}

/// The successful output of a single-page raster preview
/// ([`Engine::render_page_rgba_bounded_with_failure_diagnostics`]).
///
/// The raster-path analogue of [`RenderResult`]: `page` is the rasterised
/// RGBA8 bitmap (device dimensions) instead of PDF bytes, and
/// `diagnostics` carries the **same** non-fatal front-end diagnostics
/// [`Engine::render`] surfaces: font fallbacks, `@color-profile` load
/// failures, unknown CSS properties, page overflows. Each [`Diagnostic`]
/// carries the identical stable code the print path would emit for the
/// same document, so a preview UI can render one diagnostics list for both
/// surfaces. Gated behind the `raster-preview` Cargo feature.
#[cfg(feature = "raster-preview")]
pub struct RasterPreview {
    /// The rasterised page (RGBA8 pixels + device dimensions).
    pub page: crate::page::raster::RasterPage,
    /// Non-fatal diagnostics collected during the render. May be empty.
    pub diagnostics: Vec<Diagnostic>,
    /// How many pages the document laid out.
    ///
    /// The layout that produced `page` already knows this, so carrying it
    /// out saves a caller that needs both (a page-navigation UI; a host
    /// enforcing a page ceiling on a raster request) from running
    /// [`Engine::page_count`] as a **second full layout pass** over the same
    /// input.
    pub page_count: usize,
}

/// A document laid out for rasterisation, from
/// [`Engine::raster_document_with_failure_diagnostics`]: the layout is done,
/// and any page can be painted from it at any scale.
///
/// Holding one of these keeps the laid-out document, its fonts and its
/// decoded images in memory; a painted page is allocated only by
/// [`RasterDocument::render_page`] and owned by the caller, so a host that
/// encodes each page before painting the next holds one bitmap at a time.
///
/// Gated behind the `raster-preview` Cargo feature.
#[cfg(feature = "raster-preview")]
pub struct RasterDocument {
    artifacts: pipeline::RasterArtifacts,
    diagnostics: Vec<Diagnostic>,
    /// The engine's [`EngineBuilder::with_raster_backdrop`].
    backdrop: crate::page::raster::Backdrop,
}

#[cfg(feature = "raster-preview")]
impl RasterDocument {
    /// How many pages the document laid out.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.artifacts.document.pages.len()
    }

    /// The trim size of page `page_index` in points (width, height), or
    /// `None` past the last page. This is the area a raster of the page
    /// covers: bleed and printer's marks are print-only and never painted.
    #[must_use]
    pub fn page_size_pt(&self, page_index: usize) -> Option<(f32, f32)> {
        self.artifacts
            .document
            .pages
            .get(page_index)
            .map(|page| (page.size.width(), page.size.height()))
    }

    /// The device dimensions [`RasterDocument::render_page`] would allocate
    /// for `page_index` at `scale`, computed the way the rasteriser computes
    /// them. `None` past the last page, or when the dimensions are
    /// degenerate or over [`crate::page::raster::MAX_RASTER_DIM`] on an axis.
    ///
    /// Lets a host check a budget across several pages (a total pixel
    /// ceiling, say) before painting any of them.
    #[must_use]
    pub fn device_extent(&self, page_index: usize, scale: f32) -> Option<(u32, u32)> {
        let page = self.artifacts.document.pages.get(page_index)?;
        crate::page::raster::device_extent(page, scale)
    }

    /// The non-fatal diagnostics the layout raised: the same list
    /// [`RasterPreview::diagnostics`] carries for the same document.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Paint page `page_index` (0-based) at `scale` pixels-per-point
    /// (`dpi / 72`). `max_pixels` bounds `width_px × height_px` and is
    /// checked before the bitmap is allocated; pass `u64::MAX` for no
    /// budget.
    ///
    /// # Errors
    ///
    /// The page-level refusals of
    /// [`Engine::render_page_rgba_bounded_with_failure_diagnostics`]:
    /// [`RasterError::PageOutOfRange`], [`RasterError::TooManyPixels`], and
    /// [`RasterError::Render`] carrying a [`RenderError::ResourceLimit`]
    /// when the dimensions are degenerate or over the per-axis cap.
    pub fn render_page(
        &self,
        page_index: usize,
        scale: f32,
        max_pixels: u64,
    ) -> Result<crate::page::raster::RasterPage, RasterError> {
        self.render_page_with_budget(page_index, scale, Some(max_pixels))
    }

    /// [`RasterDocument::render_page`] with an optional budget. `None` is
    /// the deprecated unbudgeted methods' behaviour: no area check, and
    /// degenerate or over-cap dimensions left to the rasteriser.
    fn render_page_with_budget(
        &self,
        page_index: usize,
        scale: f32,
        max_pixels: Option<u64>,
    ) -> Result<crate::page::raster::RasterPage, RasterError> {
        let artifacts = &self.artifacts;
        let page_count = artifacts.document.pages.len();
        let page = artifacts.document.pages.get(page_index).ok_or({
            RasterError::PageOutOfRange {
                requested: page_index,
                pages: page_count,
            }
        })?;
        // The area check runs on the SAME dimensions the rasteriser will
        // allocate, derived the same way (`crate::page::raster::device_extent`),
        // so a request that passes here cannot then allocate something larger.
        // Without a budget, degenerate or over-cap dimensions are left to
        // `render_page`, which refuses them before allocating anything.
        if let Some(max_pixels) = max_pixels {
            let (width_px, height_px) = crate::page::raster::device_extent(page, scale)
                .ok_or_else(|| {
                    RasterError::Render(RenderError::ResourceLimit(
                        "raster page dimensions are degenerate or exceed the per-axis cap"
                            .to_owned(),
                    ))
                })?;
            if u64::from(width_px) * u64::from(height_px) > max_pixels {
                return Err(RasterError::TooManyPixels {
                    width_px,
                    height_px,
                    max_pixels,
                });
            }
        }
        let ctx = crate::page::raster::RasterContext {
            fonts_used: &artifacts.fonts_used,
            images: &artifacts.arena.images,
            icc: &artifacts.icc_registry,
        };
        pipeline::on_stack_for(artifacts.dom_depth, || {
            Ok(crate::page::raster::render_page_on(
                page,
                scale,
                &ctx,
                self.backdrop,
            ))
        })
        .map_err(RasterError::Render)?
        .ok_or_else(|| {
            let message = if crate::page::raster::device_extent(page, scale).is_some() {
                format!(
                    "raster page's nested transparency groups need more than {} MiB of layers",
                    crate::page::raster::MAX_GROUP_LAYER_BYTES >> 20
                )
            } else {
                "raster page dimensions are degenerate or exceed the cap".to_owned()
            };
            RasterError::Render(RenderError::ResourceLimit(message))
        })
    }
}

/// The failure modes of a raster render, kept apart as data. Carried in
/// [`FailedRaster::error`].
///
/// [`RenderError::ResourceLimit`] carries prose, so the two conditions a host
/// must answer differently — a page index that does not exist, and a raster
/// larger than the host will allocate — arrive indistinguishable at the
/// caller. This enum is what lets an HTTP surface map them to different status
/// codes and different machine-readable codes without matching on a message
/// string. Gated behind the `raster-preview` Cargo feature.
#[cfg(feature = "raster-preview")]
#[derive(Debug)]
pub enum RasterError {
    /// The requested 0-based page index is past the last page.
    PageOutOfRange {
        /// The index that was asked for.
        requested: usize,
        /// How many pages the document actually laid out.
        pages: usize,
    },
    /// The page's device dimensions at the requested scale exceed the
    /// caller's `max_pixels` budget. Reported **before** the buffer is
    /// allocated.
    TooManyPixels {
        /// Device width the request would have produced.
        width_px: u32,
        /// Device height the request would have produced.
        height_px: u32,
        /// The budget it exceeded, in pixels.
        max_pixels: u64,
    },
    /// Any other render failure, verbatim from the shared pipeline.
    Render(RenderError),
}

#[cfg(feature = "raster-preview")]
impl std::fmt::Display for RasterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RasterError::PageOutOfRange { requested, pages } => write!(
                f,
                "page_index {requested} out of range (document has {pages} page(s))"
            ),
            RasterError::TooManyPixels {
                width_px,
                height_px,
                max_pixels,
            } => write!(
                f,
                "raster of {width_px}x{height_px} px exceeds the {max_pixels}-pixel budget"
            ),
            RasterError::Render(err) => write!(f, "{err}"),
        }
    }
}

#[cfg(feature = "raster-preview")]
impl std::error::Error for RasterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RasterError::Render(err) => Some(err),
            _ => None,
        }
    }
}

/// The **failed** output of a raster preview
/// ([`Engine::render_page_rgba_bounded_with_failure_diagnostics`]). This is
/// the raster path's error type.
///
/// The mirror of [`RasterPreview`], and the raster sibling of
/// [`FailedRender`]: `error` is the [`RasterError`] the render died with,
/// and `diagnostics` is everything the render had already raised on the way
/// down. Font fallbacks, overflowing boxes, unresolvable `@color-profile`s
/// and `@font-face`s: the exact list [`RasterPreview::diagnostics`] would
/// have carried had the render finished.
///
/// It is a sibling of [`FailedRender`] rather than a generic
/// `FailedRender<E>`, so the ungated PDF error type does not carry a
/// `raster-preview`-gated parameter.
///
/// Two of the three [`RasterError`] variants are struct variants that
/// callers destructure exhaustively, and the enum is not
/// `#[non_exhaustive]`, so the diagnostics are carried *beside* the error
/// rather than inside it.
///
/// An empty list is a perfectly ordinary answer: a document that fails
/// before the cascade has genuinely raised nothing yet.
///
/// Gated behind the `raster-preview` Cargo feature.
#[cfg(feature = "raster-preview")]
#[derive(Debug)]
pub struct FailedRaster {
    /// The failure.
    pub error: RasterError,
    /// Non-fatal diagnostics raised before the failure. May be empty.
    pub diagnostics: Vec<Diagnostic>,
}

#[cfg(feature = "raster-preview")]
impl std::fmt::Display for FailedRaster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The error's own text, verbatim — a caller that only logs
        // `{failure}` sees precisely what it saw before, and reads the
        // diagnostics off the field when it wants them.
        std::fmt::Display::fmt(&self.error, f)
    }
}

#[cfg(feature = "raster-preview")]
impl std::error::Error for FailedRaster {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[cfg(feature = "raster-preview")]
impl From<FailedRaster> for RasterError {
    /// Discard the diagnostics and keep the error.
    fn from(failure: FailedRaster) -> Self {
        failure.error
    }
}

/// Builder for an [`Engine`].
///
/// Construct via [`Engine::builder`]. All setters consume `self` and return
/// `Self` so configuration reads as a fluent chain. The builder is
/// `#[must_use]`: dropping it without calling [`EngineBuilder::build`] is
/// almost certainly a bug.
#[must_use = "EngineBuilder is inert until `.build()` is called"]
#[derive(Default)]
pub struct EngineBuilder {
    options: RenderOptions,
    asset_resolver: Option<Box<dyn AssetResolver>>,
    /// Issue 32: opt-in to wrap the configured resolver in an
    /// [`AssetCache`] before handing it to the engine. Default `false`
    /// so existing call sites are unchanged byte-for-byte.
    asset_cache: bool,
    #[cfg(feature = "raster-preview")]
    raster_backdrop: crate::page::raster::Backdrop,
}

impl EngineBuilder {
    /// Choose what raster preview pages are painted onto: white paper
    /// ([`Backdrop::Paper`](crate::page::raster::Backdrop::Paper), the
    /// default and the print proof) or nothing
    /// ([`Backdrop::Transparent`](crate::page::raster::Backdrop::Transparent)).
    ///
    /// On a transparent backdrop a pixel no fragment paints comes out with
    /// alpha 0 and a translucent paint keeps its alpha, so a host gets a
    /// page it can composite over anything from one render instead of
    /// recovering alpha from a render on black and one on white.
    /// Whatever the document paints itself, backgrounds included, still
    /// paints. The PDF path is unaffected.
    ///
    /// Applies to every raster entry point of the built engine and to the
    /// [`RasterDocument`]s it lays out. Gated behind the `raster-preview`
    /// Cargo feature.
    #[cfg(feature = "raster-preview")]
    pub fn with_raster_backdrop(mut self, backdrop: crate::page::raster::Backdrop) -> Self {
        self.raster_backdrop = backdrop;
        self
    }

    /// Set the locale used for diagnostic and error messages.
    ///
    /// Accepts a BCP-47 tag (e.g. `"en"`, `"cs"`). Per `SPECIFICATION.md`
    /// §4.6 the v1 engine ships EN + CS bundles; unknown locales fall back
    /// to English. Default is `"en"` ([`Locale::En`]).
    ///
    /// Issue 141 typed the underlying field; this BCP-47 surface is
    /// preserved so existing callers (otisk CLI's `--locale` flag, the
    /// WASM binding) continue to work unchanged. New code may prefer
    /// [`Self::with_locale_typed`] to pass a [`Locale`] directly.
    pub fn with_locale(mut self, locale: &str) -> Self {
        self.options.locale = Locale::from_bcp47(locale);
        self
    }

    /// Typed counterpart to [`Self::with_locale`] — Issue 141. Accepts
    /// the [`Locale`] enum directly so callers that already speak the
    /// typed surface don't round-trip through a string.
    pub fn with_locale_typed(mut self, locale: Locale) -> Self {
        self.options.locale = locale;
        self
    }

    /// Issue 464 — register a font face by family name and raw bytes.
    ///
    /// The registered face is usable from HTML text **and** SVG `<text>`
    /// with no `@font-face` rule anywhere in the CSS. This is font
    /// *provisioning*: it exists so a caller does not have to mutate the
    /// document's stylesheet to make bytes usable, which is a step that
    /// can be forgotten on one render path and not another.
    ///
    /// **Precedence: author `@font-face` > registered font > bundled
    /// default.** Registering a family a document also declares via
    /// `@font-face` does not override the document.
    ///
    /// ## Accepted formats — GH #29
    ///
    /// **`.ttf` / `.otf` / `.ttc` (sfnt), `.woff` and — since GH #62 —
    /// `.woff2`.** Both WOFF containers are reconstructed into the sfnt
    /// they wrap and used normally. No other container is accepted —
    /// see [`otisk_text::woff`].
    ///
    /// **What "reconstructed" guarantees.** Registering `Brand.woff2`
    /// and registering the `Brand.ttf` it was made from always give you
    /// the same *font*: every glyph outline, every advance width and
    /// every side bearing is identical, so the page is identical. They
    /// give you the same PDF **bytes** as well whenever the source font
    /// was greedy-packed — which `fontTools` produces and most shipping
    /// faces are, including every face this engine bundles.
    ///
    /// The gap is the container's, not the decoder's, and it is worth
    /// knowing about because the two are indistinguishable on the page.
    /// WOFF 1.0 stores each table's bytes, so `.woff` round-trips
    /// exactly. WOFF 2.0's `glyf` transform stores point *deltas*
    /// rather than the TrueType flag byte-stream, so a decoder has to
    /// re-encode the flags — and a run of exactly two identical flags
    /// has two legal encodings *of the same length*: two plain bytes,
    /// which `fontTools`' `compileDeltasGreedy` and this decoder write,
    /// or `REPEAT` with a count of 1, which another encoder may have
    /// written. Because both are two bytes, nothing in the format's
    /// length bookkeeping can tell them apart. Measured over 205 macOS
    /// system faces: 132 reconstructed byte-identically, 58 differed in
    /// their `glyf` records for exactly this reason, and 14 differed
    /// only in `head.checkSumAdjustment` — those last because the
    /// *source* font violated the OpenType checksum identity and this
    /// decoder writes a correct value. All 205 were semantically
    /// identical across 11 000+ glyphs.
    ///
    /// It matters here only because `otisk-pdf`'s subset tag is an
    /// FNV-1a digest over the whole face byte-string, so a face that
    /// reconstructs to different bytes carries a different six-letter
    /// tag: same page, different file. If you diff PDFs byte for byte
    /// in CI, register the same container every time.
    ///
    /// ## What happens to bytes this engine cannot use
    ///
    /// They are kept, and **every render raises a `W0004 FontNotFound`
    /// diagnostic** naming the family and the bundled face that took
    /// over. They are not silently dropped: dropping them would put the
    /// engine back where GH #29 found it, where the only evidence of a
    /// container it could not read was the wrong typeface in the
    /// output.
    ///
    /// A builder method that returns `Self` has nowhere to put an
    /// error, which is why the report is deferred to the render rather
    /// than raised here. If you want the failure **at the call**, use
    /// [`Self::try_with_font`], which validates the bytes and returns
    /// `Err` — that is the method to reach for when a host wants to
    /// assert its font provisioning succeeded before it renders
    /// anything.
    ///
    /// The bytes go through the same OS/2 embedding-permission check as
    /// an `@font-face` load — a `fsType=2` face is rejected at build time
    /// through the normal font-diagnostic path, not silently accepted.
    /// Call repeatedly to register several faces (e.g. regular + bold);
    /// weight and style are read from each face's own metadata.
    pub fn with_font(mut self, family: &str, bytes: Vec<u8>) -> Self {
        self.options
            .fonts
            .push(otisk_options::options::RegisteredFont {
                family: family.to_owned(),
                bytes: std::sync::Arc::new(bytes),
            });
        self
    }

    /// GH #29 — [`Self::with_font`], but the bytes are **checked here**
    /// and a face this engine cannot use is refused at the call.
    ///
    /// Same accepted formats (sfnt — `.ttf` / `.otf` / `.ttc` — plus
    /// `.woff` and `.woff2`), same precedence, same weight/style
    /// derivation. The only difference is when you find out: `with_font`
    /// tells you on the render, through a `W0004` diagnostic; this tells
    /// you now, through an `Err`.
    ///
    /// Use it whenever the answer changes what the caller does — a host
    /// provisioning a brand face wants to fail its own startup, not
    /// print a page in the fallback. GH #29 was reported by exactly such
    /// a host: it registered a WOFF, nothing objected, and the wrong
    /// typeface was noticed by eye on the output.
    ///
    /// Validation is the same set of gates the render applies (see
    /// [`otisk_text::FontFace::validate`]), so a face accepted here
    /// cannot be rejected later. It parses nothing that outlives the
    /// call: the check borrows the bytes rather than building the
    /// `'static` face a render needs.
    ///
    /// # Errors
    ///
    /// [`RenderError::Font`] naming the family and the reason — a
    /// malformed WOFF / WOFF2 container, a malformed font, a `fsType=2`
    /// restricted-embedding face, or a face with no embeddable outline
    /// table.
    pub fn try_with_font(self, family: &str, bytes: Vec<u8>) -> Result<Self, RenderError> {
        otisk_text::FontFace::validate(&bytes, 0)
            .map_err(|e| RenderError::Font(format!("registered font \"{family}\": {e}")))?;
        Ok(self.with_font(family, bytes))
    }

    /// Issue 464 — the faces registered on this builder so far.
    ///
    /// Lets a host load a directory once via [`Self::with_font_dir`] and
    /// then hand the same `Arc`-shared bytes to many per-request engines
    /// through [`Self::with_registered_fonts`].
    #[must_use]
    pub fn registered_fonts(&self) -> &[otisk_options::options::RegisteredFont] {
        &self.options.fonts
    }

    /// GH #63 — the font-directory files this builder walked past, with
    /// the reason each one provisioned no family.
    ///
    /// The companion to [`Self::registered_fonts`], and it exists for the
    /// same host: one that loads a directory once at startup and hands
    /// the faces to many per-request engines via
    /// [`Self::with_registered_fonts`]. Such a host never renders from
    /// *this* builder, so the `W0035` diagnostics deferred to its render
    /// would never be raised — it reads them here instead and logs them
    /// once, at the point an operator can act on them.
    ///
    /// Empty for a directory the engine read whole, and empty for a
    /// builder that was never given one.
    #[must_use]
    pub fn skipped_font_files(&self) -> &[SkippedFontFile] {
        &self.options.skipped_fonts
    }

    /// GH #63 — the font directories this builder read whole without
    /// provisioning a single family.
    ///
    /// The whole-directory companion to [`Self::skipped_font_files`],
    /// and it is here for the same host: one that loads a directory once
    /// at startup and hands the faces to many per-request engines via
    /// [`Self::with_registered_fonts`], so the `W0036` deferred to
    /// *this* builder's render would never be raised. It reads them here
    /// instead and logs them once, where an operator can act.
    ///
    /// Empty for every directory that provisioned at least one face, and
    /// empty for a builder that was never given one.
    #[must_use]
    pub fn font_dirs_without_families(&self) -> &[UnusableFontDir] {
        &self.options.font_dirs_without_families
    }

    /// Issue 464 — register faces already loaded into
    /// [`RegisteredFont`]s, sharing their bytes rather than copying them.
    ///
    /// This is what a long-lived host uses: load a font set **once** at
    /// startup and hand the same `Arc`-shared bytes to every per-request
    /// engine, instead of re-reading and re-parsing the directory on each
    /// render. Same precedence as [`Self::with_font`].
    pub fn with_registered_fonts(
        mut self,
        fonts: impl IntoIterator<Item = otisk_options::options::RegisteredFont>,
    ) -> Self {
        self.options.fonts.extend(fonts);
        self
    }

    /// Issue 464 — register every font file in `dir` under the family
    /// name each face declares in its own `name` table.
    ///
    /// GH #29 / GH #62 — the accepted extensions are `.ttf` / `.otf` /
    /// `.ttc` **and `.woff` / `.woff2`**: both WOFF containers are
    /// reconstructed into the sfnt they wrap, so a directory of web
    /// fonts provisions the same faces a directory of desktop fonts
    /// does. That is the common case for a design team's font folder,
    /// which is what a font service hands them.
    ///
    /// The list is an *extension* filter, not a validity check: a file
    /// named `.woff2` that is not one is skipped like any other file
    /// that fails to parse — and, since GH #63, reported like one (see
    /// the next section).
    ///
    /// A file that does not match the extension filter — a `README.md`,
    /// a `.DS_Store`, a licence — is not a candidate at all: it is passed
    /// over in silence and reported nowhere. A normal font directory does
    /// not become a warning storm because someone dropped a text file in
    /// it. Faces are registered in sorted path order so the resulting
    /// engine is deterministic regardless of the filesystem's directory
    /// iteration order. Use [`Self::with_font`] when the CSS family name
    /// differs from the face's own.
    ///
    /// ## What happens to a candidate this engine cannot use — GH #63
    ///
    /// A file that *did* match the extension filter and still provisioned
    /// no family — unreadable, unparseable, `fsType=2` restricted, or a
    /// face whose `name` table declares no `FAMILY` record — is recorded,
    /// and **every render raises a `W0035 FontDirFileSkipped` diagnostic
    /// naming the path and the reason.** It is not silently dropped:
    /// before GH #63 all three `continue`s were silent, so a
    /// `--font-dir` of four malformed WOFF2 files rendered with
    /// `exit=0`, an empty stderr and the bundled fallback embedded —
    /// byte-size identical to pointing at an *empty* directory.
    ///
    /// This is the same bargain [`Self::with_font`] struck for GH #29 —
    /// the failure is deferred to the render rather than dropped — with
    /// one difference the directory case earns: a `W0035` names the file,
    /// because a directory of thirty fonts has to say which one.
    ///
    /// ## A directory that provisioned nothing at all — `W0036`
    ///
    /// A `--font-dir` of four malformed WOFF2 files is not a degraded
    /// render, it is a misconfigured deployment, and thirty `W0035`s say
    /// so only by arithmetic the reader of a build log has to do. That
    /// case therefore raises **one `W0036 FontDirNoFamilies` for the
    /// directory**, naming it, how many candidates it held and the first
    /// [`FONT_DIR_ERROR_PATH_CAP`] refusals, beside the per-file
    /// `W0035`s. [`Self::font_dirs_without_families`] is the same report
    /// for a host that never renders from this builder.
    ///
    /// **It is not an error.** GH #63 shipped it as one —
    /// `RenderError::Font` at this call — and v2.3.0 downgraded it,
    /// because "promoting a silent fallback to a hard error" is the last
    /// trigger in `docs/versioning.md` §2 and its parenthetical example
    /// is this exact change; §2.2 caps majors at roughly yearly, so a
    /// minor cannot carry it. Nothing about GH #63's substance is lost:
    /// the directory is no longer silent, every refused file still names
    /// itself and its reason, the directory names itself once more, and
    /// `--strict` still turns either into a failing build. Restoring the
    /// hard error is a major-release change — do not "fix" it forward.
    ///
    /// An `fsType=2` restricted-embedding face does not count towards
    /// `W0036`: it is a font the engine understood and a licence it is
    /// respecting, so it raises `W0035` like any other skip but keeps the
    /// directory from counting as a failed one. A document that reaches
    /// the same file through `@font-face` still gets its own `E0005`.
    ///
    /// A directory holding **no** candidate files at all — an empty
    /// directory, or one of images and stylesheets, which is what the
    /// CLI's `--font-dir` / `--asset-dir` is often pointed at — raises
    /// nothing. Nothing was offered, so nothing was refused, and this
    /// call is a no-op.
    ///
    /// Individual files that fail while *others* succeed are skipped and
    /// surface as `W0035` on every render, matching `@font-face`
    /// behaviour in spirit: a failing source never aborts a render.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError::Font`] if `dir` cannot be read. That is
    /// the only failure left: the path is wrong or unreadable, which no
    /// diagnostic can work around because there is nothing to walk.
    pub fn with_font_dir(mut self, dir: impl AsRef<std::path::Path>) -> Result<Self, RenderError> {
        let dir = dir.as_ref();
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| RenderError::Font(format!("font dir {}: {e}", dir.display())))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    // GH #29 — `woff` joins the list because
                    // `FontFace::parse` reconstructs the sfnt inside
                    // one; GH #62 — `woff2` joins it for the same
                    // reason, once `to_sfnt` learned the format.
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "ttf" | "otf" | "ttc" | "woff" | "woff2"
                    )
                })
            })
            .collect();
        // Determinism: `read_dir` order is filesystem-defined.
        paths.sort();
        // GH #63 — counted per call, not per builder: two `with_font_dir`
        // calls are two directories, and one of them being empty of
        // usable faces is that directory's failure.
        let candidates = paths.len();
        // Files the engine made sense of: registered, or recognised as a
        // font it is forbidden to embed. The second is why this is not
        // simply `registered`: an `fsType=2` face is a real font, the
        // licence is the engine respecting it, and a document reaching
        // the same file through `@font-face` still gets its `E0005`. A
        // directory of restricted faces is a licensing problem to report,
        // not a deployment to refuse.
        let mut understood = 0_usize;
        let mut skipped: Vec<SkippedFontFile> = Vec::new();
        for path in paths {
            let display = path.display().to_string();
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    skipped.push(SkippedFontFile {
                        path: display,
                        reason: SkippedFontReason::Unreadable(err.to_string()),
                    });
                    continue;
                }
            };
            // The family name comes from the face itself; a directory of
            // fonts carries no CSS aliasing intent.
            let face = match otisk_text::FontFace::parse(bytes.clone()) {
                Ok(face) => face,
                Err(otisk_text::FontError::RestrictedEmbedding) => {
                    understood += 1;
                    skipped.push(SkippedFontFile {
                        path: display,
                        reason: SkippedFontReason::RestrictedEmbedding,
                    });
                    continue;
                }
                Err(err) => {
                    skipped.push(SkippedFontFile {
                        path: display,
                        reason: SkippedFontReason::Unparseable(err.to_string()),
                    });
                    continue;
                }
            };
            let Some(family) = face
                .face
                .names()
                .into_iter()
                .find(|n| n.name_id == ttf_parser::name_id::FAMILY)
                .and_then(|n| n.to_string())
            else {
                skipped.push(SkippedFontFile {
                    path: display,
                    reason: SkippedFontReason::NoFamilyName,
                });
                continue;
            };
            understood += 1;
            self.options
                .fonts
                .push(otisk_options::options::RegisteredFont {
                    family,
                    bytes: std::sync::Arc::new(bytes),
                });
        }
        // GH #63 — the whole directory was refused. `candidates > 0` is
        // what keeps a `README.md`-only or image-only directory (the CLI
        // spells the same flag `--asset-dir`) out of this arm: nothing
        // was offered, so nothing was refused. Reported as `W0036` on
        // every render rather than returned as an `Err`: see the
        // method's docs for why the minor cannot carry the hard error.
        if understood == 0 && candidates > 0 {
            self.options
                .font_dirs_without_families
                .push(UnusableFontDir {
                    path: dir.display().to_string(),
                    candidates,
                    detail: describe_skipped(&skipped),
                });
        }
        self.options.skipped_fonts.extend(skipped);
        Ok(self)
    }

    /// Select the output color profile.
    ///
    /// Drives the PDF/X-4 OutputIntent of the emitted document (Issue
    /// 74): [`ColorProfile::SrgbOnly`] (the default), FOGRA39, or
    /// SWOP v2. See `SPECIFICATION.md` §4.4 for the color-management
    /// contract.
    pub fn with_color_profile(mut self, profile: ColorProfile) -> Self {
        self.options.color_profile = profile;
        self
    }

    /// Select the ISO conformance level the emitted document claims —
    /// Issue 447.
    ///
    /// [`ConformanceTarget::PdfX4`] (the default) claims PDF/X-4;
    /// [`ConformanceTarget::PdfA2b`] claims PDF/A-2b. The two are
    /// mutually exclusive — a single file cannot claim both — which is
    /// why this takes an enum rather than a flag.
    ///
    /// **Orthogonal to [`Self::with_color_profile`].** The conformance
    /// target picks the standard; the colour profile picks the
    /// OutputIntent colour space. Every combination (A-2b × sRGB,
    /// A-2b × FOGRA39, …) is valid and neither call implies the other.
    ///
    /// **Observable since Issue 448**, in exactly two places, both
    /// document *identity*: the XMP identification schema
    /// (`pdfxid:GTS_PDFXVersion` → `pdfaid:part` = 2 +
    /// `pdfaid:conformance` = B, and `pdf:Trapped` dropped) and the
    /// `/OutputIntents` `/S` subtype (`/GTS_PDFX` → `/GTS_PDFA1`).
    /// Nothing structural moves — same `%PDF-1.7` header, same Info dict
    /// (including `/Trapped /False`), same layout, same `/ID` — so the
    /// default [`ConformanceTarget::PdfX4`] still reproduces the pre-447
    /// bytes exactly.
    pub fn with_conformance(mut self, conformance: ConformanceTarget) -> Self {
        self.options.conformance = conformance;
        self
    }

    /// Apply resource limits (max pages, memory, render time).
    ///
    /// See [`ResourceLimits`] and `SPECIFICATION.md` §3.8 — these are
    /// hard-enforced by the engine, not advisory.
    pub fn with_resource_limits(mut self, limits: ResourceLimits) -> Self {
        self.options.resource_limits = limits;
        self
    }

    /// Override the uniform page margin in millimeters.
    ///
    /// Applies to every side; used when the document does not specify its
    /// own `@page` margin. Default is 25 mm (`SPECIFICATION.md` §5.2 /
    /// page geometry). Convenience wrapper around
    /// [`Self::with_margins`] / [`Margins::uniform_mm`] retained from
    /// Phase 1 so existing callers (`otisk render --margins …`, the WASM
    /// surface) keep working byte-for-byte.
    ///
    /// Calling this pins the margins **explicitly** — a subsequent
    /// `@page { margin: ...; }` in the stylesheet cannot override the
    /// builder's choice. See [`RenderOptions`] for the full precedence
    /// stack.
    pub fn with_margins_mm(mut self, margins_mm: f32) -> Self {
        self.options.margins = Some(Margins::uniform_mm(margins_mm));
        self
    }

    /// Set the per-side page margins directly.
    ///
    /// Use this when the four sides need different insets (e.g. wider
    /// outer margin for binding). Values are in **points**; pair with
    /// [`Margins::uniform`], [`Margins::uniform_mm`] or [`Margins::new`]
    /// to construct the argument.
    ///
    /// Pins the margins explicitly — an `@page` rule cannot override
    /// the builder's choice. See [`RenderOptions`] for the precedence
    /// stack.
    pub fn with_margins(mut self, margins: Margins) -> Self {
        self.options.margins = Some(margins);
        self
    }

    /// Select the page trim-box size.
    ///
    /// Default is [`PageSize::A4`]. Pair with
    /// [`Self::with_page_orientation`] to flip into landscape; use
    /// [`PageSize::Custom`] for sizes outside the named ISO / US set.
    ///
    /// Pins the page size explicitly — an `@page { size: ...; }` in
    /// the stylesheet cannot override the builder's choice. See
    /// [`RenderOptions`] for the precedence stack.
    pub fn with_page_size(mut self, size: PageSize) -> Self {
        self.options.page_size = Some(size);
        self
    }

    /// Set the page orientation. Default [`Orientation::Portrait`].
    ///
    /// [`Orientation::Landscape`] swaps the width / height of the
    /// configured [`PageSize`] — so e.g. A4 landscape becomes 841.89 ×
    /// 595.28 pt inside the rendered PDF's `/MediaBox`.
    ///
    /// Pins the orientation explicitly — an `@page` rule cannot
    /// override the builder's choice. See [`RenderOptions`] for the
    /// precedence stack.
    pub fn with_page_orientation(mut self, orientation: Orientation) -> Self {
        self.options.page_orientation = Some(orientation);
        self
    }

    /// Inject an [`AssetResolver`] for fetching images, fonts and other
    /// referenced resources.
    ///
    /// Per `SPECIFICATION.md` §3.7 / §3.8 the engine performs **no**
    /// automatic network or filesystem access; without a resolver every
    /// non-inline asset reference fails with [`FetchError::NotPermitted`].
    pub fn with_asset_resolver(mut self, resolver: Box<dyn AssetResolver>) -> Self {
        self.asset_resolver = Some(resolver);
        self
    }

    /// Issue 104 — configure the engine-side self-preflight pass
    /// level.
    ///
    /// Default is [`PreflightLevel::None`] (the pass does not run
    /// and the PDF bytes stay byte-identical to the pre-Issue-104
    /// emit path). Set to [`PreflightLevel::Warn`] to run the pass
    /// and report any failed rule as a `W0032 PreflightFindings`
    /// diagnostic (the render still succeeds); set to
    /// [`PreflightLevel::Fail`] to instead return
    /// [`RenderError::Preflight`], carrying the report as JSON, on any
    /// failed rule.
    pub fn with_preflight(mut self, level: PreflightLevel) -> Self {
        self.options.preflight = level;
        self
    }

    /// Issue 118 — opt in to the `/ObjStm` post-process compression
    /// pass. Default `false` keeps the WASM-parity byte-identical
    /// baseline (52 fixtures); set `true` to run the lopdf-backed
    /// pass after `pdf-writer`'s `Pdf::finish()` and shrink the
    /// resulting PDF by 20-40 % on text-heavy fixtures.
    ///
    /// Gated behind the `compressed-objstm` Cargo feature. The
    /// method is only compiled when the feature is on so a caller
    /// who forgot to enable the feature gets a clean
    /// `method not found` error at compile time rather than a
    /// silent no-op.
    ///
    /// See [`crate::options::RenderOptions::compress_objstm`] and
    /// [`crate::pdf::rebuild_with_objstm`] for the pass mechanics
    /// and the identity-on-failure contract.
    #[cfg(feature = "compressed-objstm")]
    pub fn with_compress_objstm(mut self, enabled: bool) -> Self {
        self.options.compress_objstm = enabled;
        self
    }

    /// Issue 351 — opt in to ČSN 01 6910 smart-quote substitution.
    /// Default `false` keeps output byte-identical to the pre-Issue-351
    /// baseline (the WASM-parity fixtures never set it). When `true`,
    /// straight ASCII quotes in body text are rewritten to their
    /// locale-correct Unicode forms before shaping — Czech runs
    /// (`lang="cs"`) get `„…“` / `‚…‘` and a contraction apostrophe `’`;
    /// English runs get `“…”` / `‘…’`; other languages are left
    /// verbatim. See [`crate::options::RenderOptions::smart_quotes`] and
    /// [`crate::text::smart_quotes`] for the substitution rules.
    pub fn with_smart_quotes(mut self, enabled: bool) -> Self {
        self.options.smart_quotes = enabled;
        self
    }

    /// Issue 352 — opt in to ČSN 01 6910 §C smart-dash + ellipsis
    /// substitution. Default `false` keeps output byte-identical to the
    /// pre-Issue-352 baseline (the WASM-parity fixtures never set it).
    /// When `true`, body text gets `...` → `…`, a spaced hyphen ` - ` →
    /// ` – ` (the Czech *pomlčka*), a numeric range `5-10` → `5–10`, and
    /// `<num> x <num>` → `<num> × <num>` before shaping; compound-word
    /// hyphens (`Praha-východ`) are left as an ASCII hyphen. See
    /// [`crate::options::RenderOptions::smart_dashes`] and
    /// [`crate::text::smart_dashes`] for the substitution rules.
    pub fn with_smart_dashes(mut self, enabled: bool) -> Self {
        self.options.smart_dashes = enabled;
        self
    }

    /// Issue 354 — opt in to ČSN 01 6910 thin-space thousands rendering.
    /// Default `false` keeps output byte-identical to the pre-Issue-354
    /// baseline (the WASM-parity fixtures never set it). When `true`, a
    /// regular space used as a thousands separator inside a number
    /// (`1 234 567`, leading group 1–3 digits, each following group
    /// exactly 3) is replaced with a U+202F NARROW NO-BREAK SPACE before
    /// shaping — both non-breaking and visually narrow, the visual
    /// companion to Issue 353's non-breaking thousands. Bare numbers
    /// (`1234567`) and non-thousands spaces (`12 cats`) are untouched. See
    /// [`crate::options::RenderOptions::smart_numbers`] and
    /// [`crate::text::smart_numbers`] for the substitution rule.
    pub fn with_smart_numbers(mut self, enabled: bool) -> Self {
        self.options.smart_numbers = enabled;
        self
    }

    /// Opt in to wrapping the configured resolver in an [`AssetCache`]
    /// before passing it to the engine (Issue 32).
    ///
    /// Default `false` — the resolver flows through untouched, byte-for-
    /// byte identical to pre-Issue-32 behaviour. Set `true` when the
    /// document references the same URL many times (e.g. a logo
    /// `url(logo.png)` reused across selectors) and you want each unique
    /// URL fetched exactly once. The cache is transparent: with caching
    /// on, [`Engine::render`] still produces the same PDF bytes as with
    /// caching off; the only observable difference is the number of
    /// upstream `fetch` calls.
    ///
    /// Capacity is fixed at [`DEFAULT_MAX_ENTRIES`]. Callers that need a
    /// different bound should construct the [`AssetCache`] themselves
    /// and pass it through [`Self::with_asset_resolver`].
    pub fn with_asset_cache(mut self, enabled: bool) -> Self {
        self.asset_cache = enabled;
        self
    }

    /// Finalize the builder and produce an [`Engine`].
    ///
    /// # Errors
    ///
    /// Returns [`RenderError`] if the configuration is internally
    /// inconsistent (e.g. zero resource limits). In Phase 1 no such
    /// validation is implemented yet; the method nonetheless returns a
    /// `Result` so future validation does not break the API.
    pub fn build(self) -> Result<Engine, RenderError> {
        // Materialise the resolver: the engine always carries a concrete
        // resolver so the pipeline never has to special-case "no resolver
        // configured". The default is a deliberately-empty in-memory
        // resolver — every `fetch` returns `FetchError::NotFound`, which
        // is exactly the right behaviour when there are no `@font-face`
        // rules and no other asset references (the bundled fallback font
        // covers font lookup without touching the resolver).
        let resolver: Box<dyn AssetResolver> = self
            .asset_resolver
            .unwrap_or_else(|| Box::new(InMemoryResolver::new()));
        // Issue 32: wrap in `AssetCache` only when the opt-in is on.
        // The cache is byte-transparent (see `asset::cache` docstring)
        // so this is observably equivalent to the unwrapped path —
        // verified by the Issue 31 WASM parity test, which still
        // produces SHA-256-identical PDFs with or without the cache.
        let asset_resolver: Box<dyn AssetResolver> = if self.asset_cache {
            Box::new(AssetCache::new(resolver))
        } else {
            resolver
        };
        Ok(Engine {
            options: self.options,
            asset_resolver,
            #[cfg(feature = "raster-preview")]
            raster_backdrop: self.raster_backdrop,
        })
    }
}
