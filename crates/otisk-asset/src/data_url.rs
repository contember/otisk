//! RFC 2397 `data:` URL parsing + decoding (Issue 372).
//!
//! `data:` URLs carry an asset's bytes inline in the document
//! (`<img src="data:image/png;base64,iVBOR…">`, `@font-face { src:
//! url(data:font/ttf;base64,…) }`, `background-image: url(data:…)`,
//! `content: url(data:…)`, and SVG `href`s). They are never *fetched*:
//! the bytes are already present. So we decode them at the asset-
//! resolution layer **before** dispatching to any [`crate::AssetResolver`]
//! — see [`crate::AssetResolver::resolve`]. Every resolver (in-memory,
//! filesystem, HTTP, cache wrapper) therefore gets `data:` support for
//! free, and a sandboxed "no resolver" configuration still renders inline
//! assets.
//!
//! ## Grammar (RFC 2397 §3)
//!
//! ```text
//! data:[<mediatype>][;base64],<data>
//! ```
//!
//! * `<mediatype>` is optional; when absent the default is `text/plain`.
//!   We do not act on the media type at all — the downstream image decoder
//!   sniffs magic bytes and the font loader sniffs the sfnt header, so the
//!   declared type is advisory. We parse past it only to find the `,`
//!   payload separator and to notice the `;base64` flag.
//! * Without `;base64` the payload is percent-encoded text (RFC 3986
//!   §2.1). We percent-decode it. (This is *data-body* percent decoding,
//!   distinct from filesystem-URL percent decoding handled elsewhere.)
//! * With `;base64` the payload is RFC 4648 base64. We decode it with a
//!   single linear-time pass (Prince 14.3's lesson: no quadratic
//!   concatenation).
//!
//! ## Size cap
//!
//! A multi-MB inline image must not let a decode balloon unbounded. The
//! decoder takes the cap as an argument, checks it against the decoded
//! length and returns [`DataUrlError::TooLarge`] before allocating the
//! output past it. [`crate::AssetResolver::resolve`]'s provided body
//! passes [`DEFAULT_MAX_DATA_URL_BYTES`]; the engine's render pipeline
//! passes `ResourceLimits::max_data_url_bytes` (`otisk-options`), which
//! defaults to the same value. This crate has no dependency on the
//! options crate, so the default lives here.

/// Per-asset decoded-size cap for `data:` URLs: 64 MiB.
///
/// Large enough for any realistic inline raster or font (a 64 MiB decoded
/// PNG is already an enormous print asset); small enough that a malicious
/// or runaway `data:` payload cannot balloon a render's memory on its
/// own. `otisk-options`'
/// `ResourceLimits::max_data_url_bytes` defaults to this same value, and
/// a render applies that field rather than this constant.
pub const DEFAULT_MAX_DATA_URL_BYTES: usize = 64 * 1024 * 1024;

/// Failure decoding a `data:` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataUrlError {
    /// The URL did not start with `data:` — not a data URL at all.
    NotDataUrl,
    /// The `data:` URL is malformed: missing the `,` payload separator,
    /// invalid base64, or invalid percent-encoding. The string describes
    /// the specific defect (kept short — never the payload itself).
    Malformed(String),
    /// The decoded payload would exceed the per-asset cap. Reports the
    /// cap and the byte length the payload would have decoded to.
    TooLarge {
        /// The configured cap (bytes).
        cap: usize,
        /// The length the decoded payload would have reached (bytes).
        decoded_len: usize,
    },
}

impl std::fmt::Display for DataUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataUrlError::NotDataUrl => write!(f, "not a data: URL"),
            DataUrlError::Malformed(why) => write!(f, "malformed data: URL: {why}"),
            DataUrlError::TooLarge { cap, decoded_len } => write!(
                f,
                "data: URL decodes to {decoded_len} bytes, over the {cap}-byte cap"
            ),
        }
    }
}

impl std::error::Error for DataUrlError {}

