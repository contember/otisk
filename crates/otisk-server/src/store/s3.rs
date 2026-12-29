//! The object-store (S3 / Cloudflare R2) [`AssetStore`] backend (Issue 442),
//! gated behind the `s3` cargo feature so the default build pulls no cloud SDK.
//!
//! ## One trait, three backings
//!
//! Built on the Apache Arrow [`object_store`] crate, whose `ObjectStore` trait
//! abstracts S3, R2, MinIO, local disk, and an in-memory fake behind a single
//! async interface. That choice is deliberate: the production path (R2) and the
//! default test path (`object_store::memory::InMemory`) run the **exact same**
//! [`S3Store`] code — only the backing `ObjectStore` differs — so the default
//! suite exercises the real put/get/exists/key-layout/error-mapping logic with
//! zero container dependency, and the only S3-specific surface (SigV4 auth, the
//! R2 endpoint, retries) is left to the opt-in MinIO/R2 integration test.
//!
//! ## Key layout & idempotency
//!
//! Keys are `assets/<sha256>` (a flat content-addressed namespace under an
//! `assets/` prefix), or — for a tenant-scoped key since Issue 459 —
//! `tenants/<segment>/assets/<sha256>`. A tenancy-off deployment only ever
//! produces the former, so its existing bucket needs no migration.
//! Content-addressing makes a `put` idempotent and safe to
//! repeat from any replica: identical key ⇒ identical bytes, no write-conflict.
//! `put` writes unconditionally (an overwrite with identical content is a
//! harmless no-op); a pre-`put` HEAD tells the idempotent
//! [`PutOutcome::Created`] / [`PutOutcome::AlreadyPresent`] apart so the HTTP
//! layer can still answer `201` vs `200`.
//!
//! ## Error mapping (503-vs-404)
//!
//! An object-store `NotFound` is a genuine *absent* asset (→ `Ok(None)` /
//! `Ok(false)`); every other error is a backend *outage* (→ [`StoreError`] →
//! `503` `StoreUnavailable`, distinct from the `422` a missing asset uses). The
//! infallible [`AssetStore::get`] / [`AssetStore::contains`] degrade an outage
//! to "absent" with a loud log (matching [`DiskStore`](super::DiskStore)); the
//! fallible `try_*` variants surface it.
//!
//! ## Eviction / GC
//!
//! The object store never evicts under memory pressure (it is the durable
//! tier), so it implements no pinning — it is fronted by the in-memory hot
//! cache of a [`TieredStore`](super::TieredStore), whose cache tier owns
//! pinning, exactly as the disk backend is. Orphan GC is delegated to a bucket
//! lifecycle policy (no in-process sweep) — see `docs/http-api.md`.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use object_store::aws::AmazonS3Builder;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};

use super::{AssetStore, PutOutcome, StoreError, StoreKey};
use crate::config::S3Config;

/// An [`AssetStore`] backed by any [`object_store::ObjectStore`].
///
/// Held as `Arc<dyn ObjectStore>` so the SAME impl backs the production
/// `AmazonS3` (R2 / S3 / MinIO) and the in-memory test fake — there is no
/// separate "filesystem-for-test" code path.
pub struct S3Store {
    inner: Arc<dyn ObjectStore>,
}

impl S3Store {
    /// Wrap an arbitrary [`ObjectStore`] (used by tests to inject
    /// `object_store::memory::InMemory` — the same code path as prod).
    #[must_use]
    pub fn from_object_store(inner: Arc<dyn ObjectStore>) -> Self {
        Self { inner }
    }

