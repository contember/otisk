//! The v1 in-memory LRU [`AssetStore`] implementation ([`MemoryStore`]).
//!
//! A bounded in-memory LRU that evicts by total bytes. In Issue 435 it became
//! one of N backends behind the [`AssetStore`](super::AssetStore) trait, and it
//! doubles as the hot-cache tier of a [`TieredStore`](super::TieredStore) over
//! a persistent backing store.
//!
//! ## Pinning (eviction safety under concurrency)
//!
//! A `POST /render` resolves a set of asset hashes, then runs the render on a
//! blocking thread. If a *concurrent* `PUT /assets` pushed the store over its
//! byte cap during that window, a naive LRU could evict an asset the in-flight
//! render still needs → a spurious `NotFound` mid-render. To prevent that, a
//! render pins every hash it references (via [`Pinnable::pin_keys`] /
//! [`Pinnable::unpin_keys`], surfaced through the store-agnostic
//! [`PinGuard`](super::PinGuard)); pinned entries are never eviction
//! candidates. The guard unpins on drop, so a panicking render can't leak a
//! permanent pin. A persistent backend that never evicts (disk/object store)
//! implements [`Pinnable`] as a no-op — there is nothing to protect.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;

use super::{AssetStore, Pinnable, PutOutcome, StoreError, StoreKey};

/// A bounded in-memory LRU [`AssetStore`].
///
/// Evicts least-recently-used entries when a `put` would push the total
/// stored bytes over `max_bytes`. Pinned entries (referenced by an in-flight
/// render) are skipped during eviction. A single asset larger than the whole
/// cap is still stored (we never reject a put for being "too big for the
/// cache" — the per-asset HTTP cap is the size guard); it simply evicts
/// everything else and sits alone.
pub struct MemoryStore {
    inner: Mutex<Inner>,
    max_bytes: u64,
}

/// One stored payload plus its recency generation (see [`Inner::lru`]).
struct Slot {
    bytes: Bytes,
    /// The generation stamped by the most recent `touch`. Only the LRU entry
    /// carrying this same generation is live; older queue entries for the key
    /// are stale and skipped during eviction.
    generation: u64,
}

struct Inner {
    /// Content keyed by address. `Bytes` is refcounted, so handing a clone to
    /// a render is cheap and the store keeps its own reference.
    map: HashMap<StoreKey, Slot>,
    /// LRU recency order, most-recently-used at the back, maintained lazily:
    /// a `touch` just appends a `(key, generation)` pair (O(1)) instead of
    /// linearly removing the key's old position — the old pair becomes
    /// *stale* (its generation no longer matches the slot's) and is skipped
    /// (and discarded) when eviction walks the queue. Stale buildup is capped
    /// by compaction in `touch`, keeping the whole scheme O(1) amortised
    /// however many entries the store holds.
    lru: VecDeque<(StoreKey, u64)>,
    /// The next recency generation to stamp.
    next_generation: u64,
    /// Sum of all stored payload lengths — the quantity `max_bytes` bounds.
    total_bytes: u64,
    /// Pin refcounts. A key with count > 0 is never evicted. Refcounted
    /// (not a set) so overlapping renders referencing the same asset each
    /// hold their own pin and the last one out unpins.
    pins: HashMap<StoreKey, u32>,
}

impl MemoryStore {
    /// Create an empty store bounded at `max_bytes` total payload bytes.
    #[must_use]
    pub fn new(max_bytes: u64) -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                lru: VecDeque::new(),
                next_generation: 0,
                total_bytes: 0,
                pins: HashMap::new(),
            }),
            max_bytes,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned mutex means a prior handler panicked while holding the
        // lock; the stored bytes are still valid, so recover the guard rather
        // than propagate the panic to every subsequent request.
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Inner {
    /// Mark `key` most-recently-used: stamp a fresh generation on its slot and
    /// append the pair to the recency queue. O(1) — the key's previous queue
    /// entry is left behind as a stale pair for eviction/compaction to skip.
    /// The key must already be in `map`.
    fn touch(&mut self, key: &StoreKey) {
        let generation = self.next_generation;
        self.next_generation += 1;
        if let Some(slot) = self.map.get_mut(key) {
            slot.generation = generation;
        }
        self.lru.push_back((key.clone(), generation));
        // Compact once the queue is dominated by stale pairs, so its length
        // stays O(live entries) and the amortised cost per touch is O(1).
        if self.lru.len() > self.map.len().saturating_mul(2) + 16 {
            let map = &self.map;
            self.lru.retain(|(k, generation)| {
                map.get(k)
                    .is_some_and(|slot| slot.generation == *generation)
            });
        }
    }

    /// Evict least-recently-used, non-pinned entries until `total_bytes`
    /// would fit `incoming` more bytes under `max_bytes` (or nothing more is
    /// evictable). The just-inserted key is never the eviction target because
    /// it hasn't been pushed onto `lru` yet when this runs. Walks the recency
    /// queue from the front, discarding stale pairs; a pinned entry is
    /// re-queued at the back (it is in active use — MRU treatment is exactly
    /// right) so the scan is bounded by the queue length at entry.
    fn evict_to_fit(&mut self, incoming: u64, max_bytes: u64) {
        let mut budget = self.lru.len();
        while self.total_bytes.saturating_add(incoming) > max_bytes && budget > 0 {
            budget -= 1;
            let Some((candidate, generation)) = self.lru.pop_front() else {
                break;
            };
            // Stale pair (the key was re-touched or already evicted): discard.
            let live = self
                .map
                .get(&candidate)
                .is_some_and(|slot| slot.generation == generation);
            if !live {
                continue;
            }
            if self.pins.contains_key(&candidate) {
                // Pinned — keep it, try the next-oldest.
                self.lru.push_back((candidate, generation));
                continue;
            }
            if let Some(slot) = self.map.remove(&candidate) {
                self.total_bytes = self.total_bytes.saturating_sub(slot.bytes.len() as u64);
            }
        }
    }
}