/// Returns `true` iff `url` is a `data:` URL (case-insensitive scheme,
/// per RFC 3986 §3.1 schemes are case-insensitive). Cheap prefix check
/// used to gate the decode path before any allocation.
#[must_use]
pub fn is_data_url(url: &str) -> bool {
    url.len() >= 5 && url[..5].eq_ignore_ascii_case("data:")
}

/// Parse + decode a `data:` URL into its raw bytes, enforcing `cap` on the
/// decoded length.
///
/// # Errors
///
/// * [`DataUrlError::NotDataUrl`] if `url` is not a `data:` URL.
/// * [`DataUrlError::Malformed`] for a missing `,`, invalid base64, or
///   invalid percent-encoding.
/// * [`DataUrlError::TooLarge`] if the decoded payload would exceed `cap`.
pub fn decode_data_url(url: &str, cap: usize) -> Result<Vec<u8>, DataUrlError> {
    if !is_data_url(url) {
        return Err(DataUrlError::NotDataUrl);
    }
    // Strip the `data:` scheme. Indexing at 5 is safe: `is_data_url`
    // verified at least 5 ASCII bytes.
    let after_scheme = &url[5..];
    // Split metadata from payload at the FIRST comma (RFC 2397 §3 — the
    // media type and parameters precede the comma; the payload is
    // everything after it and may itself contain commas, which for a
    // base64 body are simply ignored and for a percent body are literal).
    let (meta, payload) = after_scheme
        .split_once(',')
        .ok_or_else(|| DataUrlError::Malformed("missing ',' payload separator".to_owned()))?;

    // The `;base64` flag is the last parameter when present. RFC 2397 §3
    // requires the literal `;base64` *parameter* — so the metadata must
    // contain a `;` and its last `;`-delimited token must be `base64`
    // (case-insensitive, whole-token only, to avoid matching a media-type
    // parameter *value* literally named base64). A bare `data:base64,…`
    // (mediatype spelled `base64`, no semicolon) is literal text;
    // `data:;base64,…` (empty mediatype) is base64.
    let is_base64 = meta.contains(';')
        && meta
            .rsplit(';')
            .next()
            .is_some_and(|tok| tok.eq_ignore_ascii_case("base64"));

    if is_base64 {
        decode_base64(payload, cap)
    } else {
        decode_percent(payload, cap)
    }
}

/// RFC 4648 standard base64 decode, single linear pass, capped.
///
/// Whitespace (RFC 2397 allows the transport to fold lines) is skipped.
/// Padding `=` is tolerated but not required; trailing bits are validated.
fn decode_base64(input: &str, cap: usize) -> Result<Vec<u8>, DataUrlError> {
    let bytes = input.as_bytes();
    // Upper bound on output: every 4 input chars → 3 output bytes. This
    // is only used to pre-reject obviously oversize payloads cheaply and
    // to reserve once (no quadratic growth). We still enforce `cap`
    // precisely as we push.
    let approx = bytes.len() / 4 * 3 + 3;
    let mut out = Vec::with_capacity(approx.min(cap.saturating_add(1)));

    // 24-bit accumulator filled 6 bits at a time; flushed 8 bits at a
    // time once four sextets (or a padded tail) are gathered.
    let mut acc: u32 = 0;
    let mut nbits: u32 = 0;
    let mut seen_pad = false;
    let mut sextets_in_group: u32 = 0;

    for &b in bytes {
        match b {
            b'=' => {
                seen_pad = true;
                continue;
            }
            // Skip ASCII whitespace anywhere in the body.
            b' ' | b'\t' | b'\r' | b'\n' | 0x0c => continue,
            _ => {}
        }
        if seen_pad {
            return Err(DataUrlError::Malformed(
                "base64 data after padding".to_owned(),
            ));
        }
        let val = base64_value(b)
            .ok_or_else(|| DataUrlError::Malformed(format!("invalid base64 byte 0x{b:02x}")))?;
        acc = (acc << 6) | u32::from(val);
        nbits += 6;
        sextets_in_group += 1;
        if nbits >= 8 {
            nbits -= 8;
            let byte = ((acc >> nbits) & 0xff) as u8;
            if out.len() == cap {
                return Err(DataUrlError::TooLarge {
                    cap,
                    decoded_len: cap + 1,
                });
            }
            out.push(byte);
        }
        if sextets_in_group == 4 {
            sextets_in_group = 0;
        }
    }

    // A valid base64 group is 2, 3, or 4 sextets (1, 2, or 3 output
    // bytes); a lone trailing sextet (`nbits == 6` with nothing flushed)
    // is invalid. After flushing, any leftover bits must be zero —
    // canonical encoders pad the low bits with 0.
    if sextets_in_group == 1 {
        return Err(DataUrlError::Malformed(
            "base64 input has a dangling 6-bit group".to_owned(),
        ));
    }
    if nbits > 0 && (acc & ((1 << nbits) - 1)) != 0 {
        return Err(DataUrlError::Malformed(
            "base64 trailing bits are non-zero".to_owned(),
        ));
    }
    Ok(out)
}

