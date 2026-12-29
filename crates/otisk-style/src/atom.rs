//! String type carrying a precomputed FNV-1a hash.
//!
//! # Why a hand-rolled type instead of `string_cache::Atom`
//!
//! The Servo [`selectors`] crate (see [`super::selectors::GsSelectorImpl`])
//! requires the `Identifier`, `LocalName` and `NamespaceUrl` associated
//! types to implement [`PrecomputedHash`]. `string_cache::Atom` does — but
//! the engine's DOM ([`crate::dom`]) uses `markup5ever::LocalName`, which
//! is `Atom<LocalNameStaticSet>`. Selectors *parsed* from user CSS — e.g.
//! the identifier `"warning"` in `.warning` — are arbitrary, not known to
//! that static set, so they'd need a runtime atom set. Using two different
//! `Atom<S>` instantiations on the same `SelectorImpl` is awkward (different
//! `Borrow<str>` blanket impls, no straight comparison).
//!
//! `AtomString` sidesteps that: one type for all five associated string
//! types in the selector impl. Equality and hashing go through the inner
//! `String`; `PrecomputedHash` returns the precomputed FNV-1a value. When
//! we need to compare against a `LocalName` coming out of the DOM, we go
//! through `as_str()` — both sides become `&str` and we lose nothing.
//!
//! The hash is FNV-1a 32-bit. That matches the bloom-filter convention in
//! `selectors` (the bloom takes `u32` hashes already masked to
//! `BLOOM_HASH_MASK`). It is **not** cryptographically strong — it doesn't
//! need to be; the bloom only uses it for fast reject.
//!
//! [`selectors`]: ../../selectors/index.html
//! [`PrecomputedHash`]: precomputed_hash::PrecomputedHash

use std::borrow::Borrow;
use std::fmt::{self, Debug, Display};

use cssparser::ToCss;
use precomputed_hash::PrecomputedHash;

/// Heap-allocated string with a precomputed FNV-1a 32-bit hash.
///
/// Two `AtomString`s are equal iff their bytes are equal. The hash field is
/// a *derivative cache*, never compared directly — it's only there so the
/// `selectors` crate can populate its bloom filter without re-hashing.
#[derive(Clone, Default, Eq)]
pub struct AtomString {
    inner: String,
    hash: u32,
}

impl AtomString {
    /// Construct from anything that can become a `String`. Recomputes the
    /// hash; cheap (single pass over the bytes).
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        let inner = s.into();
        let hash = fx_hash(inner.as_bytes());
        Self { inner, hash }
    }

    /// Borrow the inner `String` as a `&str`. The selectors crate calls this
    /// indirectly through the `Borrow<str>` impl when comparing identifiers.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.inner
    }
}

/// FNV-1a 32-bit. Stable across runs; deterministic in the sense the spec
/// cares about (identical input bytes → identical hash).
pub(crate) fn fx_hash(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

impl PartialEq for AtomString {
    fn eq(&self, other: &Self) -> bool {
        // Compare by bytes, not by hash — a hash collision would otherwise
        // produce a false positive.
        self.inner == other.inner
    }
}

impl PartialOrd for AtomString {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AtomString {
    /// Lexicographic byte ordering. Used by [`std::collections::BTreeMap`]
    /// keyed on `AtomString` (e.g. [`crate::text::FontCache::families`])
    /// so iteration is deterministic.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.inner.cmp(&other.inner)
    }
}

impl std::hash::Hash for AtomString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.inner.hash(state);
    }
}

impl PrecomputedHash for AtomString {
    fn precomputed_hash(&self) -> u32 {
        self.hash
    }
}

impl Debug for AtomString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&self.inner, f)
    }
}

impl Display for AtomString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.inner, f)
    }
}

impl<'a> From<&'a str> for AtomString {
    fn from(s: &'a str) -> Self {
        Self::new(s)
    }
}

impl AsRef<str> for AtomString {
    fn as_ref(&self) -> &str {
        &self.inner
    }
}

impl Borrow<str> for AtomString {
    fn borrow(&self) -> &str {
        &self.inner
    }
}

impl ToCss for AtomString {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_identifier(&self.inner, dest)
    }
}
