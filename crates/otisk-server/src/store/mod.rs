//! The content-addressed [`AssetStore`] trait and its backends.
//!
//! The store is the seam between the HTTP layer and asset persistence. v1
//! (Issue 434) shipped a single backend — a bounded in-memory LRU
//! ([`MemoryStore`]). Issue 435 adds persistent / shared backends behind the
//! same trait so a horizontally-scaled or restart-prone deployment keeps its
//! uploaded assets:
//!
//! - [`MemoryStore`] — bounded in-memory LRU (the default; v1 behaviour).
//! - [`DiskStore`] — a content-addressed directory (`<root>/<aa>/<sha256>`),
//!   durable across process restarts, zero external dependency. Good for a
//!   single host or dev.
//! - [`TieredStore`] — composes the [`MemoryStore`] hot cache over a
//!   persistent backing store (read-through LRU), so repeated renders don't
//!   re-fetch large assets from the slow tier every time.
//! - [`S3Store`] — an object-store (S3 / Cloudflare R2 / MinIO) backend, the
//!   recommended production target for a horizontally-scaled deployment
//!   (shared-across-replicas durability). Built on the `object_store` crate and
//!   gated behind the `s3` cargo feature so the default build pulls no cloud
//!   SDK (Issue 442); it composes under a [`TieredStore`] hot cache exactly as
//!   the disk backend does. `OTISK_STORE_BACKEND=s3` without the feature is a
//!   hard startup error.
//!
//! ## The route-facing seam
//!
//! Handlers never name a concrete backend: [`AppState`](crate::AppState) holds
//! a [`SharedStore`], a thin wrapper that resolves which backend (and which
//! cache tier to pin) was selected by config, then delegates the trait methods.
//! Storage concerns therefore stay out of `routes/` entirely — selecting a new
//! backend is a construction-time choice in
//! [`AppState::new`](crate::AppState::new).
//!
//! ## Content-addressing makes sharing safe
//!
//! Keys are SHA-256 of the bytes, so two replicas (or two `put`s) writing the
//! same key write identical content — there is no write-conflict to coordinate
//! and a `put` is idempotent.
//!
//! ## Per-tenant isolation (Issue 459)
//!
//! Content-addressing is *also* what made the store leak. A SHA-256 is
//! unguessable, so a shared keyspace is effectively a capability model — you
//! cannot enumerate another tenant's assets. But `HEAD /assets/{sha256}` answers
//! *"does this exact content already exist?"*, so a tenant **holding a candidate
//! document** can confirm that another tenant uploaded it. For a generic asset
//! that is nothing; for a document a competitor is known to be producing it is a
//! disclosure.
//!
//! Issue 459 closes it by making the store key a
//! ([`Namespace`], [`Sha256Hex`]) **pair** rather than a bare content address:
//!
//! - **Tenancy off** (auth disabled, or a flat / single-tenant key set) ⇒
//!   [`Namespace::Shared`] ⇒ the pre-459 keyspace and the pre-459 on-disk /
//!   in-bucket layout, byte-for-byte. An existing deployment needs **no
//!   migration**.
//! - **Tenancy on** ⇒ [`Namespace::Tenant`] ⇒ `tenants/<segment>/…`, so two
//!   tenants uploading identical bytes hold two independent entries and neither
//!   can observe the other's.
//!
//! The decision is uniform across *both* consumers of this store — uploaded
//! assets and Issue 444's `content_hash`-keyed durable job results — so a leak
//! cannot simply move from one to the other. See [`Namespace`] for the storage
//! cost this buys the isolation with.

mod disk;
mod memory;
#[cfg(feature = "s3")]
mod s3;
mod tiered;

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::hash::Sha256Hex;

pub use disk::DiskStore;
pub use memory::MemoryStore;
#[cfg(feature = "s3")]
pub use s3::S3Store;
pub use tiered::TieredStore;

/// Issue 466 — the content-addressed prefix, shared by every backend and
/// by `StoreKey::object_path`. Previously spelled only inside the S3
/// backend.
pub(crate) const ASSET_PREFIX: &str = "assets/";

