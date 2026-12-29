//! The async render-job HTTP surface (Issue 437):
//!
//! - `POST /render/jobs` — submit; returns `202 Accepted` + `{ job_id, status }`
//!   and a `Location: /render/jobs/{id}` header, immediately (no render on the
//!   request thread).
//! - `GET /render/jobs/{id}` — poll status (`queued | running | done | failed`);
//!   on `done` the result size + content hash, on `failed` the structured engine
//!   error (the same `{ error, message }` shape the sync `500` body carries).
//! - `GET /render/jobs/{id}/result` — collect the `200 application/pdf` bytes
//!   when done; `404` for an unknown / expired id; `409 Conflict` when not yet
//!   ready (the poll route is how a client waits).
//!
//! A job id is the only thing that addresses a job: 128-bit CSPRNG, and an
//! unknown, malformed or expired one is a flat `404`. This server has one
//! trust domain: anything that reaches these routes is already inside the
//! network boundary that is its only one.

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::jobs::{JobId, JobRecord, JobState};
use crate::routes::render::RenderRequest;
use crate::AppState;

/// The `202` body returned by `POST /render/jobs`.
#[derive(Serialize)]
struct SubmitAccepted {
    /// The opaque job id (also echoed in the `Location` header).
    job_id: String,
    /// Always `"queued"` at submit time.
    status: &'static str,
}

/// The `GET /render/jobs/{id}` poll body.
#[derive(Serialize)]
struct JobStatusBody {
    /// The job id (echoed for convenience).
    job_id: String,
    /// `queued | running | done | failed`.
    status: &'static str,
    /// On `done`: the byte length of the result PDF.
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<usize>,
    /// On `done`: the SHA-256 (lowercase hex) of the result, so a client can
    /// verify what `…/result` returns.
    #[serde(skip_serializing_if = "Option::is_none")]
    content_hash: Option<String>,
    /// On `done`: the media type `…/result` will answer with (Issue 469).
    /// Reported on the poll so a client can prepare its sink — pick a file
    /// extension, set a bucket's content type — before it fetches the bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<&'static str>,
    /// On `done`: where to collect the bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    result_location: Option<String>,
    /// On `failed`: the stable machine error code (e.g. `"engine_error"`) — the
    /// same code the sync route's error body would carry.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    /// On `failed`: the human-readable message (same text as the sync body).
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

/// `POST /render/jobs` — validate + pin + enqueue, return `202` immediately.
///
/// The render happens on a background worker; this handler never touches the
/// engine, so it returns long before the render could plausibly complete.
pub async fn submit_job(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<RenderRequest>,
) -> Result<Response, ApiError> {
    // Validate + pin + enqueue (no render). A bad submit (missing assets, bad
    // options) fails here with the same status the sync route would return; a
    // full queue is a 429 (no job created).
    let id = state.jobs.submit(&state, req).await?;
    let location = format!("/render/jobs/{id}");
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(SubmitAccepted {
            job_id: id.to_string(),
            status: JobState::Queued.as_str(),
        }),
    )
        .into_response())
}

/// `GET /render/jobs/{id}` — poll the job's status.
///
/// An unknown / expired id is `404`, the same outcome whether the id was never
/// minted, is malformed, or its retention window elapsed; see `lookup_job`.
pub async fn poll_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (id, mut rec) = lookup_job(&state, &id)?;

    let mut body = JobStatusBody {
        job_id: id.to_string(),
        status: rec.state.as_str(),
        size: None,
        content_hash: None,
        content_type: None,
        result_location: None,
        error: None,
        message: None,
    };
    // Issue 473 — the diagnostics of a finished render, reported on the poll
    // as well as on the collect. The poll is where a client decides what to
    // do with the artifact, so making it read the bytes first just to learn
    // the render substituted a font would be the wrong way round.
    //
    // Issue 475 — read off the RECORD rather than the result, which is what
    // lets a `failed` poll carry them too: `result` and `error` are
    // alternatives, so anything hanging off the result was unreachable for
    // exactly the failures where it matters most. Taken by value (`Arc`
    // clone, one refcount bump) so the poll — the hottest route on this
    // surface, hit in a loop by every waiting client — costs what it did
    // before.
    let diagnostics = std::sync::Arc::clone(&rec.diagnostics);
    match rec.state {
        JobState::Done => {
            if let Some(result) = rec.result.take() {
                // `size`/`content_hash` are lightweight metadata held in the
                // record — the poll never materialises a durable result's bytes.
                body.size = Some(result.size);
                body.content_hash = Some(result.content_hash);
                body.content_type = Some(result.content_type);
                body.result_location = Some(format!("/render/jobs/{id}/result"));
            }
        }
        JobState::Failed => {
            if let Some(err) = rec.error {
                body.error = Some(err.code);
                body.message = Some(err.message);
            }
        }
        JobState::Queued | JobState::Running => {}
    }
    let mut response = (StatusCode::OK, Json(body)).into_response();
    // Stamped unconditionally from the one field, so `done` and `failed` are
    // served by the same line: a `failed` poll carries the error code in the
    // body AND what the render saw in the header.
    crate::diagnostics::stamp(&mut response, &diagnostics);
    Ok(response)
}

