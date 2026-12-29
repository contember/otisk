//! 12-factor configuration: every knob reads from an `OTISK_*` env var with a
//! sane default, so the container needs no config file.
//!
//! | Var                            | Default          | Meaning                                            |
//! |--------------------------------|------------------|----------------------------------------------------|
//! | `OTISK_BIND`                   | `0.0.0.0:8080`   | TCP listen address.                                |
//! | `OTISK_MAX_ASSET_BYTES`        | `134217728` (128 MB) | per-asset `PUT` body cap.                      |
//! | `OTISK_STORE_BACKEND`          | `memory`         | asset store backend: `memory` \| `disk` \| `s3`.   |
//! | `OTISK_STORE_DISK_ROOT`        | `./otisk-assets` | CAS directory root when backend is `disk`.         |
//! | `OTISK_STORE_S3_BUCKET`        | *(unset)*        | object-store bucket (required for `s3`; needs the `s3` feature). |
//! | `OTISK_STORE_S3_ENDPOINT`      | *(unset)*        | custom S3 endpoint — Cloudflare R2 / MinIO. Unset → AWS default. |
//! | `OTISK_STORE_S3_REGION`        | *(unset)*        | S3 region (R2: `auto`).                            |
//! | `OTISK_STORE_S3_ACCESS_KEY_ID` | *(unset)*        | S3 access key id; unset → standard `AWS_*` / instance-role chain. |
//! | `OTISK_STORE_S3_SECRET_ACCESS_KEY` | *(unset)*    | S3 secret access key; unset → standard chain.      |
//! | `OTISK_STORE_MAX_BYTES`        | `1073741824` (1 GB)  | in-memory store / hot-cache byte budget (LRU evicts above). |
//! | `OTISK_FONT_DIR`               | *(unset)*        | directory of font files registered at boot (Issue 464); every face is usable by family name with no `@font-face` rule. |
//! | `OTISK_MAX_RENDER_BODY_BYTES`  | `4194304` (4 MB) | `POST /render` JSON body cap.                      |
//! | `OTISK_RENDER_TIMEOUT_MS`      | `30000`          | wall-clock budget for one render.                  |
//! | `OTISK_MAX_RASTER_PIXELS`      | `25000000` (25 MP) | ceiling on `width_px × height_px` for a `png`/`jpeg` render (Issue 469); over → `413` `raster_too_large`. |
//! | `OTISK_MAX_RASTER_TOTAL_PIXELS` | `100000000` (100 MP) | ceiling on the summed `width_px × height_px` of every page one `png`/`jpeg` render paints (`options.pages`, GH #199); over → `413` `raster_too_large`. |
//! | `OTISK_MAX_CONCURRENT_RENDERS` | `num_cpus` (≥1)  | concurrency semaphore over `spawn_blocking` renders (bounds render *count*). |
//! | `OTISK_MAX_RENDER_ASSET_BYTES` | `OTISK_STORE_MAX_BYTES` (1 GB) | total in-flight render asset-copy byte budget (bounds render *memory*). |
//! | `OTISK_JOB_WORKERS`            | `num_cpus` (≥1)  | async-job background worker count (Issue 437). |
//! | `OTISK_JOB_RETENTION_MS`      | `600000` (10 min) | how long a finished async job + its result is retained before it expires → `404` (Issue 437). |
//! | `OTISK_JOB_RESULT_STORE`       | `memory`         | where finished async-job PDF bytes live: `memory` (inline in RAM, 437 default) \| `shared` (the durable `OTISK_STORE_*` `AssetStore`, keyed by content hash — Issue 444). |
//! | `OTISK_JOB_QUEUE_MAX`          | `64`             | max accepted-but-not-yet-running async jobs; a submit beyond this is `429 queue_full` (backpressure, no job created). |
//! | `OTISK_JOB_INFLIGHT_TTL_MS`    | `3600000` (1 h)  | after this long without a verdict, a `queued`/`running` job is declared lost → `failed` (self-healing for records whose worker died). Must exceed the worst-case queue wait + render time. |
//! | `OTISK_CALLBACK_ALLOW`         | *(unset)*        | comma-separated egress allow-list for async-job `callback_url` webhooks (host / `.suffix` / IP / CIDR); **unset/empty → the feature is off and no egress is possible** (Issue 443). |
//! | `OTISK_CALLBACK_TIMEOUT_MS`    | `5000`           | per-attempt wall-clock budget for one callback POST. |
//! | `OTISK_CALLBACK_MAX_ATTEMPTS`  | `3`              | total callback attempts (1 + retries), clamped to 5. |
//! | `OTISK_CALLBACK_BACKOFF_MS`    | `200`            | base retry backoff; attempt *n* waits `backoff × 2^(n-1)`. |
//! | `OTISK_CALLBACK_MAX_INFLIGHT`  | `8`              | cap on concurrent in-flight callback deliveries. |
//! | `OTISK_CALLBACK_MAX_RESPONSE_BYTES` | `65536`     | cap on how many response bytes a callback host may make the server read. |
//!
//! ## Async-job callbacks / egress policy (Issue 443)
//!
//! `OTISK_CALLBACK_ALLOW` is the **single source of truth for what this process
//! may connect out to**. It is a comma-separated list whose entries are host
//! names (`hooks.example.com`), domain suffixes (`.example.com` — the domain and
//! any subdomain), IP literals, or CIDR blocks (`10.0.0.0/8`, `127.0.0.1/32`).
//! **Unset or empty means deny-all**: a `POST /render/jobs` carrying a
//! `callback_url` is rejected with `400` and the outbound HTTP path is never
//! constructed, so an existing deployment that does not set the variable behaves
//! byte-for-byte like the polling-only baseline (Issue 437).
//!
//! Allow-listing a *name* is not sufficient on its own — the resolved
//! address(es) are checked too, and loopback / link-local (incl.
//! `169.254.169.254`) / RFC-1918 / CGNAT / unique-local / multicast targets are
//! refused unless a CIDR entry specifically re-allows them. See
//! [`crate::callback`] for the full policy, including how the connection is
//! pinned to the validated address. A malformed entry is a hard startup error.
//!
//! ## Async-job result durability (Issue 444)
//!
//! `OTISK_JOB_RESULT_STORE` selects where a finished job's PDF bytes live. The
//! default `memory` is byte-for-byte 437: the bytes sit in the in-memory job
//! record until `OTISK_JOB_RETENTION_MS` expires. `shared` re-points result
//! writes/reads at the **same** asset store `OTISK_STORE_*` configured (memory
//! LRU / disk CAS / object store) — the result is keyed by its content hash, so
//! identical inputs dedup to one stored blob and large PDFs no longer pile up in
//! RAM. With a `disk`/`s3` asset backend this *also* makes a completed result
//! survive a restart (in-flight jobs are not recovered — see Issue 444 scope).
//! An unknown value is a hard startup error (see
//! [`AppState::new`](crate::AppState::new)).
//!
//! ## Backend selection (Issue 435)
//!
//! `OTISK_STORE_BACKEND` selects the persistence backend. It defaults to
//! `memory` so existing deploys are byte-for-byte unchanged. An *unknown*
//! value is a hard startup error (resolved in
//! [`AppState::new`](crate::AppState::new)) — a misconfigured backend in
//! production must be loud, never a silent fallback. With `disk`, the in-memory
//! store becomes a read-through hot cache (`OTISK_STORE_MAX_BYTES`) over the
//! durable CAS directory at `OTISK_STORE_DISK_ROOT`.

