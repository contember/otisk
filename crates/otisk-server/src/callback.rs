//! Async-job completion **webhook** delivery (Issue 443) — and the egress
//! policy that contains it.
//!
//! Before this module the server made **no outbound HTTP requests at all**.
//! `callback_url` opens the first egress path, which is an SSRF surface: a
//! caller who can name a URL can otherwise make the server reach into its own
//! network (`10.0.0.0/8`), its own loopback (admin ports), or a cloud metadata
//! endpoint (`169.254.169.254`) and — because delivery is server-initiated —
//! do it with the server's own network identity. Everything here exists to
//! make that impossible unless an operator explicitly opted in.
//!
//! ## The policy, in one paragraph
//!
//! `OTISK_CALLBACK_ALLOW` is a comma-separated allow-list. **Unset or empty ⇒
//! the feature is off**: [`CallbackPolicy::from_config`] returns `None`,
//! [`AppState`](crate::AppState) holds no [`CallbackDelivery`], a submit
//! carrying `callback_url` is rejected with `400`, and not one line of the
//! HTTP-client code below is reachable. That is the deny-by-default posture —
//! an existing deployment that never sets the variable behaves byte-for-byte
//! like Issue 437.
//!
//! ## Two gates, because a host-name allow-list is not SSRF protection
//!
//! A name-only allow-list is trivially defeated: the attacker controls DNS for
//! `evil.example.com` and points it at `169.254.169.254`. So every callback URL
//! passes **two** independent gates:
//!
//! 1. **Name gate** — the URL's host, exactly as written, must match a *name*
//!    entry (`hooks.example.com`, or `.example.com` for a domain + its
//!    subdomains); an IP-literal host must match an *IP/CIDR* entry. A host
//!    nobody named is refused even if it resolves somewhere harmless.
//! 2. **Address gate** — the target is **resolved**, and *every* address it
//!    resolves to must be either globally routable **or** explicitly covered by
//!    a CIDR entry. The blocked set is loopback, link-local (incl. the metadata
//!    endpoint), RFC-1918, CGNAT, unique-local, `0.0.0.0/8`, multicast and
//!    reserved — see [`BLOCKED_NETS`].
//!
//! A CIDR entry can deliberately re-open a blocked range (`127.0.0.1/32` for a
//! test deployment or a sidecar receiver) — but only when it is **at least as
//! specific** as the blocked range it overrides, so a lazy `0.0.0.0/0` can
//! never hand back loopback or the metadata endpoint. It only means "any public
//! IP literal".
//!
//! ## TOCTOU / DNS rebinding: the connection is pinned to the validated address
//!
//! Validating a resolved address and then handing the *host name* to a
//! connect() call re-opens the entire hole: the second lookup can return a
//! different (internal) address. This module never does that. Validation keeps
//! the [`SocketAddr`] it approved, delivery calls
//! [`TcpStream::connect`](tokio::net::TcpStream::connect) on **that address**,
//! and the original `host:port` is carried separately as the `Host` header so
//! virtual-hosted receivers still work. There is exactly one DNS lookup per
//! callback, at submit time, and its result is what the socket connects to —
//! so there is no window between check and use. The pinned address is
//! re-checked against the policy immediately before connect as defence in depth
//! (the policy cannot change at runtime, but a future reload must not silently
//! bypass the check).
//!
//! The cost of pinning is that a job which sits queued for a long time
//! connects to the address that was current at submit time, not at delivery
//! time. For a webhook receiver — a stable, operator-named endpoint — that is
//! the right trade: a stale address costs one failed best-effort delivery,
//! whereas re-resolving would cost the SSRF guarantee.
//!
//! ## Delivery is best-effort and is never allowed to wedge a worker
//!
//! The terminal state and the result are stored **first**; the notification is
//! then handed to a detached [`tokio::spawn`] task, so the worker returns to
//! its queue immediately. A callback host that is dead, slow, or 5xx-ing can
//! therefore never delay a render, and never affects `GET …/result`, which
//! keeps serving the bytes exactly as in the polling-only baseline. Concurrent
//! deliveries are capped by `OTISK_CALLBACK_MAX_INFLIGHT` so a wedged receiver
//! cannot accumulate sockets.
//!
//! ## Scheme support
//!
//! `http://` only. See [`parse_url`] for why `https://` is refused *loudly* at
//! submit rather than silently downgraded.
//!
//! ## One policy, not several
//!
//! [`CallbackPolicy`] is the single source of truth for where this server may
//! send an outbound request. Anything that later wants to narrow egress —
//! CORS (460), or a gateway handing down per-caller rules — intersects with it
//! in [`CallbackPolicy::validate`] rather than introducing a second policy:
//! the two gates, the blocked set, the specificity rule and the address
//! pinning stay exactly as they are.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

use crate::config::Config;

/// Address ranges that are **never** a valid callback target unless a CIDR
/// entry explicitly and specifically re-allows them.
///
/// This is the list the SSRF requirement enumerates, plus the neighbouring
/// ranges that are equally never a webhook receiver. Each entry is parsed once
/// at [`CallbackPolicy`] construction; the literals are covered by
/// [`blocked_nets_parse`](tests::blocked_nets_parse).
const BLOCKED_NETS: &[&str] = &[
    // --- IPv4 -------------------------------------------------------------
    "0.0.0.0/8",      // "this network" / the unspecified address
    "10.0.0.0/8",     // RFC 1918 private
    "100.64.0.0/10",  // RFC 6598 carrier-grade NAT
    "127.0.0.0/8",    // loopback — the server's own admin ports
    "169.254.0.0/16", // link-local — CONTAINS the cloud metadata endpoint 169.254.169.254
    "172.16.0.0/12",  // RFC 1918 private
    "192.168.0.0/16", // RFC 1918 private
    "224.0.0.0/4",    // multicast
    "240.0.0.0/4",    // reserved, incl. the 255.255.255.255 broadcast address
    // --- IPv6 -------------------------------------------------------------
    "::/8",           // unspecified (::), loopback (::1), v4-compatible/v4-mapped space
    "64:ff9b::/96",   // NAT64 — an IPv4 destination wearing an IPv6 address
    "64:ff9b:1::/48", // local-use NAT64
    "100::/64",       // discard-only
    "fc00::/7",       // unique-local (the IPv6 RFC-1918)
    "fe80::/10",      // link-local
    "ff00::/8",       // multicast
];

