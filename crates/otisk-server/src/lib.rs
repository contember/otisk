//! `otisk-server`: an HTTP service wrapping the native [`otisk::Engine`].
//!
//! An internal, synchronous request→PDF service: the browser drives a live
//! preview with `@otisk/preview` (WASM) and, on commit, POSTs the **same**
//! `(html, css, assets)` to this server, which returns the print-ready
//! PDF/X-4. Preview and final render share the same engine core and the same
//! pure-Rust colour code, so they agree on layout and colour by
//! construction; what differs is what each build offers (the preview bundle
//! deliberately carries no CMYK / PDF/X-4 export).
//!
//! Assets are content-addressed (SHA-256): upload is decoupled from render
//! (`PUT /assets/{sha256}`), and the render body references assets by hash so
//! it stays small regardless of asset weight.
//!
//! ## Module map
//! - [`callback`]: the async-job webhook deliverer **and** the outbound-egress
//!   (SSRF) policy that contains it; the server's only egress path, off by
//!   default.
//! - [`config`]: env-driven configuration (incl. `OTISK_STORE_BACKEND`).
//! - [`pages`]: page counting for the `OTISK_MAX_PAGES` ceiling.
//! - [`store`]: the [`store::AssetStore`] trait + its backends (in-memory
//!   LRU, durable disk CAS, and the [`store::TieredStore`] hot-cache compose).
//! - [`resolver`]: populate the engine's `InMemoryResolver` from the store.
//! - [`routes`]: the `/healthz`, `/assets/{sha256}`, `/render` handlers, plus
//!   the async `/render/jobs` submit/poll/collect handlers.
//! - [`jobs`]: the async render-job store + worker pool (polling, optional
//!   completion webhooks, optional durable result bytes).
//! - [`error`]: the single error → HTTP-status mapping.
//! - [`diagnostics`]: the `POST /render` diagnostics channel, the
//!   success-path counterpart of [`error`]. One response header carries
//!   what the render did that the caller did not ask for (an ignored
//!   option, a substituted font, a truncated overflow) through all three
//!   response shapes, two of which have no JSON body to put it in.
//!
//! ## Trust model
//!
//! **No authentication, and no per-caller accounting.** Identity, metering
//! and billing are a service in front of this one, not part of a render
//! engine. This server has **one trust domain** (whatever can reach it is
//! trusted to use it) and the network boundary in front of it is the only
//! boundary there is. A job id is the only thing that addresses a job. What
//! the server does enforce are the ceilings that bound what ONE DOCUMENT can
//! do to the process (`OTISK_MAX_PAGES`, `OTISK_MAX_RASTER_PIXELS`, the
//! concurrency and asset-byte caps, the body limits, the render timeout, the
//! bounded job queue): self-protection, not a budget.
//!
//! Not built: CORS, and signed (HMAC) callbacks.

pub mod callback;
pub mod config;
pub mod diagnostics;
pub mod error;
pub mod extract;
pub mod hash;
pub mod jobs;
pub mod pages;
/// Issue 469 — PNG / JPEG encoding for the raster output formats.
mod raster;
pub mod resolver;
pub mod routes;
pub mod store;
mod zip;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::{get, head, post, put};
use axum::Router;
use tokio::sync::Semaphore;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;
use tracing::Span;

use crate::callback::{CallbackDelivery, CallbackPolicy};
use crate::config::Config;
use crate::jobs::{JobSystem, MemoryJobStore};
use crate::store::{
    AssetStore, DiskStore, MemoryStore, Pinnable, SharedStore, StoreError, TieredStore,
};

