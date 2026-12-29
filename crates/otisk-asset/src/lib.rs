//! Asset resolution trait and built-in implementations.
//!
//! Per `SPECIFICATION.md` §3.7 the engine never fetches resources on its own
//! (neither over the network nor from the filesystem). Callers inject an
//! [`AssetResolver`] to opt in to whatever resolution policy they want; an
//! engine built without one resolves only `data:` URLs.
//!
//! See §3.7 for the rationale (sandbox-friendly defaults, multi-tenant SaaS
//! threat model) and §3.8 for the security contract callers must uphold.
//!
//! ## Trait shape
//!
//! Fonts, images and ICC profiles all go through the same URL-only
//! [`AssetResolver::fetch`]. There is no typed `AssetKind` parameter: no
//! resolver needs to dispatch on the asset class, the URL extension is the
//! public-facing type hint (see [`cache::mime_hint`]), and the resolver never
//! decodes bytes. A typed overload can be added later as a default method
//! that delegates to `fetch`, without breaking existing implementors.

pub mod cache;
pub mod data;
pub mod data_url;

// `HttpResolver` is a blocking socket client, so it cannot exist in
// a browser. On wasm the module is swapped for a stub that fails the build
// with a message naming that constraint. The target condition must match the
// one that drops `ureq` in Cargo.toml.
#[cfg(feature = "http")]
#[cfg_attr(
    all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none")),
    path = "http_wasm.rs"
)]
pub mod http;

pub use cache::{mime_hint, AssetCache, MimeHint, DEFAULT_MAX_ENTRIES};
pub use data_url::{
    decode_data_url, is_data_url, truncate_url_for_diagnostic, DataUrlError,
    DEFAULT_MAX_DATA_URL_BYTES, URL_DIAG_PREFIX,
};

#[cfg(feature = "http")]
pub use http::HttpResolver;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

use crate::data_url::hex_value;

/// Issue 384 — percent-decode a filesystem-URL path (RFC 3986 §2.1).
///
/// HTML / CSS exported by design tools spell spaces and Czech diacritics in
/// asset names with percent-escapes: `src="my%20image.png"` for the file
/// `my image.png`, `url(obr%C3%A1zek.png)` for `obrázek.png`. The
/// filesystem resolvers must decode these *before* joining to the root, or
/// they look for a literally-`%20`-named file and miss — the inverse of URL
/// semantics (the bug this issue fixes).
///
/// ## Lenient — invalid escapes pass through literally
///
/// Unlike the `data:`-body decoder ([`crate::data_url`]), which *rejects* a
/// malformed escape, this decoder is **lenient**: a `%` not followed by two
/// hex digits (`%ZZ`, a truncated `%2`, a trailing bare `%`) is copied
/// through verbatim. This matches how browsers treat `file:`/relative URLs
/// — a stray `%` in a filename is not a fatal error — and it means an
/// author whose file is *actually* named `100%done.txt` and who did not
/// escape the `%` still resolves (the `%do` is not a valid escape, so it
/// stays literal).
///
/// ## UTF-8
///
/// Multi-byte UTF-8 sequences are percent-encoded byte-by-byte
/// (`obrázek` → `obr%C3%A1zek`), so decoding the bytes and reinterpreting
/// the result as UTF-8 reconstructs the original name. The decoded bytes
/// are turned back into a `String` lossily; a path with non-UTF-8 bytes
/// (impossible to express in our `&str` URL anyway) would round-trip
/// through `String::from_utf8_lossy`, but every realistic asset URL is
/// valid UTF-8 once decoded.
///
/// ## Security
///
/// This function does **no** path-safety checking — it only decodes. The
/// caller MUST run the `..` / absolute-path component check on the
/// *decoded* result so a `..%2F` or `%2e%2e%2f` cannot smuggle a traversal
/// past the guard (see [`FilesystemResolver::fetch`]).
fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    // Fast path: nothing to decode. Avoids an allocation for the common
    // case of an already-decoded asset name.
    if !bytes.contains(&b'%') {
        return input.to_owned();
    }
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // A valid `%XX` needs two hex digits after the `%`. If either
            // is missing/invalid, emit the literal `%` and advance by one
            // (lenient — the rest is reconsidered as ordinary bytes).
            if let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex_value),
                bytes.get(i + 2).copied().and_then(hex_value),
            ) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Error returned from [`AssetResolver::fetch`].