/// Default per-attempt wall-clock budget for one callback POST.
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Default total attempts (1 initial + 2 retries). Small and bounded: a
/// webhook is a notification, not a durable queue.
pub(crate) const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// Hard ceiling on `OTISK_CALLBACK_MAX_ATTEMPTS` — retries are best-effort, and
/// an operator typo must not turn one dead receiver into a retry storm.
const MAX_ATTEMPTS_CEILING: u32 = 5;
/// Default base backoff; attempt *n* waits `backoff * 2^(n-1)`.
pub(crate) const DEFAULT_BACKOFF_MS: u64 = 200;
/// Default cap on concurrently in-flight callback deliveries.
pub(crate) const DEFAULT_MAX_INFLIGHT: usize = 8;
/// Default cap on how many response-body bytes a callback host may make the
/// worker read. A webhook's reply is an ack; nobody needs 64 KiB of it, and a
/// malicious host must not be able to stream gigabytes into this process.
pub(crate) const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Upper bound on an accepted `callback_url` string.
const MAX_URL_LEN: usize = 2048;

// ---------------------------------------------------------------------------
// CIDR
// ---------------------------------------------------------------------------

/// An address block: a base address plus a prefix length. Hand-rolled (rather
/// than a `cidr`/`ipnet` dependency) because the whole of it is the 60 lines
/// below, and a security-critical containment check is worth keeping auditable
/// in-tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cidr {
    base: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Parse `addr` or `addr/prefix`. A bare address is a host route (`/32`,
    /// `/128`). The base is masked to the prefix, so `10.1.2.3/8` and
    /// `10.0.0.0/8` are the same block rather than a silent mismatch.
    fn parse(raw: &str) -> Result<Self, String> {
        let (addr_part, prefix_part) = match raw.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (raw, None),
        };
        let addr: IpAddr = addr_part
            .parse()
            .map_err(|_| format!("{addr_part:?} is not an IP address"))?;
        let width = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix_part {
            None => width,
            Some(p) => {
                let n: u8 = p
                    .parse()
                    .map_err(|_| format!("{p:?} is not a CIDR prefix length"))?;
                if n > width {
                    return Err(format!("prefix /{n} exceeds the /{width} address width"));
                }
                n
            }
        };
        Ok(Self {
            base: mask(addr, prefix),
            prefix,
        })
    }

    /// Does this block contain `ip`? Mismatched families never match.
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.base, ip) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                mask(ip, self.prefix) == self.base
            }
            _ => false,
        }
    }
}

/// Zero every bit of `ip` below the top `prefix` bits.
fn mask(ip: IpAddr, prefix: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let bits = u32::from_be_bytes(v4.octets());
            let m = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            IpAddr::V4(std::net::Ipv4Addr::from((bits & m).to_be_bytes()))
        }
        IpAddr::V6(v6) => {
            let bits = u128::from_be_bytes(v6.octets());
            let m = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            IpAddr::V6(std::net::Ipv6Addr::from((bits & m).to_be_bytes()))
        }
    }
}

/// Collapse an IPv4-mapped IPv6 address (`::ffff:169.254.169.254`) to its IPv4
/// form before any policy check. Without this, the v4 blocked ranges could be
/// bypassed simply by writing the target in IPv6 notation.
fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => ip,
        },
        IpAddr::V4(_) => ip,
    }
}

// ---------------------------------------------------------------------------
// Allow-list
// ---------------------------------------------------------------------------

/// One parsed `OTISK_CALLBACK_ALLOW` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AllowEntry {
    /// An exact host name (stored lowercase): `hooks.example.com`.
    Host(String),
    /// A leading-dot entry `.example.com`, stored without the dot: matches
    /// `example.com` and any subdomain of it.
    DomainSuffix(String),
    /// An IP literal or CIDR block: `192.0.2.10`, `10.0.0.0/8`, `127.0.0.1/32`.
    Net(Cidr),
}

impl AllowEntry {
    /// Classify one raw entry. Anything containing `/` or parsing as an IP is a
    /// net; a leading `.` is a domain suffix; everything else is an exact host.
    fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("empty entry".to_owned());
        }
        if raw.contains('/') || raw.parse::<IpAddr>().is_ok() {
            return Cidr::parse(raw).map(AllowEntry::Net);
        }
        let lower = raw.to_ascii_lowercase();
        if let Some(suffix) = lower.strip_prefix('.') {
            if suffix.is_empty() {
                return Err("\".\" is not a domain suffix".to_owned());
            }
            validate_host_name(suffix)?;
            return Ok(AllowEntry::DomainSuffix(suffix.to_owned()));
        }
        validate_host_name(&lower)?;
        Ok(AllowEntry::Host(lower))
    }
}