use std::net::SocketAddr;
use std::path::PathBuf;

/// Resolved server configuration. Built once at startup from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    /// TCP listen address.
    pub bind: SocketAddr,
    /// Issue 464 — directory of font files loaded once at boot and
    /// registered on the shared engine, so a caller can use those families
    /// by name without inlining an `@font-face` rule (with base64 bytes)
    /// into every render request. Unset → no fonts beyond the bundled
    /// defaults, which is the pre-464 behaviour byte-for-byte.
    pub font_dir: Option<std::path::PathBuf>,
    /// Per-asset `PUT /assets` body cap (bytes). Over → `413`.
    pub max_asset_bytes: usize,
    /// Total in-memory store byte budget; the LRU evicts above this.
    pub store_max_bytes: u64,
    /// `POST /render` JSON body cap (bytes). Over → `413`.
    pub max_render_body_bytes: usize,
    /// Per-render wall-clock budget (milliseconds). Over → `500` (timeout).
    pub render_timeout_ms: u64,
    /// The **service** page ceiling: the most pages one render may produce.
    /// Over → `403` `page_limit_exceeded` (Issue 462).
    ///
    /// This exists because the engine's `ResourceLimits::max_pages` **truncates
    /// rather than erroring**: before 462 a document longer than the ceiling
    /// came back as a `200` carrying a silently shortened PDF. The server now
    /// always renders with `ceiling + 1` so an overrun is *detectable* by
    /// counting the emitted pages, then refuses.
    ///
    /// Raising this knob raises the engine limit too, so budget for it: the
    /// wall-clock timeout is unchanged and a long document can reach it.
    /// Memory is not capped by the engine at all (its `max_memory_bytes`
    /// has no effect), so a long document is bounded only by the
    /// container's memory limit.
    pub max_pages: u32,
    /// Issue 469 — the most **device pixels** one raster (`format: "png"` /
    /// `"jpeg"`) render may produce, i.e. `width_px × height_px`. Over →
    /// `413` `raster_too_large`.
    ///
    /// An *area* budget rather than a resolution one, because area is what
    /// costs memory: the RGBA buffer is `4 × pixels` bytes, so the default
    /// 25 MP is a 100 MB ceiling per render — and the concurrency cap
    /// multiplies it. The engine's own per-axis `MAX_RASTER_DIM` (20 000 px)
    /// does not bound this: 20 000 × 20 000 clears it and is 1.6 GB.
    ///
    /// The bound is checked against the dimensions the rasteriser is about to
    /// allocate, **before** the allocation
    /// ([`otisk::Engine::render_page_rgba_bounded_with_failure_diagnostics`]):
    /// a ceiling enforced after the fact would already have spent the memory
    /// it exists to protect.
    ///
    /// 25 MP fits A4 at ~500 dpi and A3 at ~350 dpi, well past the 300 dpi
    /// print vocabulary and far past any social preset; a caller that needs
    /// more is asking for something an operator should opt into deliberately.
    pub max_raster_pixels: u64,
    /// GH #199: the most device pixels one raster render may paint **in
    /// total**, summed over every page it selects (`options.pages`). Over →
    /// `413` `raster_too_large`, before any page is painted.
    ///
    /// Pages are painted and encoded one at a time, so the bitmap in memory
    /// is still one page, bounded by
    /// [`max_raster_pixels`](Self::max_raster_pixels); this bounds the
    /// **work** of one request (paint + encode time) and the encoded images
    /// it holds until it answers. A single-page render is not held to it.
    /// The default 100 MP is four full-size pages, or about seventy
    /// 1080 × 1350 social slides.
    pub max_raster_total_pixels: u64,
    /// Maximum concurrent renders — a semaphore bounds the blocking pool so
    /// render *count* is capped. This alone does **not** bound memory: each
    /// admitted render still copies its full referenced-asset set into a
    /// private resolver, so `max_concurrent_renders × largest-asset-set` is the
    /// unbounded worst case. [`max_render_asset_bytes`](Self::max_render_asset_bytes)
    /// is the companion knob that bounds the *bytes*.
    pub max_concurrent_renders: usize,
    /// Total in-flight render **asset-copy bytes** — the companion to
    /// [`max_concurrent_renders`](Self::max_concurrent_renders), and the knob
    /// that actually bounds peak memory. Every render reserves its referenced
    /// asset size here before copying those bytes into a private resolver, so
    /// the sum of all concurrent copies can never exceed it however many
    /// renders the count semaphore admits.
    pub max_render_asset_bytes: u64,
    /// Selected asset-store backend (`memory` default). The raw string is
    /// validated at startup in [`AppState::new`](crate::AppState::new) so an
    /// unknown value fails loudly rather than silently falling back.
    pub store_backend: String,
    /// CAS directory root used when `store_backend == "disk"`.
    pub store_disk_root: PathBuf,
    /// Object-store (S3 / R2 / MinIO) connection knobs, used when
    /// `store_backend == "s3"` (Issue 442). Always populated from the
    /// `OTISK_STORE_S3_*` env vars; only *read* when the `s3` feature is built
    /// and selected, so the struct is harmless in the default (SDK-free) build.
    pub store_s3: S3Config,
    /// Number of background workers draining the async job queue (Issue 437).
    /// These run the same engine sequence as the sync route and share the
    /// global [`render_semaphore`](crate::AppState::render_semaphore), so the
    /// total in-flight render count (sync + async) is still bounded by
    /// `max_concurrent_renders`. Defaults to the available parallelism.
    pub job_workers: usize,
    /// How long a finished async job (and its result bytes) is retained before
    /// it expires (milliseconds). After this, a poll / collect for the job id
    /// is `404` / `expired` (Issue 437). Bounds how long results live in RAM.
    pub job_retention_ms: u64,
    /// Maximum accepted-but-not-yet-running async jobs. The queue is bounded
    /// (every queued job pins its assets and holds its sources); a submit that
    /// finds it full is rejected with `429 queue_full` and creates no job.
    pub job_queue_max: usize,
    /// How long a `queued`/`running` job may go without a worker verdict
    /// before it is declared lost and fails over to `failed` (milliseconds).
    /// The self-healing backstop for records orphaned by a worker death; must
    /// generously exceed the worst-case queue wait + render time.
    pub job_inflight_ttl_ms: u64,
    /// Where a finished job's bytes live (`memory` default, or `shared` to put
    /// them in the configured asset store keyed by their content hash). An
    /// unknown value is a hard startup error, like `store_backend`.
    pub job_result_store: String,
    /// The async-job callback egress allow-list, split from
    /// `OTISK_CALLBACK_ALLOW` (Issue 443). **Empty ⇒ callbacks are disabled**
    /// and the server performs no outbound HTTP at all — the deny-by-default
    /// posture. The raw entries are parsed + validated at startup by
    /// [`CallbackPolicy::from_config`](crate::callback::CallbackPolicy::from_config),
    /// where a malformed entry is a hard startup error (a typo in a security
    /// control must never silently change the policy).
    pub callback_allow: Vec<String>,
    /// Per-attempt wall-clock budget for one callback POST (milliseconds).
    pub callback_timeout_ms: u64,
    /// Total callback attempts (the first plus its retries), clamped to a small
    /// ceiling so a dead receiver can't become a retry storm.
    pub callback_max_attempts: u32,
    /// Base retry backoff (milliseconds); attempt *n* waits `backoff × 2^(n-1)`.
    pub callback_backoff_ms: u64,
    /// Cap on concurrently in-flight callback deliveries, so a wedged receiver
    /// cannot accumulate sockets/tasks without bound.
    pub callback_max_inflight: usize,
    /// Cap on how many response-body bytes a callback host may make the server
    /// read — a malicious receiver must not be able to stream gigabytes into
    /// this process in reply to a notification.
    pub callback_max_response_bytes: usize,
}

