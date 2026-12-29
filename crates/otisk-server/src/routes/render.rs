//! `POST /render` — the engine over HTTP.
//!
//! This is the `otisk` CLI's `run_render` with the inputs arriving in the
//! request body:
//! build an [`otisk::Engine`] via the same `Engine::builder()…
//! .with_asset_resolver(r)…build()?.render(html, css)` sequence, only with a
//! store-backed resolver and the `options` map widening the builder calls. The
//! builder configuration is kept aligned with `otisk-wasm`'s
//! `build_engine_with_resolver` and the `otisk` CLI so preview, CLI, and server
//! agree on layout by construction.
//!
//! Flow:
//! 1. parse + validate the request `options` into typed engine config;
//! 2. pre-validate every referenced asset hash is in the store, totalling
//!    their bytes via the store's cheap size probe → else `422`; a set larger than the whole
//!    in-flight asset budget is a deterministic `413`;
//! 3. pin the referenced hashes so a concurrent eviction can't drop them;
//! 4. **acquire a render permit (one global cap) AND reserve the job's asset
//!    bytes** from the
//!    shared byte budget, then populate an [`otisk::InMemoryResolver`] from the
//!    store — the resolver holds a private copy of every referenced asset, so
//!    this (potentially hundreds of MB) allocation must sit *inside* both
//!    bounds, not before them: N requests waiting hold only pins + hashes, not
//!    bytes. The count permit caps how many renders run at once; the byte
//!    budget caps how many *asset-copy bytes* are resident at once — the count
//!    bound alone does not (8 renders × an 800 MB asset set is 6.4 GB);
//! 5. run the synchronous, CPU-bound render on `tokio::task::spawn_blocking`,
//!    bounded by the same permit + byte reservation and a wall-clock timeout;
//! 6. return `200 application/pdf` (bytes start `%PDF-`) — or, when
//!    `options.format` asks for raster (Issue 469), rasterise one page
//!    through the **same** layout and return `200 image/png` /
//!    `image/jpeg`;
//! 7. stamp the render's diagnostics onto the response as
//!    `X-Render-Diagnostics` (Issue 473) — see [`crate::diagnostics`] for
//!    why a header, and why the same one on all three response shapes.
//!    Since Issue 475 that includes the response when the render **fails**:
//!    everything from step (4) on returns a [`RenderFailure`], which carries
//!    the refusal *and* what the render had reported by the time it hit it,
//!    so a page-ceiling `403` says both why it was refused and what the
//!    engine saw on the way down. Issue 477 extended that to the failure
//!    475 could not reach — an engine `RenderError`, which returns no
//!    `RenderResult` — via
//!    [`otisk::Engine::render_with_failure_diagnostics`].

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use otisk::{ColorProfile, Engine, Margins, Orientation, PageSize, PreflightLevel};

use crate::diagnostics::{IgnoredReason, RenderDiagnostic};
use crate::error::{engine_error, ApiError};
use crate::extract::ApiJson;
use crate::hash::Sha256Hex;
use crate::resolver::build_resolver;
use crate::store::{AssetStore, StoreKey};
use crate::AppState;

/// The `POST /render` request body.
///
/// The fields are `pub(crate)` so the async job path
/// ([`crate::jobs`](crate::jobs), Issue 437) can deserialize the **same** body
/// and run the **same** engine sequence via [`prepare_render`] — guaranteeing
/// the async result is byte-identical to this sync route for identical inputs.
#[derive(Deserialize)]
pub struct RenderRequest {
    /// Input HTML source.
    pub(crate) html: String,
    /// A stylesheet applied after the document's `<style>` elements, so it
    /// wins a tie. `<link rel="stylesheet">` in the HTML is not loaded
    /// (notice `W0040`).
    #[serde(default)]
    pub(crate) css: String,
    /// `{ url-as-referenced-in-html/css → sha256 }`. The server resolves each
    /// URL the engine asks for to the stored bytes by hash.
    #[serde(default)]
    pub(crate) assets: HashMap<String, String>,
    /// Optional builder overrides; engine defaults apply per omitted field.
    #[serde(default)]
    pub(crate) options: RenderOptionsBody,
    /// **Async-job only** (Issue 443): where to POST the completion webhook.
    ///
    /// It lives on the shared body struct because the job submit route
    /// deserialises exactly this shape, but it is meaningful *only* on
    /// `POST /render/jobs` — the sync route has nothing to notify about, since
    /// the caller is already holding the response. The sync handler therefore
    /// rejects a present value with a `400` that points at the job route,
    /// rather than accepting and silently ignoring it (a field that looks
    /// accepted but does nothing is the worse failure mode).
    #[serde(default)]
    pub(crate) callback_url: Option<String>,
    /// Issue 466 — write the artifact to the object store instead of
    /// returning its bytes.
    ///
    /// Default `false`, which is the pre-466 shape byte-for-byte. When
    /// `true` the response is small JSON naming the stored object, and the
    /// PDF never transits the caller's runtime: with
    /// `OTISK_STORE_BACKEND=s3` the artifact lands in the same bucket the
    /// caller already reads, so it can be fetched there directly.
    ///
    /// The read direction already works this way — `assets` references
    /// content by `sha256`, so bytes a caller has stored once are not
    /// re-sent per render. This closes the write direction.
    #[serde(default)]
    pub(crate) store_output: bool,
}

/// Issue 466 — response body when `store_output` is set.
///
/// Deliberately small: a key, a length and a hash. The point of the whole
/// field is that artwork does not travel through the caller's process, so
/// the response must not carry it either.
#[derive(serde::Serialize)]
pub(crate) struct StoredArtifact {
    /// Content hash of the PDF — its address in the content-addressed
    /// store, and what a caller passes as an `assets` value to feed this
    /// artifact into a later render.
    pub(crate) sha256: String,
    /// Byte length of the stored PDF.
    pub(crate) bytes: u64,
    /// Object path within the configured backend (`assets/<sha256>`, see
    /// `StoreKey::object_path`). Lets a caller read the object straight from the
    /// bucket rather than through this service.
    pub(crate) key: String,
    /// Issue 469 — the media type of the stored bytes (`application/pdf`,
    /// `image/png`, `image/jpeg`).
    ///
    /// The store is content-addressed and carries no per-object metadata, so
    /// without this the response naming a `sha256` would leave the caller to
    /// infer the type from the `format` they sent — the same round-trip
    /// through the caller's own assumptions that Issue 468 showed goes wrong.
    /// It is stated instead, on every artifact including PDFs.
    pub(crate) content_type: &'static str,
}

/// GH #199: the `store_output` answer of a multi-page raster: one stored
/// object per page, in the order the pages were selected.
#[derive(Serialize)]
pub(crate) struct StoredPages {
    pub(crate) pages: Vec<StoredPage>,
}

/// One page of [`StoredPages`]: the fields of a [`StoredArtifact`], plus
/// which page it is and its pixel size.
#[derive(Serialize)]
pub(crate) struct StoredPage {
    /// The 0-based page index in the document.
    pub(crate) page: usize,
    /// The image's content hash, as [`StoredArtifact::sha256`].
    pub(crate) sha256: String,
    /// Stored length, as [`StoredArtifact::bytes`].
    pub(crate) bytes: u64,
    /// Object path, as [`StoredArtifact::key`].
    pub(crate) key: String,
    /// `image/png` or `image/jpeg`.
    pub(crate) content_type: &'static str,
    /// Device width of the image.
    pub(crate) width_px: u32,
    /// Device height of the image.
    pub(crate) height_px: u32,
}

/// JSON-friendly mirror of the `EngineBuilder` setter surface. Every field is
/// optional; an omitted field leaves the engine default (the same defaults
/// the `otisk` CLI ships, which already produce PDF/X-4).
#[derive(Deserialize, Default)]
pub(crate) struct RenderOptionsBody {
    /// `"A4"` (named) or `{ "w_mm": .., "h_mm": .. }` (custom).
    page_size: Option<PageSizeBody>,
    /// `"portrait"` | `"landscape"`.
    orientation: Option<String>,
    /// Scalar mm (uniform) or `{ top, right, bottom, left }` per-side mm.
    margins_mm: Option<MarginsBody>,
    /// BCP-47 locale tag for diagnostics, e.g. `"cs-CZ"`.
    locale: Option<String>,
    /// Output intent: `"srgb"` | `"fogra39"` | `"swop_v2"` (case-insensitive,
    /// `-`/`_` tolerant — same vocabulary as the WASM surface).
    color_profile: Option<String>,
    /// Engine self-preflight level: `"none"` | `"warn"` | `"fail"`.
    preflight: Option<String>,
    /// Issue 468 / 469 — requested output format: `"pdf"` (the default),
    /// `"png"`, or `"jpeg"` (`"jpg"` accepted). Anything else is `415`.
    ///
    /// The field originally existed **so that it could be refused**: before
    /// it, an unrecognised key was silently dropped and a PDF came back
    /// under a `200`, so a caller storing the response by its requested
    /// extension wrote PDF bytes to a `.png` key and recorded the wrong
    /// format, undetectable short of sniffing magic bytes. Issue 469 makes
    /// the raster answer real rather than an error.
    format: Option<String>,
    /// Issue 469 — which 0-based page to rasterise. Default `0`.
    ///
    /// A PDF is multi-page and an image is not, so the choice has to be
    /// expressible; it is not assumed, because a caller producing page 2 of
    /// a spread and silently getting page 1 has no way to notice. An index
    /// past the last page is `400 page_out_of_range`, never a clamp.
    ///
    /// **Raster-only.** Sending it with `format: "pdf"` (or with `format`
    /// absent) renders the PDF and reports an `option_ignored` diagnostic
    /// naming the field — never a silent no-op, which is what Issue 468 was
    /// filed about, but no longer a `400` either: see
    /// [`resolve_output`](RenderOptionsBody::resolve_output) for why the two
    /// are not the same case.
    page: Option<usize>,
    /// Issue 469 — raster resolution in dots per inch. Default `96`.
    ///
    /// `dpi`, not the engine's raw pixels-per-point `scale`, because dpi is
    /// the vocabulary the rest of this API already speaks (300 dpi print,
    /// 72 dpi points) and `scale = dpi / 72` is an implementation detail.
    ///
    /// The default is **96**, not 72, so that CSS pixels map 1:1 onto device
    /// pixels: 1 CSS px is 1/96 in by definition, so a page authored as
    /// `1080px` wide — which is how every social preset is written — comes
    /// out exactly 1080 px. At 72 dpi the same page would silently be 810 px.
    ///
    /// **Raster-only**, on the same terms as [`page`](Self::page).
    dpi: Option<f32>,
    /// GH #199: rasterise several pages from ONE layout: `"all"`, or a
    /// list of 0-based indices in the order wanted (`[0, 2, 5]`).
    ///
    /// The answer is then an `application/zip` holding one image per page
    /// (`page-1.png`, `page-2.png`, … named by the 1-based page number), or
    /// with `store_output` one stored object per page. The shape follows
    /// from the field being sent, not from how many pages it names, so a
    /// caller always gets the shape it asked for. Exclusive with `page`.
    ///
    /// **Raster-only**, on the same terms as [`page`](Self::page).
    pages: Option<PagesBody>,
    /// GH #199: the exact width in pixels of each rasterised page, instead
    /// of a `dpi`: the scale is set per page so the page is exactly this
    /// wide, and its height follows the page's aspect ratio. At most one of
    /// `dpi`, `width_px` and `height_px`.
    ///
    /// **Raster-only**, on the same terms as [`page`](Self::page).
    width_px: Option<u32>,
    /// GH #199: as [`width_px`](Self::width_px), for the height.
    height_px: Option<u32>,
    /// Issue 469 — JPEG quality, `1..=100`. Default `85`.
    ///
    /// **`format: "jpeg"` only.** Sent with `png` or `pdf` it is reported as
    /// an `option_ignored` diagnostic rather than applied — a quality
    /// setting that is *quietly* discarded reads as "applied" to whoever set
    /// it, which is the failure mode; being told is the remedy. Out of range
    /// on a JPEG render it is `400 jpeg_quality_out_of_range`.
    jpeg_quality: Option<u8>,
    /// GH #174 — what a `format: "layout"` render reports on: the `id`s of
    /// the elements to measure. **Layout-only.** Sent with any other format
    /// it is reported as an `option_ignored` diagnostic, not applied.
    layout: Option<LayoutOptionsBody>,
}