    /// Build an `AmazonS3`-backed store from [`S3Config`] (the `s3` arm of
    /// `build_store`). Points the standard S3 client at a custom endpoint for
    /// Cloudflare R2 (prod) or MinIO (test); credentials come from the config
    /// (which falls back to the standard env / instance-role chain when its
    /// explicit fields are unset).
    ///
    /// # Errors
    /// Returns [`StoreError`] if the builder rejects the configuration (e.g. a
    /// missing bucket) — a misconfigured `OTISK_STORE_S3_*` fails fast at
    /// startup rather than silently dropping every asset.
    pub fn from_config(cfg: &S3Config) -> Result<Self, StoreError> {
        // Start from the env chain so unset explicit fields fall back to the
        // standard AWS_*/instance-role discovery, then layer the OTISK_* knobs.
        let mut builder = AmazonS3Builder::from_env().with_bucket_name(&cfg.bucket);
        if let Some(endpoint) = &cfg.endpoint {
            builder = builder.with_endpoint(endpoint);
            // R2/MinIO are reached by a path-style custom endpoint; an http://
            // endpoint (local MinIO) must be explicitly allowed.
            builder = builder.with_virtual_hosted_style_request(false);
            if endpoint.starts_with("http://") {
                builder = builder.with_allow_http(true);
            }
        }
        if let Some(region) = &cfg.region {
            builder = builder.with_region(region);
        }
        if let Some(key) = &cfg.access_key_id {
            builder = builder.with_access_key_id(key);
        }
        if let Some(secret) = &cfg.secret_access_key {
            builder = builder.with_secret_access_key(secret);
        }
        let s3 = builder.build().map_err(|e| StoreError {
            backend: "s3",
            source: format!("AmazonS3 builder rejected the configuration: {e}"),
        })?;
        Ok(Self {
            inner: Arc::new(s3),
        })
    }

    /// The object path a content address lives at.
    ///
    /// - shared (tenancy off): `assets/<sha256>` — the pre-459 key, verbatim, so
    ///   an existing bucket needs no migration;
    /// - tenant-scoped (Issue 459): `tenants/<segment>/assets/<sha256>`.
    ///
    /// The two prefixes are disjoint by construction (`assets/` vs `tenants/`),
    /// and the segment carries no `/` (see
    /// [`Namespace::tenant`](super::Namespace::tenant)), so a tenant key can
    /// never be spelled as — or collide with — a shared one.
    fn path_for(key: &StoreKey) -> ObjectPath {
        // Issue 466 — the layout lives on `StoreKey` so the path this
        // backend writes and the path `POST /render` reports to a caller
        // are the same string by construction.
        ObjectPath::from(key.object_path())
    }

    /// Map an `object_store::Error` to either "absent" (`NotFound`) or a
    /// backend [`StoreError`] (everything else). This is the 404-vs-503 seam.
    fn outage(op: &str, err: &object_store::Error) -> StoreError {
        StoreError {
            backend: "s3",
            source: format!("{op}: {err}"),
        }
    }

    /// HEAD: `Ok(true)` present, `Ok(false)` genuinely absent, `Err` on outage.
    async fn exists(&self, key: &StoreKey) -> Result<bool, StoreError> {
        match self.inner.head(&Self::path_for(key)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(Self::outage("s3 head", &e)),
        }
    }

    /// HEAD → object size: `Ok(Some(len))` present, `Ok(None)` genuinely
    /// absent, `Err` on outage. A HEAD returns the object metadata without
    /// transferring the body, so this is the cheap size probe (no `get`).
    async fn head_len(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        match self.inner.head(&Self::path_for(key)).await {
            // `ObjectMeta::size` is already the object's byte length as `u64`.
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(Self::outage("s3 head", &e)),
        }
    }