/// Map a single ASCII byte to its 0–63 base64 value, or `None` if it is
/// not in the RFC 4648 standard alphabet.
#[inline]
fn base64_value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Percent-decode a `data:` text body (RFC 3986 §2.1), single linear pass,
/// capped. Bytes other than `%XX` escapes are copied verbatim (RFC 2397
/// text bodies are not form-encoded, so `+` stays a literal `+`).
fn decode_percent(input: &str, cap: usize) -> Result<Vec<u8>, DataUrlError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len().min(cap.saturating_add(1)));
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let decoded = if b == b'%' {
            let hi = bytes
                .get(i + 1)
                .copied()
                .and_then(hex_value)
                .ok_or_else(|| DataUrlError::Malformed("truncated percent-escape".to_owned()))?;
            let lo = bytes
                .get(i + 2)
                .copied()
                .and_then(hex_value)
                .ok_or_else(|| DataUrlError::Malformed("truncated percent-escape".to_owned()))?;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            b
        };
        if out.len() == cap {
            return Err(DataUrlError::TooLarge {
                cap,
                decoded_len: cap + 1,
            });
        }
        out.push(decoded);
    }
    Ok(out)
}

/// Map a single ASCII hex digit to its 0–15 value, or `None`.
///
/// `pub(crate)` so the filesystem-URL percent decoder (Issue 384) in
/// `lib.rs` shares the exact same hex table as the `data:` body decoder
/// here — the two decoders differ only in their *malformed-escape* policy
/// (data bodies reject, filesystem paths fall back to literal), not in
/// what a valid `%XX` means.
#[inline]
pub(crate) fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Truncate a (possibly multi-MB) URL to a short, log-safe form for
/// diagnostics: at most the first [`URL_DIAG_PREFIX`] characters, with a
/// length annotation appended for anything longer.
///
/// Short URLs pass through unchanged. A long `data:` payload becomes e.g.
/// `data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAA… (1234567-byte URL)`,
/// so a multi-MB inline image yields a tiny diagnostic string instead of
/// echoing the whole payload (Issue 372 side defect).
#[must_use]
pub fn truncate_url_for_diagnostic(url: &str) -> String {
    if url.len() <= URL_DIAG_PREFIX {
        return url.to_owned();
    }
    // Truncate on a char boundary at or before the prefix length so we
    // never split a multi-byte UTF-8 scalar.
    let mut end = URL_DIAG_PREFIX;
    while end > 0 && !url.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({}-byte URL)", &url[..end], url.len())
}

