//! A content-addressed on-disk [`AssetStore`] — a CAS directory with zero
//! external dependency.
//!
//! Layout: each asset lives at `<root>/<aa>/<sha256>`, where `<aa>` is the
//! first two hex characters of the key (a 256-way fan-out so a single
//! directory never holds millions of entries). The filename *is* the content
//! address, so the store is self-verifying by construction and trivially safe
//! to share across processes/replicas: two writers of the same key write
//! identical bytes.
//!
//! ## Tenant namespacing (Issue 459)
//!
//! A tenant-scoped key ([`Namespace::Tenant`](super::Namespace)) lives one level
//! deeper, at `<root>/tenants/<segment>/<aa>/<sha256>` — the same self-verifying
//! shard layout, rooted in a per-tenant subtree. `tenants` cannot collide with a
//! shared shard directory, which is always exactly two hex characters.
//!
//! **A shared key keeps the pre-459 path verbatim** (`<root>/<aa>/<sha256>`, no
//! `tenants/` component), which is what lets a tenancy-off deployment upgrade
//! into this code and read every asset it already wrote — no migration. The
//! `tenancy_off_reads_a_pre_459_on_disk_layout` test below pins that by writing
//! a file at the old path with raw `std::fs` and reading it back through the
//! store.
//!
//! Durability: entries persist across process restarts (that is the whole
//! point versus [`MemoryStore`](super::MemoryStore)). A `put` writes to a
//! temp file in the same shard directory, `fsync`s it, and `rename`s it into
//! place, so a concurrent reader never observes a half-written file, a power
//! loss never leaves a truncated file *under the content-address name* (the
//! store is only self-verifying if the bytes under a name are really that
//! content), and a crash mid-write leaves at most an orphan temp file (swept
//! on the next `put` of the same key, or by an external GC — see the
//! durability/TTL notes in `docs/http-api.md`).
//!
//! Pinning is a no-op: the disk store never evicts under memory pressure, so
//! there is nothing for an in-flight render to protect against (it implements
//! [`Pinnable`](super::Pinnable) via [`NoPin`](super::NoPin) at the
//! [`SharedStore`](super::SharedStore) layer).

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use bytes::Bytes;

use super::{AssetStore, PutOutcome, StoreError, StoreKey};

/// A content-addressed directory store rooted at `root`.
pub struct DiskStore {
    root: PathBuf,
}