/// GH #199: `options.pages`: `"all"`, or a list of 0-based page indices.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum PagesBody {
    /// Explicit 0-based indices.
    Indices(Vec<usize>),
    /// A keyword; only `"all"` is accepted.
    Keyword(String),
}

/// GH #174 — `options.layout`: the elements a layout report measures.
#[derive(Deserialize)]
pub(crate) struct LayoutOptionsBody {
    /// The `id`s to report on, in the order the report lists them. At most
    /// [`otisk::LayoutQuery::MAX_IDS`]; more is a `400`.
    ids: Vec<String>,
}

/// Issue 468 / 469 — output formats `POST /render` can produce, named in the
/// `415` body so a caller learns the accepted set without reading the docs.
const SUPPORTED_FORMATS: &str = "pdf, png, jpeg, layout";

/// Issue 469 — default raster resolution: 96 dpi, so 1 CSS px = 1 device px.
const DEFAULT_DPI: f32 = 96.0;

/// Issue 469 — default JPEG quality. 85 is the usual "visually lossless
/// enough for delivery" point; a social image at 85 is a fraction of the PNG
/// and shows no artefacts at typical viewing size.
const DEFAULT_JPEG_QUALITY: u8 = 85;

/// The two raster encodings `POST /render` can answer with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RasterFormat {
    /// Lossless, alpha-capable. The default choice for artwork.
    Png,
    /// Lossy, no alpha — composited onto white before encoding.
    Jpeg,
}

impl RasterFormat {
    /// The `content-type` this encoding answers with, and the type recorded
    /// on a `store_output` artifact.
    fn content_type(self) -> &'static str {
        match self {
            RasterFormat::Png => "image/png",
            RasterFormat::Jpeg => "image/jpeg",
        }
    }
}

/// What this render is supposed to produce — resolved once, from the request
/// options, before any work happens.
///
/// Modelled as a sum type rather than a set of loose optional fields so the
/// raster-only knobs cannot exist on a PDF render at all: "`dpi` was set but
/// the format is pdf" is unrepresentable past
/// [`RenderOptionsBody::apply`], so nothing downstream can read a value the
/// output does not use. What happens to such a knob is decided once, in
/// [`RenderOptionsBody::resolve_output`], where it becomes a diagnostic
/// (Issue 473) — dropping it *silently* is the failure mode, and the type
/// plus that one decision point is what makes it unreachable.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OutputSpec {
    /// PDF/X-4 — the default, and byte-for-byte the pre-469 path.
    Pdf,
    /// Rasterised pages (Issue 469; several since GH #199).
    Raster {
        /// PNG or JPEG.
        format: RasterFormat,
        /// Which pages, and therefore which answer shape.
        pages: PageSelection,
        /// How big each page comes out.
        size: RasterSize,
        /// JPEG quality `1..=100`; ignored for PNG.
        jpeg_quality: u8,
    },
    /// GH #174 — the layout report (`otisk.layout/1` JSON) for these ids.
    Layout {
        /// The requested element ids.
        ids: std::sync::Arc<[String]>,
        /// The request's input digest, written into the report so it pairs
        /// with a PDF of the same input.
        input_sha256: std::sync::Arc<str>,
    },
}

impl OutputSpec {
    /// The `content-type` the response (or the stored artifact) carries.
    pub(crate) fn content_type(&self) -> &'static str {
        match self {
            OutputSpec::Pdf => "application/pdf",
            OutputSpec::Raster {
                format,
                pages: PageSelection::One(_),
                ..
            } => format.content_type(),
            // GH #199: several pages travel as one zip (or, with
            // `store_output`, as one stored object per page, each carrying
            // its own image type).
            OutputSpec::Raster { .. } => "application/zip",
            OutputSpec::Layout { .. } => "application/json",
        }
    }
}

/// Which pages a raster render paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageSelection {
    /// `options.page` (or nothing): one page, answered as one image.
    One(usize),
    /// `options.pages: "all"`: every page, answered as a zip.
    All,
    /// `options.pages: [..]`: these pages in this order, answered as a zip.
    List(std::sync::Arc<[usize]>),
}

impl PageSelection {
    /// The 0-based indices to paint, checked against the laid-out page
    /// count.
    ///
    /// # Errors
    ///
    /// [`ApiError::PageOutOfRange`] for the first index past the end.
    fn resolve(&self, page_count: usize) -> Result<Vec<usize>, ApiError> {
        let indices: Vec<usize> = match self {
            PageSelection::One(page) => vec![*page],
            PageSelection::All => (0..page_count).collect(),
            PageSelection::List(pages) => pages.to_vec(),
        };
        if let Some(&requested) = indices.iter().find(|&&i| i >= page_count) {
            return Err(ApiError::PageOutOfRange {
                requested,
                pages: page_count,
            });
        }
        Ok(indices)
    }
}

/// How big a rasterised page comes out (GH #199).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum RasterSize {
    /// Pixels per point (`dpi / 72`), the same for every page.
    Scale(f32),
    /// Each page exactly this many pixels wide.
    WidthPx(u32),
    /// Each page exactly this many pixels tall.
    HeightPx(u32),
}

impl RasterSize {
    /// The pixels-per-point for a page of `width_pt × height_pt`.
    fn scale_for(self, (width_pt, height_pt): (f32, f32)) -> f32 {
        match self {
            RasterSize::Scale(scale) => scale,
            RasterSize::WidthPx(px) => px as f32 / width_pt,
            RasterSize::HeightPx(px) => px as f32 / height_pt,
        }
    }
}

/// The ceilings a raster render is held to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RasterLimits {
    /// Per page: `OTISK_MAX_RASTER_PIXELS`.
    pub(crate) max_pixels: u64,
    /// Summed over the selected pages: `OTISK_MAX_RASTER_TOTAL_PIXELS`.
    pub(crate) max_total_pixels: u64,
}

/// Issue 468 / 469 — resolve the requested output format, rejecting an
/// unknown one with `415`.
///
/// Case-insensitive and tolerant of surrounding whitespace, matching how the
/// neighbouring option parsers treat their vocabularies.
fn parse_format(requested: &str) -> Result<RequestedFormat, ApiError> {
    let normalized = requested.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "pdf" => Ok(RequestedFormat::Pdf),
        "png" => Ok(RequestedFormat::Raster(RasterFormat::Png)),
        // `jpg` is what a filename says and therefore what a caller mapping
        // an extension onto this field will send.
        "jpeg" | "jpg" => Ok(RequestedFormat::Raster(RasterFormat::Jpeg)),
        // GH #174 — the layout report.
        "layout" => Ok(RequestedFormat::Layout),
        _ => Err(ApiError::UnsupportedFormat {
            requested: requested.to_owned(),
            supported: SUPPORTED_FORMATS,
            hint: None,
        }),
    }
}

/// What `format` asked for, before the knobs are folded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestedFormat {
    Pdf,
    Raster(RasterFormat),
    Layout,
}

/// `page_size`: a named size string, or a custom `{ w_mm, h_mm }`.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum PageSizeBody {
    /// Named: `"A4"`, `"Letter"`, …
    Named(String),
    /// Custom millimetre dimensions.
    Custom {
        /// Trim-box width in millimetres.
        w_mm: f32,
        /// Trim-box height in millimetres.
        h_mm: f32,
    },
}

/// `margins_mm`: a uniform scalar, or per-side millimetres.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum MarginsBody {
    /// Uniform mm on all four sides.
    Uniform(f32),
    /// Per-side mm.
    PerSide {
        /// Top inset (mm).
        top: f32,
        /// Right inset (mm).
        right: f32,
        /// Bottom inset (mm).
        bottom: f32,
        /// Left inset (mm).
        left: f32,
    },
}

/// mm → pt, the canonical conversion the engine uses everywhere.
fn mm_to_pt(mm: f32) -> f32 {
    mm * 72.0 / 25.4
}

/// The granularity (bytes per permit) of the in-flight render asset-copy
/// budget. Permits are counted in **kibibytes**, not bytes, so a
/// multi-gigabyte budget stays well under [`tokio::sync::Semaphore`]'s `u32`
/// `acquire_many` ceiling: a `u32` of KiB permits spans up to ~4 TiB, whereas a
/// budget counted in raw bytes would overflow `u32` past 4 GiB.
pub(crate) const RENDER_ASSET_BUDGET_UNIT: u64 = 1024;

/// Convert a byte count into whole budget permits (KiB, rounded **up**). The
/// round-up guarantees any non-empty asset set costs at least one permit and a
/// job never under-reserves, and — used identically for both a job's need and
/// the budget's capacity — keeps the deterministic over-budget check
/// ([`prepare_render`]) exactly consistent with the semaphore's capacity
/// ([`AppState::new`](crate::AppState::new)).
#[must_use]
pub(crate) fn asset_budget_permits(bytes: u64) -> u64 {
    bytes.div_ceil(RENDER_ASSET_BUDGET_UNIT)
}

/// Reserve `total_bytes` of the shared in-flight asset-copy budget, returning
/// the permit to hold until the asset copies are freed (dropped after the
/// render). Waits — exactly like the count semaphore — when the *remaining*
/// budget is insufficient, providing backpressure; a job whose bytes exceed the
/// *whole* budget was already rejected by [`prepare_render`] with a `413`, so
/// this can never block forever. A zero-byte job (no assets) reserves zero
/// permits and returns immediately.
///
/// # Errors
/// [`ApiError::Internal`] if the budget semaphore was closed (only at shutdown).
pub(crate) async fn acquire_asset_budget(
    budget: &Arc<Semaphore>,
    total_bytes: u64,
) -> Result<OwnedSemaphorePermit, ApiError> {
    // `prepare_render` guarantees `permits <= capacity <= u32::MAX`, so the
    // saturating cast is unreachable in practice; it only avoids a panic on a
    // pathological (multi-terabyte) asset set that the `413` already rejected.
    let permits = u32::try_from(asset_budget_permits(total_bytes)).unwrap_or(u32::MAX);
    budget
        .clone()
        .acquire_many_owned(permits)
        .await
        .map_err(|_| ApiError::Internal {
            message: "render asset-budget semaphore closed".to_owned(),
        })
}

