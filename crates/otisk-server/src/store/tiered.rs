//! A two-tier [`AssetStore`]: an in-memory hot cache over a persistent backing
//! store.
//!
//! Print assets are large (a CMYK image is 20–80 MB) and a render may reference
//! the same asset across many requests. Fetching it from the persistent tier
//! (disk, or an object store over the network) every time is wasteful, so a
//! [`TieredStore`] wraps the persistent backing with a [`MemoryStore`] LRU
//! read-through cache:
//!
//! - **`get`** — check the cache; on a miss, fetch from the backing store and
//!   warm the cache, so the *second* `get` of the same key is served from
//!   memory without touching the backing store at all.
//! - **`contains`** — cache first (cheap), then the backing store.
//! - **`put`** — write the backing store first (the source of truth) and warm
//!   the cache, so a freshly-uploaded asset is already hot.
//!
//! The cache tier is also the pinning tier: a render pins on the cache so a
//! concurrent eviction can't drop an asset mid-render (the persistent tier
//! never evicts, so it needs no pinning).
//!
//! `TieredStore<Cache, Backing>` is generic over both tiers so the composition
//! is explicit and testable (the cache-hit test uses a counting fake backing
//! store), not hard-wired to one pair of concrete types.

use async_trait::async_trait;
use bytes::Bytes;

use super::{AssetStore, PutOutcome, StoreError, StoreKey};

/// A read-through cache (`Cache`) over a persistent backing store (`Backing`).
///
/// The cache is the fast tier and the source of *recency* pins; the backing
/// store is the source of *truth* and durability.
pub struct TieredStore<Cache, Backing> {
    cache: Cache,
    backing: Backing,
}

impl<Cache, Backing> TieredStore<Cache, Backing>
where
    Cache: AssetStore,
    Backing: AssetStore,
{
    /// Compose `cache` (the hot tier) over `backing` (the durable tier).
    pub fn new(cache: Cache, backing: Backing) -> Self {
        Self { cache, backing }
    }
}