///
/// `#[non_exhaustive]` so we can add variants (timeout, oversize, etc.)
/// without a breaking change.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum FetchError {
    /// The URL is well-formed and permitted, but no asset is registered for
    /// it.
    #[error("asset not found")]
    NotFound,

    /// I/O failed while reading the asset (network, disk, decoder, …).
    #[error("asset I/O error: {0}")]
    IoError(String),

    /// The resolver refused to fetch this URL. Returned by default when no
    /// resolver is configured, and by sandboxed resolvers that block
    /// unregistered schemes (`http://`, `file://`, …) per §3.8.
    #[error("asset fetch not permitted")]
    NotPermitted,

    /// A `data:` URL (RFC 2397) could not be decoded — malformed base64 /
    /// percent-encoding, a missing payload separator, or a payload over
    /// the per-asset decoded-size cap (Issue 372). The inner error never
    /// echoes the payload, so this is safe to log verbatim.
    #[error("data: URL decode failed: {0}")]
    DataUrl(#[from] DataUrlError),
}

/// Pluggable strategy for fetching assets referenced by the input document.
///
/// Implementors decide which URLs are permitted and how their bytes are
/// loaded. The engine calls [`AssetResolver::fetch`] synchronously from the
/// render thread; implementations that need async I/O should drive their
/// runtime internally (`block_on` or equivalent) or pre-fetch before
/// invoking the engine.
///
/// The trait is `Send + Sync` so an [`crate::Engine`] can be shared across
/// threads.
pub trait AssetResolver: Send + Sync {
    /// Fetch the bytes for `url`.
    ///
    /// # Errors
    ///
    /// Returns [`FetchError`] if the URL is not registered, not permitted,
    /// or I/O fails.
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError>;

    /// Resolve `url` to its bytes, intercepting `data:` URLs (RFC 2397)
    /// **before** dispatching to [`AssetResolver::fetch`] (Issue 372).
    ///
    /// `data:` URLs carry the asset inline — they are never fetched — so
    /// this provided method decodes them locally and returns the bytes.
    /// Every resolver (in-memory, filesystem, HTTP, cache wrapper) gets
    /// `data:` support for free, and even a sandboxed "no resolver"
    /// configuration renders inline images and fonts.
    ///
    /// The decode runs in a single linear pass and enforces
    /// [`crate::data_url::DEFAULT_MAX_DATA_URL_BYTES`] on the decoded
    /// length, returning [`FetchError::DataUrl`] (never the payload) on a
    /// malformed or over-cap `data:` URL. A render through `otisk::Engine`
    /// does not reach this body for a `data:` URL: the engine wraps the
    /// resolver and decodes under `ResourceLimits::max_data_url_bytes`
    /// instead, which defaults to the same value.
    ///
    /// All non-`data:` URLs fall straight through to [`Self::fetch`], so
    /// overriding `fetch` is sufficient for a custom resolver — callers
    /// should invoke `resolve`, not `fetch`, to get the `data:` branch.
    ///
    /// # Errors
    ///
    /// Returns [`FetchError::DataUrl`] for a malformed / over-cap `data:`
    /// URL, otherwise whatever [`Self::fetch`] returns.
    fn resolve(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if is_data_url(url) {
            return decode_data_url(url, DEFAULT_MAX_DATA_URL_BYTES).map_err(FetchError::from);
        }
        self.fetch(url)
    }
}

/// Built-in resolver backed by an in-memory `HashMap` of pre-registered
/// assets.
///
/// Useful for tests, deterministic CI runs, and WASM builds where the host
/// pre-fetches everything before invoking the engine
/// (`SPECIFICATION.md` §3.7 last bullet). Unknown URLs return
/// [`FetchError::NotFound`]; no network or filesystem access is performed.
#[derive(Default)]
pub struct InMemoryResolver(HashMap<String, Vec<u8>>);

