//! GH #83: a bounded, process-wide cache of decode results, keyed by the
//! bytes they were decoded from.
//!
//! ## Why process-wide
//!
//! A live preview re-renders on every keystroke, and `@otisk/preview`
//! builds a fresh `Engine` for every call, so nothing that lives on the
//! engine survives from one render to the next. The bytes do: the host hands
//! the same photo to every render. Keying on the bytes is what lets the 2nd
//! and later renders of an unchanged image skip the decode, whichever
//! engine, page or row asked for it.
//!
//! ## Why the key is the whole input, not a hash of it
//!
//! A lookup hashes a sample of the input (lengths, both ends, a stride
//! through the middle) to find candidates, then confirms a hit with a full
//! byte compare against the stored copy. A hash collision therefore costs a
//! `memcmp`, never a wrong picture, and an input crafted to collide (one
//! `otisk-server` tenant against another) gets nothing out of it. The stored
//! copy is the price: for a JPEG it is the file itself, a fraction of the
//! RGBA plane it maps to.
//!
//! ## Bounds
//!
//! Every entry is charged its key bytes plus the weight its producer
//! reports, and the least recently used entries go first once the total
//! passes the budget. A value heavier than the whole budget is returned
//! but never stored, so one huge image cannot flush everything else.
//!
//! Decoding is a pure function of the bytes, so a hit is byte-identical to
//! a fresh decode and output determinism does not depend on cache state.

use std::hash::{DefaultHasher, Hasher};
use std::sync::{Mutex, PoisonError};

/// Bytes hashed from each end of every key part.
const EDGE_SAMPLE: usize = 4096;
/// Evenly spaced bytes hashed from the middle of every key part.
const STRIDE_SAMPLES: usize = 256;

/// A byte-budgeted LRU from input bytes to a decoded value.
///
/// `V` is meant to be cheap to clone (an `Arc`): a hit hands out a clone and
/// the cache keeps its own.
pub struct DecodeCache<V> {
    budget: usize,
    state: Mutex<State<V>>,
}

struct State<V> {
    entries: Vec<Entry<V>>,
    used: usize,
    tick: u64,
}

struct Entry<V> {
    fingerprint: u64,
    key: Vec<Box<[u8]>>,
    value: V,
    cost: usize,
    last_used: u64,
}

impl<V: Clone> DecodeCache<V> {
    /// An empty cache holding at most `budget` bytes.
    #[must_use]
    pub const fn new(budget: usize) -> Self {
        Self {
            budget,
            state: Mutex::new(State {
                entries: Vec::new(),
                used: 0,
                tick: 0,
            }),
        }
    }

    /// The cached value for `key`, or the result of `produce` (stored when
    /// it fits the budget).
    ///
    /// `key` is a list of byte slices so a caller can key on several planes
    /// without concatenating them; the parts are compared one by one, so
    /// `["ab", "c"]` and `["a", "bc"]` are different keys. `produce` returns
    /// the value plus its weight in bytes, or `None` when there is nothing
    /// to cache (a failed decode is not remembered). It runs without the
    /// lock held.
    pub fn get_or_insert_with(
        &self,
        key: &[&[u8]],
        produce: impl FnOnce() -> Option<(V, usize)>,
    ) -> Option<V> {
        let fingerprint = fingerprint(key);
        if let Some(hit) = self.lock().get(fingerprint, key) {
            return Some(hit);
        }
        let (value, weight) = produce()?;
        let cost = weight.saturating_add(key.iter().map(|p| p.len()).sum());
        if cost <= self.budget {
            self.lock()
                .insert(fingerprint, key, value.clone(), cost, self.budget);
        }
        Some(value)
    }

    /// The cached value for `key`, if there is one.
    pub(crate) fn get(&self, key: &[&[u8]]) -> Option<V> {
        self.lock().get(fingerprint(key), key)
    }

    /// Store `value` under `key`, replacing any value already stored there.
    ///
    /// For a value that is not a pure function of its key, so a stale one
    /// must give way: GH #92's parsed SVGs, whose `<image href>` bytes come
    /// from a resolver the key cannot see. A value heavier than the budget
    /// is not stored (and the stale one is still dropped).
    pub(crate) fn insert(&self, key: &[&[u8]], value: V, weight: usize) {
        let fingerprint = fingerprint(key);
        let cost = weight.saturating_add(key.iter().map(|p| p.len()).sum());
        let mut state = self.lock();
        state.remove(fingerprint, key);
        if cost <= self.budget {
            state.insert(fingerprint, key, value, cost, self.budget);
        }
    }

    /// Drop every entry.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.entries.clear();
        state.used = 0;
    }

    /// Number of entries currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// `true` when nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<V>> {
        // A panic while holding the lock cannot leave an entry half-built
        // (every mutation is a push, a remove or a counter bump), so a
        // poisoned cache is still a valid one.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<V: Clone> State<V> {
    fn get(&mut self, fingerprint: u64, key: &[&[u8]]) -> Option<V> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.fingerprint == fingerprint && same_key(&e.key, key))?;
        entry.last_used = tick;
        Some(entry.value.clone())
    }

    fn remove(&mut self, fingerprint: u64, key: &[&[u8]]) {
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.fingerprint == fingerprint && same_key(&e.key, key))
        {
            let removed = self.entries.swap_remove(i);
            self.used -= removed.cost;
        }
    }

    fn insert(&mut self, fingerprint: u64, key: &[&[u8]], value: V, cost: usize, budget: usize) {
        // Another thread may have produced the same value while the lock
        // was released; keep the stored one.
        if self
            .entries
            .iter()
            .any(|e| e.fingerprint == fingerprint && same_key(&e.key, key))
        {
            return;
        }
        while self.used + cost > budget {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            else {
                break;
            };
            let evicted = self.entries.swap_remove(oldest);
            self.used -= evicted.cost;
        }
        self.tick += 1;
        self.used += cost;
        self.entries.push(Entry {
            fingerprint,
            key: key.iter().map(|p| Box::<[u8]>::from(*p)).collect(),
            value,
            cost,
            last_used: self.tick,
        });
    }
}

