//! Content-addressed asset endpoints.
//!
//! - `HEAD /assets/{sha256}` → `200` present / `404` absent (lets a client
//!   skip re-uploading a known asset).
//! - `PUT  /assets/{sha256}` → store raw body; verify `sha256(body) == key`
//!   (`400` mismatch); `201` new / `200` already-present (idempotent); `413`
//!   over the per-asset cap.
//!
//! A single asset per request means the (large) bytes are bounded by the
//! per-asset `DefaultBodyLimit` and stream straight into the store — we never
//! buffer the whole render set.
//!
//! ## Whose asset?
//!
//! Everyone's: the store is one content-addressed keyspace. Issue 459 once
//! namespaced it per tenant so `HEAD` could not answer "has *anyone* uploaded
//! this?"; Issue 487 removed tenancy, and with a single trust domain the
//! question has no one to leak to. Anything reaching these routes is already
//! inside the network boundary that is this server's only one.

use axum::extract::{Path, State};
use axum::http::StatusCode;

use crate::error::ApiError;
use crate::extract::ApiBytes;
use crate::hash::Sha256Hex;
use crate::store::{AssetStore, PutOutcome, StoreKey};
use crate::AppState;

/// `HEAD /assets/{sha256}` — presence check.
///
/// A malformed key can never be present, so it returns `404` (not `400`):
/// HEAD has no body to carry a structured error, and "absent" is the honest
/// answer for a key the store could never hold.
pub async fn head_asset(State(state): State<AppState>, Path(key): Path<String>) -> StatusCode {
    // `.await` isn't allowed in a match guard, so resolve presence first.
    match Sha256Hex::parse(&key) {
        Some(h) if state.store.contains(&StoreKey::shared(h.clone())).await => StatusCode::OK,
        _ => StatusCode::NOT_FOUND,
    }
}

/// `PUT /assets/{sha256}` — upload + content-verify + store.
///
/// The `DefaultBodyLimit` for this route (set to `OTISK_MAX_ASSET_BYTES` in
/// the router) means an over-cap body is rejected with a structured `413`
/// (via [`ApiBytes`]) *before* the whole body is buffered — a clean cap,
/// never an OOM. By the time we're here the body fits, so we hash it and
/// compare to the path key.
///
/// The write goes through the fallible [`AssetStore::try_put`]: a durable
/// backend that cannot persist the bytes is a `503 store_unavailable`, never
/// a `201` for an upload that would silently vanish on cache eviction or
/// restart.
///
pub async fn put_asset(
    State(state): State<AppState>,
    Path(key): Path<String>,
    ApiBytes(body): ApiBytes,
) -> Result<StatusCode, ApiError> {
    let expected =
        Sha256Hex::parse(&key).ok_or_else(|| ApiError::InvalidHashKey { key: key.clone() })?;
    let actual = Sha256Hex::of(&body);
    if actual != expected {
        return Err(ApiError::HashMismatch {
            expected: expected.to_string(),
            actual: actual.to_string(),
        });
    }
    let key = StoreKey::shared(expected);
    let outcome = state.store.try_put(key, body).await?;
    Ok(match outcome {
        PutOutcome::Created => StatusCode::CREATED,
        PutOutcome::AlreadyPresent => StatusCode::OK,
    })
}