/// A store address: the content hash of the bytes it names.
///
/// A newtype rather than a bare [`Sha256Hex`] because every [`AssetStore`] and
/// [`Pinnable`] method keys on it, and Issue 459 once qualified it with a
/// tenant namespace. Issue 487 removed tenancy — this server serves one trust
/// domain — so the address is the hash again, with the type kept: it is the
/// seam a future namespacing scheme would reopen, and it costs nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StoreKey {
    hash: Sha256Hex,
}

impl StoreKey {
    /// Address `hash`.
    #[must_use]
    pub fn shared(hash: Sha256Hex) -> Self {
        Self { hash }
    }

    /// The content address itself — what the client sent and what a diagnostic
    /// echoes back. Never carries the namespace, so an error body cannot leak
    /// which tenant a lookup was scoped to.
    #[must_use]
    pub fn hash(&self) -> &Sha256Hex {
        &self.hash
    }

    /// Issue 466 — the canonical relative object path for this key.
    ///
    /// `assets/<sha256>`.
    ///
    /// This is the **single definition** of the layout: the S3 backend
    /// builds its `ObjectPath` from it, and `POST /render` reports it to a
    /// caller who wants to read the artifact straight from the bucket. A
    /// second copy of this format string is exactly how a reported path
    /// and a real one drift apart.
    #[must_use]
    pub fn object_path(&self) -> String {
        format!("{ASSET_PREFIX}{}", self.hash.as_str())
    }
}

impl std::fmt::Display for StoreKey {
    /// `<hash>` — the shape the backends actually store under, so a log line
    /// names the real address.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.hash.as_str())
    }
}

/// Outcome of a [`AssetStore::put`] — distinguishes a fresh insert (`201`)
/// from an idempotent no-op on already-present content (`200`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutOutcome {
    /// The content was not present and is now stored.
    Created,
    /// The content was already present; the store is unchanged.
    AlreadyPresent,
}

/// A backend failure distinct from "not found" — a transient outage (disk I/O
/// error, object-store unreachable) rather than a missing asset.
///
/// Surfacing this distinctly is what lets a backend outage map to a `503`-class
/// server error ([`ApiError::StoreUnavailable`](crate::error::ApiError)) rather
/// than a spurious `422` missing-asset. The route-facing infallible
/// [`AssetStore`] methods log-and-degrade (an unreadable disk entry reads as
/// "absent"); the fallible [`AssetStore::size`] and [`AssetStore::try_put`]
/// surface the error so the byte-aware render-admission path and `PUT /assets`
/// can return `503` instead of masking the outage.
#[derive(Debug)]
pub struct StoreError {
    /// The backend that failed (`"disk"`, `"s3"`, …) — for the log line.
    pub backend: &'static str,
    /// Human-readable cause (an `io::Error`'s display, an SDK error, …).
    pub source: String,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `backend: "config"` is used for startup configuration failures that
        // are not about a store at all (see `config::check_removed_env`).
        // Labelling those "store backend error" sends an operator to check a
        // bucket over an auth-configuration problem.
        if self.backend == "config" {
            write!(f, "startup configuration rejected: {}", self.source)
        } else {
            write!(f, "{} store backend error: {}", self.backend, self.source)
        }
    }
}

impl std::error::Error for StoreError {}