impl RenderOptionsBody {
    /// Fold the validated options onto an [`otisk::EngineBuilder`]. Returns a
    /// `400` [`ApiError`] for any unrecognised enum string so a typo'd
    /// `color_profile` / `orientation` / `preflight` is a clear client error
    /// rather than a silent default.
    ///
    /// Also returns the request-level diagnostics
    /// [`resolve_output`](Self::resolve_output) raised — the options this
    /// output cannot use (Issue 473). They are produced here, during
    /// validation, precisely so the sync route and the async submit report
    /// the identical list for the identical body, the same parity property
    /// [`OutputSpec`] itself has.
    fn apply(
        self,
        mut builder: otisk::EngineBuilder,
        input_sha256: &str,
    ) -> Result<(otisk::EngineBuilder, OutputSpec, Vec<RenderDiagnostic>), ApiError> {
        // Issue 468/469 — resolved FIRST, and inside `apply` rather than in
        // the sync handler, because the async submit route runs this same
        // function: a format the target route cannot produce must be refused
        // at submit time, not become a job that fails later (or worse,
        // succeeds with the wrong media type).
        let (output, diagnostics) = self.resolve_output(input_sha256)?;
        if let Some(ps) = self.page_size {
            let size = match ps {
                PageSizeBody::Named(name) => parse_page_size(&name)?,
                PageSizeBody::Custom { w_mm, h_mm } => {
                    PageSize::custom(mm_to_pt(w_mm), mm_to_pt(h_mm))
                }
            };
            builder = builder.with_page_size(size);
        }
        if let Some(o) = self.orientation {
            builder = builder.with_page_orientation(parse_orientation(&o)?);
        }
        if let Some(m) = self.margins_mm {
            let margins = match m {
                MarginsBody::Uniform(v) => Margins::uniform(mm_to_pt(v)),
                MarginsBody::PerSide {
                    top,
                    right,
                    bottom,
                    left,
                } => Margins::new(
                    mm_to_pt(top),
                    mm_to_pt(right),
                    mm_to_pt(bottom),
                    mm_to_pt(left),
                ),
            };
            builder = builder.with_margins(margins);
        }
        if let Some(loc) = self.locale {
            builder = builder.with_locale(&loc);
        }
        if let Some(cp) = self.color_profile {
            builder = builder.with_color_profile(parse_color_profile(&cp)?);
        }
        if let Some(pf) = self.preflight {
            builder = builder.with_preflight(parse_preflight(&pf)?);
        }
        Ok((builder, output, diagnostics))
    }

    /// Issue 469 / 473 — fold `format` / `page` / `dpi` / `jpeg_quality`
    /// into one [`OutputSpec`], plus the diagnostics for any of them that
    /// this output cannot use.
    ///
    /// ## Why some of these refuse and some of them warn (Issue 473)
    ///
    /// Issue 468's rule — *an option that is accepted and then discarded is
    /// worse than an error* — is right, and this function still enforces it
    /// where it bites. Issue 469 applied it to two cases that are not alike,
    /// and Issue 473 separates them by what ignoring the field actually
    /// costs the caller:
    ///
    /// | Ignored field | The output the caller gets | Harm |
    /// |---|---|---|
    /// | `format` | a **PDF** when they asked for a PNG | real — PDF bytes land at a `.png` key under a `200`, undetectable short of sniffing magic bytes |
    /// | `dpi` / `page` / `jpeg_quality` on a PDF | **exactly correct** — a PDF is vector, there is no raster to scale or page to pick | none downstream; the caller merely believes a knob applied |
    ///
    /// So `format` stays a hard `415` and the raster-only knobs became
    /// [`DiagnosticCode::OptionIgnored`](crate::diagnostics::DiagnosticCode::OptionIgnored)
    /// warnings on an otherwise byte-identical render. The check sat in the
    /// `format`-is-`None` arm, so it also fired for callers who never sent
    /// `format` at all — every caller sending `dpi`, not just those varying
    /// the format — turning a harmless no-op into a total render failure and
    /// buying no output correctness for it.
    ///
    /// ## What is *not* validated
    ///
    /// A field being ignored is **not** range-checked. A `dpi` of `-5` on a
    /// PDF render warns and renders; `jpeg_quality: 900` on a PNG does the
    /// same. Validating a value you have already decided to discard is the
    /// worst of both answers — it refuses a request whose output would have
    /// been correct, for a field that could not have changed it. On the
    /// raster path, where the values are actually used, both checks stay
    /// exactly as strict as Issue 469 made them — and now carry their own
    /// error codes ([`ApiError::JpegQualityOutOfRange`],
    /// [`ApiError::InvalidDpi`]) instead of the generic `bad_request`.
    fn resolve_output(
        &self,
        input_sha256: &str,
    ) -> Result<(OutputSpec, Vec<RenderDiagnostic>), ApiError> {
        let requested = match &self.format {
            Some(f) => parse_format(f)?,
            None => RequestedFormat::Pdf,
        };
        let mut diagnostics = Vec::new();
        // GH #174 — `layout` only means something to a layout report; on
        // any other format it is told, not refused, like the raster knobs.
        if requested != RequestedFormat::Layout && self.layout.is_some() {
            diagnostics.push(RenderDiagnostic::OptionIgnored {
                field: "layout",
                reason: IgnoredReason::LayoutOnly,
            });
        }
        if requested == RequestedFormat::Layout {
            // The raster knobs mean nothing to a report either.
            for (name, present) in self.raster_knobs() {
                if present {
                    diagnostics.push(RenderDiagnostic::OptionIgnored {
                        field: name,
                        reason: IgnoredReason::RasterOnly,
                    });
                }
            }
            // A report needs to know what to measure, and is bounded before
            // anything renders.
            let Some(layout) = &self.layout else {
                return Err(ApiError::BadRequest {
                    reason: "format \"layout\" needs options.layout.ids: the ids of the \
                             elements to report on"
                        .to_owned(),
                });
            };
            if layout.ids.len() > otisk::LayoutQuery::MAX_IDS {
                return Err(ApiError::BadRequest {
                    reason: format!(
                        "options.layout.ids names {} ids; at most {} are allowed",
                        layout.ids.len(),
                        otisk::LayoutQuery::MAX_IDS
                    ),
                });
            }
            return Ok((
                OutputSpec::Layout {
                    ids: layout.ids.clone().into(),
                    input_sha256: input_sha256.into(),
                },
                diagnostics,
            ));
        }
        let RequestedFormat::Raster(format) = requested else {
            // PDF. Every raster knob is meaningless here — the output is
            // correct regardless, so the caller is told rather than refused.
            for (name, present) in self.raster_knobs() {
                if present {
                    diagnostics.push(RenderDiagnostic::OptionIgnored {
                        field: name,
                        reason: IgnoredReason::RasterOnly,
                    });
                }
            }
            return Ok((OutputSpec::Pdf, diagnostics));
        };

        // PNG is lossless, so there is no quality to set — the encoder never
        // reads the value. Same shape as the PDF arm: warn, do not refuse,
        // and do not range-check what is not used.
        let jpeg_quality = if format == RasterFormat::Png {
            if self.jpeg_quality.is_some() {
                diagnostics.push(RenderDiagnostic::OptionIgnored {
                    field: "jpeg_quality",
                    reason: IgnoredReason::JpegOnly,
                });
            }
            DEFAULT_JPEG_QUALITY
        } else {
            match self.jpeg_quality {
                Some(q) if (1..=100).contains(&q) => q,
                // The value IS used here, so an out-of-range one is a real
                // refusal — under its own code since Issue 473.
                Some(q) => return Err(ApiError::JpegQualityOutOfRange { quality: q }),
                None => DEFAULT_JPEG_QUALITY,
            }
        };

        let size = self.resolve_size()?;
        let pages = self.resolve_pages()?;

        Ok((
            OutputSpec::Raster {
                format,
                pages,
                size,
                jpeg_quality,
            },
            diagnostics,
        ))
    }