/// Object-store (S3 / Cloudflare R2 / MinIO) configuration for the `s3` backend
/// (Issue 442), read from `OTISK_STORE_S3_*`. Only `bucket` is required when the
/// `s3` backend is selected; `endpoint` switches the standard S3 client to a
/// custom host (R2: `https://<account>.r2.cloudflarestorage.com`; MinIO: a
/// local `http://…`). Credentials are optional — when unset, the `object_store`
/// `AmazonS3Builder` falls back to the standard `AWS_*` env / instance-role
/// chain. Held by [`Config`] regardless of feature so the default build still
/// compiles; only consumed by the feature-gated S3 store.
#[derive(Clone, Debug, Default)]
pub struct S3Config {
    /// Bucket name (`OTISK_STORE_S3_BUCKET`). Required for the `s3` backend.
    pub bucket: String,
    /// Custom endpoint URL (`OTISK_STORE_S3_ENDPOINT`) — R2 / MinIO. Unset uses
    /// the AWS default S3 host for `region`.
    pub endpoint: Option<String>,
    /// Region (`OTISK_STORE_S3_REGION`); R2 uses `auto`.
    pub region: Option<String>,
    /// Access key id (`OTISK_STORE_S3_ACCESS_KEY_ID`). Unset → env/role chain.
    pub access_key_id: Option<String>,
    /// Secret access key (`OTISK_STORE_S3_SECRET_ACCESS_KEY`). Unset → chain.
    pub secret_access_key: Option<String>,
}