/// Content-addressed byte store. `Send + Sync` so the axum app state can
/// share one instance across every request-handling task.
///
/// Keys are [`Sha256Hex`] content addresses; the store never has to trust a
/// key (the route handler verified `sha256(body) == key` before `put`).
///
/// The route-facing methods ([`get`](AssetStore::get) /
/// [`contains`](AssetStore::contains) / [`put`](AssetStore::put)) are
/// infallible by design — they preserve v1's semantics so the handlers don't
/// change, and a backend hiccup degrades to "absent" / a logged warning rather
/// than poisoning the request path. The fallible [`size`](AssetStore::size) and
/// [`try_put`](AssetStore::try_put) variants expose the distinction between
/// "absent" and "backend outage" (see [`StoreError`]): `size` because
/// byte-aware render admission must total the referenced-asset bytes *before*
/// copying them (and a mid-total outage must surface as `503`, not undercount),
/// and `try_put` because `PUT /assets` must answer `503` — never a lying `201`
/// — when the durable tier didn't retain the bytes.
///
/// ## Async (Issue 442)
///
/// The trait is **async**: the object-store (S3/R2) backend the production
/// target needs is async-native, and bridging an async client from a sync trait
/// (block-on a runtime handle) is a deadlock hazard on a single-threaded
/// reactor. The memory + disk backends satisfy the async trait trivially (their
/// bodies stay synchronous inside an `async fn` — no behavioural change), and
/// every store call now happens in async context *before* the CPU-bound render
/// is offloaded to `spawn_blocking`. The trait is consumed as a trait object
/// (`Arc<dyn AssetStore>` / `&dyn AssetStore`), which native `async fn`-in-trait
/// does not yet make dyn-compatible, so `#[async_trait]` boxes the futures.
// clippy 1.99's `double_must_use` fires inside the `#[async_trait]`
// expansion, which marks each boxed-future method `#[must_use]`. The
// attribute is the macro's, not ours; async-trait 0.1.92 drops it but needs
// syn 3, a second syn in the build for one lint.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait AssetStore: Send + Sync {
    /// Fetch the bytes stored under `key`, if present.
    async fn get(&self, key: &StoreKey) -> Option<Bytes>;

    /// `true` when `key` is present without materialising its bytes — backs
    /// `HEAD /assets/{sha256}` and the `POST /render` pre-validation.
    async fn contains(&self, key: &StoreKey) -> bool;

    /// Store `bytes` under `key`. Idempotent: a second `put` of the same key
    /// is an [`PutOutcome::AlreadyPresent`] no-op (content-addressing
    /// guarantees identical bytes for identical keys).
    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome;

    /// The stored byte length of `key`: `Ok(Some(len))` when present,
    /// `Ok(None)` when genuinely absent, `Err` on a backend outage.
    ///
    /// This is a **cheap size probe** — it must not materialise the payload
    /// (memory: an O(1) map peek; disk: a `stat`; object store: a `HEAD`) — so
    /// byte-aware render admission can total a job's referenced-asset bytes and
    /// reserve budget *before* the memory-heavy copy into the resolver. It is
    /// fallible (unlike [`contains`](AssetStore::contains), which degrades an
    /// outage to `false`) so a mid-total backend outage surfaces as `503`
    /// rather than silently under-counting the reservation.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the backend cannot be reached / read.
    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError>;

    /// Fallible store: like [`put`](AssetStore::put), but a failed durable
    /// write surfaces as `Err` instead of degrading to a logged warning. This
    /// is what lets `PUT /assets` answer `503` — never `201` — when the
    /// durable tier didn't retain the bytes, and what makes the async-job
    /// durable-result fallback (Issue 444) actually observable. The default
    /// delegates to the infallible [`put`](AssetStore::put) — backends with a
    /// real outage mode (disk, s3) override it.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the backend cannot persist the bytes.
    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        Ok(self.put(key, bytes).await)
    }
}

/// Forward [`AssetStore`] through a shared reference so a tier can be held as
/// `Arc<dyn AssetStore>` (e.g. the in-memory cache tier of a [`TieredStore`]
/// that is *also* held as the [`Pinnable`] eviction tier). All methods just
/// delegate to the pointee.
#[async_trait]
impl AssetStore for Arc<dyn AssetStore> {
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        (**self).get(key).await
    }
    async fn contains(&self, key: &StoreKey) -> bool {
        (**self).contains(key).await
    }
    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        (**self).put(key, bytes).await
    }
    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        (**self).size(key).await
    }
    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        (**self).try_put(key, bytes).await
    }
}

/// Eviction-pinning, factored out of [`AssetStore`] so a backend that never
/// evicts (disk, object store) opts out with a no-op rather than carry an
/// `Arc`-self pin API it doesn't need.
///
/// A render pins every asset hash it references for its full lifetime (held by
/// a [`PinGuard`]); the in-memory cache tier skips pinned entries during
/// eviction, so a concurrent `put` can't drop an asset mid-render.
pub trait Pinnable: Send + Sync {
    /// Pin every key in `keys` (refcounted — overlapping renders each hold
    /// their own pin).
    fn pin_keys(&self, keys: &[StoreKey]);
    /// Release one pin per key.
    fn unpin_keys(&self, keys: &[StoreKey]);
}