    /// The raster-only knobs, by name, and whether each was sent: what a
    /// non-raster render reports as `option_ignored`.
    fn raster_knobs(&self) -> [(&'static str, bool); 6] {
        [
            ("page", self.page.is_some()),
            ("pages", self.pages.is_some()),
            ("dpi", self.dpi.is_some()),
            ("width_px", self.width_px.is_some()),
            ("height_px", self.height_px.is_some()),
            ("jpeg_quality", self.jpeg_quality.is_some()),
        ]
    }

    /// GH #199: `dpi` / `width_px` / `height_px` into one [`RasterSize`].
    fn resolve_size(&self) -> Result<RasterSize, ApiError> {
        match (self.dpi, self.width_px, self.height_px) {
            (dpi, None, None) => {
                let dpi = dpi.unwrap_or(DEFAULT_DPI);
                // A non-finite or non-positive dpi is refused here rather
                // than normalised: the rasteriser silently substitutes 1.0
                // for a bad scale, which would answer a nonsense request with
                // a plausible image at an unrequested resolution. The upper
                // bound is the pixel ceiling, enforced against the real page
                // size once layout is known: a dpi limit alone cannot bound
                // a buffer whose other factor is the page.
                if !dpi.is_finite() || dpi <= 0.0 {
                    return Err(ApiError::InvalidDpi { dpi });
                }
                Ok(RasterSize::Scale(dpi / 72.0))
            }
            (None, Some(px), None) | (None, None, Some(px)) => {
                // Zero is refused for the reason a bad dpi is: the
                // rasteriser would quietly paint something else. The upper
                // bound is the per-axis cap; past it the page could never be
                // painted, so say so now rather than after the layout.
                let max = otisk::page::raster::MAX_RASTER_DIM;
                if px == 0 || px > max {
                    let field = if self.width_px.is_some() {
                        "width_px"
                    } else {
                        "height_px"
                    };
                    return Err(ApiError::BadRequest {
                        reason: format!("{field} {px} is invalid; expected 1..={max}"),
                    });
                }
                Ok(if self.width_px.is_some() {
                    RasterSize::WidthPx(px)
                } else {
                    RasterSize::HeightPx(px)
                })
            }
            _ => Err(ApiError::BadRequest {
                reason: "send at most one of dpi, width_px and height_px: each sets the \
                         raster size on its own"
                    .to_owned(),
            }),
        }
    }

    /// GH #199: `page` / `pages` into one [`PageSelection`].
    fn resolve_pages(&self) -> Result<PageSelection, ApiError> {
        let pages = match (&self.page, &self.pages) {
            (Some(_), Some(_)) => {
                return Err(ApiError::BadRequest {
                    reason: "send page or pages, not both: page answers with one image, \
                             pages with a zip of images"
                        .to_owned(),
                });
            }
            (page, None) => return Ok(PageSelection::One(page.unwrap_or(0))),
            (None, Some(pages)) => pages,
        };
        match pages {
            PagesBody::Keyword(word) if word.trim().eq_ignore_ascii_case("all") => {
                Ok(PageSelection::All)
            }
            PagesBody::Keyword(word) => Err(ApiError::BadRequest {
                reason: format!(
                    "pages {word:?} is not understood; send \"all\" or a list of 0-based \
                     page indices"
                ),
            }),
            PagesBody::Indices(list) if list.is_empty() => Err(ApiError::BadRequest {
                reason: "pages is an empty list; name at least one 0-based page index, or \
                         send \"all\""
                    .to_owned(),
            }),
            PagesBody::Indices(list) => {
                let mut seen = std::collections::BTreeSet::new();
                if let Some(dup) = list.iter().find(|&&i| !seen.insert(i)) {
                    return Err(ApiError::BadRequest {
                        reason: format!("pages names page {dup} twice; each page can appear once"),
                    });
                }
                Ok(PageSelection::List(list.as_slice().into()))
            }
        }
    }
}

// The string→enum vocabulary below no longer lives here: each accepted-
// spellings table is owned by the enum in its home crate
// (`PageSize::parse_lenient` / `Orientation::parse_lenient` in `otisk-geom`,
// `ColorProfile::parse_lenient` / `PreflightLevel::parse_lenient` in
// `otisk-options`). The wasm-bindgen preview surface (`otisk-wasm`) calls
// the same `ColorProfile::parse_lenient`, so preview and final render share
// one vocabulary by construction (review consolidation). These wrappers keep
// the server's own error contract: a `None` becomes a `400` naming the
// offending input and the valid names, taken from each enum's `NAMES`.

/// `"a", "b", "c"`: the accepted names, quoted, for a `400` reason.
fn quoted(names: &[&str]) -> String {
    names
        .iter()
        .map(|n| format!("{n:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parse a named page size, mapping an unknown name to the server's `400`.
/// Case-insensitive so `"a4"` and `"A4"` both work (see
/// [`PageSize::parse_lenient`]).
fn parse_page_size(name: &str) -> Result<PageSize, ApiError> {
    PageSize::parse_lenient(name).ok_or_else(|| {
        // Echo the ASCII-lowercased input, byte-identical to the pre-
        // consolidation match arm (which bound `other` to the lowercased
        // string it matched on).
        let shown = name.to_ascii_lowercase();
        let names = PageSize::NAMES.join(", ");
        ApiError::BadRequest {
            reason: format!(
                "unknown page_size {shown:?}; named sizes: {names}, or {{ w_mm, h_mm }}"
            ),
        }
    })
}

/// Parse the orientation string, mapping an unknown name to the server's
/// `400` (see [`Orientation::parse_lenient`]).
fn parse_orientation(s: &str) -> Result<Orientation, ApiError> {
    Orientation::parse_lenient(s).ok_or_else(|| {
        // Echo the ASCII-lowercased input, byte-identical to the pre-
        // consolidation match arm.
        let shown = s.to_ascii_lowercase();
        let names = quoted(Orientation::NAMES);
        ApiError::BadRequest {
            reason: format!("unknown orientation {shown:?}; accepted: {names}"),
        }
    })
}

/// Parse the colour-profile / output-intent string, mapping an unknown name
/// to the server's `400`. The accepted spellings (`srgb`, `fogra39`,
/// `swop_v2`/`swop-v2`/`swopv2`; case-insensitive) are owned by
/// [`ColorProfile::parse_lenient`] — the very same parser the WASM preview
/// surface uses, so the frontend has one vocabulary for preview and final
/// render.
fn parse_color_profile(s: &str) -> Result<ColorProfile, ApiError> {
    ColorProfile::parse_lenient(s).ok_or_else(|| {
        let names = quoted(ColorProfile::NAMES);
        ApiError::BadRequest {
            reason: format!("unknown color_profile {s:?}; accepted: {names}"),
        }
    })
}

/// Parse the preflight-level string, mapping an unknown name to the server's
/// `400` (see [`PreflightLevel::parse_lenient`]).
fn parse_preflight(s: &str) -> Result<PreflightLevel, ApiError> {
    PreflightLevel::parse_lenient(s).ok_or_else(|| {
        // Echo the ASCII-lowercased input, byte-identical to the pre-
        // consolidation match arm.
        let shown = s.to_ascii_lowercase();
        let names = quoted(PreflightLevel::NAMES);
        ApiError::BadRequest {
            reason: format!("unknown preflight {shown:?}; accepted: {names}"),
        }
    })
}

/// Validate the `assets` map, parsing each hash string into a [`Sha256Hex`].
///
/// A malformed hash value is a `400` (the client wrote a bad content address).
fn parse_asset_map(raw: HashMap<String, String>) -> Result<HashMap<String, StoreKey>, ApiError> {
    let mut out = HashMap::with_capacity(raw.len());
    for (url, hash) in raw {
        let parsed = Sha256Hex::parse(&hash).ok_or_else(|| ApiError::BadRequest {
            reason: format!("asset {url:?} has invalid hash {hash:?}: expected 64 lowercase hex"),
        })?;
        out.insert(url, StoreKey::shared(parsed));
    }
    Ok(out)
}

/// A **validated but not yet materialised** render, shared between the sync
/// route and the async job worker ([`crate::jobs`](crate::jobs), Issue 437).
///
/// Deliberately lightweight: it carries the referenced asset *hashes*, the
/// [`PinGuard`](crate::store::PinGuard) keeping them safe from eviction, the
/// `(html, css)` sources, and the options-configured [`otisk::EngineBuilder`]
/// — but **no asset bytes**. The bytes are copied out of the store only in
/// [`materialize_render`], which both callers run *under a render permit and a
/// byte-budget reservation* (of [`total_asset_bytes`](Self::total_asset_bytes)):
/// that is what keeps a burst of requests (or a deep async job queue, which
/// holds one of these per queued job) from stacking hundreds of MB of asset
/// copies in RAM. The count permit bounds how many renders copy at once; the
/// byte reservation bounds how many asset-copy bytes are resident at once (the
/// count bound alone would not — N renders each copying a huge set still sum
/// unboundedly). The pin guarantees the store still has the assets when
/// materialisation finally runs.
///
/// Both paths then run the identical `builder…build()?.render(html, css)`
/// sequence — that is what makes the async result byte-identical to the sync
/// route. The async path holds the pin for the **job's** lifetime (it moves
/// into the job at submit) rather than the request's.
pub(crate) struct PreparedRender {
    /// The options-configured builder (validation already done); the resolver
    /// is attached in [`materialize_render`].
    builder: otisk::EngineBuilder,
    /// The validated `{url → key}` asset references (no bytes).
    assets: HashMap<String, StoreKey>,
    /// Total byte size of the referenced asset set (summed from the store's
    /// size probe during validation). This is the amount [`materialize_render`]
    /// will copy into the resolver, so it is the amount reserved from the
    /// in-flight asset-copy budget before that copy runs. Carried here so the
    /// async job worker reserves the identical budget the sync route does.
    total_asset_bytes: u64,
    /// The wall-clock budget this render gets: the server's
    /// `OTISK_RENDER_TIMEOUT_MS`. Carried on the prepared render so the sync
    /// route and the async worker enforce the same number — the parity
    /// invariant that keeps `POST /render` and `POST /render/jobs`
    /// interchangeable.
    effective_timeout_ms: u64,
    /// Issue 469 — what this render must produce (PDF, or one rasterised
    /// page at a given index / scale). Resolved during option validation so
    /// both routes see the identical answer.
    output: OutputSpec,
    /// Issue 473 — the request-level diagnostics option validation raised:
    /// options this output cannot use. Resolved alongside
    /// [`output`](Self::output), and for the same reason — the sync route
    /// and the async worker must report the identical list, so it is
    /// computed once, here, rather than twice.
    option_diagnostics: Vec<RenderDiagnostic>,
    /// GH #174 — the digest of everything in the request that shapes the
    /// document (see [`input_digest`]), stamped on the response so a PDF and
    /// a layout report of the same input can be paired.
    input_sha256: String,
    /// Holds the asset pins for as long as the caller keeps it alive.
    pin: crate::store::PinGuard,
    /// The HTML source.
    html: String,
    /// The CSS source.
    css: String,
}

impl PreparedRender {
    /// What this render must produce (Issue 469).
    #[must_use]
    pub(crate) fn output(&self) -> OutputSpec {
        self.output.clone()
    }

    /// The request's input digest (GH #174).
    #[must_use]
    pub(crate) fn input_sha256(&self) -> &str {
        &self.input_sha256
    }

    /// The request-level diagnostics validation raised (Issue 473) — the
    /// options this output cannot use.
    ///
    /// Returned by value because both callers read it *before*
    /// [`materialize_render`] consumes the prepared work (exactly as they
    /// already do for [`output`](Self::output)); the vector holds at most
    /// three `Copy` entries, so the clone is free in every sense that
    /// matters.
    #[must_use]
    pub(crate) fn option_diagnostics(&self) -> Vec<RenderDiagnostic> {
        self.option_diagnostics.clone()
    }

    /// The total referenced-asset byte size — the amount the caller must
    /// reserve from the shared asset-copy budget before [`materialize_render`].
    #[must_use]
    pub(crate) fn total_asset_bytes(&self) -> u64 {
        self.total_asset_bytes
    }

    /// The wall-clock budget for this render.
    #[must_use]
    pub(crate) fn effective_timeout_ms(&self) -> u64 {
        self.effective_timeout_ms
    }
}

/// A materialised render, ready for `spawn_blocking`: the built [`Engine`]
/// (resolver populated — the asset bytes now live in it), the pin, and the
/// sources. Produced by [`materialize_render`] under a render permit.
pub(crate) struct ReadyRender {
    /// The configured engine, ready to `.render(html, css)`.
    pub(crate) engine: Engine,
    /// Holds the asset pins for as long as the caller keeps it alive.
    pub(crate) pin: crate::store::PinGuard,
    /// The HTML source.
    pub(crate) html: String,
    /// The CSS source.
    pub(crate) css: String,
}

/// Steps (2)–(3) of the render flow, shared between the sync route and the
/// async job submit: pre-validate referenced assets, pin them, and validate
/// the request options onto an [`otisk::EngineBuilder`]. Cheap — no asset
/// bytes are copied here (that is [`materialize_render`], run under a render
/// permit). The returned [`PreparedRender`] carries the pin so the caller
/// decides its lifetime (the request's, for sync; the job's, for async).
///
/// The builder's [`otisk::ResourceLimits::max_render_seconds`] is aligned to
/// `OTISK_RENDER_TIMEOUT_MS` (rounded up to whole seconds): the HTTP timeout
/// only detaches the response — it cannot cancel a synchronous render — so
/// the engine's own wall-clock limit is the mechanism that actually stops a
/// runaway render and frees its semaphore permit. Leaving it at the engine
/// default would let a zombie render outlive the HTTP timeout arbitrarily
/// (or, with a raised `OTISK_RENDER_TIMEOUT_MS`, kill legitimate renders
/// early).
///
/// # Errors
///
/// - [`ApiError::MissingAssets`] — a referenced hash is not in the store.
/// - [`ApiError::StoreUnavailable`] — the store backend errored while probing
///   an asset's size (a genuine outage, mapped to `503` rather than a spurious
///   `422` missing-asset).
/// - [`ApiError::RenderAssetsTooLarge`] — the referenced asset set is larger
///   than the entire in-flight asset-copy budget, so it could never be admitted.
/// - [`ApiError::BadRequest`] — a malformed asset hash or an unrecognised
///   option enum value.
pub(crate) async fn prepare_render(
    state: &AppState,
    req: RenderRequest,
) -> Result<PreparedRender, ApiError> {
    // GH #174 — digested before anything consumes the request.
    let input_sha256 = input_digest(&req, &state.fonts_fingerprint);
    let assets = parse_asset_map(req.assets)?;

    // (2) Pre-validate + size: every referenced hash must be in the store, and
    // we total the referenced-asset bytes in the same pass via the store's
    // cheap `size` probe (an O(1) peek / `stat` / `HEAD` — no payload copied).
    // The total is what the render will copy into its resolver, so it is what
    // admission reserves from the shared byte budget *before* the copy. `size`
    // is async (the store may be a network object store) and fallible, so a
    // genuine backend outage surfaces as `503` (never a false `422`); listing
    // all missing hashes lets the client PUT them in one round-trip and retry.
    let mut missing = Vec::new();
    let mut total_asset_bytes: u64 = 0;
    for (url, key) in &assets {
        match state.store.size(key).await? {
            Some(len) => total_asset_bytes = total_asset_bytes.saturating_add(len),
            None => missing.push(crate::resolver::MissingAsset {
                url: url.clone(),
                hash: key.hash().clone(),
            }),
        }
    }
    if !missing.is_empty() {
        return Err(ApiError::MissingAssets(missing));
    }

    // Deterministic over-budget rejection: an asset set larger than the WHOLE
    // in-flight budget can never be admitted, so fail it now with a clear `413`
    // rather than let it block forever on a reservation it could never satisfy.
    // The permit arithmetic matches the semaphore's capacity exactly (both go
    // through `asset_budget_permits`), so the boundary is consistent.
    let budget_bytes = state.config.max_render_asset_bytes;
    if asset_budget_permits(total_asset_bytes) > asset_budget_permits(budget_bytes) {
        return Err(ApiError::RenderAssetsTooLarge {
            total_bytes: total_asset_bytes,
            budget_bytes,
        });
    }

    // (3) Pin the referenced hashes. For the sync route the guard is moved into
    // the blocking closure (held for the render); for the async job it moves
    // into the job (held from submit until the render completes).
    let keys: Vec<StoreKey> = assets.values().cloned().collect();
    let pin = state.store.pin(&keys);

    let effective_timeout_ms = state.config.render_timeout_ms;

    // Align the engine's own wall-clock backstop with the HTTP timeout (see
    // the doc comment above). Applied before the request options so a future
    // options-level limits surface would win.
    let mut limits = otisk::ResourceLimits::default();
    let timeout_secs = effective_timeout_ms.div_ceil(1000).max(1);
    limits.max_render_seconds = u32::try_from(timeout_secs).unwrap_or(u32::MAX);
    // The page ceiling, pushed down into the engine as `ceiling + 1`.
    //
    // Two things happen at once. The engine stops laying out past that bound
    // (it truncates rather than erroring), so an over-ceiling document costs us
    // ONE page of wasted work instead of the whole 5000-page run — the ceiling
    // is a real protection, not just a bill. And `ceiling + 1` (never
    // `ceiling`) is what makes the refusal *detectable*: a document that fits
    // renders to ≤ ceiling pages, one that doesn't renders to exactly
    // ceiling + 1, so counting the pages of the emitted PDF distinguishes them
    // without depending on a truncation diagnostic (`OverflowTruncated` also
    // fires for ordinary intra-page overflow, so it cannot carry this signal).
    //
    // Issue 462 made this unconditional: before it, the detection page was
    // only added when a tenant quota was configured, so the common case
    // answered `200` with a silently truncated PDF.
    limits.max_pages = state.config.max_pages.saturating_add(1);
    // Issue 464 — provision the operator-configured fonts
    // (`OTISK_FONT_DIR`), read once at startup into `AppState::fonts` and
    // shared by `Arc` here, so the hot path neither walks the directory
    // nor re-parses a face. Without this the only way to get a face into
    // a server render is to inline an `@font-face` rule carrying base64
    // bytes into every request body.
    let builder = Engine::builder()
        .with_resource_limits(limits)
        .with_registered_fonts(state.fonts.iter().cloned());

    // Validate + apply the request options now, so a typo'd option fails the
    // sync route — and the async submit — with a synchronous `400`.
    let (builder, output, option_diagnostics) = req.options.apply(builder, &input_sha256)?;

    Ok(PreparedRender {
        builder,
        assets,
        total_asset_bytes,
        effective_timeout_ms,
        output,
        option_diagnostics,
        input_sha256,
        pin,
        html: req.html,
        css: req.css,
    })
}

/// GH #174 — the digest that pairs a PDF with a layout report of the same
/// input: SHA-256 over the HTML, the CSS, the asset map (sorted), the
/// options that shape the document and the fingerprint of the fonts this
/// server registers (`OTISK_FONT_DIR`, see [`AppState::fonts_fingerprint`]),
/// which shape it too. The options that only choose the output
/// (`format`, `page`, `pages`, `dpi`, `width_px`, `height_px`,
/// `jpeg_quality`, `layout`) and the delivery
/// fields (`store_output`, `callback_url`) are left out, so a PDF request
/// and a layout request that differ only in those get the same digest.
///
/// Each part is length-prefixed, so no two different inputs share a byte
/// stream. The options are hashed as a JSON object with sorted keys; the
/// asset map's values are content hashes, so the digest covers asset bytes
/// too.
pub(crate) fn input_digest(req: &RenderRequest, fonts_fingerprint: &str) -> String {
    use sha2::{Digest, Sha256};
    let o = &req.options;
    let options = serde_json::to_string(&serde_json::json!({
        "page_size": o.page_size,
        "orientation": o.orientation,
        "margins_mm": o.margins_mm,
        "locale": o.locale,
        "color_profile": o.color_profile,
        "preflight": o.preflight,
    }))
    .unwrap_or_default();
    let assets: std::collections::BTreeMap<&String, &String> = req.assets.iter().collect();
    let assets = serde_json::to_string(&assets).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(b"otisk-input/1");
    for part in [
        req.html.as_str(),
        req.css.as_str(),
        &assets,
        &options,
        fonts_fingerprint,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Enforce the `OTISK_MAX_PAGES` ceiling on a finished render — a hard `403`
/// (Issue 462).
///
/// Shared by the sync route and the async worker so both refuse identically.
/// A `None` page count (the PDF carried no readable page tree) is **not** a
/// refusal: a ceiling must never turn an unreadable-but-successful render into
/// an error. See [`crate::pages::pdf_page_count`].
///
/// Issue 487 removed the second, tenant-scoped ceiling this used to choose
/// between; `OTISK_MAX_PAGES` is now the only knob, so the refusal is always
/// `page_limit_exceeded`.
///
/// # Errors
///
/// [`ApiError::PageLimitExceeded`] when the document produced more pages than
/// the ceiling allows.
pub(crate) fn enforce_page_ceiling(limit: u32, pdf: &[u8]) -> Result<(), ApiError> {
    let Some(pages) = crate::pages::pdf_page_count(pdf) else {
        tracing::warn!(
            limit,
            "could not read a page count off the rendered PDF; the page ceiling is not \
             enforced for this render"
        );
        return Ok(());
    };
    if pages > limit {
        return Err(ApiError::PageLimitExceeded { pages, limit });
    }
    Ok(())
}

/// Admit one render into the blocking pool, waiting as long as necessary.
///
/// # Errors
///
/// [`ApiError::Internal`] if the semaphore has been closed, which only happens
/// at shutdown.
pub(crate) async fn acquire_render_permit(
    global: &Arc<Semaphore>,
) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    Arc::clone(global)
        .acquire_owned()
        .await
        .map_err(|_| ApiError::Internal {
            message: "render concurrency semaphore closed".to_owned(),
        })
}

/// A wall-clock timeout: the server's `OTISK_RENDER_TIMEOUT_MS` ran out.
pub(crate) fn timeout_error(server_timeout_ms: u64) -> ApiError {
    ApiError::RenderTimeout {
        timeout_ms: server_timeout_ms,
    }
}

/// Step (4): copy the pinned assets out of the store into the engine's
/// [`otisk::InMemoryResolver`] and build the [`Engine`]. This is the memory-
/// heavy step (a private copy of every referenced asset), so **both** callers
/// run it only after acquiring a render permit *and* reserving the job's
/// [`total_asset_bytes`](PreparedRender::total_asset_bytes) from the shared
/// in-flight asset-copy budget. The count permit bounds render concurrency; the
/// byte reservation is what actually bounds peak asset-copy memory — the count
/// bound alone does not (it caps renders, not the bytes each one copies).
///
/// # Errors
///
/// - [`ApiError::MissingAssets`] — an asset vanished between validation and
///   materialisation. The pin makes this unreachable for cache eviction; it
///   remains reachable only through genuine backing-store loss.
/// - [`ApiError::Engine`] — the builder rejected the configuration.
pub(crate) async fn materialize_render(
    store: &dyn AssetStore,
    prepared: PreparedRender,
) -> Result<ReadyRender, ApiError> {
    let PreparedRender {
        builder,
        assets,
        total_asset_bytes: _,
        // The wall-clock budget is read off the prepared work by the caller
        // *before* materialisation (both paths do), so it is deliberately
        // dropped here rather than threaded through `ReadyRender`.
        effective_timeout_ms: _,
        output: _,
        // Read off the prepared work by the caller before materialisation
        // (both paths do), for the same reason `output` is.
        option_diagnostics: _,
        // Read off by the sync handler before the render, for the headers.
        input_sha256: _,
        pin,
        html,
        css,
    } = prepared;
    let resolver = build_resolver(store, &assets)
        .await
        .map_err(ApiError::MissingAssets)?;
    let engine = builder
        .with_asset_resolver(Box::new(resolver))
        .build()
        .map_err(|e| engine_error(&e))?;
    Ok(ReadyRender {
        engine,
        pin,
        html,
        css,
    })
}

/// `POST /render`. See the module docs for the flow.
///
pub async fn render(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<RenderRequest>,
) -> Result<Response, ApiError> {
    // `callback_url` is an async-job concept (Issue 443). On the sync route the
    // caller already has the response in hand, so a webhook is meaningless —
    // and silently ignoring the field would leave an integrator waiting for a
    // notification that is never coming. Say so instead.
    if req.callback_url.is_some() {
        return Err(ApiError::CallbackUrlRejected {
            reason: "callback_url is only supported on POST /render/jobs; the synchronous \
                     POST /render returns the PDF in the response itself"
                .to_owned(),
        });
    }
    // Issue 466 — read before `req` is consumed by `prepare_render`.
    let store_output = req.store_output;
    // (2)–(3) Validate + pin — cheap, no asset bytes — shared with the async
    // path.
    //
    // A failure *here* is pre-render: request validation refused before the
    // engine ran, so there is nothing for the engine to have reported and the
    // option diagnostics do not exist yet (the list is built by the very
    // validation that failed). Such a refusal therefore carries no
    // diagnostics header — see `docs/http-api.md`, *Diagnostics on a failed
    // render*.
    let prepared = prepare_render(&state, req).await?;
    // Issue 475 — read before `prepared` is moved into the render. These are
    // the request-level entries, and they are known from here on regardless
    // of whether the render produces a value: every refusal below carries
    // them.
    let request_diagnostics = prepared.option_diagnostics();
    let input_sha256 = prepared.input_sha256().to_owned();
    match render_prepared(&state, prepared, store_output, request_diagnostics.clone()).await {
        // (6) The success shapes: `200` with the media type the request asked
        // for — `application/pdf` by default, `image/png` / `image/jpeg` for a
        // raster (Issue 469) — or the `StoredArtifact` JSON (Issue 466). Both
        // are built here, in the handler, so the one status this route can
        // succeed with is named where a reader (and
        // `tests/http_surface.rs`) can see it.
        Ok(RenderAnswer { body, diagnostics }) => {
            let mut response = match body {
                ResponseBody::Inline {
                    bytes,
                    content_type,
                } => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, content_type)],
                    bytes,
                )
                    .into_response(),
                ResponseBody::Stored(artifact) => {
                    (StatusCode::OK, axum::Json(artifact)).into_response()
                }
                ResponseBody::StoredPages(pages) => {
                    (StatusCode::OK, axum::Json(pages)).into_response()
                }
            };
            // Issue 473 — the inline response is opaque bytes, so the header
            // is the ONLY place a diagnostic can go without restructuring it
            // into a JSON envelope and breaking every current caller. The
            // `StoredArtifact` body is deliberately left alone for the same
            // reason: one carrier for every shape is the whole point, and a
            // body field would exist on exactly one of them.
            crate::diagnostics::stamp(&mut response, &diagnostics);
            stamp_input(&mut response, &input_sha256);
            Ok(response)
        }
        Err(RenderFailure { error, diagnostics }) => {
            // The request-level entries first, then the engine's — the
            // identical order the success path uses, because this is the
            // identical channel and a client must not be able to tell which
            // path built the list.
            let mut all = request_diagnostics;
            all.extend(diagnostics);
            Ok(crate::diagnostics::error_response(error, &all))
        }
    }
}

/// GH #174 — `x-otisk-input-sha256` and `x-otisk-engine-build` on a
/// successful render: with them a caller pairs a PDF with the layout report
/// of the same input (the report carries the same digest in its body).
pub(crate) fn stamp_input(response: &mut axum::response::Response, input_sha256: &str) {
    let headers = response.headers_mut();
    if let Ok(value) = header::HeaderValue::from_str(input_sha256) {
        headers.insert("x-otisk-input-sha256", value);
    }
    if let Ok(value) = header::HeaderValue::from_str(otisk::ENGINE_BUILD) {
        headers.insert("x-otisk-engine-build", value);
    }
}

/// What a successful render answers with, before it becomes a [`Response`].
///
/// Kept as data rather than a built response so [`render`] — the handler —
/// stays the single place that names this route's success status and stamps
/// the diagnostics channel, for both shapes.
struct RenderAnswer {
    /// The body to send.
    body: ResponseBody,
    /// The full diagnostics list: request-level entries then the engine's.
    diagnostics: Vec<RenderDiagnostic>,
}

/// The two success shapes of `POST /render`.
enum ResponseBody {
    /// The artifact itself, under the media type it was produced as.
    Inline {
        /// The finished artifact.
        bytes: Vec<u8>,
        /// `application/pdf`, `image/png` or `image/jpeg`.
        content_type: &'static str,
    },
    /// Issue 466 — the artifact went to the store; this names it.
    Stored(StoredArtifact),
    /// GH #199: a multi-page raster went to the store, one object per page.
    StoredPages(StoredPages),
}

/// The render itself, once the request has been validated and its assets
/// pinned: admit, materialise, render, and answer.
///
/// Split out of [`render`] by Issue 475 so every refusal from here on is a
/// [`RenderFailure`] — a refusal *plus* what the render had already reported —
/// rather than a bare [`ApiError`] that drops the diagnostics on its way out.
/// The `?` operator still works on an `ApiError`: [`From`] gives it an empty
/// diagnostics list, which is the correct answer for a path that never had
/// any.
async fn render_prepared(
    state: &AppState,
    prepared: PreparedRender,
    store_output: bool,
    // Issue 473 — the options this output cannot use, resolved during
    // validation. Handed in rather than re-read so the success path and the
    // failure path (which merges the caller's copy) report one list, not two
    // that happen to agree.
    request_diagnostics: Vec<RenderDiagnostic>,
) -> Result<RenderAnswer, RenderFailure> {
    let total_asset_bytes = prepared.total_asset_bytes();
    // Issue 469 — PDF or one rasterised page, decided during option
    // validation above.
    let output = prepared.output();
    // Read before the render takes `output`.
    let content_type = output.content_type();
    // The engine's own diagnostics join these after the render.
    let mut diagnostics = request_diagnostics;
    let raster_limits = RasterLimits {
        max_pixels: state.config.max_raster_pixels,
        max_total_pixels: state.config.max_raster_total_pixels,
    };
    // Read off the prepared work BEFORE it is consumed by materialisation, so
    // the timeout branch and the page check below use exactly the numbers the
    // engine was configured with.
    let page_limit = state.config.max_pages;
    let timeout = std::time::Duration::from_millis(prepared.effective_timeout_ms());

    // Count-bound: admission caps how many renders run at once. A render at the
    // cap QUEUES — it is never shed with a `429`. Acquired BEFORE
    // materialisation, so a queue of waiting requests holds pins, not asset
    // bytes.
    let permit = acquire_render_permit(&state.render_admission).await?;

    // Byte-bound: reserve this job's asset-copy bytes from the shared budget,
    // also BEFORE materialisation. This is what actually bounds peak asset-copy
    // memory — the count permit alone does not (N renders each copying a large
    // set sum unboundedly). A job over the whole budget was already rejected by
    // `prepare_render` (413), so this only ever waits for earlier renders to
    // free their bytes; it never blocks forever.
    let budget_permit = acquire_asset_budget(&state.render_asset_budget, total_asset_bytes).await?;

    // (4) Materialise the asset copies + engine under both reservations.
    let ReadyRender {
        engine,
        pin,
        html,
        css,
    } = materialize_render(state.store(), prepared).await?;

    // (5) Offload to the blocking pool. The permit, byte reservation, and pin
    // guard are all moved into the closure so they're held for the render's
    // full lifetime — the byte reservation frees only once the resolver (and
    // its asset copies) is dropped with the engine.
    let join = tokio::task::spawn_blocking(move || {
        // Hold the pin + permit + byte reservation across the sync render.
        let _pin = pin;
        let _permit = permit;
        let _budget_permit = budget_permit;
        let rendered = render_output(&engine, &html, &css, output, raster_limits, page_limit)?;
        // GH #199: a multi-page raster answered inline is packed into its
        // zip here, on the blocking pool; with `store_output` its pages stay
        // apart, one stored object each.
        if store_output {
            Ok::<_, RenderFailure>(rendered)
        } else {
            let (bytes, diagnostics) = rendered.into_bytes()?;
            Ok(RenderOutput {
                artifact: Artifact::Bytes(bytes),
                diagnostics,
            })
        }
    });

    // Bound the wall-clock. On timeout the blocking task keeps running (we
    // can't cancel a synchronous render), but the client gets a prompt `500`
    // instead of hanging; the engine's `max_render_seconds` — aligned to this
    // same timeout in `prepare_render` — is what actually stops the runaway
    // render and frees its permit shortly after.
    // The page ceiling (a hard `403`) and the encode both happened inside the
    // blocking closure above — see `render_output`. What comes back is the
    // finished response body, or the refusal.
    let rendered = match tokio::time::timeout(timeout, join).await {
        Ok(Ok(render_result)) => render_result?,
        // Issue 475, task 4 — the panic and the timeout are the two paths with
        // NO returned value, so there is nothing to read diagnostics off:
        // whatever the render reported died with the task. They carry the
        // request-level entries the caller supplied and nothing more. The gap
        // is deliberate and bounded — see the module docs on `crate::diagnostics`
        // and `docs/http-api.md`.
        Ok(Err(join_err)) => {
            return Err(ApiError::Internal {
                message: format!("render task failed: {join_err}"),
            }
            .into());
        }
        Err(_elapsed) => {
            return Err(timeout_error(state.config.render_timeout_ms).into());
        }
    };

    // Issue 473 — the request-level diagnostics first (they are about the
    // request), then the engine's, in the order the engine raised them.
    let RenderOutput {
        artifact,
        diagnostics: engine_diagnostics,
    } = rendered;
    diagnostics.extend(engine_diagnostics);

    let bytes = match artifact {
        Artifact::Bytes(bytes) => bytes,
        // GH #199: only `store_output` leaves the pages apart (the inline
        // answer was zipped on the blocking pool): store each one.
        Artifact::Pages(pages) => {
            let mut stored = Vec::with_capacity(pages.len());
            for page in pages {
                let artifact = store_artifact(state, page.bytes, page.content_type)
                    .await
                    .map_err(|error| RenderFailure::after(&diagnostics, error))?;
                stored.push(StoredPage {
                    page: page.page,
                    sha256: artifact.sha256,
                    bytes: artifact.bytes,
                    key: artifact.key,
                    content_type: artifact.content_type,
                    width_px: page.width_px,
                    height_px: page.height_px,
                });
            }
            return Ok(RenderAnswer {
                body: ResponseBody::StoredPages(StoredPages { pages: stored }),
                diagnostics,
            });
        }
    };

    // (6) Issue 466 — write the artifact to the store and answer with a
    // small JSON body naming it, instead of streaming the PDF back. The
    // point is that artwork does not transit the caller's runtime: with
    // the `s3` backend the object lands in the bucket they already read.
    if store_output {
        let body = store_artifact(state, bytes, content_type)
            .await
            .map_err(|error| RenderFailure::after(&diagnostics, error))?;
        return Ok(RenderAnswer {
            body: ResponseBody::Stored(body),
            diagnostics,
        });
    }

    Ok(RenderAnswer {
        body: ResponseBody::Inline {
            bytes,
            content_type,
        },
        diagnostics,
    })
}

/// Issue 466: write one artifact to the store under its own content hash and
/// name it.
///
/// The key is the artifact's own content hash, which is what the
/// content-addressed store is built on, so no new key-naming scheme, and
/// the returned `sha256` can be fed straight back as an `assets` value in a
/// later render.
async fn store_artifact(
    state: &AppState,
    bytes: Vec<u8>,
    content_type: &'static str,
) -> Result<StoredArtifact, crate::store::StoreError> {
    let hash = Sha256Hex::of(&bytes);
    let key = StoreKey::shared(hash);
    let size = bytes.len() as u64;
    let body = StoredArtifact {
        sha256: key.hash().to_string(),
        bytes: size,
        key: key.object_path(),
        content_type,
    };
    // `try_put`, not `put`: a failed durable write must surface as
    // `503`, never as a `200` naming an object that is not there.
    state
        .store
        .try_put(key, axum::body::Bytes::from(bytes))
        .await?;
    Ok(body)
}

/// The whole synchronous, CPU-bound half of a render: produce the artifact,
/// enforce the page ceiling on it, and encode. Returns the response bytes.
///
/// **Shared by the sync route and the async job worker**, which is what makes
/// `POST /render` and `POST /render/jobs` produce identical bytes for
/// identical inputs — the property this crate has maintained since Issue 437,
/// now extended to raster.
///
/// Everything runs here, on the blocking pool, deliberately:
///
/// - **The encode belongs on this side.** A 25-megapixel PNG is real CPU work;
///   doing it on the async runtime thread would stall the reactor for every
///   other connection the worker thread is driving.
/// - **The ceiling is checked before the encode**, so an over-ceiling render
///   never pays to compress an image that is about to be thrown away.
/// - The PDF branch's ceiling check parses the emitted document
///   ([`enforce_page_ceiling`]), which is likewise not free and likewise does
///   not belong on the reactor.
///
/// Both branches go through the same configured [`Engine`], and the raster
/// branch reuses the **same** layout front-end the PDF branch does (see
/// [`otisk::Engine::render_page_rgba_bounded_with_failure_diagnostics`]), so a
/// page rendered as PNG
/// and the same page rendered as PDF agree on geometry by construction rather
/// than by calibration.
pub(crate) fn render_output(
    engine: &Engine,
    html: &str,
    css: &str,
    output: OutputSpec,
    raster_limits: RasterLimits,
    page_limit: u32,
) -> Result<RenderOutput, RenderFailure> {
    on_render_stack(|| render_output_here(engine, html, css, output, raster_limits, page_limit))
}

/// GH #193: the stack every render runs on, 64 MiB.
///
/// The engine's cascade, box-tree and layout passes recurse once per level
/// of DOM nesting, at 14–20 KiB of stack per level in a release build,
/// and the engine admits documents up to 1024 levels deep. That needs
/// 16–20 MiB in a release build. The threads a render would otherwise run on are far smaller:
/// tokio's blocking pool, like `std::thread`, gives each thread 2 MiB, so
/// about 140 nested `<div>`s (a few KB of HTML) overflowed the stack and
/// aborted the whole process, taking every other request with it.
///
/// 64 MiB is about three times what the limit needs in release and leaves
/// room for layout paths that cost more per level (block, inline, flex,
/// float, positioned, clipped, transformed, list and nested-table nesting
/// all render at the limit on it). It is address space reserved per
/// running render (at most `OTISK_MAX_CONCURRENT_RENDERS` at once), not
/// memory committed up front: pages are touched only as deep as a render
/// actually recurses.
///
/// The engine itself moves a deeply nested document to a stack sized for
/// it. This one covers the rest of the request's work, HTML parsing and
/// encoding included, whatever thread the runtime gives.
pub(crate) const RENDER_STACK_BYTES: usize = 64 << 20;

/// Run `f` on a thread of [`RENDER_STACK_BYTES`] and return its result.
///
/// The render runs on its own thread rather than on whatever thread the
/// caller is on, so the guarantee holds however the runtime was built: by
/// `main.rs`, by a test, or by an embedder calling [`crate::serve`] on its
/// own runtime. The thread is scoped, so `f` may borrow, and a panic in it
/// is resumed on the caller's thread exactly as if `f` had run there (the
/// blocking task then fails as it always has).
fn on_render_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .name("otisk-render".to_owned())
            .stack_size(RENDER_STACK_BYTES)
            .spawn_scoped(scope, f);
        match spawned {
            Ok(handle) => match handle.join() {
                Ok(value) => value,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            // The OS refused a thread (out of threads or address space).
            // Nothing to render on: fail the render the way a panic does.
            Err(error) => panic!("could not start a render thread: {error}"),
        }
    })
}