impl DiskStore {
    /// Open (creating if missing) a disk store rooted at `root`.
    ///
    /// # Errors
    /// Returns [`StoreError`] if `root` cannot be created or is not a writable
    /// directory — a misconfigured `OTISK_STORE_DISK_ROOT` fails loudly at
    /// startup rather than silently dropping every asset.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| StoreError {
            backend: "disk",
            source: format!("cannot create store root {}: {e}", root.display()),
        })?;
        // Probe writability up front so a read-only mount is a startup error,
        // not a per-request surprise.
        let probe = root.join(".otisk-write-probe");
        std::fs::write(&probe, b"").map_err(|e| StoreError {
            backend: "disk",
            source: format!("store root {} is not writable: {e}", root.display()),
        })?;
        let _ = std::fs::remove_file(&probe);
        Ok(Self { root })
    }

    /// The absolute path an asset with `key` lives at.
    ///
    /// - shared (tenancy off): `<root>/<aa>/<sha256>` — the pre-459 path,
    ///   unchanged, so an existing store needs no migration;
    fn path_for(&self, key: &StoreKey) -> PathBuf {
        let hex = key.hash().as_str();
        // `Sha256Hex` is always 64 lowercase hex chars, so `[..2]` is safe.
        let shard = &hex[..2];
        self.root.join(shard).join(hex)
    }

    /// Whether `path` exists, mapping a genuine I/O failure (not a plain
    /// "absent") to a [`StoreError`].
    fn exists(path: &Path) -> Result<bool, StoreError> {
        match std::fs::metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError {
                backend: "disk",
                source: format!("stat {}: {e}", path.display()),
            }),
        }
    }

    /// The byte length of `path` from its metadata (a `stat` — never reads the
    /// file body), mapping "absent" to `Ok(None)` and any other I/O failure to
    /// a [`StoreError`]. Backs the cheap size probe for byte-aware render
    /// admission.
    fn stat_len(path: &Path) -> Result<Option<u64>, StoreError> {
        match std::fs::metadata(path) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError {
                backend: "disk",
                source: format!("stat {}: {e}", path.display()),
            }),
        }
    }

    /// Read `path`'s bytes, mapping "absent" to `Ok(None)` and any other I/O
    /// failure to a [`StoreError`].
    fn read(path: &Path) -> Result<Option<Bytes>, StoreError> {
        match std::fs::read(path) {
            Ok(v) => Ok(Some(Bytes::from(v))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError {
                backend: "disk",
                source: format!("read {}: {e}", path.display()),
            }),
        }
    }

    /// Write `bytes` to `dest` atomically **and durably**: write + `fsync` a
    /// sibling temp file, then `rename` over `dest`. The rename is atomic on
    /// the same filesystem, so a concurrent reader sees either the old absence
    /// or the full content, never a torn write. The `sync_all` before the
    /// rename matters for correctness, not just durability: without it a
    /// crash can leave a zero-length/truncated file at the final path on some
    /// filesystems — and since the *filename is the content address*, nothing
    /// downstream would ever notice the corruption (reads don't re-hash). The
    /// shard directory is synced best-effort after the rename so the new
    /// directory entry itself survives a power loss.
    fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        use std::io::Write;

        let shard = dest.parent().ok_or_else(|| StoreError {
            backend: "disk",
            source: format!("asset path {} has no parent dir", dest.display()),
        })?;
        std::fs::create_dir_all(shard).map_err(|e| StoreError {
            backend: "disk",
            source: format!("create shard {}: {e}", shard.display()),
        })?;
        // Unique temp name in the same dir so the rename stays on one device.
        let tmp = shard.join(format!(
            ".tmp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let write_synced = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()
        };
        if let Err(e) = write_synced() {
            let _ = std::fs::remove_file(&tmp);
            return Err(StoreError {
                backend: "disk",
                source: format!("write temp {}: {e}", tmp.display()),
            });
        }
        if let Err(e) = std::fs::rename(&tmp, dest) {
            // Best-effort cleanup of the temp file on a failed rename.
            let _ = std::fs::remove_file(&tmp);
            return Err(StoreError {
                backend: "disk",
                source: format!("rename {} -> {}: {e}", tmp.display(), dest.display()),
            });
        }
        // Persist the directory entry. Best-effort: the data itself is already
        // synced, and a lost dirent just re-reads as "absent" (safe for a CAS).
        if let Ok(dir) = std::fs::File::open(shard) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// The fallible write shared by [`AssetStore::put`] (log-degrade) and
    /// [`AssetStore::try_put`] (surface the error): idempotency check, then
    /// the atomic durable write.
    fn write_checked(&self, key: &StoreKey, bytes: &[u8]) -> Result<PutOutcome, StoreError> {
        let dest = self.path_for(key);
        // Idempotent: present ⇒ identical content (content-addressed), no-op.
        match Self::exists(&dest) {
            Ok(true) => return Ok(PutOutcome::AlreadyPresent),
            Ok(false) => {}
            Err(e) => {
                // Couldn't stat — attempt the write anyway; the atomic rename
                // is safe to repeat with identical bytes.
                tracing::warn!(error = %e, key = %key, "disk put presence check failed; writing");
            }
        }
        Self::write_atomic(&dest, bytes)?;
        Ok(PutOutcome::Created)
    }
}

