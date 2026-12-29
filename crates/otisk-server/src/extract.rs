//! Request extractors that route axum's built-in rejections through the
//! central [`ApiError`] map, so *every* non-2xx body — including the `413`
//! from a `DefaultBodyLimit` overrun and the `400` from malformed JSON — has
//! the same structured `{ error, message }` shape. Without these wrappers,
//! axum's stock `Json`/`Bytes` extractors answer those failures with plain
//! text bodies, silently violating the error contract `error.rs` documents.

use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::Json;
use bytes::Bytes;
use serde::de::DeserializeOwned;

use crate::error::{ApiError, BodyKind};
use crate::AppState;

/// [`Json`] with [`ApiError`] rejections: an over-cap body maps to the
/// structured `413` ([`ApiError::PayloadTooLarge`], `kind: Render` — both
/// JSON routes are capped by `OTISK_MAX_RENDER_BODY_BYTES`) and any parse
/// failure to the structured `400` ([`ApiError::BadRequest`]).
pub struct ApiJson<T>(pub T);

impl<T> FromRequest<AppState> for ApiJson<T>
where
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(map_json_rejection(
                &rejection,
                state.config.max_render_body_bytes,
            )),
        }
    }
}

/// Map a [`JsonRejection`] to the structured error. The length-limit overrun
/// surfaces (wrapped) as a `413`-status rejection; everything else — bad
/// JSON syntax, a type mismatch, a missing `content-type` — is the client's
/// `400`.
fn map_json_rejection(rejection: &JsonRejection, limit_bytes: usize) -> ApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::PayloadTooLarge {
            limit_bytes,
            kind: BodyKind::Render,
        }
    } else {
        ApiError::BadRequest {
            reason: rejection.body_text(),
        }
    }
}

/// [`Bytes`] with [`ApiError`] rejections, for the raw asset upload: an
/// over-cap body maps to the structured `413` (`kind: Asset`, capped by
/// `OTISK_MAX_ASSET_BYTES`); any other body-read failure is a `400`.
pub struct ApiBytes(pub Bytes);

impl FromRequest<AppState> for ApiBytes {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        match Bytes::from_request(req, state).await {
            Ok(bytes) => Ok(Self(bytes)),
            Err(rejection) => Err(map_bytes_rejection(
                &rejection,
                state.config.max_asset_bytes,
            )),
        }
    }
}

/// Map a [`BytesRejection`] to the structured error (the `413`/`400` split,
/// same rule as [`map_json_rejection`]).
fn map_bytes_rejection(rejection: &BytesRejection, limit_bytes: usize) -> ApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::PayloadTooLarge {
            limit_bytes,
            kind: BodyKind::Asset,
        }
    } else {
        ApiError::BadRequest {
            reason: rejection.body_text(),
        }
    }
}