/// Issue 472 — the revision of the **HTTP surface** this build serves,
/// reported on `GET /healthz` as `http_surface_revision`.
///
/// **Bump this in the same commit that changes the surface.** "Changes the
/// surface" means any trigger in the HTTP-breaking list of
/// [`docs/versioning.md`](https://github.com/contember/otisk/blob/main/docs/versioning.md)
/// §1.5 — a request that previously succeeded now fails, a response field
/// removed or retyped, a status code changed for an unchanged request, an
/// error `code` renamed. Purely additive changes (a new optional request
/// field, a new response field, a new error `code` on a new condition) do
/// **not** bump it: a consumer built against revision *n* keeps working, and
/// bumping on additions would train callers to ignore the number.
///
/// **Why this is not `option_env!`-injected like [`otisk::ENGINE_VERSION`].**
/// That constant answers "which build am I running", so it has to come from
/// the release tag. This one answers "which *contract* does this build
/// serve", which is a property of the source tree and is decided by the
/// author of the change — a reviewer can see the bump in the diff next to
/// the change that earned it. Injecting it would put the one fact a human
/// must assert back into the build system.
///
/// **Why an integer and not a semver triple.** It answers exactly one
/// question — *is this the surface I was built against?* — and a triple
/// invites a compatibility-range argument this service is far too young to
/// have.
///
/// **Revision 1** was the surface documented in `docs/http-api.md` as of
/// v1.7.0, and still the surface after Issue 473, which downgraded the
/// raster-only `POST /render` refusals to diagnostics, gave the two
/// surviving raster refusals their own error `code`s, and added the
/// `X-Render-Diagnostics` header — all of which land in §1.5.2's
/// non-breaking list (a widening, a generic `code` refined into a specific
/// one, a new response header). A consumer built against revision 1 keeps
/// working, unchanged; that is the test, not "did anything about `/render`
/// change".
///
/// Issue 475 did not move it either: it put that same header on the
/// **failure** responses. §1.5.2's "new response headers" clause covers a
/// header on an error response for the reason recorded there — a header adds
/// no field to a body, so no body changed shape, no status moved and no
/// `code` was renamed. A client that does not read the header sees a
/// byte-identical response.
///
/// **Revision 3** is what this build serves. v3.7.0 moved it: a stylesheet
/// or `style` attribute that nests more than 64 levels, or a selector with
/// more than 256 combinators, used to render and is now a
/// `500 engine_error`. A lowered limit is a §1.5.1 trigger.
///
/// **Revision 2** came with v2.1.0 (Issue 487): authentication and per-tenant metering left the server, removing
/// `401 unauthorized`, the `429` / `403` quota `code`s, the `retry_after`
/// field on `ErrorBody` and the `X-Quota-*` / `Retry-After` headers. Removals
/// are §1.5.1 triggers, so the number moved and `CHANGELOG.md` names the
/// break — the two halves clause 1 trades for letting an HTTP break ship in a
/// minor. Note that the revision is a **compatibility** number: revision 2 is
/// not "the surface with 473's diagnostics in it" — those are in every build
/// that serves 1 as well.
///
/// The number is repeated in prose in `docs/versioning.md` §1.5.3 and
/// `docs/http-api.md`, because that is where a consumer reads the value to
/// compile into its boot check; those statements are gated against this
/// constant by `the_docs_state_the_revision_this_build_serves`
/// (`crates/otisk-server/tests/http_surface.rs`), after they drifted a full
/// revision behind it (GH #24).
///
/// Earlier surfaces are deliberately **not** numbered retroactively: no
/// build before Issue 472 reports the field at all, so a retroactive number
/// would be a history nothing can be asserted against. A consumer that
/// reads no `http_surface_revision` is talking to a **pre-472 build** and
/// should treat the surface as unknown, not as revision 0.
pub const HTTP_SURFACE_REVISION: u32 = 3;