/// Reject anything that is not a plausible DNS name before it can reach the
/// resolver: no whitespace, no control characters, no `@`/`:`/`%`, sane label
/// and total lengths.
fn validate_host_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 253 {
        return Err(format!("{name:?} is not a valid host name (length)"));
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err(format!("{name:?} has an empty DNS label"));
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("{name:?} has an invalid DNS label {label:?}"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!(
                "{name:?} contains a character that is not valid in a host name"
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// URL parsing
// ---------------------------------------------------------------------------

/// The host of a callback URL, as written.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HostSpec {
    /// A DNS name (lowercased) — needs resolution before the address gate.
    Name(String),
    /// An IP literal — no resolution needed; the address gate sees it directly.
    Ip(IpAddr),
}

/// A parsed `http://host[:port]/path?query` callback URL.
#[derive(Clone, Debug)]
struct ParsedUrl {
    host: HostSpec,
    port: u16,
    /// `host` or `host:port`, exactly as written — the `Host` header value.
    authority: String,
    /// Origin-form request target; always starts with `/`.
    path_and_query: String,
}

/// Parse and sanity-check a callback URL.
///
/// Deliberately hand-rolled rather than pulling a URL crate: the accepted
/// grammar here is intentionally *narrower* than RFC 3986, and narrowing is the
/// point. In particular **userinfo is rejected outright** — `http://good.example
/// .com@169.254.169.254/` is a real-world SSRF filter bypass that only works
/// against parsers which accept userinfo, and the cheapest defence is not to
/// accept it at all.
///
/// `https://` is refused with its own message rather than downgraded: this
/// build links no TLS stack (see the crate's dependency posture — the client is
/// built on the `hyper` already in the tree, and adding rustls + a certificate
/// store to the default build for a "could"-priority notification was judged the
/// wrong trade). A silent downgrade to cleartext would be far worse than a loud
/// `400`, so the caller is told exactly what happened.
fn parse_url(raw: &str) -> Result<ParsedUrl, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("callback_url is empty".to_owned());
    }
    if raw.len() > MAX_URL_LEN {
        return Err(format!("callback_url exceeds {MAX_URL_LEN} characters"));
    }
    if !raw.is_ascii() || raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(
            "callback_url must be printable ASCII with no whitespace or control characters"
                .to_owned(),
        );
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err(
            "https callback URLs are not supported by this build (no TLS stack is linked in); \
             use an http:// receiver reachable from the server"
                .to_owned(),
        );
    }
    let Some(rest) = lower
        .starts_with("http://")
        .then(|| &raw["http://".len()..])
    else {
        return Err("callback_url must be an absolute http:// URL".to_owned());
    };

    // Split authority from the rest at the first `/`, `?` or `#`.
    let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority_raw, tail) = rest.split_at(cut);
    if authority_raw.is_empty() {
        return Err("callback_url has no host".to_owned());
    }
    if authority_raw.contains('@') {
        // See the doc comment: userinfo is a classic allow-list bypass.
        return Err("callback_url must not contain userinfo (\"@\")".to_owned());
    }

    // Drop the fragment; it is never sent on the wire anyway.
    let tail = tail.split('#').next().unwrap_or("");
    let path_and_query = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };

    // host / port. A bracketed literal is IPv6; otherwise a single `:` splits
    // an all-digit port (a second `:` means an unbracketed IPv6 literal, which
    // is ambiguous and refused).
    let (host_str, port) = if let Some(after) = authority_raw.strip_prefix('[') {
        let Some(close) = after.find(']') else {
            return Err("callback_url has an unterminated [IPv6] host".to_owned());
        };
        let (h, remainder) = after.split_at(close);
        let remainder = &remainder[1..]; // skip ']'
        let port = parse_port(remainder)?;
        (h.to_owned(), port)
    } else {
        match authority_raw.split_once(':') {
            Some((h, p)) => {
                if p.contains(':') {
                    return Err(
                        "callback_url has an unbracketed IPv6 host; write it as http://[::1]:port/"
                            .to_owned(),
                    );
                }
                (h.to_owned(), parse_port(&format!(":{p}"))?)
            }
            None => (authority_raw.to_owned(), 80),
        }
    };

    if host_str.is_empty() {
        return Err("callback_url has no host".to_owned());
    }
    let host = match host_str.parse::<IpAddr>() {
        Ok(ip) => HostSpec::Ip(normalize(ip)),
        Err(_) => {
            let lower_host = host_str.to_ascii_lowercase();
            validate_host_name(&lower_host)
                .map_err(|e| format!("callback_url host is invalid: {e}"))?;
            HostSpec::Name(lower_host)
        }
    };

    // The `Host` header must reproduce the authority as written (minus the
    // default port), so virtual-hosted receivers route correctly even though we
    // connect to a pinned IP.
    let authority = if port == 80 {
        host_display(&host)
    } else {
        format!("{}:{port}", host_display(&host))
    };

    Ok(ParsedUrl {
        host,
        port,
        authority,
        path_and_query,
    })
}

/// Render a host for the `Host` header (IPv6 literals get their brackets back).
fn host_display(host: &HostSpec) -> String {
    match host {
        HostSpec::Name(n) => n.clone(),
        HostSpec::Ip(IpAddr::V4(v4)) => v4.to_string(),
        HostSpec::Ip(IpAddr::V6(v6)) => format!("[{v6}]"),
    }
}

/// Parse the `:port` remainder of an authority; empty means the http default.
fn parse_port(remainder: &str) -> Result<u16, String> {
    if remainder.is_empty() {
        return Ok(80);
    }
    let Some(digits) = remainder.strip_prefix(':') else {
        return Err(format!("callback_url has a malformed port {remainder:?}"));
    };
    if digits.is_empty() {
        return Ok(80);
    }
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("callback_url has a non-numeric port {digits:?}"));
    }
    digits
        .parse::<u16>()
        .map_err(|_| format!("callback_url port {digits:?} is out of range"))
        .and_then(|p| {
            if p == 0 {
                Err("callback_url port 0 is not connectable".to_owned())
            } else {
                Ok(p)
            }
        })
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// The validated destination of a callback: the address we will connect to
/// (**pinned** at validation time) plus the header/target strings.
#[derive(Clone, Debug)]
pub struct CallbackTarget {
    /// The URL as the caller supplied it — logs only, never re-parsed.
    url: String,
    /// `Host` header value (`host` or `host:port`).
    authority: String,
    /// Origin-form request target (`/path?query`).
    path_and_query: String,
    /// The single validated address the delivery connects to. This is the
    /// TOCTOU fix: no second DNS lookup ever happens.
    addr: SocketAddr,
}

