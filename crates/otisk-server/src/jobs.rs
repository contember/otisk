//! Async render-job path (Issue 437): submit a render, get a job id back
//! immediately, poll for status, then collect the PDF — so a heavy multi-page
//! print job doesn't hold an HTTP request slot (and a render-pool slot) for its
//! whole duration or trip a gateway timeout.
//!
//! ## Shape (v1: polling-only, in-memory)
//!
//! - [`MemoryJobStore`]: job metadata in RAM, bounded by retention TTL.
//!   Result bytes can live elsewhere (see *Persistent result bytes* below);
//!   the metadata never does.
//! - [`JobSystem`] — owns the store, a bounded MPMC queue, and the worker handles. It
//!   is cloned into [`AppState`](crate::AppState); the workers are spawned once
//!   at startup ([`JobSystem::spawn`]).
//!
//! ## Parity with the sync route — the load-bearing invariant
//!
//! A worker runs the **exact** engine sequence the sync `POST /render` runs, by
//! calling the shared [`prepare_render`](crate::routes::render::prepare_render)
//! and `engine.render(html, css)`. So `GET /render/jobs/{id}/result` is
//! byte-for-byte identical to `POST /render` for the same inputs.
//!
//! ## Concurrency cap is global
//!
//! Workers admit through the **same**
//! [`render_admission`](crate::AppState::render_admission) the sync route uses,
//! so async + sync share one global in-flight render bound — a flood of async
//! jobs can't push total concurrent renders past `OTISK_MAX_CONCURRENT_RENDERS`.
//!
//! ## The queue
//!
//! One bounded MPMC channel of [`QueuedJob`]s owns capacity
//! (`OTISK_JOB_QUEUE_MAX` → `429 queue_full`), backpressure, worker wakeups
//! and shutdown. Jobs run in submission order: the server has a single trust
//! domain, so FIFO is the fair order. A refused `try_send` hands the job back,
//! so a full or closed queue leaves nothing queued behind.
//!
//! ## Pin-handoff, and why queued jobs hold no asset bytes
//!
//! The [`PinGuard`](crate::store::PinGuard) for a job's referenced assets is
//! built at **submit** and moved **into the job** (it lives in [`QueuedJob`]),
//! so a queued job's assets survive store eviction pressure until the worker
//! runs the render — then the guard drops with the job.
//!
//! Crucially, the queued job holds *only* the pin + hashes + sources: the
//! asset **bytes** are copied into the engine's resolver by the worker, under
//! a render permit
//! ([`materialize_render`](crate::routes::render::materialize_render)). A
//! deep queue therefore costs pins and strings, not hundreds of MB of asset
//! copies.
//!
//! ## Backpressure
//!
//! The queue is **bounded** by `OTISK_JOB_QUEUE_MAX`. A submit that finds it
//! full is rejected with `429 queue_full` (no job is created) — the memory
//! backstop against a submit flood, which costs the caller one cheap request
//! per job but would otherwise cost this process RAM until the workers catch
//! up.
//!
//! ## Persistent result bytes (Issue 444)
//!
//! 437 kept the result PDF bytes **in RAM** inside the [`JobRecord`], bounded
//! only by `OTISK_JOB_RETENTION_MS`. Issue 444 moves the heavy bytes into the
//! durable [`AssetStore`](crate::store::AssetStore) (disk CAS / object store /
//! the in-memory LRU) — reusing the *same* substrate Issues 435/442 shipped,
//! not a third storage abstraction:
//!
//! - The engine is deterministic, so a result is content-addressed by its
//!   SHA-256 (`content_hash`, already computed on `done`). That hash **is** an
//!   [`Sha256Hex`](crate::hash::Sha256Hex) asset key, so identical inputs →
//!   identical result → **one** stored blob (free dedup).
//! - Only the bytes move out. The lightweight metadata (status / timestamps /
//!   error / a pointer to the result key) stays in the [`MemoryJobStore`],
//!   so N finished large jobs no longer grow RAM unbounded — the [`JobResult`]
//!   for a durable result holds **no** byte buffer, just the key + a pin.
//! - The path is **opt-in** via `OTISK_JOB_RESULT_STORE` (default `memory` =
//!   437's inline-in-RAM behaviour, byte-for-byte). `shared` re-points result
//!   writes/reads at the configured [`AssetStore`].
//!
//! ### Reconciling the two retention clocks
//!
//! Job metadata expires by `OTISK_JOB_RETENTION_MS`; the durable store has its
//! *own* lifecycle (the in-memory LRU evicts by byte budget; disk/object-store
//! GC is external). To stop a collectable job's bytes being reclaimed before
//! its metadata expires, the [`JobResult`] for a durable result **pins** the
//! result key on the store's eviction tier (a [`PinGuard`](crate::store::PinGuard))
//! for exactly as long as the record lives. When the record is reaped at TTL,
//! the guard drops → the key unpins → the LRU may reclaim it. (Disk / object
//! stores pin on the no-op tier, so the pin is harmless there and the bytes
//! simply outlive the metadata until external GC.)
//!
//! ## Completion webhooks (Issue 443)
//!
//! A submit may carry an optional `callback_url`. Polling stays the default and
//! is completely unchanged; when a URL *is* supplied, the worker POSTs a small
//! JSON notification (`{ job_id, status, content_hash, size, result_location }`
//! — a **link**, never the PDF bytes) once the job reaches a terminal state.
//!
//! Two properties are load-bearing:
//!
//! - **The URL is vetted at submit**, against the egress policy in
//!   [`crate::callback`], which is deny-by-default (`OTISK_CALLBACK_ALLOW`
//!   unset ⇒ no callbacks exist and [`JobSystem::callback`] is `None`, so the
//!   outbound path is not merely unused but unreachable). A refused URL is a
//!   `400` *before* a job is created — no pins, no queue slot, no socket.
//! - **Delivery never touches the job's fate.** The terminal state and result
//!   are stored first; the notification is then handed to a detached task
//!   ([`CallbackDelivery::notify`]). A dead, slow, or 5xx-ing receiver costs a
//!   background task and a log line — the worker moves straight on to the next
//!   job and `GET …/result` keeps serving the bytes.
//!
//! ## Who can read a job
//!
//! Anyone who has its id. Records carry no owner: the id (128 bits of CSPRNG)
//! is the only thing that addresses a job, and an unknown, malformed or
//! expired one is a flat `404`. This server has one trust domain: whatever
//! reached the route is already inside the boundary.
//!
//! ## Deferred (follow-ups, explicitly NOT built here)
//!
//! - Signed/authenticated callbacks (an HMAC body signature so a receiver can
//!   verify the origin) — Issue 443 Out of scope; a follow-up if an integrator
//!   needs it. So is pushing the PDF bytes in the callback body.
//! - Full cross-restart in-flight job **recovery** (Issue 444 Out of scope) —
//!   the engine render isn't resumable, so a `running` job lost to a crash is
//!   simply absent (→ `404`) on restart. 444 persists completed *result bytes*
//!   only, not in-flight job state; the metadata map is still in-RAM.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::Semaphore;

use crate::callback::{CallbackDelivery, CallbackTarget, Notification};
use crate::error::ApiError;
use crate::hash::Sha256Hex;
use crate::routes::render::{
    acquire_asset_budget, materialize_render, prepare_render, PreparedRender, RenderRequest,
};
use crate::store::{AssetStore, PinGuard, SharedStore};
use crate::AppState;

/// A job identifier: an opaque, URL-safe, **unguessable** token — 16 random
/// bytes (OS CSPRNG) hex-encoded to 32 chars. Randomness is what keeps an id
/// from being guessable: job ids appear in `Location` headers, logs and
/// callback payloads, and a sequential id would let anyone who learns one
/// enumerate its neighbours. Records carry no owner, so the id is the
/// **only** thing protecting a job. Random ids also collide neither within a
/// process nor across restarts. Treated as an
/// opaque string everywhere downstream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JobId(String);

