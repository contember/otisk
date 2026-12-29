//! One place that maps every server-layer failure to an HTTP status + a
//! structured JSON body. Centralising it keeps the route handlers free of
//! `StatusCode` literals and makes the status contract auditable in one file.
//!
//! Status contract (from the spec's API contract):
//! - `400` — content/key mismatch on `PUT /assets` (`sha256(body) != path`).
//! - `404` — `HEAD /assets/{h}` for an absent asset, or an async job id
//!   (`GET /render/jobs/{id}`) that is unknown / expired (Issue 437).
//! - `413` — a body exceeds the per-asset or per-render cap (routed through
//!   the [`crate::extract`] wrappers so the body is the structured JSON, not
//!   axum's plain-text default), **or** a `POST /render`'s referenced assets
//!   total more bytes than the whole `OTISK_MAX_RENDER_ASSET_BYTES` in-flight
//!   budget — a render that could never be admitted, failed deterministically
//!   rather than left to block on the byte budget forever.
//! - `413` — a `POST /render` raster (`format: "png"`/`"jpeg"`) would exceed
//!   `OTISK_MAX_RASTER_PIXELS` (Issue 469). Refused before the buffer is
//!   allocated, so the ceiling actually bounds memory.
//! - `415` — `POST /render` asked for an output `format` the route cannot
//!   produce (Issue 468) — an unknown format anywhere, or a raster format on
//!   the PDF-only async job route (Issue 469).
//! - `400` — a `POST /render` raster asked for a `page` index past the last
//!   page (Issue 469). Refused rather than clamped: answering with a page the
//!   caller did not ask for is the same silent-wrong-output class as 468.
//! - `422` — `POST /render` references an asset hash not in the store.
//! - `400` — a `POST /render/jobs` `callback_url` the egress policy refuses
//!   (Issue 443): not on `OTISK_CALLBACK_ALLOW`, malformed, or resolving to a
//!   loopback / link-local / private / metadata address.
//! - `429` — the async job queue is at `OTISK_JOB_QUEUE_MAX`; retry later.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::resolver::MissingAsset;
use crate::store::StoreError;