impl InMemoryResolver {
    /// Create an empty resolver. Use [`InMemoryResolver::add`] to register
    /// assets.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `bytes` under `url`. Subsequent [`AssetResolver::fetch`]
    /// calls for that exact URL return a clone of these bytes.
    ///
    /// Replaces any existing entry for the same URL.
    ///
    /// ## Issue 384 — register with DECODED names
    ///
    /// `fetch` percent-decodes the requested URL before the map lookup (so
    /// a document referencing `my%20image.png` finds the asset), so
    /// registration keys must be the *decoded* spelling: call
    /// `add("my image.png", …)`, not `add("my%20image.png", …)`. An author
    /// who registers the escaped form will not be found by a document that
    /// uses the same escaped form, because the lookup side is decoded.
    pub fn add(&mut self, url: impl Into<String>, bytes: Vec<u8>) {
        self.0.insert(url.into(), bytes);
    }
}

impl AssetResolver for InMemoryResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        // Issue 384 — decode percent-escapes before the lookup so the
        // in-memory resolver matches the filesystem resolver's URL
        // semantics (`my%20image.png` → registered `my image.png`). The
        // fast path in `percent_decode_path` makes the common
        // already-decoded URL allocation-free. No `?`/`#` stripping here:
        // in-memory keys are author-chosen names, not file paths, so a
        // registered key may legitimately contain those characters.
        let decoded = percent_decode_path(url);
        self.0
            .get(decoded.as_str())
            .cloned()
            .ok_or(FetchError::NotFound)
    }
}

/// Built-in resolver rooted at a single filesystem directory.
///
/// Issue 23 (the `otisk` CLI) needs a way to load designer-supplied fonts off
/// disk; per `SPECIFICATION.md` §3.7 we provide it as an opt-in resolver
/// rather than letting the engine touch the filesystem on its own.
///
/// ## Sandbox contract
///
/// `fetch(url)` interprets `url` as a relative path under [`Self::root`]
/// and refuses anything that would escape that root, per §3.8:
///
/// * Absolute paths (`/etc/passwd`, `C:\Windows\…`) → [`FetchError::NotPermitted`].
/// * Any path containing a `..` component → [`FetchError::NotPermitted`].
///   The check is on the *raw* components — we never join-then-canonicalise,
///   because `canonicalize` would follow symlinks and let an attacker plant
///   a link inside the root pointing outside.
/// * Otherwise the path is joined to `root` and read with `std::fs::read`.
///   `NotFound` and other I/O errors are mapped to [`FetchError::NotFound`]
///   / [`FetchError::IoError`] respectively.
///
/// The resolver does **not** follow symlinks transparently — symlinks
/// inside `root` are still readable (we go through `fs::read`, which
/// follows them), but the *URL* the caller asked for must not itself
/// contain `..`. Hardening against symlink escape needs a canonicalisation
/// step that Phase 1 does not ship; callers that need it must wrap this
/// resolver themselves.
pub struct FilesystemResolver {
    root: PathBuf,
}

