//! HTTP(S) asset resolver middleware ([`HttpResolver`]).
//!
//! Per `SPECIFICATION.md` §3.7 the engine itself never reaches the network;
//! `HttpResolver` is an opt-in user-supplied resolver that does. It wraps an
//! inner [`AssetResolver`] and only takes over URLs whose scheme is
//! `http://` or `https://` — everything else falls through to the inner
//! resolver so callers can chain HTTP on top of e.g. [`crate::FilesystemResolver`]
//! or [`crate::InMemoryResolver`].
//!
//! ## Why no cache
//!
//! Caching is an explicit non-goal here — wrap the resolver in
//! [`crate::AssetCache`] (or let the engine do it via
//! [`crate::EngineBuilder::with_asset_cache`]) if you need it. Each
//! [`HttpResolver::fetch`] otherwise hits the network. Keeping the HTTP
//! middleware tiny means the cache, fetch and dispatch policies stay
//! orthogonal and individually testable.
//!
//! ## Why `ureq`
//!
//! `ureq` is a synchronous, pure-Rust HTTP client. Sync matches the
//! [`AssetResolver::fetch`] signature (the engine calls resolvers from the
//! render thread; spec §3.7 names "block_on or equivalent" as the contract
//! for any I/O implementation), and pure Rust matches the rest of the
//! engine's "no FFI" posture. We deliberately do **not** pull `tokio` /
//! `reqwest` — they would force the whole resolver stack into an async
//! world the engine has no use for.
//!
//! ## User-Agent
//!
//! Google Fonts in particular varies the served font format by `User-Agent`:
//! modern browser UAs get WOFF2, IE11-on-Win7 gets WOFF, and `wget`/`curl`
//! UAs get TTF. All three are usable now — the loader reads TTF/OTF
//! natively (rustybuzz + ttf-parser) and reconstructs WOFF 1.0 (GH #29)
//! and WOFF 2.0 (GH #62) — so this is no longer a correctness
//! constraint. The `wget`-style UA stays the default anyway: changing
//! it would change the bytes an existing caller's fetch returns, and
//! therefore the font program in their artifact, for no gain. Callers
//! who need a different UA construct the resolver with
//! [`HttpResolver::with_user_agent`].
//!
//! ## Error mapping
//!
//! * Network failure / non-2xx response → [`FetchError::IoError`] with
//!   the HTTP status or `ureq` error string.
//! * Inner resolver refused **and** the URL is not http/https →
//!   [`FetchError::NotPermitted`] (the inner resolver's own error is
//!   preserved when it returned something other than `NotPermitted`).

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use super::{AssetResolver, FetchError};

/// User-Agent string used by [`HttpResolver::new`] when no override is
/// configured. Picked so `fonts.googleapis.com` returns a TTF payload the
/// engine can parse directly — see the module docs.
pub const DEFAULT_USER_AGENT: &str = "Wget/1.21";

/// Maximum HTTP response body size accepted by [`HttpResolver`]: 32 MiB.
///
/// Responses larger than this fail with [`FetchError::IoError`] naming the
/// URL and the cap — they are never silently truncated to a prefix. The
/// engine's `ResourceLimits` is the outer bound; failing here gives a more
/// specific error message than a downstream decode failure would.
const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Resolver middleware that fetches `http://` and `https://` URLs over
/// the network and delegates everything else to an inner resolver.
///
/// `HttpResolver` itself implements [`AssetResolver`] so it slots into
/// [`crate::EngineBuilder::with_asset_resolver`] like any other resolver.
/// Construct with [`HttpResolver::new`] (default User-Agent) or
/// [`HttpResolver::with_user_agent`] for a custom UA.
///
/// ## Chaining
///
/// Typical setup wraps a [`crate::FilesystemResolver`] so designer-supplied
/// local fonts still work while remote stylesheets (Google Fonts, CDN
/// imports) succeed:
///
/// ```no_run
/// use otisk_asset::http::HttpResolver;
/// use otisk_asset::FilesystemResolver;
///
/// // Wrap a filesystem resolver so local assets resolve while remote
/// // stylesheets / fonts are fetched over HTTP. The engine takes this as
/// // `Box<dyn AssetResolver>` via `Engine::builder().with_asset_resolver`.
/// let local = FilesystemResolver::new("./assets");
/// let resolver = HttpResolver::new(Box::new(local));
/// # let _: HttpResolver = resolver;
/// ```
///
/// ## Determinism
///
/// HTTP fetches are inherently non-deterministic — a remote endpoint can
/// change its response between renders. Callers that need byte-identical
/// PDF output across runs should either pre-fetch the bytes into an
/// [`crate::InMemoryResolver`] before invoking the engine (§3.7 last
/// bullet) or compose `HttpResolver` with [`crate::AssetCache`] **and**
/// freeze the cache by serialising it between runs.
pub struct HttpResolver {
    inner: Box<dyn AssetResolver>,
    user_agent: String,
    /// SSRF posture. `false` (the default) rejects any URL that resolves
    /// to a non-globally-routable address — loopback, RFC-1918 private,
    /// link-local (incl. the `169.254.169.254` cloud-metadata endpoint),
    /// CGNAT, unique-local IPv6, etc. Set to `true` via
    /// [`HttpResolver::allow_private_networks`] only when the caller
    /// deliberately fetches from an internal host. See that method.
    allow_private_networks: bool,
}