/// A no-op [`Pinnable`] for backends that never evict (nothing to protect).
pub struct NoPin;

impl Pinnable for NoPin {
    fn pin_keys(&self, _keys: &[StoreKey]) {}
    fn unpin_keys(&self, _keys: &[StoreKey]) {}
}

/// RAII pin: holds a refcount pin on a set of asset keys, releasing them when
/// dropped. Keeps the assets a render references safe from eviction for the
/// render's full lifetime, even across a `spawn_blocking` boundary. Backed by
/// a store-agnostic [`Pinnable`] so it works the same whether the active tier
/// is an LRU cache or a never-evicting persistent store.
pub struct PinGuard {
    pinnable: Arc<dyn Pinnable>,
    keys: Vec<StoreKey>,
}

impl PinGuard {
    /// Pin `keys` on `pinnable` for the lifetime of the returned guard.
    #[must_use]
    pub fn new(pinnable: Arc<dyn Pinnable>, keys: &[StoreKey]) -> Self {
        pinnable.pin_keys(keys);
        Self {
            pinnable,
            keys: keys.to_vec(),
        }
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        self.pinnable.unpin_keys(&self.keys);
    }
}

/// The route-facing store: a backend (possibly tiered) plus the tier that
/// owns eviction-pinning. [`AppState`](crate::AppState) holds one of these
/// behind an `Arc`, so the handlers see a single concrete type whose
/// [`AssetStore`] methods delegate to whichever backend config selected — no
/// handler ever names a backend.
///
/// It is also the **single place** the Issue 459 isolation decision is made:
/// every caller asks [`namespace`](SharedStore::namespace) for the keyspace to
/// address, so assets, renders and durable job results cannot drift apart.
pub struct SharedStore {
    /// The resolved backend (a [`MemoryStore`], a [`DiskStore`], or a
    /// [`TieredStore`] composing them). All trait calls delegate here.
    backend: Arc<dyn AssetStore>,
    /// The tier that pins against eviction. For `memory` / a tiered store it
    /// is the in-memory cache tier; for a never-evicting persistent backend
    /// it is [`NoPin`].
    pin_tier: Arc<dyn Pinnable>,
}

impl SharedStore {
    /// Wrap `backend` with `pin_tier` as the pinning tier.
    #[must_use]
    pub fn new(backend: Arc<dyn AssetStore>, pin_tier: Arc<dyn Pinnable>) -> Self {
        Self { backend, pin_tier }
    }

    /// Build a memory-only store — v1's default. The same `MemoryStore` is
    /// both the backend and the pinning tier.
    #[must_use]
    pub fn memory(max_bytes: u64) -> Self {
        let mem = Arc::new(MemoryStore::new(max_bytes));
        Self {
            backend: Arc::clone(&mem) as Arc<dyn AssetStore>,
            pin_tier: mem as Arc<dyn Pinnable>,
        }
    }

    /// Pin every key in `keys` for the lifetime of the returned guard, so a
    /// concurrent eviction in the cache tier can't drop an asset an in-flight
    /// render needs. A never-evicting backend pins on [`NoPin`] (a harmless
    /// no-op). Pinning a key that isn't present is harmless.
    #[must_use]
    pub fn pin(self: &Arc<Self>, keys: &[StoreKey]) -> PinGuard {
        PinGuard::new(Arc::clone(&self.pin_tier), keys)
    }
}

#[async_trait]
impl AssetStore for SharedStore {
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        self.backend.get(key).await
    }

    async fn contains(&self, key: &StoreKey) -> bool {
        self.backend.contains(key).await
    }

    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        self.backend.put(key, bytes).await
    }

    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        self.backend.size(key).await
    }

    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        self.backend.try_put(key, bytes).await
    }
}

#[cfg(test)]
mod tests {}