/// `GET /render/jobs/{id}/result` — collect the rendered bytes.
///
/// - `done` → `200` carrying the artifact under the media type the render
///   produced — `application/pdf`, or `image/png` / `image/jpeg` for a raster
///   job (Issue 469). Byte-identical to the same request on `POST /render`.
/// - unknown / expired id → `404` (see `lookup_job`).
/// - not yet ready (`queued`/`running`) or `failed` → `409 Conflict` (poll the
///   status route to wait / read the failure).
///
/// The lookup happens **before** any result is materialised, so an unknown id
/// never causes a durable-store fetch.
pub async fn job_result(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (id, rec) = lookup_job(&state, &id)?;

    match rec.state {
        JobState::Done => {
            let result = rec.result.ok_or_else(|| ApiError::Internal {
                message: "job is done but holds no result".to_owned(),
            })?;
            // Inline results return their in-RAM bytes; durable results (Issue
            // 444) are fetched from the asset store by the content hash the
            // worker stored them under — read off the record, so the write and
            // the read address the same key by construction. The pin held by
            // the record guarantees a durable result was retained for the
            // record's life, so a miss here is a genuine backend loss → 500.
            let bytes =
                state
                    .jobs
                    .result_bytes(&result)
                    .await
                    .ok_or_else(|| ApiError::Internal {
                        message: "durable result bytes are no longer available".to_owned(),
                    })?;
            // Issue 469 — the type the worker actually produced, recorded on
            // the result. Hard-coding `application/pdf` here is what kept the
            // async route PDF-only: a PNG job would have handed back image
            // bytes labelled as a PDF, which is the mislabelling GH#20 was
            // filed about, rebuilt on this route.
            let mut response = (
                StatusCode::OK,
                [(header::CONTENT_TYPE, result.content_type)],
                bytes,
            )
                .into_response();
            // Issue 473 — the async collect answers with opaque bytes, so
            // the header is the only carrier here too. The diagnostics were
            // recorded on the record at `mark_done`; the render itself is
            // long over by the time this route runs.
            crate::diagnostics::stamp(&mut response, &rec.diagnostics);
            Ok(response)
        }
        // Not ready yet, or terminally failed — the bytes don't exist. Reflect
        // that as 409 so the client polls the status route rather than treating
        // a transient "not ready" as a permanent 404.
        JobState::Queued | JobState::Running | JobState::Failed => {
            let mut response = (
                StatusCode::CONFLICT,
                Json(NotReadyBody {
                    error: "not_ready",
                    status: rec.state.as_str(),
                    message: format!(
                        "job is {}; poll GET /render/jobs/{id} until status is done",
                        rec.state.as_str()
                    ),
                }),
            )
                .into_response();
            // Issue 475 — a `failed` collect carries the same header its poll
            // does, rather than being the one shape that answers about this
            // job and says nothing. Empty (so: no header at all) while the job
            // is still queued or running, which is what "nothing to report
            // yet" honestly means.
            crate::diagnostics::stamp(&mut response, &rec.diagnostics);
            Ok(response)
        }
    }
}

/// The `409` body for a result collected before the job is `done`.
#[derive(Serialize)]
struct NotReadyBody {
    error: &'static str,
    status: &'static str,
    message: String,
}

/// Resolve a raw `{id}` path segment to its job, or `404`.
///
/// The single lookup both read routes use. A segment that is not a well-formed
/// job id (so cannot be one we minted) and an id with no record (never minted,
/// or reaped at `OTISK_JOB_RETENTION_MS`) return the *same*
/// [`ApiError::JobNotFound`] from the *same* `return`, so the response is
/// byte-identical (same `404`, same `{ "error": "job_not_found", … }` body,
/// same headers). The denial is logged server-side only.
fn lookup_job(state: &AppState, raw_id: &str) -> Result<(JobId, JobRecord), ApiError> {
    let Some((id, rec)) =
        JobId::parse(raw_id).and_then(|id| state.jobs.store().get(&id).map(|rec| (id, rec)))
    else {
        tracing::debug!(
            job_id = %raw_id,
            "job lookup denied: unknown, malformed or expired job id"
        );
        return Err(ApiError::JobNotFound);
    };
    Ok((id, rec))
}