impl HttpResolver {
    /// Wrap `inner` so that `http://` and `https://` URLs are fetched
    /// over the network with the default [`DEFAULT_USER_AGENT`] and all
    /// other URLs are delegated to `inner`.
    #[must_use]
    pub fn new(inner: Box<dyn AssetResolver>) -> Self {
        Self {
            inner,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            allow_private_networks: false,
        }
    }

    /// Like [`HttpResolver::new`] but with a caller-supplied User-Agent.
    ///
    /// Use this when the default Wget-style UA
    /// ([`DEFAULT_USER_AGENT`], `"Wget/1.21"` — which makes
    /// `fonts.googleapis.com` answer with TTF rather than WOFF2; either
    /// is usable since GH #62, and the default is kept for byte
    /// stability rather than out of necessity) is not what the target
    /// host expects — for example, an internal CDN that requires a
    /// contact address in the UA string for abuse reporting.
    #[must_use]
    pub fn with_user_agent(inner: Box<dyn AssetResolver>, user_agent: impl Into<String>) -> Self {
        Self {
            inner,
            user_agent: user_agent.into(),
            allow_private_networks: false,
        }
    }

    /// Opt out of the SSRF guard, allowing fetches whose host resolves to
    /// a private / loopback / link-local address.
    ///
    /// **Only enable this if you fully trust the input URLs.** By default
    /// `HttpResolver` refuses to connect to non-globally-routable
    /// addresses, because the URLs it fetches come from untrusted HTML /
    /// CSS (`<img src>`, `@import`, `url(...)`, `@font-face src`). Without
    /// the guard, attacker-controlled markup could make the renderer
    /// fetch `http://169.254.169.254/...` (cloud-metadata credentials),
    /// `http://127.0.0.1/...` or RFC-1918 hosts — a classic server-side
    /// request forgery. Enable this only for a closed, trusted pipeline
    /// (e.g. an internal CDN on a private network) where that markup is
    /// not attacker-controlled.
    #[must_use]
    pub fn allow_private_networks(mut self, allow: bool) -> Self {
        self.allow_private_networks = allow;
        self
    }

    /// Borrow the User-Agent string this resolver sends with every
    /// HTTP request. Exposed mostly for tests and diagnostics.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// True if `url` should be handled by the HTTP layer instead of the
    /// inner resolver. The check is a case-insensitive prefix match so
    /// `HTTP://`, `HttpS://`, etc. all hit the network path.
    fn is_http_url(url: &str) -> bool {
        // Compare raw bytes rather than slicing the `&str`: `url.get(..8)`
        // returns `None` whenever byte 8 falls inside a multi-byte UTF-8
        // char (e.g. an IDN host starting right after `http://`), which
        // would silently misroute the URL to the inner resolver.
        let bytes = url.as_bytes();
        let prefix_matches = |prefix: &[u8]| {
            bytes
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        };
        prefix_matches(b"http://") || prefix_matches(b"https://")
    }