/// [`render_output`] on the calling thread.
fn render_output_here(
    engine: &Engine,
    html: &str,
    css: &str,
    output: OutputSpec,
    raster_limits: RasterLimits,
    page_limit: u32,
) -> Result<RenderOutput, RenderFailure> {
    match output {
        OutputSpec::Pdf => {
            // Issue 477 — the engine's failure arm now carries what the
            // render raised before it died, so this is no longer the one
            // refusal on this branch that reports nothing. `engine_error`
            // is called on the *same* `RenderError` it always was — the
            // diagnostics travel beside it, not inside it, so that map's
            // pattern match is untouched.
            let result = engine
                .render_with_failure_diagnostics(html, css)
                .map_err(|failure| {
                    RenderFailure::after(
                        &RenderDiagnostic::from_engine_all(&failure.diagnostics),
                        engine_error(&failure.error),
                    )
                })?;
            // Issue 473 — `result.diagnostics` used to be dropped right
            // here, which is why no engine diagnostic had ever reached
            // an HTTP caller: not a font substitution, not an overflow,
            // not a preflight finding. The bytes are untouched.
            let diagnostics = RenderDiagnostic::from_engine_all(&result.diagnostics);
            // Issue 475 — the ceiling fires *after* a render that produced
            // both bytes and diagnostics, so this is exactly the refusal
            // whose diagnostics are most worth having: they are what says
            // why the document ran long. Attached to the failure rather
            // than dropped with it.
            enforce_page_ceiling(page_limit, &result.bytes)
                .map_err(|error| RenderFailure::after(&diagnostics, error))?;
            Ok(RenderOutput {
                diagnostics,
                artifact: Artifact::Bytes(result.bytes),
            })
        }
        OutputSpec::Raster {
            format,
            pages,
            size,
            jpeg_quality,
        } => render_raster(
            engine,
            html,
            css,
            format,
            &pages,
            size,
            jpeg_quality,
            raster_limits,
            page_limit,
        ),
        OutputSpec::Layout { ids, input_sha256 } => {
            // GH #174 — the same layout front-end as the two branches above,
            // stopped before any PDF or pixel is produced. Like them, a
            // refusal carries what the layout had raised.
            let query = otisk::LayoutQuery::ids(ids.iter().cloned());
            let mut report = engine
                .layout_report_with_failure_diagnostics(html, css, &query)
                .map_err(|failure| {
                    let error = match &failure.error {
                        // A report too large to list is the caller's
                        // request, not a server fault: `413`, not `500`.
                        otisk::RenderError::LayoutReportTooLarge(reason) => {
                            ApiError::LayoutReportTooLarge {
                                reason: reason.clone(),
                            }
                        }
                        other => engine_error(other),
                    };
                    RenderFailure::after(
                        &RenderDiagnostic::from_engine_all(&failure.diagnostics),
                        error,
                    )
                })?;
            let diagnostics = RenderDiagnostic::from_engine_all(&report.diagnostics);
            // The same ceiling, on the same laid-out page count, as raster.
            enforce_raster_page_ceiling(page_limit, report.pages.len())
                .map_err(|error| RenderFailure::after(&diagnostics, error))?;
            report.input_sha256 = Some(input_sha256.to_string());
            Ok(RenderOutput {
                artifact: Artifact::Bytes(report.to_json().into_bytes()),
                diagnostics,
            })
        }
    }
}