/// 128 MB — print assets are large (a high-res CMYK image is 20–80 MB).
const DEFAULT_MAX_ASSET_BYTES: usize = 128 * 1024 * 1024;
/// 1 GB total store budget — comfortably holds a working set of print jobs.
const DEFAULT_STORE_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// 4 MB render body — the JSON references assets by hash, so it stays small;
/// 4 MB is generous headroom over a realistic `(html, css, options)` blob.
const DEFAULT_MAX_RENDER_BODY_BYTES: usize = 4 * 1024 * 1024;
/// 30 s — mirrors the engine's `ResourceLimits` default render budget.
const DEFAULT_RENDER_TIMEOUT_MS: u64 = 30_000;
/// 100 pages — mirrors the engine's `ResourceLimits::max_pages` default, so the
/// service ceiling starts exactly where the engine's own limit always sat. What
/// changes with Issue 462 is not the number but the *behaviour* at it: an
/// overrun is now refused instead of silently truncated.
const DEFAULT_MAX_PAGES: u32 = 100;
/// 25 megapixels — a 100 MB RGBA buffer, the ceiling on one raster render
/// (Issue 469). Covers A4 at ~500 dpi / A3 at ~350 dpi; see
/// [`Config::max_raster_pixels`].
const DEFAULT_MAX_RASTER_PIXELS: u64 = 25_000_000;
/// 100 megapixels summed over the pages of one raster render (GH #199); see
/// [`Config::max_raster_total_pixels`].
const DEFAULT_MAX_RASTER_TOTAL_PIXELS: u64 = 100_000_000;
/// `memory` — preserves v1 behaviour byte-for-byte for existing deploys.
const DEFAULT_STORE_BACKEND: &str = "memory";
/// A relative CAS directory under the working dir — fine for single-host/dev;
/// production points `OTISK_STORE_DISK_ROOT` at a durable volume mount.
const DEFAULT_STORE_DISK_ROOT: &str = "./otisk-assets";
/// 10 minutes — a finished async job result is collectable for this long
/// before it expires and is reaped (so RAM doesn't fill with stale results).
const DEFAULT_JOB_RETENTION_MS: u64 = 10 * 60 * 1000;
/// 64 queued jobs — deep enough for a bursty client, shallow enough that a
/// submit flood can't stack unbounded pinned asset sets + sources in RAM.
const DEFAULT_JOB_QUEUE_MAX: usize = 64;
/// 1 hour — far above any realistic queue wait + render, so a live job is
/// never falsely declared lost, while an orphaned record still self-heals.
const DEFAULT_JOB_INFLIGHT_TTL_MS: u64 = 60 * 60 * 1000;
/// `memory` — preserves 437's inline-in-RAM result behaviour byte-for-byte.
const DEFAULT_JOB_RESULT_STORE: &str = "memory";