    /// Perform the actual GET. Split out so the dispatch logic in
    /// [`AssetResolver::fetch`] stays small and testable.
    fn fetch_http(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        // SSRF defence (unless the caller opted out):
        //
        // * A custom resolver filters DNS results down to globally-routable
        //   addresses and hands ureq *only* those. ureq connects to exactly
        //   what the resolver returns, so this also closes the DNS-rebinding
        //   hole — there is no separate "check then connect" window where the
        //   name could re-resolve to an internal IP.
        // * `redirects(0)` stops a permitted public host from 3xx-ing the
        //   fetch onward to an internal one; the 3xx is surfaced as a non-2xx
        //   error below instead of being followed.
        let allow_private = self.allow_private_networks;
        let agent = ureq::AgentBuilder::new()
            .user_agent(&self.user_agent)
            .redirects(0)
            .resolver(move |netloc: &str| -> io::Result<Vec<SocketAddr>> {
                let addrs: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
                if allow_private {
                    return Ok(addrs);
                }
                let safe: Vec<SocketAddr> = addrs
                    .into_iter()
                    .filter(|a| is_global_unicast(a.ip()))
                    .collect();
                if safe.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "refusing to connect to a non-global address (SSRF guard); \
                         call HttpResolver::allow_private_networks(true) to override",
                    ));
                }
                Ok(safe)
            })
            .build();
        let response = agent
            .get(url)
            .call()
            .map_err(|err| FetchError::IoError(format!("HTTP fetch failed: {err}")))?;
        let status = response.status();
        if !(200..300).contains(&status) {
            return Err(FetchError::IoError(format!(
                "HTTP {status} for {url}",
                status = status,
                url = url,
            )));
        }
        read_body_capped(response.into_reader(), url, MAX_HTTP_BODY_BYTES)
    }
}

/// Read `reader` to the end, enforcing `cap` on the body length.
///
/// Reads `cap + 1` bytes at most (the probe byte detects an over-cap body
/// without buffering it whole, so a runaway endpoint can't OOM us) and
/// returns [`FetchError::IoError`] naming `url` and the cap when the body
/// exceeds it. Bodies of exactly `cap` bytes succeed whole — there is no
/// silent truncation to a prefix. Split out of [`HttpResolver::fetch_http`]
/// so the cap logic is unit-testable without a network.
fn read_body_capped(reader: impl Read, url: &str, cap: usize) -> Result<Vec<u8>, FetchError> {
    let mut bytes = Vec::new();
    reader
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| FetchError::IoError(format!("HTTP read failed: {err}")))?;
    if bytes.len() > cap {
        return Err(FetchError::IoError(format!(
            "HTTP response body for {url} exceeds the {cap}-byte limit"
        )));
    }
    Ok(bytes)
}

/// `true` iff `ip` is a globally-routable unicast address that is safe to
/// fetch from. Everything else — loopback, private, link-local (incl. the
/// `169.254.169.254` cloud-metadata address), CGNAT, unspecified,
/// multicast, documentation/benchmarking/reserved ranges, and IPv6
/// unique-local — is rejected. IPv4-mapped/compatible IPv6 addresses are
/// unwrapped and re-checked as IPv4 so `::ffff:127.0.0.1` cannot slip past.
///
/// This is a hand-rolled equivalent of `IpAddr::is_global` because that
/// method is still unstable; the ranges below follow the same IANA
/// special-purpose registries it draws on.
fn is_global_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_unicast_v4(v4),
        IpAddr::V6(v6) => {
            // Unwrap any embedded IPv4 (mapped `::ffff:a.b.c.d` or the
            // deprecated compat form) and re-judge as IPv4.
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_global_unicast_v4(v4);
            }
            is_global_unicast_v6(v6)
        }
    }
}

fn is_global_unicast_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    if v4.is_loopback()          // 127.0.0.0/8
        || v4.is_private()       // 10/8, 172.16/12, 192.168/16
        || v4.is_link_local()    // 169.254.0.0/16 (incl. metadata 169.254.169.254)
        || v4.is_broadcast()     // 255.255.255.255
        || v4.is_documentation() // 192.0.2/24, 198.51.100/24, 203.0.113/24
        || v4.is_unspecified()   // 0.0.0.0
        || v4.is_multicast()
    // 224.0.0.0/4
    {
        return false;
    }
    // Ranges with no stable std predicate (still unstable as of MSRV 1.75):
    let shared = a == 100 && (64..=127).contains(&b); // 100.64.0.0/10 CGNAT
    let benchmarking = a == 198 && (b == 18 || b == 19); // 198.18.0.0/15
    let ietf_protocol = a == 192 && b == 0 && v4.octets()[2] == 0; // 192.0.0.0/24
    let reserved = a >= 240; // 240.0.0.0/4 (excl. broadcast, already handled)
    let this_network = a == 0; // 0.0.0.0/8
    !(shared || benchmarking || ietf_protocol || reserved || this_network)
}

fn is_global_unicast_v6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return false;
    }
    let first = v6.segments()[0];
    let unique_local = (first & 0xfe00) == 0xfc00; // fc00::/7
    let link_local = (first & 0xffc0) == 0xfe80; // fe80::/10
    let documentation = first == 0x2001 && v6.segments()[1] == 0x0db8; // 2001:db8::/32
    !(unique_local || link_local || documentation)
}