/// What one render produced: the response bytes, and the diagnostics the
/// engine raised while producing them (Issue 473).
///
/// The bytes are byte-for-byte what [`render_output`] returned before the
/// diagnostics channel existed — the channel reads a value the engine was
/// already handing back and the server was already discarding, so it cannot
/// move a rendered byte. A test pins exactly that.
pub(crate) struct RenderOutput {
    /// The finished artifact: PDF/X-4 bytes, the encoded raster, or (GH
    /// #199) the encoded pages of a multi-page raster.
    pub(crate) artifact: Artifact,
    /// Non-fatal diagnostics from this render, already mapped onto the HTTP
    /// channel's vocabulary. Empty for a clean render, which is the common
    /// case and emits no header at all.
    pub(crate) diagnostics: Vec<RenderDiagnostic>,
}

/// What a render produced, before it is answered with.
pub(crate) enum Artifact {
    /// One file: a PDF, one image, or a layout report.
    Bytes(Vec<u8>),
    /// GH #199: one image per selected page, in the order selected. Answered
    /// as a zip, or with `store_output` as one stored object per page.
    Pages(Vec<EncodedPage>),
}

/// One page of a multi-page raster, encoded.
pub(crate) struct EncodedPage {
    /// The 0-based page index in the document.
    pub(crate) page: usize,
    /// The image bytes.
    pub(crate) bytes: Vec<u8>,
    /// Device width.
    pub(crate) width_px: u32,
    /// Device height.
    pub(crate) height_px: u32,
    /// `image/png` or `image/jpeg`.
    pub(crate) content_type: &'static str,
    /// The entry's name in the zip: `page-<1-based number>.<ext>`.
    pub(crate) file_name: String,
}