/// Shared application state, cloned into every request task. The `Arc`s make
/// the clone cheap; the store + semaphore are the real shared singletons.
#[derive(Clone)]
pub struct AppState {
    /// The content-addressed asset store. A [`SharedStore`] wraps whichever
    /// backend `OTISK_STORE_BACKEND` selected (memory / disk + hot cache),
    /// behind an `Arc` so it can hand a `PinGuard` the eviction tier — the
    /// handlers see one concrete type and never name a backend.
    pub store: Arc<SharedStore>,
    /// The global cap on renders in flight in the blocking pool
    /// (`OTISK_MAX_CONCURRENT_RENDERS`).
    ///
    /// This caps render *count* only — it does NOT bound memory on its own
    /// (each admitted render still copies its full asset set), which is what
    /// [`render_asset_budget`](Self::render_asset_budget) is for. The async job
    /// workers (Issue 437) admit through this SAME semaphore, so sync and async
    /// share one in-flight render-count cap and neither path can be used to get
    /// more of the pool than the other.
    pub render_admission: Arc<Semaphore>,
    /// Bounds the total in-flight render asset-copy **bytes** (permits counted
    /// in KiB — see [`RENDER_ASSET_BUDGET_UNIT`](crate::routes::render::RENDER_ASSET_BUDGET_UNIT)).
    /// Every render — sync and async — reserves its referenced-asset byte size
    /// here before copying those assets into a private resolver, so the sum of
    /// all concurrent copies can never exceed `OTISK_MAX_RENDER_ASSET_BYTES`
    /// regardless of how many renders the count semaphore admits. This is the
    /// bound that actually limits peak asset-copy memory.
    pub render_asset_budget: Arc<Semaphore>,
    /// The async render-job subsystem (Issue 437): an in-memory job/result
    /// store (TTL'd by `OTISK_JOB_RETENTION_MS`) plus a background worker pool
    /// draining a FIFO queue. Workers admit through the same
    /// [`render_admission`](Self::render_admission). Cloned into every request
    /// task like the rest of the state. A job id is the only thing that
    /// addresses a job: this server has one trust domain (Issue 487), so any
    /// caller that can reach the route can poll any job whose id it holds.
    pub jobs: JobSystem,
    /// Resolved configuration (caps, timeout, bind).
    pub config: Config,
    /// Issue 464 — fonts from `OTISK_FONT_DIR`, read and parsed **once**
    /// at startup and shared (`Arc`-ed bytes) with every per-request
    /// engine. Loading them per render would re-walk the directory and
    /// re-parse every face on the hot path. Empty when the knob is unset,
    /// which is the pre-464 behaviour byte-for-byte.
    pub fonts: Arc<Vec<otisk::options::RegisteredFont>>,
    /// GH #174 — SHA-256 over the families and bytes of [`Self::fonts`],
    /// computed once with them. It goes into the input digest
    /// (`x-otisk-input-sha256`), because the fonts a server registers shape
    /// the layout as much as the request does: two servers with different
    /// font directories must not report the same digest for one request.
    pub fonts_fingerprint: Arc<str>,
}