impl CallbackTarget {
    /// The pinned destination address (the one that passed the address gate).
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The URL as submitted (diagnostics).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Why a `callback_url` was refused. Every variant becomes a `400` with a
/// message that names the actual reason — an integrator has to be able to tell
/// "you never allow-listed my host" from "your host resolves somewhere I refuse
/// to talk to".
#[derive(Debug)]
pub enum CallbackRejection {
    /// The URL is not a well-formed `http://` URL we accept.
    Malformed(String),
    /// The host is not on the allow-list (name gate).
    HostNotAllowed(String),
    /// The name did not resolve at all.
    Unresolvable { host: String, source: String },
    /// The target resolves to an address the egress policy refuses (address
    /// gate) — loopback, RFC-1918, the metadata endpoint, …
    BlockedAddress { host: String, addr: IpAddr },
}

impl CallbackRejection {
    /// The human-readable `400` message.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            CallbackRejection::Malformed(why) => format!("callback_url rejected: {why}"),
            CallbackRejection::HostNotAllowed(host) => format!(
                "callback_url host {host:?} is not on the callback egress allow-list \
                 (OTISK_CALLBACK_ALLOW)"
            ),
            CallbackRejection::Unresolvable { host, source } => {
                format!("callback_url host {host:?} could not be resolved: {source}")
            }
            CallbackRejection::BlockedAddress { host, addr } => format!(
                "callback_url host {host:?} resolves to {addr}, which the callback egress \
                 policy refuses (loopback / link-local / private / metadata address); allow it \
                 explicitly with a CIDR entry in OTISK_CALLBACK_ALLOW if that is intended"
            ),
        }
    }
}

/// The parsed, immutable egress policy. Built once at startup; the single
/// source of truth for what this process may talk to (see the module docs on
/// Issue 436 Step 2).
#[derive(Debug)]
pub struct CallbackPolicy {
    entries: Vec<AllowEntry>,
    blocked: Vec<Cidr>,
    timeout: Duration,
    max_attempts: u32,
    backoff: Duration,
    max_response_bytes: usize,
}

impl CallbackPolicy {
    /// Build the policy from configuration.
    ///
    /// Returns `Ok(None)` when `OTISK_CALLBACK_ALLOW` is unset/empty — the
    /// deny-by-default posture, in which callbacks are simply not a feature of
    /// this process.
    ///
    /// # Errors
    ///
    /// A malformed allow-list entry is a **hard startup error**, matching the
    /// crate's convention for `OTISK_STORE_BACKEND` / `OTISK_JOB_RESULT_STORE`:
    /// a typo in a security control must abort startup, never silently narrow
    /// (or widen) the policy.
    pub fn from_config(config: &Config) -> Result<Option<Self>, String> {
        if config.callback_allow.is_empty() {
            return Ok(None);
        }
        let mut entries = Vec::with_capacity(config.callback_allow.len());
        for raw in &config.callback_allow {
            let entry = AllowEntry::parse(raw)
                .map_err(|e| format!("invalid OTISK_CALLBACK_ALLOW entry {raw:?}: {e}"))?;
            entries.push(entry);
        }
        let blocked = BLOCKED_NETS
            .iter()
            .map(|n| Cidr::parse(n).expect("BLOCKED_NETS literals are valid CIDRs"))
            .collect();
        Ok(Some(Self {
            entries,
            blocked,
            timeout: Duration::from_millis(config.callback_timeout_ms.max(1)),
            max_attempts: config.callback_max_attempts.clamp(1, MAX_ATTEMPTS_CEILING),
            backoff: Duration::from_millis(config.callback_backoff_ms),
            max_response_bytes: config.callback_max_response_bytes,
        }))
    }

    /// The blocked range containing `ip`, with its prefix length — `None` when
    /// the address is ordinary routable space.
    fn blocked_prefix(&self, ip: IpAddr) -> Option<u8> {
        self.blocked
            .iter()
            .filter(|c| c.contains(ip))
            .map(|c| c.prefix)
            .max()
    }

    /// Is `ip` explicitly re-allowed by a CIDR entry?
    ///
    /// The `min_prefix` argument is the specificity rule: to override a blocked
    /// range the entry must be **at least as specific** as that range. So
    /// `127.0.0.1/32` (or `127.0.0.0/8`) can re-open loopback for a test
    /// deployment, while a blanket `0.0.0.0/0` cannot — it only means "any
    /// public IP literal". Without this rule the single most likely operator
    /// mistake would silently expose the metadata endpoint.
    fn explicitly_allowed(&self, ip: IpAddr, min_prefix: u8) -> bool {
        self.entries.iter().any(|e| match e {
            AllowEntry::Net(c) => c.prefix >= min_prefix && c.contains(ip),
            AllowEntry::Host(_) | AllowEntry::DomainSuffix(_) => false,
        })
    }

    /// The address gate: may this process open a connection to `ip`?
    fn address_allowed(&self, ip: IpAddr) -> bool {
        match self.blocked_prefix(ip) {
            None => true,
            Some(prefix) => self.explicitly_allowed(ip, prefix),
        }
    }