// ---------------------------------------------------------------------------
// Environment variables Issue 487 removed
// ---------------------------------------------------------------------------

/// The removed **security** control. Its absence does not change a budget — it
/// changes *who can reach the expensive routes*, from "a caller holding a
/// token" to "anyone who can open a socket".
///
/// A deployment that sets it believes authentication is on. If this server
/// starts anyway, that belief goes unchallenged and the exposure is silent and
/// open-ended: nothing in a request, a response or a log would ever mention it
/// again. So the process refuses to start and says why. The operator's fix is
/// to delete one line, and until they do, nothing is serving unauthenticated
/// traffic under the impression that it is protected.
///
/// This is the rule this crate already states for `OTISK_STORE_BACKEND`: a typo
/// in a security control must fail loudly rather than silently pick the
/// permissive side. A *deleted* security control has the same property.
const REMOVED_SECURITY_ENV: &[&str] = &["OTISK_API_TOKENS"];

/// Removed **metering** knobs. Inert, and their absence costs money or fairness
/// rather than access, so these warn instead of aborting: refusing to boot over
/// a stale budget variable would strand a deployment that is not in danger.
const REMOVED_METERING_ENV: &[(&str, &str)] = &[
    ("OTISK_RATE_LIMIT_PER_MIN", "per-caller rate limiting"),
    ("OTISK_RATE_LIMIT_BURST", "per-caller rate limiting"),
    ("OTISK_QUOTA_RENDERS_PER_PERIOD", "per-caller render quotas"),
    ("OTISK_QUOTA_PERIOD_MS", "per-caller render quotas"),
    ("OTISK_QUOTA_STORAGE_BYTES", "per-caller storage quotas"),
    (
        "OTISK_QUOTA_MAX_PAGES",
        "per-caller page ceilings — `OTISK_MAX_PAGES` is the service ceiling and still applies",
    ),
    (
        "OTISK_QUOTA_MAX_RENDER_MS",
        "per-caller time ceilings — `OTISK_RENDER_TIMEOUT_MS` still applies",
    ),
    (
        "OTISK_MAX_RENDERS_PER_TENANT",
        "per-tenant concurrency — `OTISK_MAX_CONCURRENT_RENDERS` is the global cap and still applies",
    ),
    ("OTISK_ASSET_ISOLATION", "per-tenant asset namespacing"),
];

