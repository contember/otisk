//! Content-address primitives: the [`Sha256Hex`] key type plus the local
//! lower-hex codec the store and the route handlers use.
//!
//! Assets are content-addressed by the SHA-256 of their bytes, spelled as a
//! 64-character lowercase hex string in the URL (`PUT /assets/{sha256}`). The
//! server computes the digest of the uploaded body and compares it to the key
//! in the path; a mismatch is a `400` (the client lied about the content).
//!
//! We hand-roll the hex codec (≈30 lines) rather than pull a `hex`
//! dependency: the alphabet is fixed, the length is fixed, and keeping it
//! local means one fewer crate in the dependency graph for the print server.

use sha2::{Digest, Sha256};

/// A validated SHA-256 content address: exactly 64 lowercase hex characters.
///
/// Constructed only through [`Sha256Hex::parse`] (validates the path segment a
/// client supplied) or [`Sha256Hex::of`] (hashes bytes the server holds), so a
/// value of this type is always a well-formed key — the store never has to
/// re-validate.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    /// Parse a path segment into a content address.
    ///
    /// Returns `None` when the segment is not exactly 64 lowercase hex
    /// characters — the only spelling we accept, so an uppercase or
    /// truncated key is rejected up front rather than silently missing in
    /// the store.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        Some(Self(s.to_owned()))
    }

    /// Hash `bytes` and return the content address of that content.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        Self(to_hex(&digest))
    }

    /// The lowercase hex string, e.g. for logging or a response body.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Sha256Hex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lower-hex encode a byte slice.
fn to_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_matches_known_vector() {
        // SHA-256("") — the canonical empty-input digest.
        let empty = Sha256Hex::of(b"");
        assert_eq!(
            empty.as_str(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn parse_rejects_bad_shapes() {
        // Too short.
        assert!(Sha256Hex::parse("abc").is_none());
        // Uppercase (we only mint lowercase).
        assert!(Sha256Hex::parse(&"A".repeat(64)).is_none());
        // Non-hex character.
        assert!(Sha256Hex::parse(&"g".repeat(64)).is_none());
        // Exactly 64 lowercase hex round-trips.
        let ok = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(Sha256Hex::parse(ok).unwrap().as_str(), ok);
    }

    #[test]
    fn of_then_parse_round_trips() {
        let h = Sha256Hex::of(b"the quick brown fox");
        assert_eq!(Sha256Hex::parse(h.as_str()).unwrap(), h);
    }
}