    /// The name gate: is the host, exactly as written, allow-listed?
    fn host_allowed(&self, host: &HostSpec) -> bool {
        self.entries.iter().any(|e| match (e, host) {
            (AllowEntry::Net(c), HostSpec::Ip(ip)) => c.contains(*ip),
            (AllowEntry::Host(h), HostSpec::Name(n)) => h == n,
            (AllowEntry::DomainSuffix(s), HostSpec::Name(n)) => {
                n == s || n.ends_with(&format!(".{s}"))
            }
            _ => false,
        })
    }

    /// Run both gates and pin the destination address.
    ///
    /// # Errors
    ///
    /// A [`CallbackRejection`] naming which gate refused the URL.
    pub async fn validate(&self, raw: &str) -> Result<CallbackTarget, CallbackRejection> {
        let parsed = parse_url(raw).map_err(CallbackRejection::Malformed)?;

        // --- Gate 1: the host, as written, must be named by the allow-list.
        if !self.host_allowed(&parsed.host) {
            return Err(CallbackRejection::HostNotAllowed(host_display(
                &parsed.host,
            )));
        }

        // --- Gate 2: resolve, then vet EVERY resolved address.
        let host_label = host_display(&parsed.host);
        let addrs: Vec<SocketAddr> = match &parsed.host {
            // An IP literal needs no resolver — it is already the address.
            HostSpec::Ip(ip) => vec![SocketAddr::new(*ip, parsed.port)],
            HostSpec::Name(name) => {
                // This runs on the SUBMIT request path, so it is bounded by the
                // same per-attempt budget the delivery uses: a name pointed at
                // a black-holed resolver must not hold an HTTP request slot.
                let lookup = tokio::net::lookup_host((name.as_str(), parsed.port));
                let resolved = match tokio::time::timeout(self.timeout, lookup).await {
                    Ok(Ok(addrs)) => addrs,
                    Ok(Err(e)) => {
                        return Err(CallbackRejection::Unresolvable {
                            host: host_label,
                            source: e.to_string(),
                        })
                    }
                    Err(_) => {
                        return Err(CallbackRejection::Unresolvable {
                            host: host_label,
                            source: format!(
                                "resolution timed out after {}ms",
                                self.timeout.as_millis()
                            ),
                        })
                    }
                };
                resolved.collect()
            }
        };
        if addrs.is_empty() {
            return Err(CallbackRejection::Unresolvable {
                host: host_label,
                source: "the name resolved to no addresses".to_owned(),
            });
        }
        // ALL addresses must pass, not merely the one we happen to pick: a name
        // that resolves to one public and one internal address is exactly the
        // shape a rebinding attempt takes, and picking the "good" one would
        // leave the bad one one retry away.
        for sa in &addrs {
            let ip = normalize(sa.ip());
            if !self.address_allowed(ip) {
                return Err(CallbackRejection::BlockedAddress {
                    host: host_label,
                    addr: ip,
                });
            }
        }
        let first = addrs[0];
        let addr = SocketAddr::new(normalize(first.ip()), parsed.port);

        Ok(CallbackTarget {
            url: raw.trim().to_owned(),
            authority: parsed.authority,
            path_and_query: parsed.path_and_query,
            addr,
        })
    }
}

// ---------------------------------------------------------------------------
// Notification payload
// ---------------------------------------------------------------------------

/// The JSON body POSTed to the callback URL on a terminal job state.
///
/// It **links, it does not push**: `result_location` points at
/// `GET /render/jobs/{id}/result` instead of carrying megabytes of PDF into
/// somebody else's HTTP handler. All five keys are always present (`null` where
/// not applicable) so a receiver can bind a fixed shape.
#[derive(Serialize, Debug, Clone)]
pub struct Notification {
    /// The job id (the same opaque token the `202` returned).
    pub job_id: String,
    /// `"done"` or `"failed"` — the terminal state.
    pub status: &'static str,
    /// SHA-256 (lowercase hex) of the result PDF; `null` on `failed`.
    pub content_hash: Option<String>,
    /// Byte length of the result PDF; `null` on `failed`.
    pub size: Option<usize>,
    /// Where to collect the bytes; `null` on `failed`.
    pub result_location: Option<String>,
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// The outbound-callback subsystem: the policy plus the in-flight cap. Held by
/// [`JobSystem`](crate::jobs::JobSystem) **only when callbacks are enabled** —
/// with an empty allow-list this type is never constructed, so no egress code
/// path exists at all.
pub struct CallbackDelivery {
    policy: Arc<CallbackPolicy>,
    /// Caps concurrent deliveries so a wedged receiver cannot accumulate
    /// sockets/tasks without bound.
    inflight: Arc<Semaphore>,
}

impl CallbackDelivery {
    /// Wire the policy up with an in-flight cap.
    #[must_use]
    pub fn new(policy: CallbackPolicy, max_inflight: usize) -> Self {
        Self {
            policy: Arc::new(policy),
            inflight: Arc::new(Semaphore::new(max_inflight.max(1))),
        }
    }

    /// Validate a submitted `callback_url`, returning the pinned target.
    ///
    /// # Errors
    ///
    /// A [`CallbackRejection`] — the caller maps it to a `400`.
    pub async fn validate(&self, raw: &str) -> Result<CallbackTarget, CallbackRejection> {
        self.policy.validate(raw).await
    }

