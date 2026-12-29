//! Resolver-level caching middleware ([`AssetCache`]) plus URL extension
//! sniffing ([`MimeHint`] / [`mime_hint`]).
//!
//! ## Why a hand-rolled cache instead of `lru` (or similar)
//!
//! Same rationale as [`crate::pdf::deflate`]: the engine must be
//! byte-deterministic across runs (`SPECIFICATION.md` §4.4), and the cache
//! sits squarely on the resolver path that feeds every byte-producing
//! stage (font loading today, image embedding in Issue 42, ICC profiles in
//! Phase 4). A third-party cache crate would buy us nothing — the
//! workload is tiny (≤ 256 small `Vec<u8>` entries per render), the
//! eviction policy is simple, and we control every observable: iteration
//! order, eviction order, the exact bytes returned on a cache hit. Pulling
//! `lru` would add a `HashMap` (nondeterministic iteration), a fresh
//! transitive dep tree, and a sliver of API surface we can't easily
//! freeze. ~80 LOC of `BTreeMap` + a side-list of insertion order keeps
//! every guarantee we need.
//!
//! ## Behaviour contract
//!
//! * On a cache hit, `AssetCache::fetch` returns *exactly* the bytes the
//!   wrapped resolver returned on the original miss — the cache is
//!   transparent and never mutates payloads. This is the load-bearing
//!   property for the Issue 31 WASM parity test: a cache-enabled render
//!   must produce byte-identical output to a cache-disabled one.
//! * Iteration order over the storage is stable
//!   (`BTreeMap<String, Arc<Vec<u8>>>`); insertion-order tracking is a
//!   separate `Vec<String>` so the LRU-lite eviction can find the oldest
//!   entry without walking a `HashMap`.
//! * `FetchError` results are **not** cached. A `NotFound` today might
//!   become a successful fetch tomorrow if the host adds the asset; a
//!   `NotPermitted` is a policy decision the resolver may revise. Caching
//!   only success keeps the cache's contract straightforward.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::{AssetResolver, FetchError};

/// Default capacity for [`AssetCache::new`]: 256 entries. Chosen as a
/// realistic upper bound for a single render: Phase 1 reaches ~5 unique
/// font URLs in the largest fixture, Phase 2's image work
/// (Issue 42) will at most add a handful more per page, and ICC
/// profiles (Phase 4) are at most one per `OutputIntent`.
pub const DEFAULT_MAX_ENTRIES: usize = 256;

/// Transparent caching middleware that wraps any [`AssetResolver`].
///
/// `AssetCache` itself implements [`AssetResolver`], so it can be the
/// resolver the engine sees — wrap your real resolver in an `AssetCache`
/// and pass that to [`crate::EngineBuilder::with_asset_resolver`] (or flip
/// the [`crate::EngineBuilder::with_asset_cache`] opt-in to have the
/// builder do it for you).
///
/// ## Internals
///
/// * Storage: `BTreeMap<String, Arc<Vec<u8>>>` keyed on the original
///   `url` string. `Arc` so cloning a cached fetch is cheap (cache hits
///   never copy bytes). The map is deterministic-iteration by
///   construction — see the module docs for why this matters.
/// * Insertion order: tracked in a side `Vec<String>` (push on insert,
///   `swap_remove`-style truncate on evict). When the cache is at
///   capacity, the **oldest** entry is dropped — a strict FIFO policy,
///   not a true LRU (we deliberately do not promote entries on hit;
///   "LRU-lite" per the issue brief). The simplification is intentional:
///   the workload is small enough that the difference between FIFO and
///   true LRU is unobservable in practice, and FIFO is one fewer mutable
///   field to reason about under the `Mutex`.
/// * Concurrency: a single [`std::sync::Mutex`] guards both the map and
///   the insertion-order list. [`AssetResolver`] is `Send + Sync` and
///   `fetch` is called from the engine's render thread today, but the
///   trait bound exists so a future caller can share the cache across
///   threads. The lock is **released** across the wrapped resolver's
///   `fetch` (a slow upstream read must not block concurrent hits on
///   unrelated URLs) — a deliberate choice that means two concurrent
///   misses for the same URL can issue two upstream fetches (a
///   tolerable cost given the workload; the insert path re-checks under
///   the lock and keeps the first entry). Every cache *hit*
///   short-circuits the upstream call.
///
/// ## Determinism
///
/// `AssetCache` is byte-transparent: a cached `fetch(url)` returns the
/// same `Vec<u8>` the first miss observed. The Issue 31 WASM parity test
/// covers the regression — flipping the cache on must not perturb PDF
/// output.
pub struct AssetCache {
    /// The wrapped resolver. Borrowed via `&dyn` through
    /// [`AssetResolver::fetch`].
    inner: Box<dyn AssetResolver>,
    /// Mutable cache state behind a single `Mutex`. See struct docstring
    /// for the lock granularity rationale.
    state: Mutex<CacheState>,
    /// Maximum number of entries before FIFO eviction kicks in.
    max_entries: usize,
}