    /// GET: `Ok(Some)` present, `Ok(None)` genuinely absent, `Err` on outage.
    async fn read(&self, key: &StoreKey) -> Result<Option<Bytes>, StoreError> {
        match self.inner.get(&Self::path_for(key)).await {
            Ok(result) => match result.bytes().await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(object_store::Error::NotFound { .. }) => Ok(None),
                Err(e) => Err(Self::outage("s3 get body", &e)),
            },
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(Self::outage("s3 get", &e)),
        }
    }

    /// PUT: the fallible write shared by [`AssetStore::put`] (log-degrade) and
    /// [`AssetStore::try_put`] (surface the error). Idempotent: present ⇒
    /// identical content (content-addressed). A pre-`put` HEAD distinguishes
    /// `Created` from `AlreadyPresent` for the 201-vs-200 contract; a HEAD
    /// outage just falls through to a (safe, identical-bytes) write.
    async fn write(&self, key: &StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        if matches!(self.exists(key).await, Ok(true)) {
            return Ok(PutOutcome::AlreadyPresent);
        }
        let path = Self::path_for(key);
        match self.inner.put(&path, PutPayload::from(bytes)).await {
            Ok(_) => Ok(PutOutcome::Created),
            Err(e) => Err(Self::outage("s3 put", &e)),
        }
    }
}

