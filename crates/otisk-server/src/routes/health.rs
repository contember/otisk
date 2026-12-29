//! `GET /healthz` — liveness/readiness. Does no engine work, touches no
//! store; a `200` means the process is up and the router is serving.
//! The container `HEALTHCHECK` hits this.
//!
//! Issue 467 — the response also carries the **engine version and build
//! identity**. A consumer runs the same compiler output through two
//! halves — `@otisk/preview` (WASM) in the browser and this service for
//! the print PDF — and relies on native↔WASM byte parity to make the
//! preview trustworthy. Those two are pinned independently (an npm
//! version on one side, an image tag on the other) and nothing enforced
//! that they match, so a skew voided the guarantee **silently**: the
//! preview is simply wrong and nothing fails. Reporting the version here
//! lets a caller assert parity at boot instead of trusting two
//! hand-edited pins.
//!
//! Issue 472 — the response also carries the **HTTP-surface revision**
//! ([`crate::HTTP_SURFACE_REVISION`]). `engine_version` answers *render
//! parity* ("will this build draw the same pixels as my WASM half?"); it
//! does not answer *request compatibility*, because the HTTP surface rides
//! along on the release tag with no contract of its own. Two builds can
//! agree on `engine_version` and still disagree about whether a given
//! request body is valid — which is exactly what happened twice in two
//! minors (`/healthz`'s body in 1.6.0, the raster-only render options in
//! 1.7.0). The revision is the second number, so a consumer can assert both
//! questions in the same boot-time check.
//!
//! The route stays **unauthenticated** (it is outside the protected
//! sub-router in `build_app`) — a parity check at startup must not need a
//! credential.

use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;

/// Body of a `GET /healthz` response.
#[derive(Debug, Serialize)]
pub struct Health {
    /// Always `"ok"` while the process is serving. Kept as a field (and
    /// first) so the response stays trivially greppable for liveness
    /// checks that predate the JSON body.
    pub status: &'static str,
    /// The engine version this build reports — the value a consumer
    /// asserts against the `@otisk/preview` version it has loaded.
    ///
    /// Tag-driven for a release (`1.5.0`); a developer or CI build
    /// reports `<cargo-version>+dev`, which is deliberately not a
    /// plausible release number.
    pub engine_version: &'static str,
    /// Exact build identity (commit sha) when one was injected at build
    /// time, else `"unknown"`. Two builds of one tag share a version but
    /// not necessarily bytes, so this is the stronger check.
    pub build: &'static str,
    /// Issue 472 — the revision of the HTTP surface this build serves; see
    /// [`crate::HTTP_SURFACE_REVISION`] for what bumps it.
    ///
    /// Added **last** on purpose: the field order is the serialisation
    /// order, and `status` staying first keeps the body trivially
    /// greppable for probes that predate the JSON body.
    pub http_surface_revision: u32,
    /// GH #174 — the layout report schema majors this server answers
    /// `format: "layout"` with (`otisk.layout/<major>`). A caller checks
    /// that the major it parses is listed before asking for a report.
    pub layout_report: &'static [u32],
}

/// Liveness probe. Always `200` while the process is serving.
pub async fn healthz() -> (StatusCode, Json<Health>) {
    (
        StatusCode::OK,
        Json(Health {
            status: "ok",
            engine_version: otisk::ENGINE_VERSION,
            build: otisk::ENGINE_BUILD,
            http_surface_revision: crate::HTTP_SURFACE_REVISION,
            layout_report: &[otisk::LayoutReport::SCHEMA_MAJOR],
        }),
    )
}