/// Inner cache state guarded by the outer `Mutex`. Split out so we can
/// hold both `entries` and `order` under the same lock without exposing
/// `Mutex<(map, vec)>` to the rest of the file.
struct CacheState {
    /// URL → bytes. `Arc` lets a hit hand back the same allocation that
    /// the original miss produced — `Arc::clone` is cheap; the returned
    /// `Vec<u8>` we then build from `(*arc).clone()` is the trait's
    /// promise of "owned bytes per call".
    entries: BTreeMap<String, Arc<Vec<u8>>>,
    /// Insertion order. The first element is the oldest entry; eviction
    /// pops from the front.
    order: Vec<String>,
}

impl AssetCache {
    /// Wrap `inner` with the default capacity ([`DEFAULT_MAX_ENTRIES`]).
    #[must_use]
    pub fn new(inner: Box<dyn AssetResolver>) -> Self {
        Self::with_capacity(inner, DEFAULT_MAX_ENTRIES)
    }

    /// Wrap `inner` with a custom capacity. `max_entries == 0` is legal:
    /// every `fetch` then misses the cache and delegates straight to
    /// `inner` (the entry would be evicted immediately on insert).
    #[must_use]
    pub fn with_capacity(inner: Box<dyn AssetResolver>, max_entries: usize) -> Self {
        Self {
            inner,
            state: Mutex::new(CacheState {
                entries: BTreeMap::new(),
                order: Vec::new(),
            }),
            max_entries,
        }
    }

    /// Borrow the configured capacity.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Number of entries currently held. Mainly useful for tests and
    /// debug introspection; eviction is automatic on insert.
    #[must_use]
    pub fn len(&self) -> usize {
        // Lock poisoning is unreachable in practice — neither inner
        // operation panics under normal use — so unwrapping is the
        // pragmatic choice. A poisoned lock signals a bug elsewhere
        // and the engine cannot continue rendering anyway.
        self.state
            .lock()
            .expect("AssetCache mutex poisoned")
            .entries
            .len()
    }

    /// True iff `len() == 0`. Provided so [`Self::len`] satisfies the
    /// `clippy::len_without_is_empty` lint.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl AssetResolver for AssetCache {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        // Fast path: cache hit. Clone the `Arc` while holding the lock,
        // then drop the lock before materialising the `Vec<u8>` — keeps
        // the critical section minimal.
        {
            let state = self.state.lock().expect("AssetCache mutex poisoned");
            if let Some(arc) = state.entries.get(url) {
                return Ok((**arc).clone());
            }
        }

        // Miss: delegate to the inner resolver outside the lock so a
        // slow filesystem read does not block concurrent hits on
        // unrelated URLs.
        let bytes = self.inner.fetch(url)?;