impl RenderOutput {
    /// The single file this render answers with: the artifact itself, or
    /// for a multi-page raster the zip of its pages. CPU work (a CRC over
    /// every page), so it belongs on the blocking pool.
    ///
    /// # Errors
    ///
    /// [`ApiError::Internal`] when the pages do not fit a classic zip, which
    /// the raster ceilings keep a request far away from.
    pub(crate) fn into_bytes(self) -> Result<(Vec<u8>, Vec<RenderDiagnostic>), RenderFailure> {
        let RenderOutput {
            artifact,
            diagnostics,
        } = self;
        match artifact {
            Artifact::Bytes(bytes) => Ok((bytes, diagnostics)),
            Artifact::Pages(pages) => match zip_pages(pages) {
                Ok(bytes) => Ok((bytes, diagnostics)),
                Err(error) => Err(RenderFailure::after(&diagnostics, error)),
            },
        }
    }
}

/// Pack encoded pages into the zip a multi-page raster answers with.
///
/// Consumes the pages and drops each once it is in the archive, so the
/// encoded images are not held twice.
fn zip_pages(pages: Vec<EncodedPage>) -> Result<Vec<u8>, ApiError> {
    let too_large = |_| ApiError::Internal {
        message: "the rasterised pages are too large for one zip archive".to_owned(),
    };
    let mut zip = crate::zip::Writer::new();
    for page in pages {
        zip.add(&page.file_name, &page.bytes).map_err(too_large)?;
    }
    zip.finish().map_err(too_large)
}