/// Refuse to start when a removed **security** control is configured, and warn
/// about removed metering knobs.
///
/// Takes its lookup as a closure so the tests do not have to mutate process
/// environment shared with every other test in the binary.
///
/// # Errors
///
/// The message names the variable, says what it used to do, and says where
/// that job went — an operator reading it should not have to find the
/// changelog to understand what happened to their configuration.
pub fn check_removed_env(get: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    for (name, what) in REMOVED_METERING_ENV {
        if get(name).is_some_and(|v| !v.trim().is_empty()) {
            tracing::warn!(
                "{name} is set but no longer does anything: Issue 487 removed {what} from \
                 otisk-server. Metering belongs to the gateway in front of this server. \
                 Remove the variable to silence this."
            );
        }
    }

    let configured: Vec<&str> = REMOVED_SECURITY_ENV
        .iter()
        .copied()
        .filter(|name| get(name).is_some_and(|v| !v.trim().is_empty()))
        .collect();
    if configured.is_empty() {
        return Ok(());
    }

    Err(format!(
        "{} is set, but this build has no authentication: Issue 487 removed the bearer-token \
         gate, and every route is now open to anything that can reach the port.\n\n\
         Refusing to start, because starting would leave you serving unauthenticated traffic \
         while your configuration says otherwise — and nothing after this point would ever \
         mention it again.\n\n\
         Authentication now belongs in front of this server (a gateway, a service mesh, a \
         private network). Once that is true, delete the variable and start again.",
        configured.join(", "),
    ))
}