/// A structured error returned by the API. Serialised as the JSON body of the
/// error response; the HTTP status comes from [`ApiError::status`].
#[derive(Debug)]
pub enum ApiError {
    /// `400` — the uploaded body's SHA-256 did not match the `{sha256}` path
    /// key. Carries the expected (path) and actual (computed) hashes so the
    /// client can see the mismatch.
    HashMismatch { expected: String, actual: String },
    /// `400` — the `{sha256}` path segment is not a 64-char lowercase hex
    /// string (malformed content address).
    InvalidHashKey { key: String },
    /// `413` — a request body exceeded its configured cap.
    PayloadTooLarge { limit_bytes: usize, kind: BodyKind },
    /// `413` — the render's referenced assets total more bytes than the entire
    /// `OTISK_MAX_RENDER_ASSET_BYTES` in-flight budget, so the render could
    /// never be admitted no matter how idle the server is. Failing it
    /// deterministically (rather than acquiring a budget it can never satisfy,
    /// which would block forever) is what keeps the byte-aware admission from
    /// deadlocking on an oversized job. Carries the offending total and the
    /// budget so the client sees exactly how far over it is.
    RenderAssetsTooLarge { total_bytes: u64, budget_bytes: u64 },
    /// `422` — one or more referenced asset hashes are not in the store.
    MissingAssets(Vec<MissingAsset>),
    /// `404` — an async job id (`GET /render/jobs/{id}` / `…/result`) is
    /// unknown, malformed, or its retention window elapsed. All three are
    /// deliberately indistinguishable — same status, same body, one
    /// construction site in `routes::jobs::lookup_job`.
    JobNotFound,
    /// `400` — the `POST /render` body could not be parsed (bad JSON, or an
    /// unknown enum value in `options`). Carries a human-readable reason.
    BadRequest { reason: String },
    /// `400` — a submitted `callback_url` was refused by the callback egress
    /// policy (Issue 443). Carries the specific reason (disabled feature,
    /// malformed URL, un-allow-listed host, or a blocked resolved address) so
    /// an integrator can tell "you never allow-listed my host" from "your host
    /// resolves somewhere the server refuses to talk to". The submit is
    /// rejected **before** any job is created and before any socket is opened.
    CallbackUrlRejected { reason: String },
    /// `415` — the request asked for an output `format` this server cannot
    /// produce (Issue 468).
    ///
    /// Before this existed the field was **silently dropped** and a PDF
    /// came back under a `200`, so a caller storing the response by its
    /// requested extension wrote PDF bytes to a `.png` key and recorded
    /// the wrong format, with nothing to detect short of sniffing magic
    /// bytes. Refusing is the same call Issue 462 made for the truncated
    /// `200`: a well-formed, plausible, wrong result is worse than an
    /// error.
    ///
    /// `supported` names the accepted set so a caller learns what to send
    /// without reading the docs.
    UnsupportedFormat {
        /// The value the caller asked for, echoed back.
        requested: String,
        /// The formats the route that refused can actually produce.
        supported: &'static str,
        /// An extra sentence appended to the message when the refusal is
        /// route-specific rather than absolute — the async job route
        /// produces PDF only (Issue 469), and a caller who asked it for a
        /// PNG needs to be told the synchronous route can, not merely that
        /// "png is unsupported". `None` when there is nothing to add.
        hint: Option<&'static str>,
    },
    /// `400` — the requested raster `page` index is past the last page
    /// (Issue 469).
    ///
    /// Distinct from every other refusal because the remedy is specific and
    /// the caller can compute it: the body carries the document's actual page
    /// count, so a client asking for page 3 of a 2-page document learns the
    /// range rather than being told "resource limit". Not clamped to the last
    /// page — silently answering with a different page than the one asked for
    /// is the Issue 468 failure mode wearing a different hat.
    PageOutOfRange {
        /// The 0-based index the caller asked for.
        requested: usize,
        /// How many pages the document laid out.
        pages: usize,
    },
    /// `400` — `jpeg_quality` is outside `1..=100` on a render that will
    /// actually encode a JPEG (Issue 473).
    ///
    /// Split out of the generic [`BadRequest`](ApiError::BadRequest) so it
    /// is branchable like its raster-lane siblings
    /// (`unsupported_format`, `page_out_of_range`, `raster_too_large`). A
    /// caller that cannot tell *which* option a `400 bad_request` refused
    /// has to string-match an English message to recover, which is the
    /// reason the same refusal on a PDF render broke a consumer badly enough
    /// to need Issue 473 at all.
    ///
    /// **Raised only where the field is used.** On a PDF or PNG render
    /// `jpeg_quality` is ignored and therefore *not* validated — see
    /// [`crate::diagnostics::DiagnosticCode::OptionIgnored`]; validating a
    /// field you have already decided to discard is the worst of both
    /// answers.
    JpegQualityOutOfRange {
        /// The value the caller sent, echoed back.
        quality: u8,
    },
    /// `400` — `dpi` is not a finite value above zero on a render that will
    /// actually rasterise (Issue 473).
    ///
    /// Split out of the generic [`BadRequest`](ApiError::BadRequest) for the
    /// same reason as [`JpegQualityOutOfRange`](ApiError::JpegQualityOutOfRange),
    /// and — like it — raised only on the raster path: a nonsense `dpi` on a
    /// PDF render is ignored and warned about, not refused.
    ///
    /// The value is refused rather than normalised because the rasteriser
    /// silently substitutes `1.0` for a bad scale, which would answer a
    /// nonsense request with a plausible image at a resolution nobody asked
    /// for.
    InvalidDpi {
        /// The value the caller sent, echoed back (`0`, `-5`, `NaN`, `inf`).
        dpi: f32,
    },
    /// `413` — a raster render's device dimensions exceed
    /// `OTISK_MAX_RASTER_PIXELS` (Issue 469).
    ///
    /// `413` for the same reason the asset-budget refusal is: the caller
    /// asked for an output too large for this service to materialise. The
    /// buffer is `4 × pixels` bytes, so the ceiling is a memory bound, and it
    /// is checked **before** the allocation — a refusal issued afterwards
    /// would have already spent what it exists to protect.
    ///
    /// The body carries the dimensions the request *would* have produced, so
    /// a caller can divide down to a `dpi` that fits instead of bisecting.
    RasterTooLarge {
        /// Device width the request would have produced.
        width_px: u32,
        /// Device height the request would have produced.
        height_px: u32,
        /// The ceiling it exceeded (`OTISK_MAX_RASTER_PIXELS`).
        limit_pixels: u64,
    },
    /// `413`: the pages a multi-page raster render selects add up to more
    /// device pixels than `OTISK_MAX_RASTER_TOTAL_PIXELS` (GH #199).
    ///
    /// The same code as [`RasterTooLarge`](ApiError::RasterTooLarge): to a
    /// caller both say "ask for fewer pixels", and one code keeps the
    /// branching simple. Checked after layout and before any page is
    /// painted.
    RasterSetTooLarge {
        /// How many pages were selected.
        pages: usize,
        /// Their summed `width_px × height_px`.
        total_pixels: u64,
        /// The ceiling it exceeded (`OTISK_MAX_RASTER_TOTAL_PIXELS`).
        limit_pixels: u64,
    },
    /// GH #174 — `413`: the layout report would be larger than the engine
    /// lists (more lines over all its elements than
    /// `otisk::LayoutQuery::MAX_REPORTED_LINES`; nested ids repeat lines).
    /// The caller's request, not a server fault, and the same request will
    /// never succeed: asking for fewer or less nested ids does.
    LayoutReportTooLarge {
        /// The engine's sentence saying which bound was crossed.
        reason: String,
    },
    /// `429` — the async render-job queue is at `OTISK_JOB_QUEUE_MAX`. The
    /// submit was **not** accepted (no job exists); the client should retry
    /// after a backoff. Bounding the queue is the memory backstop: every
    /// queued job pins its assets and holds its sources, so an unbounded
    /// queue would let a submit flood exhaust RAM long before any render ran.
    QueueFull,
    /// `403` — the render laid out more pages than the **service** ceiling
    /// (`OTISK_MAX_PAGES`) allows (Issue 462).
    ///
    /// Issue 487 removed the per-tenant page quota this was once distinguished
    /// from; `OTISK_MAX_PAGES` is the only page ceiling, it applies to
    /// everybody, and the caller's move is to split the document.
    ///
    /// Before 462 this condition had no error at all — the engine truncates at
    /// `max_pages` instead of failing, so an over-long document was answered
    /// with `200` and a silently shortened PDF.
    PageLimitExceeded {
        /// Pages the document produced (bounded to `limit + 1` by the engine's
        /// own `max_pages`, so this reads as "more than the ceiling").
        pages: u32,
        /// The ceiling (`OTISK_MAX_PAGES`).
        limit: u32,
    },
    /// `500` — the engine rejected the render. `code` is a stable diagnostic
    /// tag (the `RenderError` variant); `message` is the localized text.
    Engine { code: &'static str, message: String },
    /// `500` — the render exceeded `OTISK_RENDER_TIMEOUT_MS`.
    RenderTimeout { timeout_ms: u64 },
    /// `500` — the render task panicked or was cancelled (a bug, not bad
    /// input). Kept distinct from `Engine` so it stands out in logs.
    Internal { message: String },
    /// `503` — the asset-store backend (disk / object store) is unreachable or
    /// errored. Distinct from `422` missing-asset: the asset may well exist,
    /// the *backend* is down, so the client should retry — not re-upload.
    /// Carries the failing backend tag and cause for the diagnostic.
    StoreUnavailable {
        backend: &'static str,
        source: String,
    },
}

/// Which body cap was exceeded — distinguishes the asset cap from the render
/// cap in the `413` diagnostic.
#[derive(Debug, Clone, Copy)]
pub enum BodyKind {
    /// `PUT /assets` body over `OTISK_MAX_ASSET_BYTES`.
    Asset,
    /// `POST /render` body over `OTISK_MAX_RENDER_BODY_BYTES`.
    Render,
}

impl BodyKind {
    fn as_str(self) -> &'static str {
        match self {
            BodyKind::Asset => "asset",
            BodyKind::Render => "render",
        }
    }
}