/// GH #174 — the fingerprint of the registered fonts, in registration
/// order: each family and its bytes, length-prefixed, through SHA-256.
fn fonts_fingerprint(fonts: &[otisk::options::RegisteredFont]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for font in fonts {
        hasher.update((font.family.len() as u64).to_be_bytes());
        hasher.update(font.family.as_bytes());
        hasher.update((font.bytes.len() as u64).to_be_bytes());
        hasher.update(font.bytes.as_slice());
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl AppState {
    /// Build fresh state from `config`, constructing the asset-store backend
    /// `OTISK_STORE_BACKEND` selected.
    ///
    /// # Errors
    ///
    /// Returns a [`StoreError`] if the backend is misconfigured — an unknown
    /// backend name or a disk root that can't be created/written. This is a
    /// **fail-fast at startup**: a production misconfig aborts the process with
    /// a clear message rather than silently falling back to a different (or
    /// empty) store.
    /// # Panics
    ///
    /// Spawns the async job workers via [`tokio::spawn`], so it must be called
    /// from within a tokio runtime context (the binary's `serve` and the
    /// `#[tokio::test]` harness both satisfy this).
    pub fn new(config: Config) -> Result<Self, StoreError> {
        // Issue 487 removed authentication. A deployment that still configures
        // it is told so here, before anything binds a port — see
        // `config::check_removed_env` for why this aborts rather than warns.
        crate::config::check_removed_env(|k| std::env::var(k).ok()).map_err(|source| {
            StoreError {
                backend: "config",
                source,
            }
        })?;
        let store = Arc::new(build_store(&config)?);
        // One global semaphore: the hard ceiling on renders in flight, shared
        // by the sync route and the job workers.
        let render_admission = Arc::new(Semaphore::new(config.max_concurrent_renders));
        // Issue 464 — read the operator's font directory ONCE. A bad path
        // is not fatal: the service still renders with the bundled faces,
        // which is strictly better than refusing to boot over a font knob.
        // `EngineBuilder::with_font_dir` is reused so the CLI, the server
        // and any embedder agree on which files count as fonts and on the
        // family name each face is registered under.
        //
        // GH #63 — a font the walk could not use is no longer dropped in
        // silence. The per-render `W0035` / `W0036` route does not reach
        // this deployment: the service reads the directory once here and
        // hands the *faces* to per-request engines, so the builder that
        // recorded the skips never renders anything. It logs them
        // instead, at startup, where an operator can act on them — both
        // the per-file skips and the whole-directory refusal it used to
        // swallow with `unwrap_or_default`. Still not fatal: refusing to
        // boot over a font knob is worse than booting with the bundled
        // faces, and now the log says which it is.
        let fonts: Vec<otisk::options::RegisteredFont> = match &config.font_dir {
            Some(dir) => match otisk::Engine::builder().with_font_dir(dir) {
                Ok(builder) => {
                    for skipped in builder.skipped_font_files() {
                        tracing::warn!(
                            path = %skipped.path,
                            reason = %skipped.reason.detail(),
                            "OTISK_FONT_DIR: font file skipped; it provisions no family",
                        );
                    }
                    // The whole-directory verdict, logged after the
                    // per-file lines it summarises: "none of them
                    // worked" is what an operator acts on, and counting
                    // the lines above against the directory's contents
                    // is not something a log reader should have to do.
                    // v2.3.0 moved this off `Err` (see
                    // `with_font_dir`); it lands on the same
                    // not-fatal-but-loud footing the read failure below
                    // already had.
                    for unusable in builder.font_dirs_without_families() {
                        tracing::warn!(
                            dir = %unusable.path,
                            candidates = unusable.candidates,
                            detail = %unusable.detail,
                            "OTISK_FONT_DIR provisioned no families at all; \
                             rendering with the bundled faces only",
                        );
                    }
                    builder.registered_fonts().to_vec()
                }
                Err(err) => {
                    tracing::warn!(
                        dir = %dir.display(),
                        %err,
                        "OTISK_FONT_DIR could not be used; rendering with the bundled faces only",
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        // The in-flight asset-copy byte budget as a semaphore whose permits are
        // KiB (so a multi-GB budget stays under tokio's u32 `acquire_many`
        // ceiling — see `RENDER_ASSET_BUDGET_UNIT`). Capacity is the budget in
        // KiB, computed via the SAME `asset_budget_permits` the admission check
        // uses so the boundary is exactly consistent, clamped to [1, u32::MAX]:
        // ≥1 so a no-asset render can always acquire its zero permits, and
        // ≤u32::MAX so `acquire_many` can express the whole budget.
        let budget_units =
            crate::routes::render::asset_budget_permits(config.max_render_asset_bytes)
                .clamp(1, u64::from(u32::MAX));
        let render_asset_budget = Arc::new(Semaphore::new(budget_units as usize));
        // The async job subsystem: an in-memory, TTL'd job store plus a worker
        // pool that drains the queue against the SHARED render semaphore, so
        // async + sync renders never jointly exceed the cap.
        let job_store = Arc::new(MemoryJobStore::new(
            config.job_retention_ms,
            config.job_inflight_ttl_ms,
        ));
        // Issue 444: where finished result PDF bytes live. `memory` (default)
        // keeps them inline in the job record (437, byte-for-byte); `shared`
        // re-points them at the durable `OTISK_STORE_*` asset store keyed by
        // content hash. An unknown value is a hard startup error (loud, never a
        // silent fallback), matching `OTISK_STORE_BACKEND`'s contract.
        let result_store: Option<Arc<SharedStore>> = match config.job_result_store.as_str() {
            "memory" => None,
            "shared" => Some(Arc::clone(&store)),
            other => {
                return Err(StoreError {
                    backend: "config",
                    source: format!(
                    "unknown OTISK_JOB_RESULT_STORE {other:?}; expected \"memory\" or \"shared\""
                ),
                })
            }
        };
        // `shared` over the in-memory asset backend is a degenerate combo: the
        // result bytes never leave RAM (no restart durability — the whole point
        // of `shared`), yet they now also count against the asset store's LRU
        // byte budget and are pinned for each job's life, adding a second
        // eviction pressure for no gain. Warn loudly; a `disk`/`s3` asset
        // backend is required for durability.
        if config.job_result_store == "shared" && config.store_backend == "memory" {
            tracing::warn!(
                "OTISK_JOB_RESULT_STORE=shared with OTISK_STORE_BACKEND=memory gives no \
                 restart durability (result bytes stay in RAM) while adding the asset-store \
                 LRU as a second eviction pressure on results; use a disk/s3 asset backend \
                 for durability, or leave OTISK_JOB_RESULT_STORE=memory (the default)."
            );
        }
        // Issue 443: the outbound callback subsystem. `OTISK_CALLBACK_ALLOW`
        // unset/empty → `None` → the server has NO egress path at all (a submit
        // carrying `callback_url` is a 400, and no HTTP client is ever
        // constructed). This is the deny-by-default posture, and it is why an
        // existing deployment that never sets the variable is byte-for-byte on
        // the Issue 437 polling path. A malformed allow-list entry is a hard
        // startup error, like every other misconfigured knob here — a typo in a
        // security control must never silently change the policy.
        let callback = match CallbackPolicy::from_config(&config) {
            Ok(Some(policy)) => {
                tracing::info!(
                    entries = config.callback_allow.len(),
                    "async-job callbacks enabled (OTISK_CALLBACK_ALLOW)"
                );
                Some(Arc::new(CallbackDelivery::new(
                    policy,
                    config.callback_max_inflight,
                )))
            }
            Ok(None) => None,
            Err(source) => {
                return Err(StoreError {
                    backend: "config",
                    source,
                })
            }
        };
        let jobs = JobSystem::spawn(
            job_store,
            &store,
            result_store,
            &render_admission,
            &render_asset_budget,
            config.job_workers,
            crate::jobs::WorkerLimits {
                render_timeout_ms: config.render_timeout_ms,
                max_raster_pixels: config.max_raster_pixels,
                max_raster_total_pixels: config.max_raster_total_pixels,
                max_pages: config.max_pages,
            },
            config.job_queue_max,
            callback,
        );
        Ok(Self {
            store,
            render_admission,
            render_asset_budget,
            jobs,
            fonts_fingerprint: fonts_fingerprint(&fonts).into(),
            fonts: Arc::new(fonts),
            config,
        })
    }

    /// The `dyn AssetStore` view, for handlers that only need the trait.
    #[must_use]
    pub fn store(&self) -> &dyn AssetStore {
        self.store.as_ref()
    }
}

/// Resolve `config.store_backend` into a [`SharedStore`].
///
/// - `memory` (default) — the v1 bounded in-memory LRU; identical behaviour to
///   before Issue 435.
/// - `disk` — a durable content-addressed directory at `store_disk_root`,
///   fronted by the in-memory LRU as a read-through hot cache (a
///   [`TieredStore`]). The cache tier owns eviction-pinning.
/// - `s3` — an object-store (S3 / Cloudflare R2 / MinIO) backing, fronted by the
///   in-memory LRU hot cache (a [`TieredStore`]), exactly like `disk`. Requires
///   the `s3` cargo feature; without it, selecting `s3` is a hard startup error
///   (the default build pulls no cloud SDK — Issue 435 contract).
/// - anything else — a hard startup error naming the bad value.
fn build_store(config: &Config) -> Result<SharedStore, StoreError> {
    match config.store_backend.as_str() {
        "memory" => Ok(SharedStore::memory(config.store_max_bytes)),
        "disk" => {
            let disk = DiskStore::open(&config.store_disk_root)?;
            // Hot cache (also the pin tier) over the durable disk backing.
            let cache = Arc::new(MemoryStore::new(config.store_max_bytes));
            let tiered = TieredStore::new(
                Arc::clone(&cache) as Arc<dyn AssetStore>,
                Arc::new(disk) as Arc<dyn AssetStore>,
            );
            tracing::info!(
                root = %config.store_disk_root.display(),
                "asset store: disk (CAS) + in-memory hot cache"
            );
            Ok(SharedStore::new(
                Arc::new(tiered) as Arc<dyn AssetStore>,
                cache as Arc<dyn Pinnable>,
            ))
        }
        "s3" => build_s3_store(config),
        other => Err(StoreError {
            backend: "config",
            source: format!(
                "unknown OTISK_STORE_BACKEND {other:?}; expected \"memory\", \"disk\", or \"s3\""
            ),
        }),
    }
}

/// Construct the `s3` backend (Issue 442): an `object_store`-backed
/// [`S3Store`](crate::store::S3Store) over Cloudflare R2 / S3 / MinIO, fronted
/// by the in-memory LRU hot cache as a [`TieredStore`] (the cache tier owns
/// eviction-pinning; the object store never evicts). The bucket is required;
/// orphan GC is delegated to a bucket lifecycle policy (no in-process sweep).
#[cfg(feature = "s3")]
fn build_s3_store(config: &Config) -> Result<SharedStore, StoreError> {
    use crate::store::S3Store;

    if config.store_s3.bucket.is_empty() {
        return Err(StoreError {
            backend: "s3",
            source: "OTISK_STORE_S3_BUCKET is required for OTISK_STORE_BACKEND=s3".to_owned(),
        });
    }
    let s3 = S3Store::from_config(&config.store_s3)?;
    let cache = Arc::new(MemoryStore::new(config.store_max_bytes));
    let tiered = TieredStore::new(
        Arc::clone(&cache) as Arc<dyn AssetStore>,
        Arc::new(s3) as Arc<dyn AssetStore>,
    );
    tracing::info!(
        bucket = %config.store_s3.bucket,
        endpoint = config.store_s3.endpoint.as_deref().unwrap_or("(aws default)"),
        "asset store: s3/object-store + in-memory hot cache"
    );
    Ok(SharedStore::new(
        Arc::new(tiered) as Arc<dyn AssetStore>,
        cache as Arc<dyn Pinnable>,
    ))
}

/// Without the `s3` feature, selecting `OTISK_STORE_BACKEND=s3` is a hard
/// startup error — the default build pulls no cloud SDK (Issue 435 contract),
/// so the backend simply isn't compiled in. The misconfig is loud, never a
/// silent fallback.
#[cfg(not(feature = "s3"))]
fn build_s3_store(_config: &Config) -> Result<SharedStore, StoreError> {
    Err(StoreError {
        backend: "s3",
        source: "the s3/object-store backend is not compiled in; rebuild otisk-server with \
                 --features s3, or use OTISK_STORE_BACKEND=memory or disk"
            .to_owned(),
    })
}

/// Build the axum [`Router`] with all routes, body limits, and middleware
/// wired. Pure function of `state` — integration tests drive this with
/// `tower::ServiceExt::oneshot`, no real socket required.
///
/// Body limits are set **explicitly per route group** (the spec calls this
/// out): the `/render` JSON route gets the small render cap, while
/// `PUT /assets` gets the large per-asset cap. axum's stock 2 MB default is
/// overridden on both so the contract is auditable here rather than implicit.
///
/// The Issue 458 limiter is attached the same way — **per method router**, on
/// exactly the three expensive routes (`POST /render`, `POST /render/jobs`,
/// `PUT /assets`) — so `HEAD /assets` (a cheap presence probe) and the job
/// poll/collect routes are untouched: metering a poll would punish the very
/// clients that use the async path correctly. Each is layered *after* its
/// `DefaultBodyLimit`, which makes the limiter the **outer** of the two: an
/// over-budget caller is refused before a 128 MB body is read.
pub fn build_app(state: AppState) -> Router {
    // Asset routes: HEAD has no body; PUT carries the (large) asset bytes and
    // gets the per-asset cap so an over-cap upload is a clean `413` before the
    // body is fully buffered.
    let asset_routes = Router::new()
        .route("/assets/{sha256}", head(routes::assets::head_asset))
        .route(
            "/assets/{sha256}",
            put(routes::assets::put_asset)
                .layer(DefaultBodyLimit::max(state.config.max_asset_bytes)),
        );

    // Render route: small JSON body cap — the body references assets by hash,
    // so it stays in the KB range.
    let render_routes = Router::new().route(
        "/render",
        post(routes::render::render)
            .layer(DefaultBodyLimit::max(state.config.max_render_body_bytes)),
    );

    // Async render-job routes (Issue 437): submit / poll / collect. The submit
    // body is the SAME `(html, css, assets, options)` JSON as `POST /render`,
    // so it gets the same body cap; the poll/collect routes carry no body.
    let job_routes = Router::new()
        .route(
            "/render/jobs",
            post(routes::jobs::submit_job)
                .layer(DefaultBodyLimit::max(state.config.max_render_body_bytes)),
        )
        .route("/render/jobs/{id}", get(routes::jobs::poll_job))
        .route("/render/jobs/{id}/result", get(routes::jobs::job_result));

    let routes = Router::new()
        .merge(asset_routes)
        .merge(render_routes)
        .merge(job_routes);

    Router::new()
        .route("/healthz", get(routes::health::healthz))
        .merge(routes)
        // The id + trace layers wrap EVERYTHING (incl. healthz) via `.layer`.
        // Per-request id: generate a UUID on ingress, propagate it to the
        // response so logs + clients can correlate.
        //
        // The audit layer (Issue 436, task 7; tenant added by Issue 456 task 6)
        // builds on `tower_http`'s `TraceLayer` so every request emits a
        // structured line correlated by the existing `x-request-id`:
        //   - on request: an `http_request` span with `method`, `uri`, the
        //     request id, and empty `tenant`/`key_id` slots; later events nest
        //     under it.
        //   - in `auth::require_token`: the resolved identity is *recorded* into
        //     those slots, so every event emitted while serving the request
        //     carries the tenant — and forwarded on the response extensions,
        //     because this layer sits OUTSIDE the auth `route_layer` and can no
        //     longer see the request.
        //   - on response: the response `status` + request `latency` + the
        //     `tenant` the request was attributed to (`-` for `/healthz`, which
        //     is unauthenticated and never carries an identity).
        // The bearer token is never a field here — auth logs only its outcome,
        // and the tenant / key id are ids, not secrets.
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|req: &axum::http::Request<axum::body::Body>| {
                    // The request id is attached by `SetRequestIdLayer` (an
                    // inner layer on ingress); surface it so the audit line
                    // correlates request → response.
                    let request_id = req
                        .headers()
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-");
                    tracing::info_span!(
                        "http_request",
                        method = %req.method(),
                        uri = %req.uri(),
                        request_id = %request_id,
                    )
                })
                .on_response(
                    |response: &axum::http::Response<_>, latency: Duration, _: &Span| {
                        tracing::info!(
                            status = response.status().as_u16(),
                            latency_ms = latency.as_millis(),
                            "request completed"
                        );
                    },
                ),
        )
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .with_state(state)
}

/// Bind to `config.bind`, serve the app, and shut down gracefully on SIGTERM /
/// Ctrl-C (draining in-flight renders so container rollouts don't drop
/// requests).
///
/// # Errors
///
/// Returns an [`std::io::Error`] if the asset-store backend is misconfigured
/// (fail-fast at startup — see [`AppState::new`]), the listener can't bind, or
/// the server loop fails.
pub async fn serve(config: Config) -> std::io::Result<()> {
    let bind = config.bind;
    // Fail fast on a misconfigured store backend before we bind a socket, so a
    // bad `OTISK_STORE_BACKEND` / unwritable disk root aborts startup loudly.
    let state = AppState::new(config).map_err(|e| {
        tracing::error!(error = %e, "startup refused; not binding a port");
        std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string())
    })?;
    let app = build_app(state);

    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(%bind, "otisk-server listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
}

/// Resolve when the process receives SIGTERM (orchestrator rollout) or Ctrl-C
/// (interactive). Either fires the graceful-shutdown drain.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => tracing::warn!(%err, "failed to install SIGTERM handler"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received Ctrl-C; draining in-flight renders"),
        () = terminate => tracing::info!("received SIGTERM; draining in-flight renders"),
    }
}

#[cfg(all(test, feature = "s3"))]
mod s3_build_tests {
    use super::*;
    use crate::config::S3Config;

    fn base_config() -> Config {
        let mut config = Config::from_env();
        config.store_backend = "s3".to_owned();
        config
    }

    #[test]
    fn s3_backend_requires_a_bucket() {
        // An empty OTISK_STORE_S3_BUCKET is a hard startup error in the s3 arm
        // (never a silent fallback to a different store).
        let mut config = base_config();
        config.store_s3 = S3Config::default(); // empty bucket
                                               // `SharedStore` (the Ok arm) is not `Debug`, so match rather than `expect_err`.
        let err = match build_store(&config) {
            Err(e) => e,
            Ok(_) => panic!("s3 with no bucket must fail fast, not build a store"),
        };
        assert_eq!(err.backend, "s3");
        assert!(
            err.to_string().contains("OTISK_STORE_S3_BUCKET"),
            "the error must name the missing bucket knob: {err}"
        );
    }

    #[test]
    fn s3_backend_builds_a_tiered_store_from_config() {
        // With a bucket + endpoint the s3 arm constructs the client (no network
        // on build) and composes the memory hot cache over it — the same
        // TieredStore shape the disk arm uses.
        let mut config = base_config();
        config.store_s3 = S3Config {
            bucket: "otisk-build-test".to_owned(),
            endpoint: Some("http://127.0.0.1:9000".to_owned()),
            region: Some("us-east-1".to_owned()),
            access_key_id: Some("test".to_owned()),
            secret_access_key: Some("test".to_owned()),
        };
        assert!(
            build_store(&config).is_ok(),
            "s3 arm must build a working tiered store from a valid config"
        );
    }
}