impl JobId {
    /// Mint a fresh, unguessable id.
    fn next() -> Self {
        let mut raw = [0u8; 16];
        if getrandom::fill(&mut raw).is_err() {
            // The OS CSPRNG is effectively infallible on our targets; if it
            // ever does fail, degrade to a unique-but-predictable id rather
            // than refusing service (jobs are gated by the bearer token).
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            raw[..8].copy_from_slice(&n.to_be_bytes());
            raw[8..].copy_from_slice(&((nanos as u64) ^ n.rotate_left(32)).to_be_bytes());
        }
        let mut id = String::with_capacity(32);
        for b in raw {
            use std::fmt::Write;
            let _ = write!(id, "{b:02x}");
        }
        Self(id)
    }

    /// The opaque string form (the path segment / `Location` value).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parse a path segment back into a [`JobId`]. The id is opaque, so this
    /// only sanity-checks it is non-empty ASCII-hex of the expected length —
    /// any other shape can't be one we minted, so the lookup will `404`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(Self(s.to_owned()))
        } else {
            None
        }
    }
}

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The lifecycle state of a job, as reported by `GET /render/jobs/{id}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Accepted, waiting for a free worker.
    Queued,
    /// A worker is running the render.
    Running,
    /// The render finished; the result is collectable.
    Done,
    /// The render failed; the structured engine error is available.
    Failed,
}

impl JobState {
    /// The wire string for the `status` field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
        }
    }
}

/// A finished render result held in the job store. The lightweight metadata —
/// `content_hash` + `size` — is always in memory (it backs the `done` poll);
/// the heavy PDF bytes live either inline in RAM (437 default) or in the
/// durable [`AssetStore`](crate::store::AssetStore) keyed by `content_hash`
/// (Issue 444 opt-in), per [`payload`](JobResult::payload).
#[derive(Clone)]
pub struct JobResult {
    /// SHA-256 (lowercase hex) of the result bytes, surfaced on the `done` poll
    /// so a client can verify a collected result. When the payload is durable
    /// this doubles as the [`AssetStore`](crate::store::AssetStore) key.
    pub content_hash: String,
    /// Byte length of the result, surfaced on the `done` poll. Kept here so
    /// the poll never has to materialise a durable result's bytes just to report
    /// its size.
    pub size: usize,
    /// Issue 469 — the media type of the stored bytes, so `…/result` serves
    /// what was actually produced.
    ///
    /// Before this the collect route answered a hard-coded
    /// `application/pdf`, which is why the async route could not offer raster
    /// at all: a PNG job would have handed back image bytes labelled as a
    /// PDF, i.e. the exact mislabelling GH#20 was filed about, rebuilt on the
    /// other route. Recording the type on the result is what makes the async
    /// path able to answer honestly.
    pub content_type: &'static str,
    /// Where the bytes actually live.
    payload: JobResultPayload,
}

/// The two homes for a finished result's bytes. `Inline` is 437's default —
/// the refcounted [`Bytes`] live in the [`JobRecord`] until TTL (refcounted so
/// a collect hands out a view, never a copy). `Durable` keeps no
/// byte buffer at all: the bytes are in the [`AssetStore`](crate::store::AssetStore)
/// under `content_hash`, and the held [`PinGuard`] keeps the store from evicting
/// them before the record expires (retention-clock reconciliation).
#[derive(Clone)]
enum JobResultPayload {
    /// 437 behaviour: the PDF bytes held in RAM in the job record.
    Inline(Bytes),
    /// Issue 444: the bytes are in the durable store under `content_hash`. The
    /// held [`PinGuard`] is never read — it exists purely for its `Drop`, which
    /// unpins the result key when the last clone of the record goes away (TTL
    /// reap), so the pin's lifetime *is* the record's lifetime.
    Durable(#[allow(dead_code)] Arc<PinGuard>),
}

impl JobResult {
    /// An inline result (437 default): the bytes live in RAM in the record.
    #[must_use]
    pub fn inline(bytes: Bytes, content_hash: String, content_type: &'static str) -> Self {
        Self {
            content_hash,
            size: bytes.len(),
            content_type,
            payload: JobResultPayload::Inline(bytes),
        }
    }

    /// A durable result (Issue 444): the bytes are in the [`AssetStore`] under
    /// `content_hash`; `pin` holds them against eviction for the record's life.
    #[must_use]
    fn durable(
        content_hash: String,
        size: usize,
        content_type: &'static str,
        pin: PinGuard,
    ) -> Self {
        Self {
            content_hash,
            size,
            content_type,
            payload: JobResultPayload::Durable(Arc::new(pin)),
        }
    }

    /// Inline bytes if this result holds them in RAM, else `None` (a durable
    /// result is fetched from the store by [`content_hash`](JobResult::content_hash)
    /// in the collect route). The poll route never needs the bytes — it reads
    /// `size`/`content_hash` directly. [`Bytes`] is refcounted: this is a
    /// view, not a copy.
    #[must_use]
    pub fn inline_bytes(&self) -> Option<Bytes> {
        match &self.payload {
            JobResultPayload::Inline(bytes) => Some(bytes.clone()),
            JobResultPayload::Durable(_) => None,
        }
    }
}

/// The diagnostics a job carries, as the store holds them (Issue 475).
///
/// Refcounted rather than owned: a [`JobRecord`] is cloned on every poll and
/// every collect, and this list never changes after the terminal mark.
pub type JobDiagnostics = Arc<[crate::diagnostics::RenderDiagnostic]>;

/// No diagnostics — the state of a job that has not rendered yet, and of one
/// whose failure had nothing to report.
fn no_diagnostics() -> JobDiagnostics {
    Arc::from(Vec::new())
}

/// The full record for one job, as the store holds it.
#[derive(Clone)]
pub struct JobRecord {
    /// Current lifecycle state.
    pub state: JobState,
    /// On `Done`: the result. `None` otherwise.
    pub result: Option<JobResult>,
    /// On `Failed`: the structured error code + message (the SAME shape the
    /// sync `500` body carries). `None` otherwise.
    pub error: Option<JobErrorBody>,
    /// Issue 475 — what this render reported, on **either** terminal state.
    ///
    /// Issue 473 recorded this on [`JobResult`], which made it structurally
    /// impossible for a `Failed` job to carry any: `result` and `error` are
    /// alternatives, and the diagnostics lived inside the one a failure does
    /// not have. Yet the diagnostics most worth having are precisely the ones
    /// attached to a failure — a document that raised ten warnings and *then*
    /// hit the page ceiling was reporting the `403` and nothing else.
    ///
    /// Hoisting it to the record is the whole fix: the diagnostics now exist
    /// independently of whether a result does. Empty while the job is
    /// in-flight, and empty for a failure that had nothing to report (a
    /// timeout, a panic — see [`crate::diagnostics`] on that bounded gap).
    ///
    /// `Arc<[_]>` because a [`JobRecord`] is cloned on **every** poll and
    /// collect, and this is metadata that never changes after the terminal
    /// mark.
    pub diagnostics: JobDiagnostics,
    /// When this record was last mutated — drives retention/TTL expiry.
    updated: Instant,
}

/// The structured error attached to a `Failed` job — mirrors the sync error
/// body's `{ error, message }` so the async failure shape matches the sync
/// `500` exactly.
#[derive(Clone)]
pub struct JobErrorBody {
    /// Stable machine code (e.g. `"engine_error"`, `"bad_request"`).
    pub code: &'static str,
    /// Human-readable message.
    pub message: String,
}

impl JobErrorBody {
    /// Derive the structured error from an [`ApiError`], reusing its central
    /// status→code→message mapping so a failed async job is indistinguishable
    /// in shape from the sync route's error body.
    fn from_api_error(err: &ApiError) -> Self {
        Self {
            code: err.code(),
            message: err.message(),
        }
    }
}

/// The job store: a `Mutex<HashMap>` of records, expired lazily on every
/// access by a retention TTL so finished results don't accumulate in RAM.
/// Bounded by time (retention), not by count: the retention window is the
/// memory backstop. Large result bytes can be moved out of the record into
/// the asset store (`OTISK_JOB_RESULT_STORE=shared`, see the module doc).
pub struct MemoryJobStore {
    inner: Mutex<HashMap<JobId, JobRecord>>,
    retention: Duration,
    /// How long a `Queued`/`Running` record may sit un-updated before it is
    /// declared lost (→ `Failed`). See [`MemoryJobStore::new`].
    inflight_ttl: Duration,
}

impl MemoryJobStore {
    /// A store that retains finished jobs for `retention_ms` before they
    /// expire, and fails over in-flight records after `inflight_ttl_ms`.
    ///
    /// The in-flight TTL is the self-healing backstop for records whose
    /// worker never delivered a verdict — a worker task cancelled at shutdown
    /// mid-render, or a bug between `mark_running` and the terminal mark.
    /// Without it such a record would poll as `queued`/`running` forever
    /// (finished-only reaping can never touch it). It must be generously
    /// larger than the worst-case queue wait + render time — expiring a
    /// *live* queued job would only cost that job a spurious failure, but is
    /// wrong; the default (1 h) is far above any realistic wait.
    #[must_use]
    pub fn new(retention_ms: u64, inflight_ttl_ms: u64) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            retention: Duration::from_millis(retention_ms),
            inflight_ttl: Duration::from_millis(inflight_ttl_ms),
        }
    }

    /// Lazy reaping, called on each access (no background sweeper):
    ///
    /// 1. an in-flight (`Queued`/`Running`) record un-updated for longer than
    ///    the in-flight TTL transitions to `Failed` ("lost") — it then ages
    ///    out through the normal retention path below;
    /// 2. a finished (`Done`/`Failed`) record older than the retention window
    ///    is dropped, so an expired id reads as absent.
    fn reap_expired(&self, map: &mut HashMap<JobId, JobRecord>) {
        let now = Instant::now();
        for rec in map.values_mut() {
            let in_flight = matches!(rec.state, JobState::Queued | JobState::Running);
            if in_flight && now.duration_since(rec.updated) >= self.inflight_ttl {
                rec.state = JobState::Failed;
                // `diagnostics` stays as it is — empty, since the record never
                // reached a terminal mark. A job the server lost has, by
                // definition, nothing to report about its render.
                rec.error = Some(JobErrorBody {
                    code: "internal_error",
                    message: "job was lost by the server (no worker verdict within the \
                              in-flight TTL); resubmit"
                        .to_owned(),
                });
                rec.updated = now;
            }
        }
        let retention = self.retention;
        map.retain(|_, rec| {
            let finished = matches!(rec.state, JobState::Done | JobState::Failed);
            !(finished && now.duration_since(rec.updated) >= retention)
        });
    }

    /// Insert a freshly-accepted job in [`JobState::Queued`].
    pub fn insert_queued(&self, id: JobId) {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        self.reap_expired(&mut map);
        map.insert(
            id,
            JobRecord {
                state: JobState::Queued,
                result: None,
                error: None,
                diagnostics: no_diagnostics(),
                updated: Instant::now(),
            },
        );
    }

    /// Transition a job to [`JobState::Running`] (worker picked it up). A
    /// missing id (already reaped) is a no-op.
    pub fn mark_running(&self, id: &JobId) {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        if let Some(rec) = map.get_mut(id) {
            rec.state = JobState::Running;
            rec.updated = Instant::now();
        }
    }

    /// Store a successful result, with the diagnostics that render raised,
    /// and transition to [`JobState::Done`].
    pub fn mark_done(&self, id: &JobId, result: JobResult, diagnostics: JobDiagnostics) {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        if let Some(rec) = map.get_mut(id) {
            rec.state = JobState::Done;
            rec.result = Some(result);
            rec.diagnostics = diagnostics;
            rec.updated = Instant::now();
        }
    }

    /// Store a structured error, with whatever the render had reported before
    /// it failed, and transition to [`JobState::Failed`].
    ///
    /// The diagnostics are a parameter of *both* terminal marks rather than of
    /// the result, which is what lets a failed job carry them at all.
    pub fn mark_failed(&self, id: &JobId, error: JobErrorBody, diagnostics: JobDiagnostics) {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        if let Some(rec) = map.get_mut(id) {
            rec.state = JobState::Failed;
            rec.error = Some(error);
            // Issue 475 — set on the SAME line of the same method the success
            // path uses, so the two terminal states cannot drift into
            // reporting differently.
            rec.diagnostics = diagnostics;
            rec.updated = Instant::now();
        }
    }

    /// Fetch a job record, or `None` for an unknown / expired / reaped id.
    #[must_use]
    pub fn get(&self, id: &JobId) -> Option<JobRecord> {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        self.reap_expired(&mut map);
        map.get(id).cloned()
    }

    /// Delete a record outright. Used to roll back an `insert_queued` when the
    /// enqueue itself fails (queue full/closed): the client got an error, so
    /// no job may remain pollable. A missing id is a no-op.
    pub fn remove(&self, id: &JobId) {
        let mut map = self.inner.lock().expect("job store mutex poisoned");
        map.remove(id);
    }
}

/// A unit of queued work handed to a worker: the *validated* render (hashes +
/// sources + configured builder — **no asset bytes**; the worker materialises
/// those under a render permit) and — crucially — the
/// [`PinGuard`](crate::store::PinGuard), which moved out of the submit handler
/// and into this struct, so the assets the queued job references can't be
/// evicted before the worker renders.
struct QueuedJob {
    id: JobId,
    prepared: PreparedRender,
    /// The **validated, address-pinned** webhook target (Issue 443), or `None`
    /// for a polling-only job. Validation already happened at submit, so the
    /// worker has nothing left to decide: it either has an approved target or
    /// it makes no outbound request at all.
    callback: Option<Arc<CallbackTarget>>,
}

/// The async job subsystem, cloned into [`AppState`](crate::AppState). Holds
/// the job store, the (bounded) queue sender, and the shared render semaphore
/// the workers drain against.
#[derive(Clone)]
pub struct JobSystem {
    store: Arc<MemoryJobStore>,
    /// The bounded job queue. It owns capacity (`OTISK_JOB_QUEUE_MAX` →
    /// `429 queue_full`), backpressure, worker wakeups and shutdown.
    queue: async_channel::Sender<QueuedJob>,
    /// A parked clone of the MPMC receiver, held only to keep the channel
    /// **open** when `worker_count` is 0 (tests freeze the queue that way to
    /// exercise the `429` bound): async-channel closes a channel once its last
    /// receiver drops, so with no workers this handle is what lets a submit
    /// fill the queue and get `Full` (→ `429`) instead of `Closed`. It is
    /// never drained. Workers still exit normally at shutdown — each worker's
    /// own receiver clone returns `Err(Closed)` from `recv` once every sender
    /// is dropped, regardless of this parked handle.
    _receiver: async_channel::Receiver<QueuedJob>,
    /// The durable result store (Issue 444), or `None` for 437's inline-in-RAM
    /// behaviour. When `Some`, a finished render's PDF bytes are `put` here keyed
    /// by `content_hash` and the [`JobRecord`] keeps only a pinned pointer; when
    /// `None`, the bytes live inline in the record (byte-for-byte 437).
    result_store: Option<Arc<SharedStore>>,
    /// The outbound callback subsystem (Issue 443), or `None` when
    /// `OTISK_CALLBACK_ALLOW` is unset/empty. `None` is the deny-by-default
    /// posture in its strongest form: with no delivery handle there is no
    /// validated target, no detached task, and no socket — the server's egress
    /// path does not exist for that deployment.
    callback: Option<Arc<CallbackDelivery>>,
}

/// The service-wide render bounds a worker needs, carried together.
///
/// The service-wide scalars threaded identically down the same four-deep call chain
/// (`spawn` → `worker_loop` → `run_job` → `execute_job`). Bundling them keeps
/// that chain growing by one parameter rather than one per bound, and makes
/// it obvious at every hop that these are the service-wide limits.
#[derive(Debug, Clone, Copy)]
pub struct WorkerLimits {
    /// Wall-clock budget for one render (`OTISK_RENDER_TIMEOUT_MS`), the same
    /// backstop the sync route uses.
    pub render_timeout_ms: u64,
    /// Issue 469 — ceiling on a raster render's `width_px × height_px`
    /// (`OTISK_MAX_RASTER_PIXELS`).
    pub max_raster_pixels: u64,
    /// GH #199: ceiling on the summed pixels of every page one raster
    /// render paints (`OTISK_MAX_RASTER_TOTAL_PIXELS`).
    pub max_raster_total_pixels: u64,
    /// Issue 462 — ceiling on a render's page count (`OTISK_MAX_PAGES`), the
    /// same number the sync route enforces so the two paths refuse the same
    /// documents.
    pub max_pages: u32,
}

impl JobSystem {
    /// Build the subsystem and spawn `worker_count` background workers draining
    /// the queue (a `worker_count` of 0 spawns none — config guarantees ≥ 1 in
    /// production; tests use 0 to freeze the queue). Workers share BOTH
    /// `admission` (the global in-flight render *count* cap) and
    /// `render_asset_budget` (one global in-flight asset-copy *byte* budget)
    /// with the sync route, so async + sync jobs jointly respect both bounds.
    /// `limits` carries the service-wide render bounds (wall clock, raster
    /// pixel ceiling, page ceiling), the same numbers the sync route enforces. `queue_max` bounds how many accepted jobs
    /// may wait for a worker; a submit beyond it is rejected with `429`.
    ///
    /// The workers are detached tokio tasks; they live for the process. On
    /// graceful shutdown the queue sender is dropped with `AppState`, the
    /// channel closes, and the workers exit once drained.
    /// `asset_store` is the store the workers materialise render assets from
    /// (under a permit); `result_store` is the durable result backend (Issue
    /// 444): pass `Some` to store finished PDF bytes in the
    /// [`AssetStore`](crate::store::AssetStore) (keeping only a pinned pointer
    /// in the in-memory record), or `None` for 437's inline-in-RAM behaviour.
    // Nine construction inputs: the job store, the asset + result stores, the
    // two shared render-admission bounds (the admission policy + the byte
    // budget), and three scalar knobs. They are distinct shared singletons wired once at
    // startup, so grouping them into a struct purely to satisfy the arg-count
    // lint would add indirection without clarifying anything.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn spawn(
        store: Arc<MemoryJobStore>,
        asset_store: &Arc<SharedStore>,
        result_store: Option<Arc<SharedStore>>,
        admission: &Arc<Semaphore>,
        render_asset_budget: &Arc<Semaphore>,
        worker_count: usize,
        limits: WorkerLimits,
        queue_max: usize,
        callback: Option<Arc<CallbackDelivery>>,
    ) -> Self {
        // A real bounded MPMC channel: every worker holds its own cloneable
        // receiver and pulls jobs concurrently, with no shared receiver mutex
        // and no serialisation across `recv().await`. Capacity is `queue_max`
        // (min 1, since async-channel rejects a zero-capacity bounded channel);
        // a submit that finds it full is rejected with `429` (see `submit`).
        let (tx, rx) = async_channel::bounded::<QueuedJob>(queue_max.max(1));
        for _ in 0..worker_count {
            let rx = rx.clone();
            let store = Arc::clone(&store);
            let asset_store = Arc::clone(asset_store);
            let result_store = result_store.clone();
            let admission = Arc::clone(admission);
            let budget = Arc::clone(render_asset_budget);
            let callback = callback.clone();
            tokio::spawn(async move {
                worker_loop(
                    rx,
                    store,
                    &asset_store,
                    result_store,
                    admission,
                    budget,
                    limits,
                    callback,
                )
                .await;
            });
        }
        Self {
            store,
            queue: tx,
            _receiver: rx,
            result_store,
            callback,
        }
    }

    /// The job store, for the poll / collect handlers.
    #[must_use]
    pub fn store(&self) -> &MemoryJobStore {
        &self.store
    }

    /// Materialise the PDF bytes of a finished result for the collect route.
    ///
    /// An inline result (437) returns its in-RAM bytes directly. A durable
    /// result (Issue 444) is fetched from the [`AssetStore`](crate::store::AssetStore)
    /// by `content_hash`; the result's [`PinGuard`] guarantees the key was still
    /// present (not evicted) for the record's whole life, so this is expected to
    /// hit — `None` here means the durable backend genuinely lost the blob
    /// (e.g. external GC raced the metadata TTL), which the route maps to a `500`.
    pub async fn result_bytes(&self, result: &JobResult) -> Option<Bytes> {
        if let Some(inline) = result.inline_bytes() {
            return Some(inline);
        }
        // Durable: the bytes live in the asset store under the content hash,
        // the same key `store_result` wrote them to.
        let store = self.result_store.as_ref()?;
        let hash = Sha256Hex::parse(&result.content_hash)?;
        store.get(&crate::store::StoreKey::shared(hash)).await
    }

    /// Validate + prepare the render (pinning its assets — no asset bytes are
    /// copied), record the job as `queued`, and enqueue it. Returns the new id.
    ///
    /// The pin is built here (in [`prepare_render`]) and moves into the queued
    /// job, so the assets survive eviction until the worker runs.
    ///
    /// # Errors
    ///
    /// - The same `ApiError`s the sync route's validation does (missing
    ///   assets, bad options, …), so a bad submit fails *synchronously* with
    ///   the same status the sync route would return — no job is created.
    /// - [`ApiError::CallbackUrlRejected`] (`400`) when a supplied
    ///   `callback_url` is refused by the egress policy (Issue 443) — checked
    ///   **first**, so a disallowed URL costs neither a pin nor a queue slot.
    /// - [`ApiError::QueueFull`] (`429`) when `OTISK_JOB_QUEUE_MAX` jobs are
    ///   already waiting — the submit is rolled back; no job is created.
    pub async fn submit(
        &self,
        state: &AppState,
        mut req: RenderRequest,
    ) -> Result<JobId, ApiError> {
        // Vet the webhook target before anything else: a refused URL must not
        // leave behind pinned assets or an accepted job.
        let callback = self.validate_callback(req.callback_url.take()).await?;
        let prepared = prepare_render(state, req).await?;
        let id = JobId::next();
        // Insert the record BEFORE the enqueue: a worker could pull the job
        // the instant it lands in the channel, and its `mark_running` on a
        // not-yet-inserted id would be a silent no-op (the job would render
        // yet never become collectable). A failed enqueue rolls it back.
        self.store.insert_queued(id.clone());
        // A full/closed queue hands the job back, so nothing is left queued.
        match self.queue.try_send(QueuedJob {
            id: id.clone(),
            prepared,
            callback,
        }) {
            Ok(()) => Ok(id),
            Err(async_channel::TrySendError::Full(_)) => {
                self.store.remove(&id);
                Err(ApiError::QueueFull)
            }
            // Closed (workers gone — only at shutdown): an internal error
            // rather than silently dropping the job.
            Err(async_channel::TrySendError::Closed(_)) => {
                self.store.remove(&id);
                Err(ApiError::Internal {
                    message: "job queue is closed".to_owned(),
                })
            }
        }
    }

    /// Resolve a submitted `callback_url` into a validated, address-pinned
    /// target — or a `400`.
    ///
    /// The three outcomes, in order:
    ///
    /// 1. no `callback_url` → `None`: pure polling, byte-for-byte the Issue 437
    ///    behaviour, and no egress code is touched;
    /// 2. a `callback_url` but **no delivery subsystem** (`OTISK_CALLBACK_ALLOW`
    ///    unset/empty) → `400`. This is the deny-by-default rule: the feature is
    ///    off, and the caller is told so explicitly rather than having the field
    ///    silently ignored;
    /// 3. a `callback_url` with callbacks enabled → the two-gate egress check in
    ///    [`crate::callback`] (allow-listed host **and** every resolved address
    ///    permitted), returning the pinned [`CallbackTarget`] or a `400` naming
    ///    the reason.
    async fn validate_callback(
        &self,
        url: Option<String>,
    ) -> Result<Option<Arc<CallbackTarget>>, ApiError> {
        let Some(url) = url else {
            return Ok(None);
        };
        let Some(delivery) = self.callback.as_ref() else {
            return Err(ApiError::CallbackUrlRejected {
                reason: "callback delivery is disabled on this server: OTISK_CALLBACK_ALLOW is \
                         unset or empty, so no outbound callback target is permitted (deny by \
                         default). Poll GET /render/jobs/{id} instead."
                    .to_owned(),
            });
        };
        match delivery.validate(&url).await {
            Ok(target) => Ok(Some(Arc::new(target))),
            Err(rejection) => {
                tracing::debug!(reason = %rejection.message(), "callback_url refused at submit");
                Err(ApiError::CallbackUrlRejected {
                    reason: rejection.message(),
                })
            }
        }
    }
}

/// One worker: take the next job off its own clone of the MPMC receiver and
/// render it under a render permit (so async + sync never jointly exceed the
/// global in-flight cap), holding the job's pin for the render's lifetime.
/// The channel hands each job to exactly one waiting worker.
// Eight inputs, all owned/borrowed shared singletons handed down from
// `JobSystem::spawn` and threaded through unchanged; see the note there.
#[allow(clippy::too_many_arguments)]
async fn worker_loop(
    rx: async_channel::Receiver<QueuedJob>,
    store: Arc<MemoryJobStore>,
    asset_store: &Arc<SharedStore>,
    result_store: Option<Arc<SharedStore>>,
    admission: Arc<Semaphore>,
    render_asset_budget: Arc<Semaphore>,
    limits: WorkerLimits,
    callback: Option<Arc<CallbackDelivery>>,
) {
    // `recv` returns `Err(Closed)` once every sender is dropped AND the queue is
    // drained (shutdown) — the loop then exits.
    while let Ok(job) = rx.recv().await {
        run_job(
            job,
            &store,
            asset_store,
            result_store.as_ref(),
            &admission,
            &render_asset_budget,
            limits,
            callback.as_ref(),
        )
        .await;
    }
}

/// Render one queued job: acquire a global render permit, mark it `running`,
/// materialise the asset copies + engine (under the permit), run the
/// synchronous engine render on the blocking pool (holding the pin + permit),
/// bound it by the wall-clock timeout, and store the result/error.
// Eight inputs for the same reason `JobSystem::spawn` has nine: they are the
// distinct shared singletons the worker was handed, threaded through unchanged.
#[allow(clippy::too_many_arguments)]
async fn run_job(
    job: QueuedJob,
    store: &MemoryJobStore,
    asset_store: &Arc<SharedStore>,
    result_store: Option<&Arc<SharedStore>>,
    admission: &Arc<Semaphore>,
    render_asset_budget: &Arc<Semaphore>,
    limits: WorkerLimits,
    callback: Option<&Arc<CallbackDelivery>>,
) {
    let QueuedJob {
        id,
        prepared,
        callback: target,
    } = job;

    // A record the in-flight TTL already declared lost (or that vanished
    // entirely) has told its client "failed — resubmit"; rendering it anyway
    // would resurrect a supposedly-terminal job. Skip it (dropping the pin).
    match store.get(&id) {
        Some(rec) if rec.state == JobState::Queued => {}
        _ => {
            tracing::warn!(job_id = %id, "skipping stale queued job (record lost or already terminal)");
            return;
        }
    }

    execute_job(
        &id,
        prepared,
        store,
        asset_store,
        result_store,
        admission,
        render_asset_budget,
        limits,
    )
    .await;

    // The webhook fires only AFTER the terminal state + result are in the
    // store, and `notify` detaches — so a dead receiver can never delay this
    // worker's next job, nor make the result uncollectable.
    if let (Some(delivery), Some(target)) = (callback, target) {
        notify_terminal(delivery, target, store, &id);
    }
}

/// Build the completion notification from the record the store now holds, and
/// hand it to the detached deliverer.
///
/// Reading the record back — rather than threading the outcome out of
/// [`execute_job`] — is deliberate: the webhook then reports **exactly** what a
/// poll of `GET /render/jobs/{id}` reports, by construction, so the two can
/// never drift apart. It also means the payload is built from the same
/// lightweight metadata the poll uses (`content_hash` / `size` off the record),
/// never by materialising a durable result's bytes.
fn notify_terminal(
    delivery: &Arc<CallbackDelivery>,
    target: Arc<CallbackTarget>,
    store: &MemoryJobStore,
    id: &JobId,
) {
    let Some(rec) = store.get(id) else {
        tracing::debug!(
            job_id = %id,
            "job record expired before its callback could be built; skipping delivery"
        );
        return;
    };
    let note = match rec.state {
        JobState::Done => {
            let (content_hash, size) = rec
                .result
                .map_or((None, None), |r| (Some(r.content_hash), Some(r.size)));
            Notification {
                job_id: id.to_string(),
                status: JobState::Done.as_str(),
                content_hash,
                size,
                // A LINK, not the bytes: the receiver collects the PDF from the
                // same route a poller would.
                result_location: Some(format!("/render/jobs/{id}/result")),
            }
        }
        JobState::Failed => Notification {
            job_id: id.to_string(),
            status: JobState::Failed.as_str(),
            content_hash: None,
            size: None,
            result_location: None,
        },
        // Not terminal — only reachable if the record was recycled underneath
        // us. Nothing to announce.
        JobState::Queued | JobState::Running => return,
    };
    delivery.notify(target, note);
}

/// The render itself: acquire the global admission bounds, materialise, run the
/// engine, and record the verdict. Split out of [`run_job`] so the terminal
/// state is guaranteed to be stored **before** any webhook is considered.
// Eight inputs, threaded through unchanged from the worker; see `JobSystem::spawn`.
#[allow(clippy::too_many_arguments)]
async fn execute_job(
    id: &JobId,
    prepared: PreparedRender,
    store: &MemoryJobStore,
    asset_store: &Arc<SharedStore>,
    result_store: Option<&Arc<SharedStore>>,
    admission: &Arc<Semaphore>,
    render_asset_budget: &Arc<Semaphore>,
    limits: WorkerLimits,
) {
    // Admit through the SAME semaphore the sync route uses, so async + sync
    // share one global in-flight render bound. We mark the job `running` only AFTER the permit is in hand, so the
    // observable `running` state reflects renders actually executing (a job
    // blocked on admission stays `queued`) — and the count of `running` jobs can
    // never exceed the cap.
    // Issue 473/475 — the options this output cannot use, resolved at SUBMIT
    // by the same validation the sync route runs, so a job reports the
    // identical diagnostics the sync render of the same body would. Read
    // FIRST, before anything can fail: every refusal below carries these,
    // whether or not the render ever ran.
    let option_diagnostics: JobDiagnostics = Arc::from(prepared.option_diagnostics());

    let permit = match crate::routes::render::acquire_render_permit(admission).await {
        Ok(p) => p,
        Err(api) => {
            store.mark_failed(
                id,
                JobErrorBody::from_api_error(&api),
                Arc::clone(&option_diagnostics),
            );
            return;
        }
    };

    store.mark_running(id);

    // Reserve this job's asset-copy bytes from the SAME shared byte budget the
    // sync route uses (so async + sync jointly bound peak asset-copy memory,
    // exactly as they jointly bound render count via `render_semaphore`).
    // Acquired before materialisation, so a job waiting on the budget holds
    // pins, not bytes. An over-whole-budget set was already rejected at submit
    // (`prepare_render` → 413), so this only waits for earlier renders' bytes.
    let total_asset_bytes = prepared.total_asset_bytes();
    // The same ceilings the sync route applies, so the two paths cannot drift.
    let page_limit = limits.max_pages;
    let effective_timeout_ms = prepared.effective_timeout_ms();
    // Issue 469 — PDF or one rasterised page, decided at submit by the SAME
    // option validation the sync route runs. Read here, before materialisation
    // consumes the prepared work.
    let output = prepared.output();
    // Read before the render takes `output`.
    let content_type = output.content_type();
    let budget_permit = match acquire_asset_budget(render_asset_budget, total_asset_bytes).await {
        Ok(p) => p,
        Err(api) => {
            store.mark_failed(
                id,
                JobErrorBody::from_api_error(&api),
                Arc::clone(&option_diagnostics),
            );
            return;
        }
    };

    // Materialise the asset copies + engine now — under the permit + budget, so
    // queued jobs waiting behind either bound hold pins, not asset bytes (the
    // same ordering the sync route uses).
    let ready = match materialize_render(asset_store.as_ref(), prepared).await {
        Ok(ready) => ready,
        Err(api) => {
            store.mark_failed(
                id,
                JobErrorBody::from_api_error(&api),
                Arc::clone(&option_diagnostics),
            );
            return;
        }
    };
    let crate::routes::render::ReadyRender {
        engine,
        pin,
        html,
        css,
    } = ready;

    let timeout = Duration::from_millis(effective_timeout_ms);
    // Identical to the sync route: hold the pin + permit across the synchronous
    // render on the blocking pool. The pin (moved in from submit) drops here,
    // unpinning the assets once the render completes.
    let join = tokio::task::spawn_blocking(move || {
        let _pin = pin;
        let _permit = permit;
        let _budget_permit = budget_permit;
        // The SAME function the sync route runs — render, enforce the page
        // ceiling, encode — which is what keeps `POST /render/jobs` producing
        // bytes identical to `POST /render` for identical inputs, raster
        // included (Issue 469).
        crate::routes::render::render_output(
            &engine,
            &html,
            &css,
            output,
            crate::routes::render::RasterLimits {
                max_pixels: limits.max_raster_pixels,
                max_total_pixels: limits.max_raster_total_pixels,
            },
            page_limit,
        )
        // A multi-page raster (`options.pages`, GH #199) is served as the
        // same zip the sync route answers with inline, packed here on the
        // blocking pool like the encode before it.
        .and_then(crate::routes::render::RenderOutput::into_bytes)
    });

    match tokio::time::timeout(timeout, join).await {
        Ok(Ok(Ok((bytes, engine_diagnostics)))) => {
            let diagnostics = merged_diagnostics(&option_diagnostics, engine_diagnostics);
            let hash = Sha256Hex::of(&bytes);
            let content_hash = hash.as_str().to_owned();
            let result = store_result(result_store, hash, content_hash, bytes, content_type).await;
            store.mark_done(id, result, diagnostics);
        }
        // The render was refused — a `RenderError` mapped to the sync route's
        // 500 body, or one of its `4xx` refusals (the page ceiling, an
        // out-of-range raster page, an over-cap resolution). All of them land
        // on the job as `failed` carrying the code the sync route would have
        // returned, so the two surfaces stay indistinguishable.
        //
        // Issue 475 — and now carrying what the render reported before it was
        // refused, merged in exactly the order the sync route merges it. That
        // is what makes the poll of a failed job and the sync refusal of the
        // same body agree, which a test pins.
        Ok(Ok(Err(failure))) => {
            let crate::routes::render::RenderFailure { error, diagnostics } = failure;
            store.mark_failed(
                id,
                JobErrorBody::from_api_error(&error),
                merged_diagnostics(&option_diagnostics, diagnostics),
            );
        }
        // The blocking task panicked / was cancelled — a bug, not bad input.
        // No returned value, so no engine diagnostics exist to record: the
        // request-level ones are all this can honestly carry (Issue 475's
        // documented, bounded gap — see `crate::diagnostics`).
        Ok(Err(join_err)) => {
            store.mark_failed(
                id,
                JobErrorBody {
                    code: "internal_error",
                    message: format!("render task failed: {join_err}"),
                },
                Arc::clone(&option_diagnostics),
            );
        }
        // Wall-clock timeout — same shape (and, since Issue 458, the same
        // quota-vs-server classification) the sync route uses. The render is
        // still running on the blocking pool, so there is nothing to read
        // diagnostics off here either.
        Err(_elapsed) => {
            let api = crate::routes::render::timeout_error(limits.render_timeout_ms);
            store.mark_failed(
                id,
                JobErrorBody::from_api_error(&api),
                Arc::clone(&option_diagnostics),
            );
        }
    }
}

/// Issue 473/475 — the request-level diagnostics first (they are about the
/// request), then the engine's, in the order the engine raised them.
///
/// The **same** order the sync route builds, deliberately: the two paths
/// report one list for one input, on success and on failure alike, and a
/// client must not be able to tell which transport produced it.
fn merged_diagnostics(
    request_level: &JobDiagnostics,
    engine: Vec<crate::diagnostics::RenderDiagnostic>,
) -> JobDiagnostics {
    if engine.is_empty() {
        // The common case: nothing to merge, so share the existing allocation.
        return Arc::clone(request_level);
    }
    let mut all = request_level.to_vec();
    all.extend(engine);
    Arc::from(all)
}

/// Build the [`JobResult`] for a successful render, storing the heavy PDF bytes
/// durably when a `result_store` is configured (Issue 444) and otherwise keeping
/// them inline in RAM (437 default).
///
/// On the durable path the bytes go through the fallible
/// [`AssetStore::try_put`] under their content hash (idempotent, so identical
/// inputs dedup to one blob), then the key is **pinned** for the result's life
/// so the retention clocks reconcile: the bytes can't be evicted before the
/// metadata record TTLs out. On a `try_put` error (backend outage) we fall
/// back to an inline result rather than hand back a result whose bytes the
/// collect route couldn't fetch — correctness over the RAM saving. (`try_put`
/// — not a post-`put` `contains` probe — is load-bearing here: with a tiered
/// store a `contains` after `put` would be answered by the just-warmed hot
/// cache and could never observe the durable tier's failure.)
async fn store_result(
    result_store: Option<&Arc<SharedStore>>,
    hash: Sha256Hex,
    content_hash: String,
    bytes: Vec<u8>,
    content_type: &'static str,
) -> JobResult {
    let bytes = Bytes::from(bytes);
    let Some(store) = result_store else {
        return JobResult::inline(bytes, content_hash, content_type);
    };
    let size = bytes.len();
    let key = crate::store::StoreKey::shared(hash);
    match store.try_put(key.clone(), bytes.clone()).await {
        Ok(_) => {
            // Pin the result key for the record's life so a concurrent
            // eviction (the in-memory LRU tier) can't drop the bytes before
            // the metadata expires. A never-evicting backend (disk / object
            // store) pins on the no-op tier.
            let pin = store.pin(std::slice::from_ref(&key));
            JobResult::durable(content_hash, size, content_type, pin)
        }
        Err(e) => {
            // The durable write didn't take (backend outage). Keep the bytes
            // in RAM so `…/result` still returns them — degraded to 437's
            // behaviour for this one job rather than a result that 500s on
            // collect. NOTE: such a result does not survive a restart.
            tracing::warn!(
                error = %e,
                content_hash = %content_hash,
                "durable result store did not retain the result; falling back to in-RAM bytes"
            );
            JobResult::inline(bytes, content_hash, content_type)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_id_round_trips_and_is_unique() {
        let a = JobId::next();
        let b = JobId::next();
        assert_ne!(a, b, "consecutive ids must differ");
        assert_eq!(JobId::parse(a.as_str()).unwrap(), a);
        // Wrong shapes don't parse to an id we'd have minted.
        assert!(JobId::parse("short").is_none());
        assert!(JobId::parse(&"g".repeat(32)).is_none());
    }

    /// A generous in-flight TTL that never fires within a test run.
    const NEVER_STALE_MS: u64 = 3_600_000;

    #[test]
    fn memory_store_lifecycle_transitions() {
        let store = MemoryJobStore::new(60_000, NEVER_STALE_MS);
        let id = JobId::next();
        store.insert_queued(id.clone());
        assert_eq!(store.get(&id).unwrap().state, JobState::Queued);
        store.mark_running(&id);
        assert_eq!(store.get(&id).unwrap().state, JobState::Running);
        store.mark_done(
            &id,
            JobResult::inline(
                Bytes::from_static(b"%PDF-"),
                "deadbeef".to_owned(),
                "application/pdf",
            ),
            no_diagnostics(),
        );
        let rec = store.get(&id).unwrap();
        assert_eq!(rec.state, JobState::Done);
        assert_eq!(&rec.result.unwrap().inline_bytes().unwrap()[..], b"%PDF-");
    }

    #[test]
    fn memory_store_expires_finished_jobs_after_retention() {
        // Zero retention: a finished job is reaped on the very next access.
        let store = MemoryJobStore::new(0, NEVER_STALE_MS);
        let id = JobId::next();
        store.insert_queued(id.clone());
        // Queued (in-flight) is never reaped, even at zero retention.
        assert!(store.get(&id).is_some(), "queued job must not expire");
        store.mark_done(
            &id,
            JobResult::inline(Bytes::new(), String::new(), "application/pdf"),
            no_diagnostics(),
        );
        // Finished + zero retention → gone on the next get.
        assert!(
            store.get(&id).is_none(),
            "a finished job past retention must read as absent (expired)"
        );
    }

    #[test]
    fn a_failed_job_keeps_the_diagnostics_its_render_raised() {
        // ACCEPTANCE (475): the carrier is the RECORD, not the result — so a
        // job that reaches `Failed` still holds what its render reported.
        // Before this, `diagnostics` lived on `JobResult` and `result`/`error`
        // are alternatives, so this was impossible by construction: the
        // refusal a caller most needs explaining was the one that explained
        // nothing.
        let store = MemoryJobStore::new(60_000, NEVER_STALE_MS);
        let id = JobId::next();
        store.insert_queued(id.clone());
        assert!(
            store.get(&id).unwrap().diagnostics.is_empty(),
            "an in-flight job has nothing to report yet"
        );

        let raised = vec![crate::diagnostics::RenderDiagnostic::Engine {
            code: otisk::DiagCode::OverflowTruncated,
            severity: otisk::Severity::Info,
        }];
        store.mark_failed(
            &id,
            JobErrorBody {
                code: "page_limit_exceeded",
                message: "render produced at least 3 pages".to_owned(),
            },
            Arc::from(raised.clone()),
        );

        let rec = store.get(&id).expect("record still within retention");
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.result.is_none(), "a failed job has no result…");
        assert_eq!(
            &rec.diagnostics[..],
            &raised[..],
            "…and yet it carries the diagnostics, because they no longer hang \
             off the result it does not have",
        );
        assert_eq!(
            rec.error.expect("the failure is still reported").code,
            "page_limit_exceeded"
        );
    }

    #[test]
    fn unknown_id_is_absent() {
        let store = MemoryJobStore::new(60_000, NEVER_STALE_MS);
        assert!(store.get(&JobId::next()).is_none());
    }

    #[test]
    fn stale_in_flight_job_fails_over_after_inflight_ttl() {
        // Zero in-flight TTL: a queued/running record whose worker never
        // delivers a verdict reads as `failed` (with the "lost" diagnostic) on
        // the next access instead of polling as in-flight forever.
        let store = MemoryJobStore::new(60_000, 0);
        let id = JobId::next();
        store.insert_queued(id.clone());
        let rec = store.get(&id).expect("record still within retention");
        assert_eq!(rec.state, JobState::Failed, "stale in-flight → failed");
        let err = rec.error.expect("lost job carries the diagnostic");
        assert_eq!(err.code, "internal_error");
        assert!(
            err.message.contains("lost"),
            "message should say the job was lost: {}",
            err.message
        );

        // And the failed record then ages out through normal retention.
        let store = MemoryJobStore::new(0, 0);
        let id = JobId::next();
        store.insert_queued(id.clone());
        assert!(
            store.get(&id).is_none(),
            "stale → failed → zero retention reaps it in the same pass"
        );
    }

    #[test]
    fn remove_rolls_back_a_queued_record() {
        let store = MemoryJobStore::new(60_000, NEVER_STALE_MS);
        let id = JobId::next();
        store.insert_queued(id.clone());
        store.remove(&id);
        assert!(store.get(&id).is_none(), "removed record must be absent");
        // Removing an unknown id is a harmless no-op.
        store.remove(&JobId::next());
    }

    // --- Issue 444: durable result store ------------------------------------

    use crate::store::{AssetStore, Pinnable, PutOutcome, SharedStore, StoreKey};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A counting fake [`AssetStore`] (+ [`Pinnable`]) for the durable-result
    /// tests: it records how many byte buffers it holds and the live pin count,
    /// so a test can assert result bytes land HERE (the durable store) — not in
    /// the in-memory job record — and that the pin is released exactly when the
    /// record drops.
    #[derive(Default)]
    struct CountingAssetStore {
        blobs: Mutex<HashMap<StoreKey, Bytes>>,
        puts: AtomicUsize,
        live_pins: AtomicUsize,
    }

    impl CountingAssetStore {
        fn blob_count(&self) -> usize {
            self.blobs.lock().unwrap().len()
        }
        fn live_pins(&self) -> usize {
            self.live_pins.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl AssetStore for CountingAssetStore {
        async fn get(&self, key: &StoreKey) -> Option<Bytes> {
            self.blobs.lock().unwrap().get(key).cloned()
        }
        async fn contains(&self, key: &StoreKey) -> bool {
            self.blobs.lock().unwrap().contains_key(key)
        }
        async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
            self.puts.fetch_add(1, Ordering::SeqCst);
            match self.blobs.lock().unwrap().insert(key, bytes) {
                Some(_) => PutOutcome::AlreadyPresent,
                None => PutOutcome::Created,
            }
        }
        async fn size(&self, key: &StoreKey) -> Result<Option<u64>, crate::store::StoreError> {
            Ok(self.blobs.lock().unwrap().get(key).map(|b| b.len() as u64))
        }
    }

    impl Pinnable for CountingAssetStore {
        fn pin_keys(&self, keys: &[StoreKey]) {
            self.live_pins.fetch_add(keys.len(), Ordering::SeqCst);
        }
        fn unpin_keys(&self, keys: &[StoreKey]) {
            self.live_pins.fetch_sub(keys.len(), Ordering::SeqCst);
        }
    }

    /// Wrap a single [`CountingAssetStore`] as both the backend and the pin tier
    /// of a [`SharedStore`], the shape `store_result`/`result_bytes` consume.
    fn shared_over(fake: &Arc<CountingAssetStore>) -> Arc<SharedStore> {
        Arc::new(SharedStore::new(
            Arc::clone(fake) as Arc<dyn AssetStore>,
            Arc::clone(fake) as Arc<dyn Pinnable>,
        ))
    }

    #[tokio::test]
    async fn durable_result_round_trips_byte_identical() {
        // ACCEPTANCE (444): with a durable result store, `…/result` returns the
        // byte-identical PDF — the bytes survive the round-trip through the
        // content-addressed store.
        let fake = Arc::new(CountingAssetStore::default());
        let store = shared_over(&fake);
        let pdf = b"%PDF-1.7 durable result bytes".to_vec();
        let key = Sha256Hex::of(&pdf);
        let hash = key.as_str().to_owned();

        let result = store_result(
            Some(&store),
            key,
            hash.clone(),
            pdf.clone(),
            "application/pdf",
        )
        .await;
        // It is a DURABLE result: holds no inline bytes.
        assert!(
            result.inline_bytes().is_none(),
            "a durable result must not keep the bytes inline in the record"
        );
        assert_eq!(result.content_hash, hash);
        assert_eq!(result.size, pdf.len());

        // The bytes are fetched back from the store, byte-identical.
        let jobs = JobSystem::spawn(
            Arc::new(MemoryJobStore::new(60_000, NEVER_STALE_MS)),
            &store,
            Some(Arc::clone(&store)),
            &Arc::new(Semaphore::new(1)),
            &Arc::new(Semaphore::new(1)),
            1,
            WorkerLimits {
                render_timeout_ms: 1_000,
                max_raster_pixels: 25_000_000,
                max_raster_total_pixels: 100_000_000,
                max_pages: 100,
            },
            64,
            None,
        );
        let got = jobs
            .result_bytes(&result)
            .await
            .expect("durable bytes present");
        assert_eq!(&got[..], &pdf[..], "durable result must be byte-identical");
    }

    #[tokio::test]
    async fn durable_results_do_not_grow_record_ram_and_dedup() {
        // ACCEPTANCE (444): N finished large jobs do NOT pile their bytes into
        // the in-memory records — the bytes live in the durable store. We assert
        // via the counting fake: every result holds no inline bytes, and
        // identical inputs dedup to ONE stored blob (content-addressed).
        let fake = Arc::new(CountingAssetStore::default());
        let store = shared_over(&fake);

        let big = vec![0xABu8; 4096];
        let key = Sha256Hex::of(&big);
        let hash = key.as_str().to_owned();

        let mut results = Vec::new();
        for _ in 0..16 {
            let r = store_result(
                Some(&store),
                key.clone(),
                hash.clone(),
                big.clone(),
                "application/pdf",
            )
            .await;
            assert!(
                r.inline_bytes().is_none(),
                "no finished job may retain its bytes inline under the durable store"
            );
            results.push(r);
        }
        // 16 identical results → exactly ONE blob in the durable store (dedup),
        // and the in-memory records carry none of the 4 KiB payloads.
        assert_eq!(
            fake.blob_count(),
            1,
            "identical results must dedup to a single content-addressed blob"
        );
        // Drop every record: the pins release, so the store may reclaim.
        drop(results);
        assert_eq!(
            fake.live_pins(),
            0,
            "dropping all records must release every result pin"
        );
    }

    #[tokio::test]
    async fn durable_result_pin_outlives_until_record_drops() {
        // The retention-clock reconciliation: the result key is pinned for as
        // long as the record (clone of it) lives, and only unpins when the last
        // clone drops — so the bytes can't be evicted before the metadata TTLs.
        let fake = Arc::new(CountingAssetStore::default());
        let store = shared_over(&fake);
        let pdf = b"%PDF- pinned".to_vec();
        let key = Sha256Hex::of(&pdf);
        let hash = key.as_str().to_owned();

        let result = store_result(Some(&store), key, hash, pdf, "application/pdf").await;
        assert_eq!(fake.live_pins(), 1, "a durable result pins its key");
        // Cloning the record (the store's `get` returns a clone) keeps the pin
        // alive via the shared `Arc<PinGuard>`.
        let clone = result.clone();
        assert_eq!(
            fake.live_pins(),
            1,
            "an Arc-shared pin is not double-counted"
        );
        drop(result);
        assert_eq!(fake.live_pins(), 1, "pin survives while a clone is live");
        drop(clone);
        assert_eq!(
            fake.live_pins(),
            0,
            "pin releases when the last clone drops"
        );
    }

    #[tokio::test]
    async fn inline_result_keeps_bytes_in_ram_when_no_durable_store() {
        // Default 437 behaviour: with no result store, the bytes stay inline in
        // the record (byte-for-byte the pre-444 path).
        let pdf = b"%PDF- inline".to_vec();
        let key = Sha256Hex::of(&pdf);
        let hash = key.as_str().to_owned();
        let result = store_result(None, key, hash, pdf.clone(), "application/pdf").await;
        assert_eq!(
            &result
                .inline_bytes()
                .expect("inline path keeps bytes in RAM")[..],
            &pdf[..]
        );
    }

    /// An [`AssetStore`] whose every write fails — the "durable backend down"
    /// fixture for the `store_result` fallback test.
    struct FailingPutStore;

    #[async_trait::async_trait]
    impl AssetStore for FailingPutStore {
        async fn get(&self, _key: &StoreKey) -> Option<Bytes> {
            None
        }
        async fn contains(&self, _key: &StoreKey) -> bool {
            // Deliberately `true`: simulates the tiered-store trap where a
            // warmed hot cache would answer a post-put `contains` probe even
            // though the durable write failed. `store_result` must not be
            // fooled — it has to key off `try_put`, not `contains`.
            true
        }
        async fn put(&self, _key: StoreKey, _bytes: Bytes) -> PutOutcome {
            PutOutcome::Created
        }
        async fn size(&self, _key: &StoreKey) -> Result<Option<u64>, crate::store::StoreError> {
            Ok(None)
        }
        async fn try_put(
            &self,
            _key: StoreKey,
            _bytes: Bytes,
        ) -> Result<PutOutcome, crate::store::StoreError> {
            Err(crate::store::StoreError {
                backend: "test",
                source: "simulated durable-write outage".to_owned(),
            })
        }
    }

    impl Pinnable for FailingPutStore {
        fn pin_keys(&self, _keys: &[StoreKey]) {}
        fn unpin_keys(&self, _keys: &[StoreKey]) {}
    }

    #[tokio::test]
    async fn durable_write_failure_falls_back_to_inline_bytes() {
        // A durable-store outage must degrade to 437's inline behaviour for
        // that job — the result stays collectable — and must be OBSERVABLE via
        // try_put even when a hot cache would answer `contains` with true.
        let failing = Arc::new(FailingPutStore);
        let store = Arc::new(SharedStore::new(
            Arc::clone(&failing) as Arc<dyn AssetStore>,
            failing as Arc<dyn Pinnable>,
        ));
        let pdf = b"%PDF- outage".to_vec();
        let key = Sha256Hex::of(&pdf);
        let hash = key.as_str().to_owned();

        let result = store_result(
            Some(&store),
            key,
            hash.clone(),
            pdf.clone(),
            "application/pdf",
        )
        .await;
        let inline = result
            .inline_bytes()
            .expect("a failed durable write must fall back to inline bytes");
        assert_eq!(&inline[..], &pdf[..]);
        assert_eq!(result.content_hash, hash);
    }
}