impl Config {
    /// Read configuration from the environment, applying defaults for any
    /// unset / unparseable variable (an unparseable value logs a warning and
    /// falls back rather than aborting startup).
    #[must_use]
    pub fn from_env() -> Self {
        let bind = env_parse("OTISK_BIND").unwrap_or_else(|| {
            "0.0.0.0:8080"
                .parse()
                .expect("hard-coded default bind address is valid")
        });
        let default_concurrency = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        // Hoisted: the store budget is also the *default* for the render
        // asset-copy budget (the copies are the same order of magnitude as the
        // working set the store holds), so it is read once and reused below.
        let store_max_bytes = env_parse("OTISK_STORE_MAX_BYTES").unwrap_or(DEFAULT_STORE_MAX_BYTES);
        // Hoisted for the same reason: the global render cap is also the
        // *default* per-tenant cap (Issue 457 — work-conserving, so a lone
        // tenant still gets the whole pool), and the ceiling it is clamped to.
        let max_concurrent_renders = env_parse("OTISK_MAX_CONCURRENT_RENDERS")
            .filter(|&n| n >= 1)
            .unwrap_or(default_concurrency);
        Self {
            bind,
            max_asset_bytes: env_parse("OTISK_MAX_ASSET_BYTES").unwrap_or(DEFAULT_MAX_ASSET_BYTES),
            store_max_bytes,
            max_render_body_bytes: env_parse("OTISK_MAX_RENDER_BODY_BYTES")
                .unwrap_or(DEFAULT_MAX_RENDER_BODY_BYTES),
            render_timeout_ms: env_parse("OTISK_RENDER_TIMEOUT_MS")
                .unwrap_or(DEFAULT_RENDER_TIMEOUT_MS),
            // A ceiling of 0 pages would refuse every render, which is never
            // what an operator means — treat it (and any unparseable value) as
            // "unset" rather than bricking the service on a typo.
            max_pages: env_parse::<u32>("OTISK_MAX_PAGES")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_MAX_PAGES),
            // Same "0 is never what an operator means" treatment as
            // `max_pages`: a zero-pixel budget would refuse every raster
            // render, so a typo falls back to the default rather than
            // silently disabling the feature.
            max_raster_pixels: env_parse::<u64>("OTISK_MAX_RASTER_PIXELS")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_MAX_RASTER_PIXELS),
            // Same treatment again: zero would refuse every raster render.
            max_raster_total_pixels: env_parse::<u64>("OTISK_MAX_RASTER_TOTAL_PIXELS")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_MAX_RASTER_TOTAL_PIXELS),
            max_concurrent_renders,
            // Per-tenant render cap (Issue 457). Unset → the global cap, which
            // makes the gate purely a queue-discipline device rather than a
            // capacity reservation. A zero/blank override is ignored here and
            // the value is clamped to the global cap when the admission policy
            // is built (`RenderAdmission::new`), so a post-hoc edit of
            // `max_concurrent_renders` (as the tests do) can never leave a
            // per-tenant cap above the global ceiling.
            // Byte-aware render admission budget. A zero/blank override is
            // ignored (a 0-byte budget would reject every render referencing
            // any asset); unset falls back to the store byte budget.
            max_render_asset_bytes: env_parse("OTISK_MAX_RENDER_ASSET_BYTES")
                .filter(|&n| n >= 1)
                .unwrap_or(store_max_bytes),
            // The backend string is captured here but validated at store
            // construction (an unknown value is a hard startup error, not a
            // silent fallback — see `AppState::new`). We lowercase so `Disk`
            // and `disk` are the same selection.
            store_backend: std::env::var("OTISK_STORE_BACKEND")
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|_| DEFAULT_STORE_BACKEND.to_owned()),
            store_disk_root: std::env::var("OTISK_STORE_DISK_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from(DEFAULT_STORE_DISK_ROOT)),
            // Object-store (S3/R2/MinIO) knobs — only consumed when the `s3`
            // feature is built and `OTISK_STORE_BACKEND=s3`. Empty bucket is a
            // hard startup error in that arm (see `build_store`).
            store_s3: S3Config {
                bucket: std::env::var("OTISK_STORE_S3_BUCKET").unwrap_or_default(),
                endpoint: env_opt("OTISK_STORE_S3_ENDPOINT"),
                region: env_opt("OTISK_STORE_S3_REGION"),
                access_key_id: env_opt("OTISK_STORE_S3_ACCESS_KEY_ID"),
                secret_access_key: env_opt("OTISK_STORE_S3_SECRET_ACCESS_KEY"),
            },
            // Async-job worker count: default to the available parallelism, same
            // as the render concurrency (the workers share one global render
            // semaphore, so this only bounds queue-drain parallelism).
            job_workers: env_parse("OTISK_JOB_WORKERS")
                .filter(|&n| n >= 1)
                .unwrap_or(default_concurrency),
            job_retention_ms: env_parse("OTISK_JOB_RETENTION_MS")
                .unwrap_or(DEFAULT_JOB_RETENTION_MS),
            job_queue_max: env_parse("OTISK_JOB_QUEUE_MAX")
                .filter(|&n| n >= 1)
                .unwrap_or(DEFAULT_JOB_QUEUE_MAX),
            job_inflight_ttl_ms: env_parse("OTISK_JOB_INFLIGHT_TTL_MS")
                .filter(|&n| n >= 1)
                .unwrap_or(DEFAULT_JOB_INFLIGHT_TTL_MS),
            // Issue 459 asset/result isolation: captured here, validated at
            // construction (an unknown value is a hard startup error).
            // Lowercased so `Auto`/`auto` are the same selection.
            font_dir: std::env::var("OTISK_FONT_DIR")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from),
            // Result-bytes home: captured here, validated at construction (an
            // unknown value is a hard startup error — see `AppState::new`).
            // Lowercased so `Shared`/`shared` are the same selection.
            job_result_store: std::env::var("OTISK_JOB_RESULT_STORE")
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|_| DEFAULT_JOB_RESULT_STORE.to_owned()),
            // The callback egress allow-list. Unset/empty → an empty vec →
            // callbacks are DISABLED (deny by default): no outbound HTTP path is
            // constructed at all. Parsed into the real policy at startup.
            callback_allow: parse_list(std::env::var("OTISK_CALLBACK_ALLOW").ok().as_deref()),
            callback_timeout_ms: env_parse("OTISK_CALLBACK_TIMEOUT_MS")
                .filter(|&n| n >= 1)
                .unwrap_or(crate::callback::DEFAULT_TIMEOUT_MS),
            callback_max_attempts: env_parse("OTISK_CALLBACK_MAX_ATTEMPTS")
                .filter(|&n| n >= 1)
                .unwrap_or(crate::callback::DEFAULT_MAX_ATTEMPTS),
            callback_backoff_ms: env_parse("OTISK_CALLBACK_BACKOFF_MS")
                .unwrap_or(crate::callback::DEFAULT_BACKOFF_MS),
            callback_max_inflight: env_parse("OTISK_CALLBACK_MAX_INFLIGHT")
                .filter(|&n| n >= 1)
                .unwrap_or(crate::callback::DEFAULT_MAX_INFLIGHT),
            callback_max_response_bytes: env_parse("OTISK_CALLBACK_MAX_RESPONSE_BYTES")
                .filter(|&n| n >= 1)
                .unwrap_or(crate::callback::DEFAULT_MAX_RESPONSE_BYTES),
        }
    }
}