        // Insert. Re-check inside the lock because another thread may
        // have raced us and populated the same URL while we were in
        // the inner resolver. If that happened we keep the existing
        // entry — both bytes are equivalent by the resolver contract,
        // and not re-inserting avoids bumping the insertion order
        // (which would change which entry gets evicted next).
        let mut state = self.state.lock().expect("AssetCache mutex poisoned");
        if !state.entries.contains_key(url) {
            // Evict if we'd exceed capacity. We evict *before* inserting
            // so the new entry's URL ends up at the tail of `order` —
            // the canonical "newest" slot.
            while state.entries.len() >= self.max_entries && !state.order.is_empty() {
                let oldest = state.order.remove(0);
                state.entries.remove(&oldest);
            }
            // `max_entries == 0` falls through here: the new entry is
            // dropped immediately by the next caller's eviction pass,
            // but the bytes we return are still correct.
            if state.entries.len() < self.max_entries {
                state
                    .entries
                    .insert(url.to_owned(), Arc::new(bytes.clone()));
                state.order.push(url.to_owned());
            }
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// MimeHint
// ---------------------------------------------------------------------------

/// File-extension–based content type hint.
///
/// Returned by [`mime_hint`] for URLs whose final `.ext` matches a known
/// asset class. Image embedding (Issue 42) consumes the variants under
/// "image" to short-circuit decoders it can't handle; the font and ICC
/// variants exist so the same helper covers every Phase 2 / Phase 4
/// resolver consumer.
///
/// `Unknown` is the only variant the helper does **not** emit — it is
/// reserved for the caller's fallback arm. The function returns
/// `Option<MimeHint>` and never produces `Some(MimeHint::Unknown)`; a URL
/// without a recognised extension yields `None`. Keeping `Unknown` as a
/// public variant lets callers store the result in a non-`Option` field
/// (`MimeHint::Unknown` is the sentinel) when that ergonomics fits
/// better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MimeHint {
    /// PNG image (`.png`).
    Png,
    /// JPEG image (`.jpg` or `.jpeg`).
    Jpeg,
    /// TIFF image (`.tif` or `.tiff`).
    Tiff,
    /// ICC color profile (`.icc` or `.icm`).
    Icc,
    /// TrueType font (`.ttf`).
    Ttf,
    /// OpenType font (`.otf`).
    Otf,
    /// Web Open Font Format 1 (`.woff`).
    Woff,
    /// Web Open Font Format 2 (`.woff2`).
    Woff2,
    /// No recognised extension. Never returned by [`mime_hint`] — that
    /// function returns `None` — but kept as a public sentinel so
    /// callers can fold the `None` arm into a single match.
    Unknown,
}

/// Sniff the trailing extension of `url` (lowercased, ASCII-only) and
/// return the matching [`MimeHint`], or `None` if the extension is
/// missing / unrecognised.
///
/// Recognition is conservative: only extensions in the Phase 2 / Phase 4
/// roadmap are listed. The function operates purely on the URL string —
/// no filesystem access, no HEAD request, no byte sniffing. Callers
/// downstream of [`AssetResolver::fetch`] should always re-verify the
/// magic bytes before decoding; this helper is a *hint* for cheap
/// dispatch, not a content-type oracle.
///
/// Algorithm:
/// 1. Strip any trailing query string (`?…`) or fragment (`#…`) — `url`
///    here is the resolver key, which is almost always a relative path,
///    but stylesheets do occasionally include `url(logo.png?v=2)` and
///    we want both copies to share the cache and the same hint.
/// 2. Find the last `.` in the remaining string.
/// 3. Match the trailing slice (ASCII-lowercased) against the known
///    extension table.
#[must_use]
pub fn mime_hint(url: &str) -> Option<MimeHint> {
    // Step 1: strip query / fragment. We strip `?` first because it
    // always precedes `#` in well-formed URLs (RFC 3986 §3.4 / §3.5),
    // but we then run `#`-stripping defensively too in case the
    // resolver key is a path that happens to contain a `#`.
    let after_query = url.split_once('?').map(|(p, _)| p).unwrap_or(url);
    let path = after_query
        .split_once('#')
        .map(|(p, _)| p)
        .unwrap_or(after_query);

    // Step 2: locate the final `.` in the **basename**, not the full
    // path — a directory like `my.fonts/logo` must not match `.fonts`.
    let basename = match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    };
    let dot = basename.rfind('.')?;
    let ext = &basename[dot + 1..];
    if ext.is_empty() {
        return None;
    }