impl FilesystemResolver {
    /// Create a resolver rooted at `root`. The path is stored verbatim;
    /// fetch resolution joins each requested URL to it.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Borrow the configured root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl AssetResolver for FilesystemResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        // Issue 430 — strip any query string (`?…`) / fragment (`#…`)
        // before joining, mirroring `cache::mime_hint`'s step 1:
        // stylesheets occasionally write `url(logo.png?v=2)`, which
        // gets a PNG mime hint, but no file is literally named
        // `logo.png?v=2` on disk. `?` is stripped first (it precedes
        // `#` in well-formed URLs, RFC 3986 §3.4 / §3.5), then `#`
        // defensively.
        //
        // Font `#index` (TTC face selector, Issue 375): the loader strips
        // that fragment via `split_face_fragment` *before* it ever calls
        // the resolver, so by the time a URL reaches here any remaining
        // `#…` is an ordinary fragment safe to drop for the file lookup.
        let url = url.split_once('?').map(|(p, _)| p).unwrap_or(url);
        let url = url.split_once('#').map(|(p, _)| p).unwrap_or(url);
        // Issue 384 — percent-decode AFTER stripping `?`/`#` but BEFORE the
        // `..`/absolute safety check below, so `my%20image.png` resolves to
        // `my image.png` while a decoded `..%2F` / `%2e%2e%2f` still trips
        // the `ParentDir` guard and cannot escape the root. Decoding a
        // `?`/`#`-bearing escape (`%3F`, `%23`) recreates a literal `?`/`#`
        // *inside a filename*, which is intentional — the structural
        // delimiters were already removed above, so what remains is data.
        let decoded = percent_decode_path(url);
        let candidate = Path::new(&decoded);
        if candidate.is_absolute() {
            return Err(FetchError::NotPermitted);
        }
        for component in candidate.components() {
            match component {
                // `..` escapes the root — refuse.
                Component::ParentDir => return Err(FetchError::NotPermitted),
                // A Windows prefix (`C:`) or root component reaching this
                // arm means an absolute path that `is_absolute()` did not
                // catch on the current platform; treat it as escape.
                Component::Prefix(_) | Component::RootDir => {
                    return Err(FetchError::NotPermitted);
                }
                Component::CurDir | Component::Normal(_) => {}
            }
        }
        let full = self.root.join(candidate);
        match std::fs::read(&full) {
            Ok(bytes) => Ok(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(FetchError::NotFound),
            Err(err) => Err(FetchError::IoError(err.to_string())),
        }
    }
}

#[cfg(test)]
mod fs_tests {
    use super::{AssetResolver, FetchError, FilesystemResolver};
    use std::fs;

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        // Include process id + tag to keep parallel test runs isolated.
        p.push(format!("otisk-fs-resolver-{}-{}", std::process::id(), tag));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn fetch_reads_file_from_root() {
        let root = tmp_root("read");
        fs::write(root.join("font.ttf"), b"OTTO-bytes").unwrap();
        let resolver = FilesystemResolver::new(&root);
        let bytes = resolver.fetch("font.ttf").unwrap();
        assert_eq!(bytes, b"OTTO-bytes");
    }

    #[test]
    fn fetch_rejects_parent_dir_escape() {
        let root = tmp_root("escape");
        let resolver = FilesystemResolver::new(&root);
        let err = resolver.fetch("../etc/passwd").unwrap_err();
        assert!(matches!(err, FetchError::NotPermitted));
    }

    #[test]
    fn fetch_rejects_absolute_path() {
        let root = tmp_root("abs");
        let resolver = FilesystemResolver::new(&root);
        // Pick a path that is absolute on both Unix and Windows in spirit.
        let abs = if cfg!(windows) {
            "C:\\Windows"
        } else {
            "/etc/passwd"
        };
        let err = resolver.fetch(abs).unwrap_err();
        assert!(matches!(err, FetchError::NotPermitted));
    }

    #[test]
    fn fetch_missing_file_returns_not_found() {
        let root = tmp_root("missing");
        let resolver = FilesystemResolver::new(&root);
        let err = resolver.fetch("does-not-exist.ttf").unwrap_err();
        assert!(matches!(err, FetchError::NotFound));
    }

    /// Issue 430 — a cache-busting query string (`logo.png?v=2`) or a
    /// fragment must resolve to the on-disk file `logo.png`, mirroring
    /// the `?`/`#` stripping `cache::mime_hint` performs before
    /// extension sniffing.
    #[test]
    fn fetch_strips_query_and_fragment() {
        let root = tmp_root("query");
        fs::write(root.join("logo.png"), b"PNG-bytes").unwrap();
        let resolver = FilesystemResolver::new(&root);
        assert_eq!(resolver.fetch("logo.png?v=2").unwrap(), b"PNG-bytes");
        assert_eq!(resolver.fetch("logo.png#frag").unwrap(), b"PNG-bytes");
        assert_eq!(resolver.fetch("logo.png?v=2#frag").unwrap(), b"PNG-bytes");
    }