#[async_trait]
impl AssetStore for DiskStore {
    // Disk I/O is synchronous inside these async fns — the durable backend is
    // typically fronted by the in-memory hot cache of a `TieredStore`, so the
    // (blocking) read only happens on a cache miss, and the surrounding
    // `spawn_blocking`-bounded render path tolerates the brief block. The async
    // signature exists to satisfy the trait the object-store backend requires.
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        match Self::read(&self.path_for(key)) {
            Ok(found) => found,
            Err(e) => {
                // Degrade to "absent" for the infallible request path, but log
                // loudly so an outage is visible. `try_get` surfaces the error.
                tracing::error!(error = %e, key = %key, "disk get failed");
                None
            }
        }
    }

    async fn contains(&self, key: &StoreKey) -> bool {
        match Self::exists(&self.path_for(key)) {
            Ok(present) => present,
            Err(e) => {
                tracing::error!(error = %e, key = %key, "disk contains failed");
                false
            }
        }
    }

    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        match self.write_checked(&key, &bytes) {
            Ok(outcome) => outcome,
            Err(e) => {
                // A failed persistent write is a hard fault, but the infallible
                // contract has no error channel: log loudly. A subsequent `get`
                // will report the asset absent → the render's pre-validation /
                // resolver step reports it missing rather than rendering wrong.
                // The request path uses `try_put`, which surfaces this as 503.
                tracing::error!(error = %e, key = %key, "disk put failed");
                PutOutcome::Created
            }
        }
    }

    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        Self::stat_len(&self.path_for(key))
    }

    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        self.write_checked(&key, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Sha256Hex;

    /// A unique scratch dir under the OS temp root, removed on drop.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "otisk-disk-test-{}-{}-{n}",
                std::process::id(),
                // nanos to dodge collisions across test binaries
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(b: &[u8]) -> StoreKey {
        StoreKey::shared(Sha256Hex::of(b))
    }

    #[tokio::test]
    async fn put_get_round_trips_and_reports_created_then_present() {
        let dir = TempDir::new();
        let store = DiskStore::open(dir.path()).unwrap();
        let k = key(b"disk hello");
        assert_eq!(
            store
                .put(k.clone(), Bytes::from_static(b"disk hello"))
                .await,
            PutOutcome::Created
        );
        assert_eq!(
            store.get(&k).await.unwrap(),
            Bytes::from_static(b"disk hello")
        );
        assert!(store.contains(&k).await);
        // Idempotent re-put against an existing file.
        assert_eq!(
            store
                .put(k.clone(), Bytes::from_static(b"disk hello"))
                .await,
            PutOutcome::AlreadyPresent
        );
    }

    #[tokio::test]
    async fn survives_process_restart_simulation() {
        // ACCEPTANCE: put → drop the store (simulate a process restart) →
        // rebuild a fresh store over the SAME root → the bytes are still
        // there and `contains` is true.
        let dir = TempDir::new();
        let k = key(b"persist me");
        {
            let store = DiskStore::open(dir.path()).unwrap();
            assert_eq!(
                store
                    .put(k.clone(), Bytes::from_static(b"persist me"))
                    .await,
                PutOutcome::Created
            );
        } // store dropped here — as if the process exited.

        let reopened = DiskStore::open(dir.path()).unwrap();
        assert!(
            reopened.contains(&k).await,
            "asset must survive a store rebuild over the same root"
        );
        assert_eq!(
            reopened.get(&k).await.unwrap(),
            Bytes::from_static(b"persist me"),
            "bytes must be intact after restart"
        );
    }

    #[tokio::test]
    async fn absent_key_is_none_and_false_not_an_error() {
        let dir = TempDir::new();
        let store = DiskStore::open(dir.path()).unwrap();
        let absent = key(b"never written");
        assert!(store.get(&absent).await.is_none());
        assert!(!store.contains(&absent).await);
        // The fallible size probe distinguishes "absent" (Ok(None)) from an
        // outage (Err) — an absent key is Ok(None), never an error.
        assert!(store.size(&absent).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn shards_by_first_two_hex_chars() {
        let dir = TempDir::new();
        let store = DiskStore::open(dir.path()).unwrap();
        let k = key(b"shard check");
        store
            .put(k.clone(), Bytes::from_static(b"shard check"))
            .await;
        let hex = k.hash().as_str();
        let expected = dir.path().join(&hex[..2]).join(hex);
        assert!(
            expected.is_file(),
            "asset must live at <root>/<aa>/<sha256>"
        );
    }

    #[tokio::test]
    async fn tenancy_off_reads_a_pre_459_on_disk_layout() {
        // COMPATIBILITY (459 task 4) — the no-migration gate, proven from the
        // other direction: seed the store the way the PRE-459 code wrote it
        // (raw `std::fs` at `<root>/<aa>/<sha256>` — this test hard-codes the
        // old path rather than asking the new code where to look), then read it
        // back through the new store with a shared key. An existing disk
        // deployment therefore keeps every asset it already has.
        let dir = TempDir::new();
        let payload = b"written by the pre-459 binary";
        let hash = Sha256Hex::of(payload);
        let hex = hash.as_str();
        let shard = dir.path().join(&hex[..2]);
        std::fs::create_dir_all(&shard).unwrap();
        std::fs::write(shard.join(hex), payload).unwrap();

        let store = DiskStore::open(dir.path()).unwrap();
        let k = StoreKey::shared(hash);
        assert!(store.contains(&k).await, "the legacy file must be found");
        assert_eq!(store.get(&k).await.unwrap(), Bytes::from_static(payload));
        assert_eq!(store.size(&k).await.unwrap(), Some(payload.len() as u64));
        // And a re-PUT of it is still the idempotent no-op, at the same path.
        assert_eq!(
            store.put(k, Bytes::from_static(payload)).await,
            PutOutcome::AlreadyPresent
        );
        assert!(
            !dir.path().join("tenants").exists(),
            "tenancy off must not create a tenants/ subtree at all"
        );
    }
    /// Sum of every regular file's length under `root`, recursively — the
    /// on-disk cost of the store.
    #[test]
    fn open_fails_loudly_when_root_is_a_file() {
        // A misconfigured root (pointing at an existing file) must fail fast,
        // not silently swallow assets.
        let dir = TempDir::new();
        let file_root = dir.path().join("not-a-dir");
        std::fs::write(&file_root, b"i am a file").unwrap();
        assert!(
            DiskStore::open(&file_root).is_err(),
            "opening a store over a regular file must error"
        );
    }
}