impl ApiError {
    /// The HTTP status for this error — the single source of truth for the
    /// status contract.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            ApiError::HashMismatch { .. }
            | ApiError::InvalidHashKey { .. }
            | ApiError::CallbackUrlRejected { .. }
            | ApiError::PageOutOfRange { .. }
            | ApiError::JpegQualityOutOfRange { .. }
            | ApiError::InvalidDpi { .. }
            | ApiError::BadRequest { .. } => StatusCode::BAD_REQUEST,
            ApiError::PayloadTooLarge { .. }
            | ApiError::RenderAssetsTooLarge { .. }
            | ApiError::RasterTooLarge { .. }
            | ApiError::RasterSetTooLarge { .. }
            | ApiError::LayoutReportTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            // `415`, not `400`: the request is well-formed, the server just
            // cannot produce the media type it asks for.
            ApiError::UnsupportedFormat { .. } => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ApiError::MissingAssets(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ApiError::JobNotFound => StatusCode::NOT_FOUND,
            ApiError::QueueFull => StatusCode::TOO_MANY_REQUESTS,
            // Hard ceilings: waiting changes nothing, so `403` and no retry.
            ApiError::PageLimitExceeded { .. } => StatusCode::FORBIDDEN,
            ApiError::Engine { .. }
            | ApiError::RenderTimeout { .. }
            | ApiError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
            ApiError::StoreUnavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// A stable machine-readable error code for the JSON body. `pub(crate)` so
    /// the async job path (Issue 437) can record the same code on a `failed`
    /// job that the sync route would put in its error body.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            ApiError::HashMismatch { .. } => "hash_mismatch",
            ApiError::InvalidHashKey { .. } => "invalid_hash_key",
            ApiError::PayloadTooLarge { .. } => "payload_too_large",
            ApiError::RenderAssetsTooLarge { .. } => "render_assets_too_large",
            ApiError::MissingAssets(_) => "missing_assets",
            ApiError::JobNotFound => "job_not_found",
            ApiError::CallbackUrlRejected { .. } => "callback_url_rejected",
            ApiError::UnsupportedFormat { .. } => "unsupported_format",
            ApiError::PageOutOfRange { .. } => "page_out_of_range",
            ApiError::JpegQualityOutOfRange { .. } => "jpeg_quality_out_of_range",
            ApiError::InvalidDpi { .. } => "invalid_dpi",
            ApiError::RasterTooLarge { .. } => "raster_too_large",
            ApiError::RasterSetTooLarge { .. } => "raster_too_large",
            ApiError::LayoutReportTooLarge { .. } => "layout_report_too_large",
            ApiError::QueueFull => "queue_full",
            ApiError::PageLimitExceeded { .. } => "page_limit_exceeded",
            ApiError::BadRequest { .. } => "bad_request",
            ApiError::Engine { .. } => "engine_error",
            ApiError::RenderTimeout { .. } => "render_timeout",
            ApiError::Internal { .. } => "internal_error",
            ApiError::StoreUnavailable { .. } => "store_unavailable",
        }
    }

    /// The human-readable message for this error — the exact text the JSON
    /// error body carries. `pub(crate)` so the async job path (Issue 437) can
    /// record the same message on a `failed` job that the sync route would put
    /// in its `500` body, keeping the two failure shapes identical.
    pub(crate) fn message(&self) -> String {
        match self {
            ApiError::HashMismatch { expected, actual } => {
                format!("content hash mismatch: path key {expected} but body hashes to {actual}")
            }
            ApiError::InvalidHashKey { key } => {
                format!("invalid content address {key:?}: expected 64 lowercase hex characters")
            }
            ApiError::PayloadTooLarge { limit_bytes, kind } => {
                format!("{} body exceeds the {limit_bytes}-byte cap", kind.as_str())
            }
            ApiError::UnsupportedFormat {
                requested,
                supported,
                hint,
            } => format!(
                "output format {requested:?} is not supported here; supported: {supported}{}",
                hint.map(|h| format!(". {h}")).unwrap_or_default(),
            ),
            ApiError::JpegQualityOutOfRange { quality } => {
                format!("jpeg_quality {quality} is out of range; expected 1..=100")
            }
            ApiError::InvalidDpi { dpi } => {
                format!("dpi {dpi} is invalid; expected a finite value above 0")
            }
            ApiError::PageOutOfRange { requested, pages } => format!(
                "page {requested} does not exist: the document laid out {pages} page(s), so \
                 valid indices are 0..{}",
                pages.saturating_sub(1)
            ),
            ApiError::LayoutReportTooLarge { reason } => reason.clone(),
            ApiError::RasterTooLarge {
                width_px,
                height_px,
                limit_pixels,
            } => format!(
                "the requested raster is {width_px}x{height_px} px \
                 ({} pixels), over this service's ceiling of {limit_pixels}; \
                 lower `dpi`, `width_px` or `height_px` (an operator can raise \
                 OTISK_MAX_RASTER_PIXELS)",
                u64::from(*width_px) * u64::from(*height_px)
            ),
            ApiError::RasterSetTooLarge {
                pages,
                total_pixels,
                limit_pixels,
            } => format!(
                "the {pages} requested pages come to {total_pixels} pixels in total, over \
                 this service's ceiling of {limit_pixels} for one render; ask for fewer \
                 pages or a smaller size (an operator can raise \
                 OTISK_MAX_RASTER_TOTAL_PIXELS)"
            ),
            ApiError::RenderAssetsTooLarge {
                total_bytes,
                budget_bytes,
            } => format!(
                "referenced assets total {total_bytes} bytes, over the \
                 {budget_bytes}-byte in-flight render asset budget \
                 (OTISK_MAX_RENDER_ASSET_BYTES); this render can never be admitted"
            ),
            ApiError::MissingAssets(missing) => format!(
                "{} referenced asset(s) are not in the store; PUT them and retry",
                missing.len()
            ),
            ApiError::JobNotFound => "no such job (unknown id or expired result)".to_owned(),
            ApiError::CallbackUrlRejected { reason } => reason.clone(),
            ApiError::QueueFull => "render job queue is full; retry after a backoff".to_owned(),
            ApiError::PageLimitExceeded { pages, limit } => format!(
                "render produced at least {pages} pages, over this service's ceiling of \
                 {limit}; split the document into shorter parts (retrying the same input \
                 will always produce the same page count). An operator can raise \
                 OTISK_MAX_PAGES, which also raises the engine's own page limit."
            ),
            ApiError::BadRequest { reason } => reason.clone(),
            ApiError::Engine { message, .. } => message.clone(),
            ApiError::RenderTimeout { timeout_ms } => {
                format!("render exceeded the {timeout_ms}ms timeout")
            }
            ApiError::Internal { message } => message.clone(),
            ApiError::StoreUnavailable { backend, source } => {
                format!("asset store backend ({backend}) unavailable: {source}")
            }
        }
    }

    /// How many seconds a client should wait before retrying, or `None` when
    /// The `missing_assets` detail list for the `422` body — empty for every
    /// other variant.
    fn missing_body(&self) -> Vec<MissingAssetBody> {
        match self {
            ApiError::MissingAssets(missing) => missing
                .iter()
                .map(|m| MissingAssetBody {
                    url: m.url.clone(),
                    hash: m.hash.to_string(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

impl From<StoreError> for ApiError {
    /// A backend [`StoreError`] becomes a `503` [`ApiError::StoreUnavailable`]
    /// — never a `422`. This is the mapping that keeps a transient backend
    /// outage from masquerading as a missing asset.
    fn from(err: StoreError) -> Self {
        ApiError::StoreUnavailable {
            backend: err.backend,
            source: err.source,
        }
    }
}

/// The JSON body shape for an error response.
#[derive(Serialize)]
struct ErrorBody {
    /// Stable machine-readable code (e.g. `"missing_assets"`).
    error: &'static str,
    /// Human-readable message.
    message: String,
    /// For `missing_assets`: the `(url, hash)` pairs the store lacked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing: Vec<MissingAssetBody>,
}

/// One missing-asset entry in the `422` body.
#[derive(Serialize)]
struct MissingAssetBody {
    url: String,
    hash: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let code = self.code();
        let message = self.message();
        let missing = self.missing_body();
        // Log server-side faults at error level; client faults at debug.
        if status.is_server_error() {
            tracing::error!(error = code, %message, "request failed");
        } else {
            tracing::debug!(error = code, %message, "request rejected");
        }
        (
            status,
            Json(ErrorBody {
                error: code,
                message,
                missing,
            }),
        )
            .into_response()
    }
}

/// Map an [`otisk::RenderError`] to an [`ApiError::Engine`] carrying a stable
/// variant tag. The engine's `RenderError` is `#[non_exhaustive]`, so the
/// wildcard arm keeps this compiling across engine releases; the `Display`
/// text is always preserved as the message.
#[must_use]
pub fn engine_error(err: &otisk::RenderError) -> ApiError {
    use otisk::RenderError;
    // Match on the variants we know to give a stable `code`; everything else
    // falls to a generic tag. We deliberately do not echo input back beyond
    // the engine's own message (which is designer-friendly per §4.6).
    let code = match err {
        RenderError::Parse(_) => "parse",
        RenderError::Layout(_) => "layout",
        RenderError::Font(_) => "font",
        RenderError::Pdf(_) => "pdf",
        RenderError::ResourceLimit(_) => "resource_limit",
        RenderError::Preflight(_) => "preflight",
        _ => "render",
    };
    ApiError::Engine {
        code,
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_url_rejection_maps_to_400_with_a_dedicated_code() {
        // ACCEPTANCE (443 Task 1): a disallowed callback_url is a CLEAR 400 —
        // its own machine code, not lumped in with generic bad_request, so a
        // client can branch on it.
        let api = ApiError::CallbackUrlRejected {
            reason: "callback_url host \"evil.example\" is not on the allow-list".to_owned(),
        };
        assert_eq!(api.status(), StatusCode::BAD_REQUEST);
        assert_eq!(api.code(), "callback_url_rejected");
        assert!(api.message().contains("evil.example"));
    }

    #[test]
    fn store_error_maps_to_503_distinct_from_422() {
        // A backend outage must surface as a 503-class server error, never the
        // 422 a missing asset uses — so a client retries rather than
        // re-uploading a present asset.
        let api: ApiError = StoreError {
            backend: "disk",
            source: "read /assets/aa/..: input/output error".to_owned(),
        }
        .into();
        assert_eq!(api.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(api.code(), "store_unavailable");
        // Guard the distinction explicitly.
        assert_ne!(api.status(), ApiError::MissingAssets(Vec::new()).status());
    }

    // -----------------------------------------------------------------------
    // Issue 458 — rate limits + quotas
    // -----------------------------------------------------------------------
}