#[async_trait]
impl AssetStore for S3Store {
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        match self.read(key).await {
            Ok(found) => found,
            Err(e) => {
                // Degrade to "absent" for the infallible request path, but log
                // loudly so an outage is visible. `try_get` surfaces the error.
                tracing::error!(error = %e, key = %key, "s3 get failed");
                None
            }
        }
    }

    async fn contains(&self, key: &StoreKey) -> bool {
        match self.exists(key).await {
            Ok(present) => present,
            Err(e) => {
                tracing::error!(error = %e, key = %key, "s3 contains failed");
                false
            }
        }
    }

    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        match self.write(&key, bytes).await {
            Ok(outcome) => outcome,
            Err(e) => {
                // The infallible contract has no error channel: log loudly. A
                // subsequent `get` reports the asset absent → the render's
                // pre-validation reports it missing rather than rendering
                // wrong. The request path uses `try_put` → 503.
                tracing::error!(error = %e, key = %key, "s3 put failed");
                PutOutcome::Created
            }
        }
    }

    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        self.head_len(key).await
    }

    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        self.write(&key, bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Sha256Hex;
    use object_store::memory::InMemory;

    fn key(b: &[u8]) -> StoreKey {
        StoreKey::shared(Sha256Hex::of(b))
    }

    /// The default-suite store: the REAL `S3Store` code path over an in-memory
    /// `ObjectStore` (no container). Exercises put/get/head/key-layout/error
    /// mapping identically to prod.
    fn in_memory_store() -> S3Store {
        S3Store::from_object_store(Arc::new(InMemory::new()))
    }

    #[tokio::test]
    async fn put_get_round_trips_and_reports_created_then_present() {
        // ACCEPTANCE: put → get returns bytes → contains true; re-put is the
        // idempotent AlreadyPresent no-op.
        let store = in_memory_store();
        let k = key(b"s3 hello");
        assert_eq!(
            store.put(k.clone(), Bytes::from_static(b"s3 hello")).await,
            PutOutcome::Created
        );
        assert_eq!(
            store.get(&k).await.unwrap(),
            Bytes::from_static(b"s3 hello")
        );
        assert!(store.contains(&k).await);
        assert_eq!(
            store.put(k.clone(), Bytes::from_static(b"s3 hello")).await,
            PutOutcome::AlreadyPresent
        );
    }

    #[tokio::test]
    async fn absent_key_is_none_and_false_not_an_error() {
        // A genuine miss is `None`/`false`/`Ok(false)` — NOT a backend outage.
        // This is the 404-side of the 503-vs-404 distinction.
        let store = in_memory_store();
        let absent = key(b"never uploaded to s3");
        assert!(store.get(&absent).await.is_none());
        assert!(!store.contains(&absent).await);
        // The fallible size probe reports a genuine miss as Ok(None), never Err.
        assert!(store.size(&absent).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn size_reports_object_length_via_head() {
        // The size probe returns the stored byte length without transferring
        // the body (it is a HEAD) — the quantity byte-aware render admission
        // totals before copying.
        let store = in_memory_store();
        let k = key(b"sized object");
        let payload = Bytes::from_static(b"sized object");
        store.put(k.clone(), payload.clone()).await;
        assert_eq!(
            store.size(&k).await.unwrap(),
            Some(payload.len() as u64),
            "size must report the exact stored length"
        );
    }

    #[tokio::test]
    async fn keys_live_under_the_assets_prefix() {
        // The content address maps to `assets/<sha256>` in the bucket.
        let store = in_memory_store();
        let k = key(b"prefix check");
        store
            .put(k.clone(), Bytes::from_static(b"prefix check"))
            .await;
        let expected = ObjectPath::from(format!("assets/{}", k.hash().as_str()));
        // The object is reachable at exactly that path via the raw store.
        assert!(store.inner.head(&expected).await.is_ok());
    }

    #[tokio::test]
    async fn backend_outage_surfaces_as_error_distinct_from_absent() {
        // ACCEPTANCE (503-vs-422): a backend outage surfaces through the
        // fallible path as `Err(StoreError)` (→ 503), distinct from a genuine
        // miss (`Ok(false)` → not-found). We simulate an outage with an
        // ObjectStore whose every op fails with a non-NotFound error.
        let store = S3Store::from_object_store(Arc::new(AlwaysErrors));
        let k = key(b"anything");

        // The fallible size probe surfaces the outage as a StoreError tagged
        // "s3" (Err), distinct from a genuine miss (Ok(None)).
        let err = store
            .size(&k)
            .await
            .expect_err("a backend outage must surface as Err, not Ok(None)");
        assert_eq!(err.backend, "s3");
        // try_put likewise surfaces the outage rather than a lying Created.
        assert!(store
            .try_put(k.clone(), Bytes::from_static(b"x"))
            .await
            .is_err());

        // And it maps to a 503, never the 422 a missing asset uses.
        let api: crate::error::ApiError = err.into();
        assert_eq!(api.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_ne!(
            api.status(),
            crate::error::ApiError::MissingAssets(Vec::new()).status()
        );

        // The infallible path degrades the same outage to "absent" (logged).
        assert!(!store.contains(&k).await);
        assert!(store.get(&k).await.is_none());
    }

    /// An `ObjectStore` whose every operation fails with a generic (non-
    /// `NotFound`) error — the "backend down" fixture for the 503-vs-404 test.
    #[derive(Debug)]
    struct AlwaysErrors;

    impl std::fmt::Display for AlwaysErrors {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("AlwaysErrors")
        }
    }

    fn outage_error() -> object_store::Error {
        object_store::Error::Generic {
            store: "s3",
            source: "simulated backend outage".into(),
        }
    }

    #[async_trait]
    impl ObjectStore for AlwaysErrors {
        async fn put_opts(
            &self,
            _location: &ObjectPath,
            _payload: PutPayload,
            _opts: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            Err(outage_error())
        }
        async fn put_multipart_opts(
            &self,
            _location: &ObjectPath,
            _opts: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            Err(outage_error())
        }
        async fn get_opts(
            &self,
            _location: &ObjectPath,
            _options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            Err(outage_error())
        }
        fn delete_stream(
            &self,
            locations: futures::stream::BoxStream<'static, object_store::Result<ObjectPath>>,
        ) -> futures::stream::BoxStream<'static, object_store::Result<ObjectPath>> {
            // Drop the input, yield one outage error.
            let _ = locations;
            Box::pin(futures::stream::once(async { Err(outage_error()) }))
        }
        fn list(
            &self,
            _prefix: Option<&ObjectPath>,
        ) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
        {
            Box::pin(futures::stream::once(async { Err(outage_error()) }))
        }
        async fn list_with_delimiter(
            &self,
            _prefix: Option<&ObjectPath>,
        ) -> object_store::Result<object_store::ListResult> {
            Err(outage_error())
        }
        async fn copy_opts(
            &self,
            _from: &ObjectPath,
            _to: &ObjectPath,
            _options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            Err(outage_error())
        }
    }
}