    /// Issue 430 — the escape check runs on the stripped path, so a
    /// `..` smuggled in front of a query string is still refused.
    #[test]
    fn fetch_rejects_parent_dir_escape_with_query() {
        let root = tmp_root("escape-query");
        let resolver = FilesystemResolver::new(&root);
        let err = resolver.fetch("../etc/passwd?v=2").unwrap_err();
        assert!(matches!(err, FetchError::NotPermitted));
    }

    #[test]
    fn fetch_allows_nested_subdirectory() {
        let root = tmp_root("nested");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/font.ttf"), b"nested").unwrap();
        let resolver = FilesystemResolver::new(&root);
        let bytes = resolver.fetch("sub/font.ttf").unwrap();
        assert_eq!(bytes, b"nested");
    }

    /// Issue 384 — `my%20image.png` must resolve to the on-disk file
    /// `my image.png` (the headline bug: percent-escapes were matched
    /// literally, so the space-named file was never found).
    #[test]
    fn fetch_percent_decodes_space() {
        let root = tmp_root("pct-space");
        fs::write(root.join("my image.png"), b"SPACE-PNG").unwrap();
        let resolver = FilesystemResolver::new(&root);
        assert_eq!(resolver.fetch("my%20image.png").unwrap(), b"SPACE-PNG");
    }

    /// Issue 384 — a file literally NAMED `%20` (the space already in its
    /// name as the three characters `%`, `2`, `0`) now requires the author
    /// to double-escape (`%2520`), the inverse of the old behaviour. This
    /// pins that decoding is exactly one level deep.
    #[test]
    fn fetch_literal_percent_name_requires_double_escape() {
        let root = tmp_root("pct-literal");
        fs::write(root.join("my%20image.png"), b"LITERAL-PCT").unwrap();
        let resolver = FilesystemResolver::new(&root);
        // The double-escaped request decodes once to `my%20image.png` and
        // matches the literally-named file.
        assert_eq!(resolver.fetch("my%2520image.png").unwrap(), b"LITERAL-PCT");
        // The single-escaped request decodes to `my image.png`, which does
        // not exist here.
        assert!(matches!(
            resolver.fetch("my%20image.png"),
            Err(FetchError::NotFound)
        ));
    }

    /// Issue 384 — Czech diacritics: `obr%C3%A1zek.png` (UTF-8 bytes of
    /// `á` percent-encoded) must resolve to `obrázek.png`. This is the
    /// case Czech asset names hit constantly.
    #[test]
    fn fetch_percent_decodes_czech_diacritics() {
        let root = tmp_root("pct-czech");
        fs::write(root.join("obrázek.png"), b"CZECH-PNG").unwrap();
        let resolver = FilesystemResolver::new(&root);
        assert_eq!(resolver.fetch("obr%C3%A1zek.png").unwrap(), b"CZECH-PNG");
    }

    /// Issue 384 — SECURITY: a percent-encoded `../` (`..%2Fsecret`) must
    /// NOT escape the root. The decode runs BEFORE the `..` component
    /// check, so the decoded `../` trips the `ParentDir` guard. This is
    /// the most important test in the issue.
    #[test]
    fn fetch_rejects_encoded_traversal_slash() {
        let root = tmp_root("pct-traversal-slash");
        let resolver = FilesystemResolver::new(&root);
        let err = resolver.fetch("..%2Fsecret").unwrap_err();
        assert!(
            matches!(err, FetchError::NotPermitted),
            "decoded ../ must be refused, got {err:?}"
        );
    }