/// GH #199: the raster branch of [`render_output`]. Lay the document out
/// once, check every selected page against the ceilings, then paint and
/// encode the pages one at a time, so one bitmap is in memory at a time.
///
/// The refusals keep the precedence the single-page path always had: layout
/// errors, then an out-of-range page, then the pixel ceiling, then the page
/// ceiling. All of them now run before the first page is painted.
#[allow(clippy::too_many_arguments)]
fn render_raster(
    engine: &Engine,
    html: &str,
    css: &str,
    format: RasterFormat,
    pages: &PageSelection,
    size: RasterSize,
    jpeg_quality: u8,
    limits: RasterLimits,
    page_limit: u32,
) -> Result<RenderOutput, RenderFailure> {
    // Issue 480: a failure carries what the layout raised before it.
    let document = engine
        .raster_document_with_failure_diagnostics(html, css)
        .map_err(|failure| {
            RenderFailure::after(
                &RenderDiagnostic::from_engine_all(&failure.diagnostics),
                raster_error(failure.error),
            )
        })?;
    // The SAME front-end diagnostics the PDF branch collects (Issue 297), so
    // a document reports the same codes whichever format it was asked for.
    let diagnostics = RenderDiagnostic::from_engine_all(document.diagnostics());
    let fail = |error: ApiError| RenderFailure::after(&diagnostics, error);

    let page_count = document.page_count();
    let indices = pages.resolve(page_count).map_err(fail)?;

    // Every page's scale and extent, and the per-page and total ceilings,
    // before anything is allocated.
    let mut plan = Vec::with_capacity(indices.len());
    let mut total_pixels: u64 = 0;
    for &index in &indices {
        // `resolve` checked the index, so the page exists.
        let page_size = document.page_size_pt(index).unwrap_or((0.0, 0.0));
        let scale = size.scale_for(page_size);
        let Some((width_px, height_px)) = document.device_extent(index, scale) else {
            return Err(fail(engine_error(&otisk::RenderError::ResourceLimit(
                "raster page dimensions are degenerate or exceed the per-axis cap".to_owned(),
            ))));
        };
        let pixels = u64::from(width_px) * u64::from(height_px);
        if pixels > limits.max_pixels {
            return Err(fail(ApiError::RasterTooLarge {
                width_px,
                height_px,
                limit_pixels: limits.max_pixels,
            }));
        }
        total_pixels = total_pixels.saturating_add(pixels);
        plan.push((index, scale));
    }
    // The page ceiling before the total: a document that is too long must be
    // told so, not told to ask for fewer pages, which would still be refused.
    // After the per-page check, which is the precedence a single page always
    // had.
    enforce_raster_page_ceiling(page_limit, page_count).map_err(fail)?;
    // The total bounds a multi-page render. A single page is bounded by the
    // per-page ceiling alone, as it always was: an operator who raised that
    // for posters must not find one poster refused by a total they never set.
    let several = !matches!(pages, PageSelection::One(_));
    if several && total_pixels > limits.max_total_pixels {
        return Err(fail(ApiError::RasterSetTooLarge {
            pages: indices.len(),
            total_pixels,
            limit_pixels: limits.max_total_pixels,
        }));
    }
    // A zip cannot list more entries than this without ZIP64; refuse before
    // painting rather than after. Unreachable unless an operator raises
    // OTISK_MAX_PAGES past it.
    if several && indices.len() > crate::zip::MAX_ENTRIES {
        return Err(fail(ApiError::BadRequest {
            reason: format!(
                "{} pages selected; one zip holds at most {}",
                indices.len(),
                crate::zip::MAX_ENTRIES
            ),
        }));
    }

    let mut encoded = Vec::with_capacity(plan.len());
    for (index, scale) in plan {
        let page = document
            .render_page(index, scale, limits.max_pixels)
            .map_err(|error| fail(raster_error(error)))?;
        let bytes = crate::raster::encode(&page, format, jpeg_quality).map_err(fail)?;
        if let PageSelection::One(_) = pages {
            return Ok(RenderOutput {
                artifact: Artifact::Bytes(bytes),
                diagnostics,
            });
        }
        encoded.push(EncodedPage {
            page: index,
            file_name: page_file_name(index, page_count, format),
            bytes,
            width_px: page.width_px,
            height_px: page.height_px,
            content_type: format.content_type(),
        });
    }
    Ok(RenderOutput {
        artifact: Artifact::Pages(encoded),
        diagnostics,
    })
}

/// `page-<n>.<ext>`, `n` the 1-based page number zero-padded to the width of
/// the document's page count, so the entries sort in page order everywhere
/// (`page-01` … `page-12`).
fn page_file_name(index: usize, page_count: usize, format: RasterFormat) -> String {
    let width = page_count.max(1).to_string().len();
    let ext = match format {
        RasterFormat::Png => "png",
        RasterFormat::Jpeg => "jpg",
    };
    format!("page-{:0width$}.{ext}", index + 1)
}

/// What one render **failed** with, and what it had already reported by then
/// (Issue 475).
///
/// The mirror of [`RenderOutput`], and the reason a refusal can carry a
/// diagnostics header at all: before this, `render_output` answered
/// `Result<RenderOutput, ApiError>`, so the error arm had nowhere to put the
/// list — a document that raised ten warnings and *then* hit the page ceiling
/// reported the `403` and nothing else, discarding the warnings at exactly
/// the moment they explain the failure.
///
/// `diagnostics` is deliberately **only** what the render itself raised. The
/// request-level entries (Issue 473's `option_ignored`) are known before the
/// engine runs and are merged in by the caller, which is what keeps them
/// first in the list on the failure path exactly as they are on the success
/// path.
///
/// An empty list is the honest answer for a failure that had no value to read
/// diagnostics off — a pre-render refusal, a timeout, a panic — and
/// [`From<ApiError>`](RenderFailure::from) produces exactly that, so a `?` on
/// such a path stays a `?`. An engine `RenderError` used to be in that set;
/// since Issue 477 the engine hands its diagnostics back beside the error
/// ([`otisk::FailedRender`]), so that path builds a populated list like any
/// other — and since Issue 480 the raster branch's three refusals do the same
/// through [`otisk::FailedRaster`], which leaves the empty list to the paths
/// that genuinely never had one.
pub(crate) struct RenderFailure {
    /// The refusal, unchanged: same variant, same status, same `code`. This
    /// issue does not change which renders fail, nor how.
    pub(crate) error: ApiError,
    /// What the render had reported before it failed, already mapped onto the
    /// channel's vocabulary.
    pub(crate) diagnostics: Vec<RenderDiagnostic>,
}

impl RenderFailure {
    /// A refusal raised with a rendered document already in hand — the page
    /// ceiling, an encode failure, a post-render quota or store refusal. The
    /// diagnostics the render reported travel with it.
    ///
    /// Takes anything that converts into an [`ApiError`] so the store's
    /// `StoreError` (→ `503`) goes through the same construction as the rest.
    fn after(diagnostics: &[RenderDiagnostic], error: impl Into<ApiError>) -> Self {
        Self {
            error: error.into(),
            diagnostics: diagnostics.to_vec(),
        }
    }
}

impl From<ApiError> for RenderFailure {
    fn from(error: ApiError) -> Self {
        Self {
            error,
            diagnostics: Vec::new(),
        }
    }
}

/// Map the engine's typed raster failure onto this API's status contract
/// (Issue 469). The whole reason [`otisk::RasterError`] exists is that these
/// three answers are different: a bad index, a resolution over the ceiling,
/// and everything else.
fn raster_error(err: otisk::RasterError) -> ApiError {
    match err {
        otisk::RasterError::PageOutOfRange { requested, pages } => {
            ApiError::PageOutOfRange { requested, pages }
        }
        otisk::RasterError::TooManyPixels {
            width_px,
            height_px,
            max_pixels,
        } => ApiError::RasterTooLarge {
            width_px,
            height_px,
            limit_pixels: max_pixels,
        },
        otisk::RasterError::Render(e) => engine_error(&e),
    }
}

/// Issue 469 — the page ceiling, applied to a raster render.
///
/// [`enforce_page_ceiling`] counts pages by parsing the emitted PDF, which a
/// raster render does not produce. The count comes off the layout instead —
/// the same layout that produced the image — so the two paths refuse the same
/// documents. Without this a caller could ask a 5000-page document for one
/// PNG and pay nothing for the 4999 pages the engine still laid out.
fn enforce_raster_page_ceiling(limit: u32, pages: usize) -> Result<(), ApiError> {
    let pages = u32::try_from(pages).unwrap_or(u32::MAX);
    if pages > limit {
        return Err(ApiError::PageLimitExceeded { pages, limit });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{render_output, Artifact, OutputSpec, RasterLimits, RenderFailure};
    use crate::diagnostics::RenderDiagnostic;

    /// ACCEPTANCE (477): an engine `RenderError` on the PDF branch arrives as
    /// a [`RenderFailure`] carrying the diagnostics the render raised before
    /// it died — the same refusal it always was, no longer bare.
    ///
    /// Driven through `render_output` rather than over HTTP for one honest
    /// reason: no request this surface accepts can make the *real* engine
    /// return a `RenderError` **after** it has raised a diagnostic. The
    /// engine's post-cascade fatal errors are the `max_pages < 1` guard
    /// (this service always pushes down `ceiling + 1`, so never below 1),
    /// the wall-clock guards (the HTTP timeout always fires first — it is
    /// the same budget, and the engine's counts whole seconds) and
    /// `PreflightLevel::Fail` (which the engine's own output never trips —
    /// Issue 449 pins exactly that). So the fixture is built here, one frame
    /// below the handler, with an engine configured the way no request can
    /// configure it. Everything above this line — the merge with the
    /// request-level entries, the header on the sync refusal, the job poll
    /// and the job collect — is 475's, unchanged, and pinned by 475's tests.
    #[test]
    fn issue477_an_engine_error_arrives_with_the_diagnostics_it_raised() {
        // `max_pages = 0` is unsatisfiable, and the guard sits *after* the
        // cascade — so `frobnicate` has already been reported as `W0003` by
        // the time the render fails.
        let engine = otisk::Engine::builder()
            .with_resource_limits(otisk::ResourceLimits {
                max_pages: 0,
                ..otisk::ResourceLimits::default()
            })
            .build()
            .expect("engine builds");

        let RenderFailure { error, diagnostics } = match render_output(
            &engine,
            "<html><body><p>hi</p></body></html>",
            "p { frobnicate: 3px }",
            OutputSpec::Pdf,
            RasterLimits {
                max_pixels: u64::MAX,
                max_total_pixels: u64::MAX,
            },
            100,
        ) {
            Ok(_) => panic!("max_pages = 0 cannot be satisfied"),
            Err(failure) => failure,
        };

        // The refusal is untouched: same status, same stable `code`. This
        // issue changes what a failure REPORTS, never which renders fail.
        assert_eq!(error.code(), "engine_error");
        assert_eq!(
            error.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );

        // …and the list is no longer empty, which is the whole issue.
        assert!(
            diagnostics.iter().any(|d| matches!(
                d,
                RenderDiagnostic::Engine {
                    code: otisk::DiagCode::UnknownProperty,
                    ..
                }
            )),
            "the W0003 raised before the failure must reach the channel: \
             {diagnostics:?}",
        );
    }

    /// The same render under a satisfiable limit succeeds and reports the
    /// identical engine diagnostic — so the failure arm and the success arm
    /// draw on one list, not two.
    #[test]
    fn issue477_the_success_arm_reports_the_same_engine_diagnostic() {
        let engine = otisk::Engine::builder().build().expect("engine builds");
        let output = render_output(
            &engine,
            "<html><body><p>hi</p></body></html>",
            "p { frobnicate: 3px }",
            OutputSpec::Pdf,
            RasterLimits {
                max_pixels: u64::MAX,
                max_total_pixels: u64::MAX,
            },
            100,
        )
        .unwrap_or_else(|_| panic!("this one renders"));
        let Artifact::Bytes(bytes) = &output.artifact else {
            panic!("a PDF render answers with one file");
        };
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(
            output.diagnostics.iter().any(|d| matches!(
                d,
                RenderDiagnostic::Engine {
                    code: otisk::DiagCode::UnknownProperty,
                    ..
                }
            )),
            "{:?}",
            output.diagnostics,
        );
    }
}