/// Diagnostic URL prefix length — see [`truncate_url_for_diagnostic`].
pub const URL_DIAG_PREFIX: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_data_scheme_case_insensitively() {
        assert!(is_data_url("data:,hello"));
        assert!(is_data_url("DATA:,hello"));
        assert!(is_data_url("Data:image/png;base64,AAAA"));
        assert!(!is_data_url("https://example.com/x.png"));
        assert!(!is_data_url("dat"));
    }

    #[test]
    fn decodes_base64_payload() {
        // "Man" → "TWFu" (the canonical RFC 4648 example).
        let bytes = decode_data_url("data:text/plain;base64,TWFu", 1024).unwrap();
        assert_eq!(bytes, b"Man");
    }

    #[test]
    fn decodes_base64_with_padding_and_whitespace() {
        // "Ma" → "TWE=" ; embedded newline tolerated.
        let bytes = decode_data_url("data:;base64,TW\nE=", 1024).unwrap();
        assert_eq!(bytes, b"Ma");
    }

    #[test]
    fn decodes_percent_encoded_default_text_plain() {
        // No media type, no ;base64 → percent-decoded text/plain.
        let bytes = decode_data_url("data:,a%20b%2Bc", 1024).unwrap();
        assert_eq!(bytes, b"a b+c");
    }

    #[test]
    fn percent_body_keeps_plus_literal() {
        let bytes = decode_data_url("data:,1+1", 1024).unwrap();
        assert_eq!(bytes, b"1+1");
    }

    #[test]
    fn bare_base64_mediatype_is_literal_text_not_base64() {
        // RFC 2397 §3: base64 is signalled by the `;base64` *parameter*.
        // A mediatype spelled `base64` with no semicolon anywhere means
        // the payload is literal (percent-decoded) text.
        let bytes = decode_data_url("data:base64,SGVsbG8=", 1024).unwrap();
        assert_eq!(bytes, b"SGVsbG8=");
    }

    #[test]
    fn empty_mediatype_with_base64_parameter_stays_base64() {
        // `data:;base64,…` — empty mediatype, explicit `;base64` parameter.
        let bytes = decode_data_url("data:;base64,SGVsbG8=", 1024).unwrap();
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn mediatype_with_base64_parameter_decodes_base64() {
        let bytes = decode_data_url("data:text/plain;base64,SGVsbG8=", 1024).unwrap();
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn missing_comma_is_malformed() {
        let err = decode_data_url("data:text/plain;base64", 1024).unwrap_err();
        assert!(matches!(err, DataUrlError::Malformed(_)));
    }

    #[test]
    fn invalid_base64_byte_is_malformed() {
        let err = decode_data_url("data:;base64,**bad**", 1024).unwrap_err();
        assert!(matches!(err, DataUrlError::Malformed(_)));
    }

    #[test]
    fn dangling_base64_sextet_is_malformed() {
        // A single sextet cannot form a byte.
        let err = decode_data_url("data:;base64,A", 1024).unwrap_err();
        assert!(matches!(err, DataUrlError::Malformed(_)));
    }

    #[test]
    fn over_cap_base64_reports_too_large() {
        // "TWFu" decodes to 3 bytes; cap of 2 trips TooLarge.
        let err = decode_data_url("data:;base64,TWFu", 2).unwrap_err();
        assert!(matches!(err, DataUrlError::TooLarge { cap: 2, .. }));
    }

    #[test]
    fn over_cap_percent_reports_too_large() {
        let err = decode_data_url("data:,abcd", 2).unwrap_err();
        assert!(matches!(err, DataUrlError::TooLarge { cap: 2, .. }));
    }

    #[test]
    fn truncated_percent_escape_is_malformed() {
        let err = decode_data_url("data:,abc%4", 1024).unwrap_err();
        assert!(matches!(err, DataUrlError::Malformed(_)));
    }

    #[test]
    fn truncate_short_url_passthrough() {
        assert_eq!(truncate_url_for_diagnostic("logo.png"), "logo.png");
    }

    #[test]
    fn truncate_long_url_summarises() {
        let url = format!("data:image/png;base64,{}", "A".repeat(5000));
        let t = truncate_url_for_diagnostic(&url);
        assert!(t.len() < 120, "diagnostic must be short, got {}", t.len());
        assert!(t.starts_with("data:image/png;base64,A"));
        assert!(t.contains(&format!("({}-byte URL)", url.len())));
    }

    #[test]
    fn non_data_url_rejected() {
        let err = decode_data_url("file:///x", 1024).unwrap_err();
        assert_eq!(err, DataUrlError::NotDataUrl);
    }
}