    /// Issue 384 — SECURITY: a fully percent-encoded `../../` chain
    /// (`%2e%2e%2f%2e%2e%2fetc%2fpasswd`) must NOT escape the root either.
    /// Every byte of the `..` and the separators is encoded; decoding
    /// reconstructs a path with `ParentDir` components that the guard
    /// rejects.
    #[test]
    fn fetch_rejects_fully_encoded_traversal() {
        let root = tmp_root("pct-traversal-full");
        let resolver = FilesystemResolver::new(&root);
        let err = resolver
            .fetch("%2e%2e%2f%2e%2e%2fetc%2fpasswd")
            .unwrap_err();
        assert!(
            matches!(err, FetchError::NotPermitted),
            "decoded ../../ must be refused, got {err:?}"
        );
    }

    /// Issue 384 — an absolute path smuggled via percent-encoding
    /// (`%2Fetc%2Fpasswd` → `/etc/passwd`) must be refused as absolute.
    #[test]
    fn fetch_rejects_encoded_absolute_path() {
        let root = tmp_root("pct-abs");
        let resolver = FilesystemResolver::new(&root);
        // On Windows `/etc/passwd` is not absolute; encode a drive path.
        let encoded = if cfg!(windows) {
            "C%3A%5CWindows"
        } else {
            "%2Fetc%2Fpasswd"
        };
        let err = resolver.fetch(encoded).unwrap_err();
        assert!(
            matches!(err, FetchError::NotPermitted),
            "decoded absolute path must be refused, got {err:?}"
        );
    }

    /// Issue 384 — an invalid/truncated escape is treated as a literal
    /// `%` (lenient, browser-like): a file actually named `100%done.txt`
    /// (where `%do` is not a valid `%XX`) still resolves.
    #[test]
    fn fetch_invalid_escape_is_literal() {
        let root = tmp_root("pct-invalid");
        fs::write(root.join("100%done.txt"), b"PERCENT-LITERAL").unwrap();
        let resolver = FilesystemResolver::new(&root);
        assert_eq!(resolver.fetch("100%done.txt").unwrap(), b"PERCENT-LITERAL");
    }

    /// Issue 384 — percent-decoding composes with the Issue 430 `?`/`#`
    /// stripping: a percent-escaped name carrying a cache-buster query and
    /// a fragment still resolves to the decoded file.
    #[test]
    fn fetch_percent_decode_with_query_and_fragment() {
        let root = tmp_root("pct-query-frag");
        fs::write(root.join("my image.png"), b"COMBO").unwrap();
        let resolver = FilesystemResolver::new(&root);
        assert_eq!(resolver.fetch("my%20image.png?v=2#frag").unwrap(), b"COMBO");
    }
}

/// Issue 384 — `InMemoryResolver` percent-decode + the pure decoder.
#[cfg(test)]
mod percent_decode_tests {
    use super::{percent_decode_path, AssetResolver, FetchError, InMemoryResolver};

    /// `InMemoryResolver` decodes the looked-up URL, so a document that
    /// references `my%20image.png` finds the asset the author registered
    /// under the DECODED name `my image.png`.
    #[test]
    fn in_memory_resolver_decodes_lookup() {
        let mut mem = InMemoryResolver::new();
        mem.add("my image.png", b"IM-BYTES".to_vec());
        assert_eq!(mem.fetch("my%20image.png").unwrap(), b"IM-BYTES");
        // Czech diacritics resolve the same way.
        mem.add("obrázek.png", b"CZ-BYTES".to_vec());
        assert_eq!(mem.fetch("obr%C3%A1zek.png").unwrap(), b"CZ-BYTES");
        // An unregistered decoded name still misses.
        assert!(matches!(
            mem.fetch("absent%20file.png"),
            Err(FetchError::NotFound)
        ));
    }