#[async_trait]
impl AssetStore for MemoryStore {
    async fn get(&self, key: &StoreKey) -> Option<Bytes> {
        // In-memory + mutex-guarded: the body is synchronous (no await holds
        // the guard) — the async signature is purely to satisfy the trait.
        let mut inner = self.lock();
        let bytes = inner.map.get(key).map(|slot| slot.bytes.clone())?;
        inner.touch(key);
        Some(bytes)
    }

    async fn contains(&self, key: &StoreKey) -> bool {
        self.lock().map.contains_key(key)
    }

    async fn put(&self, key: StoreKey, bytes: Bytes) -> PutOutcome {
        let mut inner = self.lock();
        if inner.map.contains_key(&key) {
            // Content-addressed: same key ⇒ same bytes. Idempotent no-op,
            // but still bump recency so a re-PUT keeps the asset warm.
            inner.touch(&key);
            return PutOutcome::AlreadyPresent;
        }
        let incoming = bytes.len() as u64;
        inner.evict_to_fit(incoming, self.max_bytes);
        inner.total_bytes = inner.total_bytes.saturating_add(incoming);
        inner.map.insert(
            key.clone(),
            Slot {
                bytes,
                generation: 0, // stamped immediately by `touch` below
            },
        );
        inner.touch(&key);
        PutOutcome::Created
    }

    async fn size(&self, key: &StoreKey) -> Result<Option<u64>, StoreError> {
        // O(1) map peek — deliberately does NOT `touch` (a size probe for
        // admission is not a use, so it must not perturb LRU recency). The
        // in-memory store has no outage mode, so this is always `Ok`.
        Ok(self.lock().map.get(key).map(|slot| slot.bytes.len() as u64))
    }
}

impl Pinnable for MemoryStore {
    fn pin_keys(&self, keys: &[StoreKey]) {
        let mut inner = self.lock();
        for k in keys {
            *inner.pins.entry(k.clone()).or_insert(0) += 1;
        }
    }

    fn unpin_keys(&self, keys: &[StoreKey]) {
        let mut inner = self.lock();
        for k in keys {
            if let Some(count) = inner.pins.get_mut(k) {
                *count -= 1;
                if *count == 0 {
                    inner.pins.remove(k);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Sha256Hex;
    use crate::store::PinGuard;
    use std::sync::Arc;

    fn key(b: &[u8]) -> StoreKey {
        StoreKey::shared(Sha256Hex::of(b))
    }

    #[tokio::test]
    async fn put_get_round_trips_and_reports_created_then_present() {
        let store = MemoryStore::new(1024);
        let k = key(b"hello");
        assert_eq!(
            store.put(k.clone(), Bytes::from_static(b"hello")).await,
            PutOutcome::Created
        );
        assert_eq!(store.get(&k).await.unwrap(), Bytes::from_static(b"hello"));
        assert!(store.contains(&k).await);
        // Idempotent re-put.
        assert_eq!(
            store.put(k.clone(), Bytes::from_static(b"hello")).await,
            PutOutcome::AlreadyPresent
        );
    }

    #[tokio::test]
    async fn evicts_least_recently_used_over_cap() {
        // Cap holds two 4-byte payloads but not three.
        let store = MemoryStore::new(8);
        let (a, b, c) = (key(b"aaaa"), key(b"bbbb"), key(b"cccc"));
        store.put(a.clone(), Bytes::from_static(b"aaaa")).await;
        store.put(b.clone(), Bytes::from_static(b"bbbb")).await;
        // Touch `a` so `b` becomes the LRU victim.
        assert!(store.get(&a).await.is_some());
        store.put(c.clone(), Bytes::from_static(b"cccc")).await;
        assert!(store.contains(&a).await, "recently-touched a survives");
        assert!(!store.contains(&b).await, "lru victim b evicted");
        assert!(store.contains(&c).await, "new entry c present");
    }

    #[tokio::test]
    async fn pinned_entry_survives_eviction_pressure() {
        let store = Arc::new(MemoryStore::new(8));
        let (a, b, c) = (key(b"aaaa"), key(b"bbbb"), key(b"cccc"));
        store.put(a.clone(), Bytes::from_static(b"aaaa")).await;
        store.put(b.clone(), Bytes::from_static(b"bbbb")).await;
        // Pin `a` (the oldest) — eviction must skip it and drop `b` instead.
        let guard = PinGuard::new(Arc::clone(&store) as _, std::slice::from_ref(&a));
        store.put(c.clone(), Bytes::from_static(b"cccc")).await;
        assert!(
            store.contains(&a).await,
            "pinned a survives despite being oldest"
        );
        assert!(!store.contains(&b).await, "unpinned b evicted instead");
        drop(guard);
        // After unpin, `a` is evictable again.
        let d = key(b"dddd");
        store.put(d.clone(), Bytes::from_static(b"dddd")).await;
        assert!(store.contains(&d).await);
    }
    #[tokio::test]
    async fn oversized_single_asset_still_stored() {
        // A payload larger than the whole cap evicts everything else and
        // sits alone — the per-asset HTTP cap (not the store) rejects
        // genuinely-too-large uploads.
        let store = MemoryStore::new(4);
        let big = key(b"xxxxxxxx");
        store
            .put(big.clone(), Bytes::from_static(b"xxxxxxxx"))
            .await;
        assert!(store.contains(&big).await);
    }
}