    /// Hand a notification to a **detached** task and return immediately.
    ///
    /// This is the "never wedge a worker" contract: the job's terminal state and
    /// result are already stored when this is called, and nothing downstream
    /// awaits the returned future — a dead callback host costs one background
    /// task and some log lines, never a render slot or a collectable result.
    pub fn notify(&self, target: Arc<CallbackTarget>, note: Notification) {
        let policy = Arc::clone(&self.policy);
        let inflight = Arc::clone(&self.inflight);
        tokio::spawn(async move {
            // Waiting for the permit happens INSIDE the detached task, so a
            // saturated cap delays only this delivery.
            let Ok(_permit) = inflight.acquire_owned().await else {
                return;
            };
            deliver(&policy, &target, &note).await;
        });
    }
}

/// POST the notification with a bounded number of attempts and exponential
/// backoff. Best-effort throughout: every outcome is logged on the existing
/// `tracing` pipeline and nothing is propagated.
async fn deliver(policy: &CallbackPolicy, target: &CallbackTarget, note: &Notification) {
    let body = match serde_json::to_vec(note) {
        Ok(b) => Bytes::from(b),
        Err(e) => {
            tracing::error!(job_id = %note.job_id, error = %e, "failed to encode callback payload");
            return;
        }
    };
    let mut last_error = String::new();
    for attempt in 1..=policy.max_attempts {
        match post_once(policy, target, body.clone()).await {
            Ok(status) if status.is_success() => {
                tracing::info!(
                    job_id = %note.job_id,
                    url = %target.url,
                    addr = %target.addr,
                    status = status.as_u16(),
                    attempt,
                    "callback delivered"
                );
                return;
            }
            // 5xx and 429 are transient by contract; everything else (incl. a
            // 3xx we deliberately do not follow) is the receiver's final answer,
            // so retrying it would only amplify a misconfiguration.
            Ok(status) if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
                last_error = format!("HTTP {}", status.as_u16());
            }
            Ok(status) => {
                tracing::warn!(
                    job_id = %note.job_id,
                    url = %target.url,
                    status = status.as_u16(),
                    "callback rejected by the receiver (not retried); the job result is \
                     unaffected and remains collectable"
                );
                return;
            }
            Err(e) => last_error = e,
        }
        if attempt < policy.max_attempts {
            let backoff = policy.backoff * 2u32.saturating_pow(attempt - 1);
            tracing::debug!(
                job_id = %note.job_id,
                attempt,
                error = %last_error,
                backoff_ms = backoff.as_millis(),
                "callback attempt failed; retrying"
            );
            tokio::time::sleep(backoff).await;
        }
    }
    tracing::warn!(
        job_id = %note.job_id,
        url = %target.url,
        addr = %target.addr,
        attempts = policy.max_attempts,
        error = %last_error,
        "callback delivery gave up; the job result is unaffected and remains collectable \
         by polling the job's result route"
    );
}