impl AssetResolver for HttpResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if Self::is_http_url(url) {
            return self.fetch_http(url);
        }
        // Non-http/https: delegate. If the inner resolver refuses with
        // `NotPermitted` we keep that variant — the URL scheme wasn't one
        // we (HTTP) handle either, so the combined verdict is still
        // "not permitted". Other inner errors flow through unchanged.
        self.inner.fetch(url)
    }
}

#[cfg(test)]
mod tests {
    use super::{HttpResolver, DEFAULT_USER_AGENT};
    use crate::{AssetResolver, FetchError, InMemoryResolver};

    #[test]
    fn non_http_url_falls_through_to_inner() {
        let mut inner = InMemoryResolver::new();
        inner.add("font.ttf", b"OTTO-bytes".to_vec());
        let resolver = HttpResolver::new(Box::new(inner));
        let bytes = resolver.fetch("font.ttf").unwrap();
        assert_eq!(bytes, b"OTTO-bytes");
    }

    #[test]
    fn non_http_url_missing_in_inner_returns_not_found() {
        let resolver = HttpResolver::new(Box::new(InMemoryResolver::new()));
        let err = resolver.fetch("missing.ttf").unwrap_err();
        assert!(matches!(err, FetchError::NotFound));
    }

    #[test]
    fn default_user_agent_is_set() {
        let resolver = HttpResolver::new(Box::new(InMemoryResolver::new()));
        assert_eq!(resolver.user_agent(), DEFAULT_USER_AGENT);
    }

    #[test]
    fn custom_user_agent_round_trips() {
        let resolver =
            HttpResolver::with_user_agent(Box::new(InMemoryResolver::new()), "otisk-test/1.0");
        assert_eq!(resolver.user_agent(), "otisk-test/1.0");
    }