fn same_key(stored: &[Box<[u8]>], key: &[&[u8]]) -> bool {
    stored.len() == key.len() && stored.iter().zip(key).all(|(a, b)| **a == **b)
}

/// A cheap hash of `key`: every part's length, its first and last
/// [`EDGE_SAMPLE`] bytes, and [`STRIDE_SAMPLES`] bytes spread across it.
/// Only ever used to pick candidates; [`same_key`] decides.
fn fingerprint(key: &[&[u8]]) -> u64 {
    let mut h = DefaultHasher::new();
    h.write_usize(key.len());
    for part in key {
        h.write_usize(part.len());
        h.write(&part[..part.len().min(EDGE_SAMPLE)]);
        h.write(&part[part.len().saturating_sub(EDGE_SAMPLE)..]);
        let step = (part.len() / STRIDE_SAMPLES).max(1);
        for b in part.iter().step_by(step) {
            h.write_u8(*b);
        }
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn produce(
        calls: &Cell<u32>,
        v: u32,
        weight: usize,
    ) -> impl FnOnce() -> Option<(u32, usize)> + '_ {
        move || {
            calls.set(calls.get() + 1);
            Some((v, weight))
        }
    }

    #[test]
    fn second_lookup_of_the_same_bytes_is_a_hit() {
        let cache = DecodeCache::new(1024);
        let calls = Cell::new(0);
        assert_eq!(
            cache.get_or_insert_with(&[b"photo"], produce(&calls, 7, 10)),
            Some(7)
        );
        assert_eq!(
            cache.get_or_insert_with(&[b"photo"], produce(&calls, 8, 10)),
            Some(7)
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn inputs_that_share_every_sampled_byte_still_miss() {
        // Same length, same ends, same strided bytes: only the full
        // compare can tell these apart.
        let a = vec![0_u8; 3 * EDGE_SAMPLE];
        let mut b = a.clone();
        b[EDGE_SAMPLE + 1] = 1;
        assert_eq!(fingerprint(&[&a]), fingerprint(&[&b]));
        let cache = DecodeCache::new(1 << 20);
        let calls = Cell::new(0);
        assert_eq!(
            cache.get_or_insert_with(&[&a], produce(&calls, 1, 0)),
            Some(1)
        );
        assert_eq!(
            cache.get_or_insert_with(&[&b], produce(&calls, 2, 0)),
            Some(2)
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn key_parts_do_not_run_together() {
        let cache = DecodeCache::new(1024);
        let calls = Cell::new(0);
        cache.get_or_insert_with(&[b"ab", b"c"], produce(&calls, 1, 0));
        assert_eq!(
            cache.get_or_insert_with(&[b"a", b"bc"], produce(&calls, 2, 0)),
            Some(2)
        );
    }

    #[test]
    fn least_recently_used_goes_first() {
        // Each entry costs 1 key byte + 40.
        let cache = DecodeCache::new(100);
        let calls = Cell::new(0);
        cache.get_or_insert_with(&[b"a"], produce(&calls, 1, 40));
        cache.get_or_insert_with(&[b"b"], produce(&calls, 2, 40));
        cache.get_or_insert_with(&[b"a"], produce(&calls, 0, 40)); // touch a
        cache.get_or_insert_with(&[b"c"], produce(&calls, 3, 40)); // evicts b
        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.get_or_insert_with(&[b"a"], produce(&calls, 9, 40)),
            Some(1)
        );
        assert_eq!(
            cache.get_or_insert_with(&[b"b"], produce(&calls, 9, 40)),
            Some(9)
        );
    }

    #[test]
    fn a_value_over_budget_is_returned_but_not_stored() {
        let cache = DecodeCache::new(100);
        let calls = Cell::new(0);
        cache.get_or_insert_with(&[b"small"], produce(&calls, 1, 10));
        assert_eq!(
            cache.get_or_insert_with(&[b"huge"], produce(&calls, 2, 1000)),
            Some(2)
        );
        assert_eq!(
            cache.len(),
            1,
            "the huge value must not flush the small one"
        );
    }

    #[test]
    fn a_failed_produce_is_not_remembered() {
        let cache: DecodeCache<u32> = DecodeCache::new(100);
        assert_eq!(cache.get_or_insert_with(&[b"bad"], || None), None);
        assert!(cache.is_empty());
    }

    #[test]
    fn insert_replaces_the_stored_value() {
        let cache = DecodeCache::new(64);
        assert_eq!(cache.get(&[b"svg"]), None);
        cache.insert(&[b"svg"], 1_u32, 10);
        cache.insert(&[b"svg"], 2, 10);
        assert_eq!(cache.get(&[b"svg"]), Some(2));
        assert_eq!(cache.len(), 1);
        // Too heavy to store: the stale value still goes.
        cache.insert(&[b"svg"], 3, 100);
        assert_eq!(cache.get(&[b"svg"]), None);
        assert!(cache.is_empty());
    }
}