/// One POST attempt, entirely inside a wall-clock timeout.
///
/// Built on the low-level `hyper` client that axum already puts in the
/// dependency graph. That choice is load-bearing for security, not only for
/// dependency weight:
///
/// - **the connection target is ours** — `TcpStream::connect(target.addr)` uses
///   the address that passed the policy, with no name in sight, so there is no
///   check-then-resolve-again window;
/// - **redirects cannot be followed** — this layer has no redirect machinery at
///   all, so a `302 Location: http://169.254.169.254/` is just a status code we
///   log. There is no "disable redirects" setting to forget;
/// - **the response read is bounded** by `max_response_bytes`.
async fn post_once(
    policy: &CallbackPolicy,
    target: &CallbackTarget,
    body: Bytes,
) -> Result<StatusCode, String> {
    // Defence in depth: re-assert the pinned address against the policy right
    // before the socket is opened.
    if !policy.address_allowed(target.addr.ip()) {
        return Err(format!(
            "pinned address {} is no longer permitted by the egress policy",
            target.addr
        ));
    }
    let attempt = async {
        let stream = TcpStream::connect(target.addr)
            .await
            .map_err(|e| format!("connect {}: {e}", target.addr))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| format!("handshake: {e}"))?;
        // The connection future must be driven while the request is in flight.
        let pump = tokio::spawn(async move {
            let _ = conn.await;
        });

        let request = Request::builder()
            .method(Method::POST)
            .uri(&target.path_and_query)
            .header(header::HOST, &target.authority)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, "otisk-server")
            .body(Full::new(body))
            .map_err(|e| format!("build request: {e}"))?;

        let response = sender
            .send_request(request)
            .await
            .map_err(|e| format!("send: {e}"))?;
        let status = response.status();

        // Bounded read: drain at most `max_response_bytes` and then stop. A
        // receiver that streams forever costs us this cap, not our memory.
        let mut incoming = response.into_body();
        let mut read = 0usize;
        while read < policy.max_response_bytes {
            match incoming.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        read += data.len();
                    }
                }
                Some(Err(_)) | None => break,
            }
        }
        // Dropping the sender closes the connection; the pump then completes.
        drop(sender);
        drop(incoming);
        pump.abort();
        Ok(status)
    };

    match tokio::time::timeout(policy.timeout, attempt).await {
        Ok(result) => result,
        Err(_) => Err(format!("timed out after {}ms", policy.timeout.as_millis())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A policy over the given allow-list entries, with the production blocked
    /// set and fast timings.
    fn policy(allow: &[&str]) -> CallbackPolicy {
        let mut config = Config::from_env();
        config.callback_allow = allow.iter().map(|s| (*s).to_owned()).collect();
        CallbackPolicy::from_config(&config)
            .expect("test allow-lists are well formed")
            .expect("a non-empty allow-list yields a policy")
    }

    #[test]
    fn blocked_nets_parse() {
        // The hard-coded deny list must be valid CIDRs — `from_config` expects
        // on them, so a typo would be a startup panic rather than a test failure.
        for n in BLOCKED_NETS {
            Cidr::parse(n).unwrap_or_else(|e| panic!("blocked net {n:?} does not parse: {e}"));
        }
    }

    #[test]
    fn empty_allow_list_disables_the_feature() {
        // ACCEPTANCE (443 Task 4): unset/empty OTISK_CALLBACK_ALLOW means the
        // policy does not exist — no CallbackDelivery, hence no egress path.
        let mut config = Config::from_env();
        config.callback_allow = Vec::new();
        assert!(
            CallbackPolicy::from_config(&config)
                .expect("an empty allow-list is not an error")
                .is_none(),
            "an empty allow-list must yield NO policy (deny by default)"
        );
    }

    #[test]
    fn malformed_allow_entry_is_a_hard_error() {
        // A typo in a security control aborts startup rather than silently
        // widening or narrowing the policy.
        for bad in [
            "10.0.0.0/33",
            "not a host",
            "http://x",
            ".",
            "a..b",
            "10.0.0.0/x",
        ] {
            let mut config = Config::from_env();
            config.callback_allow = vec![bad.to_owned()];
            assert!(
                CallbackPolicy::from_config(&config).is_err(),
                "{bad:?} must be rejected as an allow-list entry"
            );
        }
    }

    #[test]
    fn allow_entries_classify_by_shape() {
        assert_eq!(
            AllowEntry::parse("Hooks.Example.COM").unwrap(),
            AllowEntry::Host("hooks.example.com".to_owned())
        );
        assert_eq!(
            AllowEntry::parse(".example.com").unwrap(),
            AllowEntry::DomainSuffix("example.com".to_owned())
        );
        assert!(matches!(
            AllowEntry::parse("10.0.0.0/8").unwrap(),
            AllowEntry::Net(_)
        ));
        assert!(matches!(
            AllowEntry::parse("127.0.0.1").unwrap(),
            AllowEntry::Net(_)
        ));
    }

    #[test]
    fn cidr_masks_and_contains() {
        let c = Cidr::parse("10.1.2.3/8").unwrap();
        assert_eq!(c, Cidr::parse("10.0.0.0/8").unwrap(), "base is masked");
        assert!(c.contains("10.255.255.255".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));
        // Families never cross.
        assert!(!c.contains("::1".parse().unwrap()));
        let v6 = Cidr::parse("fc00::/7").unwrap();
        assert!(v6.contains("fd12:3456::1".parse().unwrap()));
        assert!(!v6.contains("2001:db8::1".parse().unwrap()));
        // /0 contains everything of its family.
        assert!(Cidr::parse("0.0.0.0/0")
            .unwrap()
            .contains("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn blocked_ranges_are_refused_by_the_address_gate() {
        // ACCEPTANCE (443 Task 2): the internal ranges an SSRF wants.
        let p = policy(&["hooks.example.com"]);
        for blocked in [
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "169.254.169.254", // the cloud metadata endpoint
            "169.254.0.1",
            "fe80::1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "fc00::1",
            "fd00::1",
            "0.0.0.0",
            "0.1.2.3",
            "224.0.0.1",
            "255.255.255.255",
            "::",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(
                !p.address_allowed(ip),
                "{blocked} must be refused by the egress policy"
            );
        }
        // …while ordinary routable space is fine.
        for ok in ["93.184.216.34", "8.8.8.8", "2606:4700::1111"] {
            assert!(
                p.address_allowed(ok.parse().unwrap()),
                "{ok} is public and must pass the address gate"
            );
        }
    }

    #[test]
    fn ipv4_mapped_ipv6_cannot_bypass_the_v4_deny_list() {
        // ::ffff:169.254.169.254 is the metadata endpoint in IPv6 clothing.
        let p = policy(&["hooks.example.com"]);
        let mapped: IpAddr = "::ffff:169.254.169.254".parse().unwrap();
        assert!(!p.address_allowed(normalize(mapped)));
        assert!(!p.address_allowed(normalize("::ffff:127.0.0.1".parse().unwrap())));
    }

    #[test]
    fn an_explicit_specific_cidr_reopens_a_blocked_range() {
        // A test deployment must be able to say "yes, 127.0.0.1 really".
        let p = policy(&["127.0.0.1/32"]);
        assert!(p.address_allowed("127.0.0.1".parse().unwrap()));
        // …but only the range it named.
        assert!(!p.address_allowed("127.0.0.2".parse().unwrap()));
        assert!(!p.address_allowed("169.254.169.254".parse().unwrap()));
    }

    #[test]
    fn a_blanket_cidr_cannot_reopen_a_blocked_range() {
        // The specificity rule: 0.0.0.0/0 means "any public IP literal", never
        // "also loopback and the metadata endpoint".
        let p = policy(&["0.0.0.0/0"]);
        assert!(p.address_allowed("93.184.216.34".parse().unwrap()));
        assert!(!p.address_allowed("127.0.0.1".parse().unwrap()));
        assert!(!p.address_allowed("169.254.169.254".parse().unwrap()));
        assert!(!p.address_allowed("10.0.0.1".parse().unwrap()));
    }

    #[test]
    fn name_gate_requires_the_host_to_be_named() {
        let p = policy(&["hooks.example.com", ".corp.example"]);
        assert!(p.host_allowed(&HostSpec::Name("hooks.example.com".to_owned())));
        assert!(p.host_allowed(&HostSpec::Name("corp.example".to_owned())));
        assert!(p.host_allowed(&HostSpec::Name("a.b.corp.example".to_owned())));
        assert!(!p.host_allowed(&HostSpec::Name("evil.example.com".to_owned())));
        // A suffix entry must not match a look-alike sibling domain.
        assert!(!p.host_allowed(&HostSpec::Name("notcorp.example".to_owned())));
        // A name entry never authorises an IP literal, and vice versa.
        assert!(!p.host_allowed(&HostSpec::Ip("93.184.216.34".parse().unwrap())));
        let ip_policy = policy(&["127.0.0.1/32"]);
        assert!(ip_policy.host_allowed(&HostSpec::Ip("127.0.0.1".parse().unwrap())));
        assert!(!ip_policy.host_allowed(&HostSpec::Name("localhost".to_owned())));
    }

    #[test]
    fn url_parsing_accepts_the_narrow_grammar() {
        let u = parse_url("http://hooks.example.com/hook?x=1#frag").unwrap();
        assert_eq!(u.host, HostSpec::Name("hooks.example.com".to_owned()));
        assert_eq!(u.port, 80);
        assert_eq!(u.authority, "hooks.example.com");
        assert_eq!(u.path_and_query, "/hook?x=1", "the fragment is dropped");

        let u = parse_url("http://127.0.0.1:9123").unwrap();
        assert_eq!(u.host, HostSpec::Ip("127.0.0.1".parse().unwrap()));
        assert_eq!(u.port, 9123);
        assert_eq!(u.authority, "127.0.0.1:9123");
        assert_eq!(u.path_and_query, "/", "an empty path becomes /");

        let u = parse_url("http://[::1]:8080/x").unwrap();
        assert_eq!(u.host, HostSpec::Ip("::1".parse().unwrap()));
        assert_eq!(u.port, 8080);
        assert_eq!(u.authority, "[::1]:8080");

        let u = parse_url("http://h.example?q=2").unwrap();
        assert_eq!(u.path_and_query, "/?q=2");
    }

    #[test]
    fn url_parsing_rejects_the_bypass_shapes() {
        for bad in [
            // userinfo — the classic allow-list bypass
            "http://hooks.example.com@169.254.169.254/",
            "http://user:pass@169.254.169.254/",
            // wrong / dangerous schemes
            "file:///etc/passwd",
            "gopher://127.0.0.1:70/",
            "//hooks.example.com/x",
            "hooks.example.com/x",
            // no host
            "http:///path",
            // control characters / CRLF injection into the request line
            "http://hooks.example.com/a\r\nX-Injected: 1",
            "http://hooks.example.com/a b",
            // unbracketed IPv6, bad ports
            "http://::1/x",
            "http://h.example:0/",
            "http://h.example:notaport/",
            "http://h.example:99999/",
            "http://[::1/x",
        ] {
            assert!(
                parse_url(bad).is_err(),
                "{bad:?} must not parse as a callback URL"
            );
        }
    }

    #[test]
    fn https_is_refused_loudly_not_downgraded() {
        let err = parse_url("https://hooks.example.com/x").expect_err("https is unsupported");
        assert!(
            err.contains("https"),
            "the rejection must name the scheme so an integrator knows why: {err}"
        );
    }

    #[tokio::test]
    async fn empty_url_and_disallowed_host_are_rejected() {
        let p = policy(&["hooks.example.com"]);
        assert!(matches!(
            p.validate("").await,
            Err(CallbackRejection::Malformed(_))
        ));
        assert!(matches!(
            p.validate("http://evil.example.com/hook").await,
            Err(CallbackRejection::HostNotAllowed(_))
        ));
    }

    #[tokio::test]
    async fn ip_literal_targets_obey_both_gates() {
        // With ONLY a name entry, an internal IP literal fails the name gate…
        let named = policy(&["hooks.example.com"]);
        for internal in [
            "http://127.0.0.1:9000/hook",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/hook",
            "http://192.168.1.1/hook",
            "http://[::1]:9000/hook",
        ] {
            assert!(
                named.validate(internal).await.is_err(),
                "{internal} must be refused"
            );
        }
        // …and even when a CIDR entry names loopback, a DIFFERENT internal
        // range is still refused by the address gate.
        let loopback = policy(&["127.0.0.1/32"]);
        assert!(loopback
            .validate("http://127.0.0.1:9000/hook")
            .await
            .is_ok());
        assert!(matches!(
            loopback.validate("http://169.254.169.254/").await,
            Err(CallbackRejection::HostNotAllowed(_) | CallbackRejection::BlockedAddress { .. })
        ));
    }

    #[tokio::test]
    async fn resolved_address_gate_refuses_a_name_that_points_inward() {
        // ACCEPTANCE (443 Task 2), the crux: the host name IS allow-listed, and
        // the URL is still refused because the name RESOLVES to a blocked
        // address. `localhost` is the one name guaranteed to resolve to
        // loopback on every CI host without touching the network — it stands in
        // for `evil.example.com IN A 169.254.169.254`.
        let p = policy(&["localhost"]);
        let rejection = p
            .validate("http://localhost:9/hook")
            .await
            .expect_err("an allow-listed NAME resolving to loopback must still be refused");
        match rejection {
            CallbackRejection::BlockedAddress { addr, .. } => {
                assert!(
                    addr.is_loopback(),
                    "the rejection must name the resolved address; got {addr}"
                );
            }
            // A host with no `localhost` entry in /etc/hosts is conceivable;
            // an unresolvable name is also a refusal, just a different one.
            CallbackRejection::Unresolvable { .. } => {}
            other => panic!("expected an address-gate refusal, got {other:?}"),
        }

        // The same name is accepted once loopback is EXPLICITLY allow-listed —
        // proving the refusal above came from the address gate, not the name
        // gate, and that a test deployment can opt in.
        let opted_in = policy(&["localhost", "127.0.0.0/8", "::1/128"]);
        assert!(
            opted_in.validate("http://localhost:9/hook").await.is_ok(),
            "an explicit loopback CIDR must let the same allow-listed name through"
        );
    }

    #[tokio::test]
    async fn validation_pins_the_resolved_address() {
        // The TOCTOU fix, asserted: what validation approved is what delivery
        // will connect to — the target carries an address, never a name.
        let p = policy(&["127.0.0.1/32"]);
        let target = p.validate("http://127.0.0.1:9123/hook").await.unwrap();
        assert_eq!(target.addr(), "127.0.0.1:9123".parse().unwrap());
        assert_eq!(target.authority, "127.0.0.1:9123");
        assert_eq!(target.path_and_query, "/hook");
    }
}