    // Step 3: lowercase ASCII match. Using `eq_ignore_ascii_case` avoids
    // an allocation that `to_ascii_lowercase()` would force.
    let m = if ext.eq_ignore_ascii_case("png") {
        MimeHint::Png
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        MimeHint::Jpeg
    } else if ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff") {
        MimeHint::Tiff
    } else if ext.eq_ignore_ascii_case("icc") || ext.eq_ignore_ascii_case("icm") {
        MimeHint::Icc
    } else if ext.eq_ignore_ascii_case("ttf") {
        MimeHint::Ttf
    } else if ext.eq_ignore_ascii_case("otf") {
        MimeHint::Otf
    } else if ext.eq_ignore_ascii_case("woff") {
        MimeHint::Woff
    } else if ext.eq_ignore_ascii_case("woff2") {
        MimeHint::Woff2
    } else {
        return None;
    };
    Some(m)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Boxed closure type for the counting stub's payload callback.
    /// Named explicitly to keep `clippy::type-complexity` quiet — the
    /// inline `Arc<dyn Fn(&str) -> Result<Vec<u8>, FetchError> + Send +
    /// Sync>` form trips the lint at workspace's `-D warnings` setting.
    type PayloadFn = Arc<dyn Fn(&str) -> Result<Vec<u8>, FetchError> + Send + Sync>;

    /// Counting stub resolver. Every `fetch` bumps a shared counter so
    /// tests can assert how many times the cache delegated. Returns a
    /// deterministic, URL-dependent payload so a hit vs. miss is also
    /// observable in the byte stream.
    struct CountingResolver {
        calls: Arc<AtomicUsize>,
        payload: PayloadFn,
    }

    impl CountingResolver {
        fn new<F>(payload: F) -> (Self, Arc<AtomicUsize>)
        where
            F: Fn(&str) -> Result<Vec<u8>, FetchError> + Send + Sync + 'static,
        {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    calls: calls.clone(),
                    payload: Arc::new(payload),
                },
                calls,
            )
        }
    }

    impl AssetResolver for CountingResolver {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.payload)(url)
        }
    }

    #[test]
    fn cache_hit_short_circuits_inner_resolver() {
        let (inner, calls) = CountingResolver::new(|url| Ok(url.as_bytes().to_vec()));
        let cache = AssetCache::new(Box::new(inner));

        let a = cache.fetch("logo.png").unwrap();
        let b = cache.fetch("logo.png").unwrap();

        assert_eq!(a, b);
        assert_eq!(a, b"logo.png");
        // Two fetches, one upstream call.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cache_hit_returns_identical_bytes_to_miss() {
        // The load-bearing property for WASM parity: a cached hit must
        // be byte-identical to the original miss.
        let (inner, _calls) =
            CountingResolver::new(|url| Ok(format!("payload-for-{url}").into_bytes()));
        let cache = AssetCache::new(Box::new(inner));

        let miss = cache.fetch("font.ttf").unwrap();
        let hit = cache.fetch("font.ttf").unwrap();
        assert_eq!(miss, hit);
    }

    #[test]
    fn cache_evicts_oldest_when_at_capacity() {
        // Capacity 3, fetch 5 distinct URLs — first two must be gone.
        let (inner, calls) = CountingResolver::new(|url| Ok(url.as_bytes().to_vec()));
        let cache = AssetCache::with_capacity(Box::new(inner), 3);

        for url in &["a", "b", "c", "d", "e"] {
            cache.fetch(url).unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert_eq!(cache.len(), 3);

        // The two oldest entries ("a", "b") have been evicted — fetching
        // them again hits the inner resolver. The three newest ("c",
        // "d", "e") are still cached.
        cache.fetch("c").unwrap();
        cache.fetch("d").unwrap();
        cache.fetch("e").unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            5,
            "c/d/e must still be cached"
        );

        cache.fetch("a").unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            6,
            "a was evicted and should miss"
        );
        cache.fetch("b").unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            7,
            "b was evicted and should miss"
        );
    }

    #[test]
    fn cache_does_not_cache_errors() {
        // A `NotFound` today might succeed tomorrow if the host adds
        // the asset; the cache must never poison a URL on error.
        use std::sync::atomic::AtomicBool;
        let succeed = Arc::new(AtomicBool::new(false));
        let succeed_clone = succeed.clone();
        let (inner, calls) = CountingResolver::new(move |url| {
            if succeed_clone.load(Ordering::SeqCst) {
                Ok(url.as_bytes().to_vec())
            } else {
                Err(FetchError::NotFound)
            }
        });
        let cache = AssetCache::new(Box::new(inner));

        assert!(cache.fetch("late.png").is_err());
        assert!(cache.fetch("late.png").is_err());
        // Both errors hit the inner resolver — error responses are not
        // memoised.
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Once the inner starts succeeding, the cache starts caching.
        succeed.store(true, Ordering::SeqCst);
        let first = cache.fetch("late.png").unwrap();
        let second = cache.fetch("late.png").unwrap();
        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn mime_hint_recognises_every_supported_extension() {
        // Image variants.
        assert_eq!(mime_hint("logo.png"), Some(MimeHint::Png));
        assert_eq!(mime_hint("photo.jpg"), Some(MimeHint::Jpeg));
        assert_eq!(mime_hint("photo.jpeg"), Some(MimeHint::Jpeg));
        assert_eq!(mime_hint("scan.tif"), Some(MimeHint::Tiff));
        assert_eq!(mime_hint("scan.tiff"), Some(MimeHint::Tiff));

        // ICC.
        assert_eq!(mime_hint("profile.icc"), Some(MimeHint::Icc));
        assert_eq!(mime_hint("profile.icm"), Some(MimeHint::Icc));

        // Fonts.
        assert_eq!(mime_hint("font.ttf"), Some(MimeHint::Ttf));
        assert_eq!(mime_hint("font.otf"), Some(MimeHint::Otf));
        assert_eq!(mime_hint("font.woff"), Some(MimeHint::Woff));
        assert_eq!(mime_hint("font.woff2"), Some(MimeHint::Woff2));
    }

    #[test]
    fn mime_hint_is_case_insensitive() {
        assert_eq!(mime_hint("LOGO.PNG"), Some(MimeHint::Png));
        assert_eq!(mime_hint("Font.WoFF2"), Some(MimeHint::Woff2));
    }

    #[test]
    fn mime_hint_strips_query_and_fragment() {
        // Cache-busting query strings on `url(logo.png?v=2)` are common.
        assert_eq!(mime_hint("logo.png?v=2"), Some(MimeHint::Png));
        assert_eq!(mime_hint("logo.png#section"), Some(MimeHint::Png));
    }

    #[test]
    fn mime_hint_ignores_directory_components_with_dots() {
        // A directory `my.fonts/` must not be misread as `.fonts`.
        assert_eq!(mime_hint("my.fonts/logo"), None);
        assert_eq!(mime_hint("my.fonts/logo.png"), Some(MimeHint::Png));
    }

    #[test]
    fn mime_hint_returns_none_for_unknown_or_missing_extension() {
        assert_eq!(mime_hint("plain"), None);
        assert_eq!(mime_hint("archive.zip"), None);
        assert_eq!(mime_hint(""), None);
        assert_eq!(mime_hint("trailing."), None);
        // The function never produces `Some(MimeHint::Unknown)`.
        assert_ne!(mime_hint("plain"), Some(MimeHint::Unknown));
    }

    #[test]
    fn zero_capacity_cache_delegates_every_call() {
        let (inner, calls) = CountingResolver::new(|url| Ok(url.as_bytes().to_vec()));
        let cache = AssetCache::with_capacity(Box::new(inner), 0);
        cache.fetch("a").unwrap();
        cache.fetch("a").unwrap();
        cache.fetch("a").unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(cache.is_empty());
    }
}