/// Split a comma-separated `OTISK_*` list into its non-blank, trimmed entries.
/// Used by `OTISK_CALLBACK_ALLOW`, which treats `None` / `""` / `" , "`
/// identically: as **no entries**, i.e. the feature is off.
fn parse_list(raw: Option<&str>) -> Vec<String> {
    raw.into_iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Read a string env var, returning `None` when unset OR set to blank/whitespace
/// (so an empty `OTISK_STORE_S3_ENDPOINT=` is treated as "use the default", not
/// an empty endpoint). Surrounding whitespace is trimmed.
fn env_opt(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Parse an env var into `T`, returning `None` when unset or unparseable.
/// A present-but-unparseable value logs at `warn` so a typo'd override is
/// visible in the startup logs rather than silently ignored.
fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    match std::env::var(name) {
        Ok(raw) => match raw.parse() {
            Ok(v) => Some(v),
            Err(_) => {
                tracing::warn!(var = name, value = %raw, "ignoring unparseable env override; using default");
                None
            }
        },
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{check_removed_env, parse_list};

    #[test]
    fn unset_or_blank_callback_allow_is_deny_all() {
        // ACCEPTANCE (443 Task 4): an unset / empty / comma-only
        // OTISK_CALLBACK_ALLOW yields NO entries, which the callback policy
        // treats as "the feature is off" — the deny-by-default posture that
        // keeps an existing deployment byte-for-byte on the Issue 437 path.
        assert!(parse_list(None).is_empty());
        assert!(parse_list(Some("")).is_empty());
        assert!(parse_list(Some("   ")).is_empty());
        assert!(parse_list(Some(" , ,")).is_empty());
        // A real list is split + trimmed, mixing names and CIDRs.
        assert_eq!(
            parse_list(Some(" hooks.example.com , 10.0.0.0/8 ")),
            vec!["hooks.example.com".to_owned(), "10.0.0.0/8".to_owned()]
        );
    }

    #[test]
    fn a_configured_removed_security_var_refuses_startup() {
        let err =
            check_removed_env(|k| (k == "OTISK_API_TOKENS").then(|| "prod-secret".to_owned()))
                .expect_err("a set OTISK_API_TOKENS must refuse startup");
        assert!(
            err.contains("OTISK_API_TOKENS"),
            "the message names the variable: {err}"
        );
        assert!(
            err.contains("no authentication") && err.contains("Refusing to start"),
            "the message must say what is true now and what it is doing about it: {err}"
        );
        assert!(
            err.contains("in front of this server"),
            "the message must say where authentication went, or the operator has to go \
             find the changelog: {err}"
        );
    }

    #[test]
    fn an_empty_removed_security_var_is_not_configured() {
        // `FOO=` in a compose file is a common way to say "unset". Treating it
        // as configured would refuse to boot over nothing at all.
        for value in ["", "   "] {
            assert!(
                check_removed_env(|k| (k == "OTISK_API_TOKENS").then(|| value.to_owned())).is_ok(),
                "an empty value must not be treated as configured"
            );
        }
    }

    #[test]
    fn removed_metering_vars_do_not_refuse_startup() {
        // They warn. Refusing to boot over a stale budget knob would strand a
        // deployment that is not in any danger — the consequence there is cost,
        // not access.
        assert!(
            check_removed_env(|k| (k == "OTISK_QUOTA_MAX_PAGES").then(|| "50".to_owned())).is_ok()
        );
    }

    #[test]
    fn a_clean_environment_starts() {
        assert!(check_removed_env(|_| None).is_ok());
    }
}