    #[test]
    fn ssrf_guard_rejects_non_global_addresses() {
        use super::is_global_unicast;
        use std::net::IpAddr;

        // Must be rejected (SSRF targets).
        for s in [
            "127.0.0.1",              // loopback
            "169.254.169.254",        // cloud metadata (link-local)
            "10.0.0.1",               // RFC-1918
            "172.16.0.1",             // RFC-1918
            "192.168.1.1",            // RFC-1918
            "100.64.0.1",             // CGNAT
            "0.0.0.0",                // unspecified / this-network
            "198.18.0.1",             // benchmarking
            "192.0.0.1",              // IETF protocol assignments
            "240.0.0.1",              // reserved
            "::1",                    // IPv6 loopback
            "fe80::1",                // IPv6 link-local
            "fc00::1",                // IPv6 unique-local
            "::ffff:127.0.0.1",       // IPv4-mapped loopback
            "::ffff:169.254.169.254", // IPv4-mapped metadata
        ] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_global_unicast(ip), "expected {s} to be rejected");
        }

        // Must be allowed (ordinary public hosts).
        for s in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_global_unicast(ip), "expected {s} to be allowed");
        }
    }

    #[test]
    fn allow_private_networks_defaults_off_and_round_trips() {
        let r = HttpResolver::new(Box::new(InMemoryResolver::new()));
        assert!(!r.allow_private_networks);
        let r = r.allow_private_networks(true);
        assert!(r.allow_private_networks);
    }

    /// Issue 384 — an `http://` URL carrying a percent-escape (`%20`) must
    /// stay on the HTTP path and be sent RAW; it must NOT be percent-
    /// decoded (raw URL on the wire is correct — the origin server owns the
    /// decode) and must NOT fall through to the inner (filesystem/in-memory)
    /// resolver, whose Issue-384 decoding applies only to local paths.
    ///
    /// We prove routing without a network: the inner resolver registers the
    /// DECODED spelling and refuses everything else. A `%20`-bearing
    /// `http://` URL is taken by the HTTP layer (which then fails to connect
    /// to a loopback host under the SSRF guard) — it never reaches the
    /// inner resolver, so the inner hit count stays at the control value.
    #[test]
    fn http_url_with_percent_escape_routes_to_http_not_inner() {
        // Sanity: this URL is classified as HTTP, so `fetch` calls
        // `fetch_http` (raw URL) rather than `inner.fetch` (which decodes).
        assert!(HttpResolver::is_http_url(
            "http://example.invalid/a%20b.png"
        ));

        // If it had wrongly fallen through to the inner resolver, the
        // *decoded* key `a b.png` would have matched and returned bytes.
        // Instead the HTTP layer owns it and errors out (no network / SSRF),
        // so we get an IoError, never the inner bytes.
        let mut inner = InMemoryResolver::new();
        inner.add("a b.png", b"INNER-SHOULD-NOT-BE-HIT".to_vec());
        let resolver = HttpResolver::new(Box::new(inner));
        let err = resolver
            .fetch("http://127.0.0.1/a%20b.png")
            .expect_err("http URL must hit the network path and fail, not the inner resolver");
        assert!(
            matches!(err, FetchError::IoError(_)),
            "expected an HTTP-layer IoError (raw URL on the wire), got {err:?}"
        );
    }

    #[test]
    fn is_http_url_matches_case_insensitively() {
        assert!(HttpResolver::is_http_url("http://example.com"));
        assert!(HttpResolver::is_http_url("https://example.com"));
        assert!(HttpResolver::is_http_url("HTTP://example.com"));
        assert!(HttpResolver::is_http_url("HTTPS://example.com"));
        assert!(HttpResolver::is_http_url("HttpS://example.com"));
        assert!(!HttpResolver::is_http_url("file:///etc/passwd"));
        assert!(!HttpResolver::is_http_url("font.ttf"));
        assert!(!HttpResolver::is_http_url(""));
        assert!(!HttpResolver::is_http_url("ftp://example.com"));
        assert!(!HttpResolver::is_http_url("httpx://example.com"));
    }

    #[test]
    fn is_http_url_handles_idn_hosts_with_multibyte_chars_at_byte_8() {
        // `č` is 2 bytes in UTF-8; for `http://č…` byte 8 falls inside it,
        // so the old `url.get(..8)` slice returned `None` and the URL was
        // misrouted to the inner resolver.
        assert!(HttpResolver::is_http_url("http://č.example/x"));
        assert!(HttpResolver::is_http_url("https://č.example/x"));
        // Multi-byte char right after `https://` (byte 8 is the boundary,
        // byte 9+ is inside the char) — must also route to HTTP.
        assert!(HttpResolver::is_http_url("https://ž.example/x"));
        // Non-HTTP scheme with multi-byte bytes early on stays false.
        assert!(!HttpResolver::is_http_url("ftp://čž.example/x"));
    }

    #[test]
    fn read_body_capped_returns_full_body_at_exactly_the_cap() {
        let cap = 64;
        let body = vec![0xAB_u8; cap];
        let bytes = super::read_body_capped(&body[..], "http://example.com/at-cap", cap)
            .expect("body of exactly cap bytes must succeed whole");
        assert_eq!(bytes, body);
    }

    #[test]
    fn read_body_capped_errors_loudly_one_byte_over_the_cap() {
        let cap = 64;
        let body = vec![0xCD_u8; cap + 1];
        let err = super::read_body_capped(&body[..], "http://example.com/over-cap", cap)
            .expect_err("over-cap body must fail, not silently truncate");
        let FetchError::IoError(msg) = &err else {
            panic!("expected FetchError::IoError, got {err:?}");
        };
        assert!(msg.contains("http://example.com/over-cap"), "msg: {msg}");
        assert!(msg.contains("64-byte limit"), "msg: {msg}");
    }

    #[test]
    fn read_body_capped_propagates_reader_errors() {
        struct FailingReader;
        impl std::io::Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("connection reset"))
            }
        }
        let err = super::read_body_capped(FailingReader, "http://example.com/x", 64)
            .expect_err("reader error must propagate");
        let FetchError::IoError(msg) = &err else {
            panic!("expected FetchError::IoError, got {err:?}");
        };
        assert!(msg.contains("HTTP read failed"), "msg: {msg}");
    }

    /// Network-dependent: hits a stable Google Fonts CSS endpoint. Ignored
    /// by default so CI / offline runs are not flaky; run with
    /// `cargo test -p otisk --features http -- --ignored` to exercise.
    #[test]
    #[ignore]
    fn fetches_ubuntu_condensed_css_from_google_fonts() {
        let resolver = HttpResolver::new(Box::new(InMemoryResolver::new()));
        let bytes = resolver
            .fetch("https://fonts.googleapis.com/css2?family=Ubuntu+Condensed")
            .expect("Google Fonts fetch succeeded");
        // Sanity: response is non-empty UTF-8 CSS that mentions the family.
        let text = std::str::from_utf8(&bytes).expect("response is UTF-8");
        assert!(
            text.contains("Ubuntu Condensed") || text.contains("font-family"),
            "unexpected response body: {text:.200}",
        );
    }
}