    /// The pure decoder: valid escapes decode, invalid/truncated ones stay
    /// literal, multi-byte UTF-8 round-trips, and an escape-free string is
    /// returned unchanged (fast path).
    #[test]
    fn percent_decode_path_unit() {
        assert_eq!(percent_decode_path("my%20image.png"), "my image.png");
        assert_eq!(percent_decode_path("obr%C3%A1zek.png"), "obrázek.png");
        // No `%` → identity.
        assert_eq!(percent_decode_path("plain.png"), "plain.png");
        // Truncated escape at end → literal `%`.
        assert_eq!(percent_decode_path("a%2"), "a%2");
        assert_eq!(percent_decode_path("trailing%"), "trailing%");
        // Invalid hex → literal `%`, rest reconsidered.
        assert_eq!(percent_decode_path("100%done.txt"), "100%done.txt");
        assert_eq!(percent_decode_path("%ZZ"), "%ZZ");
        // Double escape decodes exactly one level.
        assert_eq!(percent_decode_path("my%2520image.png"), "my%20image.png");
    }
}

/// Issue 372 — `AssetResolver::resolve` data-URL interception tests.
#[cfg(test)]
mod resolve_data_url_tests {
    use super::{AssetResolver, FetchError, FilesystemResolver, InMemoryResolver};
    use std::fs;

    /// A resolver that refuses everything — models the sandboxed
    /// "no resolver configured" default. `resolve` must still decode
    /// `data:` URLs without ever touching `fetch`.
    struct DenyAll;
    impl AssetResolver for DenyAll {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotPermitted)
        }
    }

    // The 1×1 transparent PNG used across the data-URL pins. Base64 form
    // and the exact decoded bytes are kept side by side so the
    // "data: == file resolver byte-identical" assertion is self-evident.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn png_bytes() -> Vec<u8> {
        // Decode once via the public decoder so the literal stays in one
        // place; the file-resolver pin compares against this.
        super::decode_data_url(&format!("data:image/png;base64,{PNG_B64}"), 1 << 20).unwrap()
    }

    #[test]
    fn resolve_decodes_data_url_without_touching_fetch() {
        // DenyAll::fetch would error; resolve must short-circuit it.
        let r = DenyAll;
        let bytes = r.resolve("data:text/plain;base64,TWFu").unwrap();
        assert_eq!(bytes, b"Man");
    }

    #[test]
    fn resolve_data_png_is_byte_identical_to_file_resolver() {
        // The load-bearing determinism pin: a `data:` PNG must resolve to
        // the *same bytes* the filesystem resolver hands back for the
        // identical file. Downstream image embedding is a pure function
        // of these bytes, so the emitted PDF is byte-identical too.
        let expected = png_bytes();

        // File resolver path.
        let mut root = std::env::temp_dir();
        root.push(format!("otisk-data-url-pin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("dot.png"), &expected).unwrap();
        let fs_resolver = FilesystemResolver::new(&root);
        let via_file = fs_resolver.resolve("dot.png").unwrap();

        // Data-URL path (through a resolver that cannot fetch anything).
        let via_data = DenyAll
            .resolve(&format!("data:image/png;base64,{PNG_B64}"))
            .unwrap();

        assert_eq!(
            via_file, via_data,
            "data: PNG must match file-resolver bytes"
        );
        assert_eq!(via_data, expected);
    }

    #[test]
    fn resolve_data_url_over_cap_is_data_url_error() {
        // Force the cap low by going through `decode_data_url` directly
        // (the trait method uses the 64 MiB default). The trait surface
        // routes the same error type.
        let err = super::decode_data_url("data:;base64,TWFu", 2).unwrap_err();
        assert!(matches!(err, super::DataUrlError::TooLarge { cap: 2, .. }));
    }

    #[test]
    fn resolve_malformed_data_url_surfaces_fetch_error() {
        let err = DenyAll
            .resolve("data:image/png;base64,**bad**")
            .unwrap_err();
        assert!(matches!(err, FetchError::DataUrl(_)));
    }

    #[test]
    fn resolve_passes_non_data_urls_through_to_fetch() {
        // Non-`data:` URLs must reach the wrapped resolver unchanged.
        let mut mem = InMemoryResolver::new();
        mem.add("logo.png", b"PNGBYTES".to_vec());
        assert_eq!(mem.resolve("logo.png").unwrap(), b"PNGBYTES");
        assert!(matches!(
            mem.resolve("missing.png"),
            Err(FetchError::NotFound)
        ));
    }
}