#[async_trait]
impl<Cache, Backing> AssetStore for TieredStore<Cache, Backing>
where
    Cache: AssetStore,
    Backing: AssetStore,
{
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        // Hot path: a cache hit never touches the backing store.
        if let Some(bytes) = self.cache.get(key).await {
            return Some(bytes);
        }
        // Miss: fetch from the durable tier and warm the cache so the next
        // `get` of this key is served from memory.
        let bytes = self.backing.get(key).await?;
        self.cache.put(key.clone(), bytes.clone()).await;
        Some(bytes)
    }

    async fn contains(&self, key: &StoreKey) -> bool {
        // Cache membership is the cheap check; fall through to the durable
        // tier (the cache is a bounded LRU and may have evicted the entry).
        self.cache.contains(key).await || self.backing.contains(key).await
    }

    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        // Delegate to the fallible path and degrade: on a backing failure the
        // cache is NOT warmed (see `try_put`), so the loss stays observable.
        match self.try_put(key.clone(), bytes).await {
            Ok(outcome) => outcome,
            Err(e) => {
                tracing::error!(error = %e, key = %key, "tiered put failed in the backing tier");
                PutOutcome::Created
            }
        }
    }

    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        // A cache hit answers the size without touching the durable tier (and
        // the cache is in-memory, so it never errors). A cache miss is
        // inconclusive — the LRU may have evicted the entry — so fall through
        // to the backing store, whose outage surfaces as `Err`. No bytes are
        // materialised on either tier: this is a pure size probe.
        if let Some(len) = self.cache.size(key).await? {
            return Ok(Some(len));
        }
        self.backing.size(key).await
    }

    async fn try_put(&self, key: StoreKey, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        // The backing store is the source of truth — write it first, and only
        // warm the cache if the durable write actually took. Warming on
        // failure would mask the loss: `contains`/`get` would keep answering
        // from the hot cache while the durable tier silently lacks the bytes,
        // until an eviction or restart makes the asset vanish.
        let outcome = self.backing.try_put(key.clone(), bytes.clone()).await?;
        self.cache.put(key, bytes).await;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Sha256Hex;
    use crate::store::MemoryStore;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn key(b: &[u8]) -> StoreKey {
        StoreKey::shared(Sha256Hex::of(b))
    }

    /// A backing store that counts how many times each method was called, so a
    /// test can assert a cache hit never reached the backing tier.
    struct CountingBacking {
        inner: Mutex<std::collections::HashMap<StoreKey, Bytes>>,
        gets: AtomicUsize,
        contains_calls: AtomicUsize,
        puts: AtomicUsize,
    }

    impl CountingBacking {
        fn new() -> Self {
            Self {
                inner: Mutex::new(std::collections::HashMap::new()),
                gets: AtomicUsize::new(0),
                contains_calls: AtomicUsize::new(0),
                puts: AtomicUsize::new(0),
            }
        }
        fn gets(&self) -> usize {
            self.gets.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl AssetStore for CountingBacking {
        async fn get(&self, key: &StoreKey) -> Option<Bytes> {
            self.gets.fetch_add(1, Ordering::Relaxed);
            self.inner.lock().unwrap().get(key).cloned()
        }
        async fn contains(&self, key: &StoreKey) -> bool {
            self.contains_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.lock().unwrap().contains_key(key)
        }
        async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
            self.puts.fetch_add(1, Ordering::Relaxed);
            let mut g = self.inner.lock().unwrap();
            match g.entry(key) {
                std::collections::hash_map::Entry::Occupied(_) => PutOutcome::AlreadyPresent,
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(bytes);
                    PutOutcome::Created
                }
            }
        }
        async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
            Ok(self.inner.lock().unwrap().get(key).map(|b| b.len() as u64))
        }
    }

    #[tokio::test]
    async fn second_get_is_served_from_cache_without_hitting_backing() {
        // ACCEPTANCE (tiering): a second `get` of the same key is served from
        // the memory tier WITHOUT hitting the backing store.
        let backing = CountingBacking::new();
        let k = key(b"hot asset");
        backing
            .put(k.clone(), Bytes::from_static(b"hot asset"))
            .await;
        let baseline_gets = backing.gets(); // puts don't get; should be 0
        assert_eq!(baseline_gets, 0);

        let tiered = TieredStore::new(MemoryStore::new(1024), backing);

        // First get: cache miss → reaches backing once, warms the cache.
        assert_eq!(
            tiered.get(&k).await.unwrap(),
            Bytes::from_static(b"hot asset")
        );
        assert_eq!(tiered.backing.gets(), 1, "first get reaches backing once");

        // Second get: cache hit → backing get count must NOT increase.
        assert_eq!(
            tiered.get(&k).await.unwrap(),
            Bytes::from_static(b"hot asset")
        );
        assert_eq!(
            tiered.backing.gets(),
            1,
            "second get must be served from cache, not the backing store"
        );
    }

    #[tokio::test]
    async fn put_writes_through_to_backing_and_warms_cache() {
        let backing = CountingBacking::new();
        let tiered = TieredStore::new(MemoryStore::new(1024), backing);
        let k = key(b"write through");

        assert_eq!(
            tiered
                .put(k.clone(), Bytes::from_static(b"write through"))
                .await,
            PutOutcome::Created
        );
        // Backing got the write (durability).
        assert_eq!(tiered.backing.puts.load(Ordering::Relaxed), 1);
        // Cache is warm: a get is served without a backing get.
        let gets_before = tiered.backing.gets();
        assert_eq!(
            tiered.get(&k).await.unwrap(),
            Bytes::from_static(b"write through")
        );
        assert_eq!(
            tiered.backing.gets(),
            gets_before,
            "freshly-put asset must be hot in the cache"
        );
    }

    #[tokio::test]
    async fn contains_falls_through_to_backing_when_cache_evicted() {
        // A tiny cache forces eviction; `contains` must still find the asset
        // via the durable backing tier.
        let backing = CountingBacking::new();
        let tiered = TieredStore::new(MemoryStore::new(4), backing);
        let (a, b) = (key(b"aaaa"), key(b"bbbb"));
        tiered.put(a.clone(), Bytes::from_static(b"aaaa")).await;
        // Second put evicts `a` from the 4-byte cache, but it stays in backing.
        tiered.put(b.clone(), Bytes::from_static(b"bbbb")).await;
        assert!(
            tiered.contains(&a).await,
            "evicted-from-cache asset must still be found in the backing tier"
        );
        assert!(tiered.contains(&b).await);
    }
}
