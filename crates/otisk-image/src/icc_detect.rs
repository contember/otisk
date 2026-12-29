//! Issue 79: detect ICC profiles already embedded in source image bytes.
//!
//! PNG and JPEG carry their own optional colour-management hints; if a
//! source image declares one we want to honour it verbatim rather than
//! overwrite it with a fallback. The two on-disk shapes are
//! intentionally different:
//!
//! * **PNG** — an optional `iCCP` chunk in the chunk stream. The chunk
//!   payload is `<profile-name>\0<compression-method><zlib-data>`. The
//!   profile name is a 1-79 byte Latin-1 string. The compression method
//!   byte is always `0` (DEFLATE, per PNG 1.2 §11.3.3.4). The remaining
//!   bytes are a zlib stream of the raw ICC profile.
//! * **JPEG** — one or more `APP2` marker segments whose payload begins
//!   with the literal ASCII signature `ICC_PROFILE\0`. Per the ICC's
//!   "Embedding ICC Profiles in JFIF/EXIF JPEG files" spec each APP2
//!   chunk carries a 1-byte `seq_no`, a 1-byte `total` and the chunk's
//!   slice of the profile. JPEG segments are limited to ~65 KB, so a
//!   typical 1-3 MB CMYK profile is split across several APP2s; the
//!   parser concatenates them in `seq_no` order.
//! * **WebP** (GH #50) — an `ICCP` chunk in the RIFF chunk stream of
//!   an *extended* (`VP8X`-led) file. The payload is the raw ICC
//!   profile, uncompressed and unsplit — the simplest of the three
//!   shapes. RIFF is little-endian (PNG is big-endian) and its
//!   chunks are padded to an even length, which is the whole of what
//!   makes the walk non-obvious.
//!
//! This module never converts pixel data — it only sniffs metadata. The
//! caller (`crate::decode`) uses the result to:
//!
//! 1. Trust the embedded profile, if any, and embed it in the PDF
//!    image's `/ColorSpace [/ICCBased <ref>]` array.
//! 2. Otherwise pick a fallback (sRGB / FOGRA39 / sGray-substitute)
//!    based on the source colour class.
//!
//! ## Determinism / WASM parity
//!
//! All three parsers run in pure Rust over `&[u8]` with explicit
//! endianness (big for PNG/JPEG, little for RIFF) — no platform
//! intrinsics. WebP's `ICCP` payload is copied verbatim, so it has no
//! decode step at all. PNG's zlib decompression runs
//! through `miniz_oxide::inflate::decompress_to_vec_zlib`, which is a
//! pure-Rust implementation that is byte-deterministic across native +
//! `wasm32-unknown-unknown`. The same source image therefore produces
//! the same detected ICC blob on every Tier-1 target.

use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;

/// Hard ceiling on the inflated size of a PNG `iCCP` ICC profile chunk.
///
/// Security: the `iCCP` zlib stream is fully attacker-controlled, and a
/// few-KB highly-compressible chunk can inflate to gigabytes (a classic
/// "zip bomb") and OOM the renderer. We therefore decompress through
/// [`decompress_to_vec_zlib_with_limit`] with this bound instead of the
/// unbounded `decompress_to_vec_zlib`. 16 MiB is far above any legitimate
/// ICC profile (real-world v2/v4 profiles are a few KB to a couple of MB;
/// the spec caps a profile at `u32::MAX` bytes but no real profile
/// approaches that). A stream that inflates past the cap is treated as
/// "no embedded profile" — the caller falls back to the class-based
/// default profile, exactly as for a corrupt or absent chunk.
const MAX_ICC_PROFILE_BYTES: usize = 16 * 1024 * 1024;

/// Source-image colour class — used by the caller to pick the fallback
/// ICC profile when the source carries none.
///
/// PNG colour types map as follows (PNG 1.2 §4.1.1):
/// * `0` (gray), `4` (gray + alpha) → [`Self::Gray`]
/// * `2` (RGB), `6` (RGBA) → [`Self::Rgb`]
/// * `3` (indexed/palette) → [`Self::Rgb`] — the palette entries are
///   sRGB triplets per PNG 1.2 §10.1, so an sRGB fallback is appropriate
///   even though the on-disk bytes are 8-bit indices.
///
/// JPEG SOF marker `Nf` (number of components) maps:
/// * `1` → [`Self::Gray`]
/// * `3` → [`Self::Rgb`] (YCbCr decoded to RGB at view time)
/// * `4` → [`Self::Cmyk`] (rare; Photoshop-style ICC-tagged CMYK)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceColorClass {
    /// Single-channel grayscale.
    Gray,
    /// Three-channel additive RGB (or PNG palette, which is sRGB-encoded).
    Rgb,
    /// Four-channel subtractive CMYK (rare JPEG variant).
    Cmyk,
}

impl SourceColorClass {
    /// How many components the matching ICC profile must declare in its
    /// `/N` entry — PDF readers reject mismatches.
    #[must_use]
    pub const fn n_components(self) -> i32 {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }
}

/// Result of sniffing a source image for ICC + colour-class metadata.
#[derive(Clone, Debug)]
pub struct IccSniff {
    /// Source-image colour class derived from PNG `IHDR` / JPEG `SOFn`.
    pub class: SourceColorClass,
    /// The decoded ICC profile bytes when the source carried an
    /// embedded one (PNG `iCCP` zlib-decompressed; JPEG APP2 segments
    /// concatenated). `None` when no profile is present — the caller
    /// substitutes a bundled fallback.
    pub embedded_icc: Option<Vec<u8>>,
    /// Issue 358 — PNG `gAMA` chunk value (file gamma × 100 000; PNG
    /// 1.2 §11.3.3.2). `Some(45455)` is the value the PNG spec
    /// recommends for sRGB-encoded samples. `None` for JPEG sources
    /// and PNGs without the chunk. A declared `0` is invalid per the
    /// spec and is dropped at parse time.
    pub gama: Option<u32>,
    /// Issue 358 — PNG `cHRM` chunk values (each × 100 000; PNG 1.2
    /// §11.3.3.1) in on-disk order: white-x, white-y, red-x, red-y,
    /// green-x, green-y, blue-x, blue-y. `None` for JPEG sources and
    /// PNGs without the chunk.
    pub chrm: Option<[u32; 8]>,
    /// Issue 358 — `true` when the PNG carried an `sRGB` chunk (PNG
    /// 1.2 §11.3.3.5). The chunk's rendering-intent byte is not
    /// preserved — its presence alone declares the samples are
    /// sRGB-encoded, which (per the spec's precedence rules) makes
    /// any accompanying `gAMA` / `cHRM` purely informational.
    pub srgb: bool,
}

/// Sniff PNG metadata.
///
/// Walks the PNG chunk stream once. Always reads `IHDR` (mandatory
/// first chunk; PNG 1.2 §11.2.2) to extract the colour type. If an
/// `iCCP` chunk is encountered before `IDAT` it is zlib-decompressed
/// and returned. Malformed inputs (truncated chunk, bad CRC ignored —
/// we trust the `image` crate to have rejected it already, mismatched
/// chunk lengths) yield `None` for the ICC field and a best-effort
/// colour class; the caller already validated the image with the
/// `image` crate before calling this.
///
/// `bytes` is expected to start with the 8-byte PNG signature; if
/// not, returns `None` so the caller treats the file as un-sniffable
/// (the bundled fallback is still applied — `class` falls back to
/// [`SourceColorClass::Rgb`]).
#[must_use]
pub fn sniff_png(bytes: &[u8]) -> Option<IccSniff> {
    // 8-byte PNG signature.
    if bytes.len() < 8 || bytes[0..8] != [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let mut i = 8;
    let mut class = SourceColorClass::Rgb;
    let mut embedded: Option<Vec<u8>> = None;
    let mut have_ihdr = false;
    let mut gama: Option<u32> = None;
    let mut chrm: Option<[u32; 8]> = None;
    let mut srgb = false;
    while i + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let chunk_type = &bytes[i + 4..i + 8];
        let body_start = i + 8;
        let body_end = body_start.checked_add(len)?;
        if body_end + 4 > bytes.len() {
            // Truncated chunk — bail out with what we have.
            break;
        }
        let body = &bytes[body_start..body_end];
        match chunk_type {
            b"IHDR" => {
                // IHDR layout: width(4) height(4) bit_depth(1)
                // color_type(1) compression(1) filter(1) interlace(1).
                if body.len() >= 13 {
                    let color_type = body[9];
                    class = png_color_class(color_type);
                    have_ihdr = true;
                }
            }
            b"iCCP" => {
                // Profile name: 1-79 bytes Latin-1, terminated by `\0`.
                // Then 1 byte compression method (must be 0 = DEFLATE).
                // Then the zlib stream containing the raw ICC bytes.
                if let Some(nul) = body.iter().position(|&b| b == 0) {
                    if body.len() > nul + 2 {
                        let method = body[nul + 1];
                        if method == 0 {
                            let zlib = &body[nul + 2..];
                            // Bounded inflate: a malicious `iCCP` chunk can
                            // be a decompression bomb. Past the cap we treat
                            // it as "no profile" (Err arm ignored).
                            if let Ok(icc) =
                                decompress_to_vec_zlib_with_limit(zlib, MAX_ICC_PROFILE_BYTES)
                            {
                                embedded = Some(icc);
                            }
                        }
                    }
                }
            }
            b"gAMA" => {
                // Issue 358 — fixed 4-byte payload: file gamma ×
                // 100 000 big-endian. A declared zero is invalid (PNG
                // 1.2 §11.3.3.2 — "a gamma of 0.0 is meaningless")
                // and is treated as chunk-absent.
                if body.len() >= 4 {
                    let v = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    if v != 0 {
                        gama = Some(v);
                    }
                }
            }
            b"cHRM" => {
                // Issue 358 — fixed 32-byte payload: 8 big-endian
                // u32 chromaticity coordinates × 100 000 (white-x,
                // white-y, red-x, red-y, green-x, green-y, blue-x,
                // blue-y). Plausibility (non-degenerate primaries,
                // non-zero y values) is validated by the conversion
                // layer, not here — the sniffer stays a pure reader.
                if body.len() >= 32 {
                    let mut vals = [0u32; 8];
                    for (k, v) in vals.iter_mut().enumerate() {
                        let o = k * 4;
                        *v = u32::from_be_bytes([body[o], body[o + 1], body[o + 2], body[o + 3]]);
                    }
                    chrm = Some(vals);
                }
            }
            b"sRGB" => {
                // Issue 358 — 1-byte rendering intent. Presence alone
                // declares sRGB-encoded samples; the intent byte does
                // not affect sample interpretation, so we record only
                // the flag.
                if !body.is_empty() {
                    srgb = true;
                }
            }
            b"IDAT" => {
                // First pixel chunk — `iCCP` / `gAMA` / `cHRM` /
                // `sRGB` MUST precede IDAT per the PNG spec, so we
                // can stop scanning ancillary chunks here. Bailing
                // early keeps the walk O(header size).
                break;
            }
            b"IEND" => break,
            _ => {}
        }
        // Advance past body + 4-byte CRC.
        i = body_end + 4;
    }
    if !have_ihdr {
        // Image lacks a parsable IHDR — be conservative and don't
        // pretend to know the class. Return None so the caller can
        // fall back to the default-RGB path without claiming to
        // have sniffed anything.
        return None;
    }
    Some(IccSniff {
        class,
        embedded_icc: embedded,
        gama,
        chrm,
        srgb,
    })
}

/// Map a PNG `IHDR.color_type` byte to the engine's colour class.
const fn png_color_class(color_type: u8) -> SourceColorClass {
    match color_type {
        0 | 4 => SourceColorClass::Gray, // grayscale / gray + alpha
        // 2 = RGB, 3 = indexed (palette is sRGB-encoded), 6 = RGBA.
        _ => SourceColorClass::Rgb,
    }
}

/// Sniff JPEG metadata.
///
/// Walks the JPEG marker chain looking for:
///
/// 1. APP2 segments whose payload begins with `ICC_PROFILE\0` — their
///    payload slices are concatenated in `seq_no` order to recover the
///    full ICC profile.
/// 2. The Start-Of-Frame marker (`SOF0..SOF15` modulo the non-SOF
///    holes `C4`/`C8`/`CC`) — `Nf` (the number of components) gives
///    the colour class: 1 = Gray, 3 = RGB, 4 = CMYK.
///
/// Mirrors the segment walker in `super::read_jpeg_dimensions` (the
/// private helper used by [`super::decode`]) — kept as a sibling
/// rather than a refactor so the two helpers stay auditable
/// independently (this one is metadata-only; the dimension walker is
/// hot-path on every embed).
///
/// Returns `None` if the bytes are not a valid JPEG header.
#[must_use]
pub fn sniff_jpeg(bytes: &[u8]) -> Option<IccSniff> {
    if bytes.len() < 3 || bytes[0] != 0xFF || bytes[1] != 0xD8 || bytes[2] != 0xFF {
        return None;
    }
    let mut i = 2;
    // APP2 chunks: (seq_no, payload).
    let mut icc_chunks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut class = SourceColorClass::Rgb;
    let mut have_sof = false;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        // Skip 0xFF fill bytes.
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        // Stand-alone markers (no length / payload).
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            if marker == 0xD9 {
                break;
            }
            continue;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let seg_len = ((bytes[i] as usize) << 8) | bytes[i + 1] as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[i + 2..i + seg_len];
        let is_sof =
            (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if is_sof && payload.len() >= 6 {
            // payload: precision(1) height(2) width(2) Nf(1) ...
            let nf = payload[5];
            class = match nf {
                1 => SourceColorClass::Gray,
                4 => SourceColorClass::Cmyk,
                _ => SourceColorClass::Rgb,
            };
            have_sof = true;
        } else if marker == 0xE2 && payload.len() > 14 {
            // APP2 — check for the ICC_PROFILE signature.
            // Signature (12 bytes including the NUL terminator).
            if &payload[..12] == b"ICC_PROFILE\0" {
                let seq = payload[12];
                // payload[13] = total (used only for diagnostics)
                let chunk = payload[14..].to_vec();
                icc_chunks.push((seq, chunk));
            }
        }
        // Hitting SOS (0xDA) starts the entropy-coded compressed scan;
        // any remaining ICC chunks were emitted before it per the ICC
        // JPEG embedding spec. Continuing past SOS would require
        // parsing entropy-coded data, which we don't need to do.
        if marker == 0xDA {
            break;
        }
        i += seg_len;
    }
    if !have_sof {
        return None;
    }
    let embedded = assemble_icc_chunks(icc_chunks);
    Some(IccSniff {
        class,
        embedded_icc: embedded,
        // JPEG has no gAMA / cHRM / sRGB equivalents — colour
        // management is APP2-ICC-or-nothing (Issue 358).
        gama: None,
        chrm: None,
        srgb: false,
    })
}

/// Sort the gathered APP2 chunks by their 1-based `seq_no` and
/// concatenate. Returns `None` when the chunk list is empty or when
/// the sequence has gaps / duplicates (defensive — a real ICC encoder
/// produces a contiguous `1..=total` run; anything else is a sign of
/// corruption and we'd rather fall back than embed a half-profile).
fn assemble_icc_chunks(mut chunks: Vec<(u8, Vec<u8>)>) -> Option<Vec<u8>> {
    if chunks.is_empty() {
        return None;
    }
    chunks.sort_by_key(|(seq, _)| *seq);
    // Sanity-check the sequence: must run 1, 2, 3, ... without gaps.
    for (i, (seq, _)) in chunks.iter().enumerate() {
        let expected = u8::try_from(i + 1).ok()?;
        if *seq != expected {
            return None;
        }
    }
    let total: usize = chunks.iter().map(|(_, c)| c.len()).sum();
    let mut out = Vec::with_capacity(total);
    for (_, c) in chunks {
        out.extend_from_slice(&c);
    }
    Some(out)
}

/// Sniff WebP metadata (GH #50).
///
/// WebP's container is RIFF: the 12-byte header `"RIFF" <u32 LE
/// payload size> "WEBP"`, then a stream of chunks, each a 4-byte
/// ASCII tag + a little-endian `u32` size + that many payload bytes,
/// **padded to an even length** (a chunk whose declared size is odd
/// is followed by one `0x00` byte before the next chunk header).
/// Note the endianness flip against PNG: RIFF is little-endian
/// throughout, PNG is big-endian throughout.
///
/// Only the *extended* format carries metadata. A simple-format file
/// is `RIFF….WEBP` followed directly by a single `VP8 ` (lossy) or
/// `VP8L` (lossless) bitstream chunk and nothing else — there is no
/// room in that shape for a profile, so it is not a malformed file,
/// it is a file that definitively has none. An extended file leads
/// with a `VP8X` chunk, and `ICCP` — when present — is the chunk
/// immediately after it, always ahead of the image data (WebP
/// container spec, "Extended File Format").
///
/// Returns:
///
/// * `Some` with `embedded_icc: Some(bytes)` — an `ICCP` chunk was
///   found and its payload is returned verbatim (unlike PNG's `iCCP`
///   the payload is **not** compressed, so there is no inflate step
///   and no decompression-bomb surface).
/// * `None` — everything else: not a RIFF/WebP container, a
///   simple-format file, an extended file with no `ICCP`, or any
///   malformed / truncated container. `None` is the same answer
///   `sniff_png` gives for an un-sniffable file and the caller
///   handles it identically (bundled sRGB fallback).
///
/// The `class` on a successful sniff is always
/// [`SourceColorClass::Rgb`]: WebP has no grayscale or CMYK mode —
/// every WebP decodes to RGB(A) — so unlike PNG's `IHDR` and JPEG's
/// `SOFn` there is no colour class to read off the container, and a
/// `None` return costs the caller nothing (its fallback class is
/// `Rgb` anyway). The PNG-only `gama` / `chrm` / `srgb` fields are
/// likewise always `None` / `false`: WebP has no equivalent chunks.
///
/// ## Robustness
///
/// This is an untrusted-input path. Every arithmetic step is
/// checked, every slice is bounds-guarded against **both** the
/// buffer length and the RIFF header's declared payload size, and
/// any inconsistency (chunk running past the end, a desynchronised
/// walk caused by missing pad bytes, a zero-length `ICCP`) returns
/// `None` rather than a partial profile. There is no allocation
/// before the payload's bounds are proven.
#[must_use]
pub fn sniff_webp(bytes: &[u8]) -> Option<IccSniff> {
    // 12-byte RIFF/WEBP container header.
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    // The RIFF size field counts everything after it — the 4-byte
    // `WEBP` form type plus the whole chunk stream. Walk to whichever
    // of the declared and the real end comes first: a file truncated
    // in transit must not be read past its buffer, and a file that
    // understates its size must not have trailing bytes treated as
    // chunks.
    let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let end = declared.checked_add(8)?.min(bytes.len());
    let mut i = 12;
    let mut first_chunk = true;
    while i + 8 <= end {
        let tag = &bytes[i..i + 4];
        let size =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let body_start = i + 8;
        let body_end = body_start.checked_add(size)?;
        if body_end > end {
            // Chunk declares more bytes than the container holds —
            // truncated or hostile. Nothing from here on is
            // trustworthy.
            return None;
        }
        if first_chunk && tag != b"VP8X" {
            // Simple format (`VP8 ` / `VP8L`) — no metadata chunks
            // exist in this shape, so there is no profile to find.
            // Anything else in first position is not a WebP we
            // recognise.
            return None;
        }
        first_chunk = false;
        match tag {
            b"ICCP" => {
                if size == 0 {
                    // A declared-but-empty profile is not a profile.
                    return None;
                }
                return Some(IccSniff {
                    class: SourceColorClass::Rgb,
                    embedded_icc: Some(bytes[body_start..body_end].to_vec()),
                    gama: None,
                    chrm: None,
                    srgb: false,
                });
            }
            // Image data reached. `ICCP` must precede it per the
            // container spec, so there is none — stop rather than
            // scan a multi-megabyte bitstream for a tag that cannot
            // legally appear after this point.
            b"ALPH" | b"VP8 " | b"VP8L" | b"ANIM" | b"ANMF" => return None,
            _ => {}
        }
        // Chunks are padded to an even length: an odd declared size
        // is followed by one padding byte. `body_start` is always
        // even (12 + 8k), so the padding parity is the size's.
        i = body_end + (size & 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// 1×1 RGB PNG, no iCCP — `image::ImageBuffer::write_to` produces
    /// a tiny opaque PNG with only the mandatory chunks (IHDR / IDAT /
    /// IEND), no colour-management ancillary chunks.
    fn synth_png_rgb_no_iccp() -> Vec<u8> {
        use image::{ImageBuffer, Rgb};
        let img = ImageBuffer::from_pixel(1, 1, Rgb([10u8, 20, 30]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// 1×1 grayscale PNG, no iCCP. Source colour-type is 0 (gray); the
    /// sniffer must classify this as `Gray`.
    fn synth_png_gray_no_iccp() -> Vec<u8> {
        use image::{ImageBuffer, Luma};
        let img = ImageBuffer::from_pixel(1, 1, Luma([128u8]));
        let mut out = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// Hand-built PNG with a synthetic `iCCP` chunk. Profile name
    /// "x", compression 0, zlib-compressed payload = the literal
    /// bytes `b"hello icc"`. Validates the iCCP walker decodes the
    /// zlib stream end-to-end.
    fn synth_png_with_iccp_payload(payload: &[u8]) -> Vec<u8> {
        // Start with a plain 1×1 RGB PNG.
        let base = synth_png_rgb_no_iccp();
        // Find IDAT and splice an iCCP chunk in front of it.
        let idat_off = find_chunk_offset(&base, b"IDAT").expect("synthetic PNG has IDAT");
        // Compress `payload` with the engine's zlib encoder.
        let zlib = otisk_deflate::encode(payload);
        // iCCP body: name "x" + \0 + 0x00 (DEFLATE) + zlib stream.
        let mut body = Vec::new();
        body.push(b'x');
        body.push(0);
        body.push(0);
        body.extend_from_slice(&zlib);
        // Chunk header: length (BE) + type + body + CRC32(type+body).
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
        chunk.extend_from_slice(b"iCCP");
        chunk.extend_from_slice(&body);
        // CRC32 over (type + body) per PNG spec.
        let mut crc_input = Vec::with_capacity(4 + body.len());
        crc_input.extend_from_slice(b"iCCP");
        crc_input.extend_from_slice(&body);
        let crc = crc32(&crc_input);
        chunk.extend_from_slice(&crc.to_be_bytes());
        let mut out = Vec::with_capacity(base.len() + chunk.len());
        out.extend_from_slice(&base[..idat_off - 8]); // up to start of IDAT len field
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&base[idat_off - 8..]);
        out
    }

    /// Find the byte offset of the chunk body (first byte after the
    /// 4-byte type field) for the named chunk. Returns the offset of
    /// the first body byte; the chunk's length field starts at
    /// `offset - 8`. None when the chunk isn't present.
    fn find_chunk_offset(bytes: &[u8], chunk: &[u8; 4]) -> Option<usize> {
        let mut i = 8;
        while i + 8 <= bytes.len() {
            let len =
                u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
            if &bytes[i + 4..i + 8] == chunk {
                return Some(i + 8);
            }
            i = i + 8 + len + 4;
        }
        None
    }

    /// CRC-32 (IEEE 802.3) — the polynomial PNG uses. Pure-Rust
    /// reference implementation; only used by the test helper above.
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// 4×5 RGB JPEG, no APP2 ICC. Stock JPEG encoder output from the
    /// `image` crate — emits APP0 (JFIF) but no APP2.
    fn synth_jpeg_rgb_no_icc() -> Vec<u8> {
        use image::{ImageBuffer, Rgb};
        let img = ImageBuffer::from_pixel(4, 5, Rgb([100u8, 150, 200]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    /// Take a plain JPEG and splice a single APP2 ICC_PROFILE segment
    /// in front of the SOF marker. Real-world ICC-tagged JPEGs split
    /// the profile across multiple APP2s when it exceeds ~65 KB; the
    /// single-chunk case is the most common and the one this helper
    /// exercises. The multi-chunk concatenation path is covered by
    /// the dedicated `jpeg_multi_app2_segments_concat_in_seq_order`
    /// test below.
    fn synth_jpeg_with_app2(profile: &[u8]) -> Vec<u8> {
        let base = synth_jpeg_rgb_no_icc();
        // Build the APP2 segment payload: 12-byte signature
        // "ICC_PROFILE\0" + seq + total + profile chunk.
        let mut payload = Vec::new();
        payload.extend_from_slice(b"ICC_PROFILE\0");
        payload.push(1); // seq_no
        payload.push(1); // total
        payload.extend_from_slice(profile);
        // Segment: FF E2 <len_hi> <len_lo> <payload>. `len` counts
        // itself (2 bytes) + payload.
        let seg_len = payload.len() + 2;
        let mut seg = Vec::with_capacity(seg_len + 2);
        seg.push(0xFF);
        seg.push(0xE2);
        seg.push(((seg_len >> 8) & 0xFF) as u8);
        seg.push((seg_len & 0xFF) as u8);
        seg.extend_from_slice(&payload);
        // Splice immediately after the SOI (FF D8) — APP2 can land
        // anywhere among the leading APPn segments.
        let mut out = Vec::with_capacity(base.len() + seg.len());
        out.extend_from_slice(&base[..2]);
        out.extend_from_slice(&seg);
        out.extend_from_slice(&base[2..]);
        out
    }

    /// Build a JPEG that splits a profile across two APP2 segments
    /// emitted out of seq_no order. The parser must concatenate them
    /// back together in seq order (1 then 2).
    fn synth_jpeg_with_two_app2_out_of_order(part1: &[u8], part2: &[u8]) -> Vec<u8> {
        let base = synth_jpeg_rgb_no_icc();
        let mut prefix = Vec::new();
        prefix.extend_from_slice(&base[..2]); // SOI
                                              // Emit the seq=2 segment first.
        for (seq, total, part) in [(2u8, 2u8, part2), (1u8, 2u8, part1)] {
            let mut payload = Vec::new();
            payload.extend_from_slice(b"ICC_PROFILE\0");
            payload.push(seq);
            payload.push(total);
            payload.extend_from_slice(part);
            let seg_len = payload.len() + 2;
            prefix.push(0xFF);
            prefix.push(0xE2);
            prefix.push(((seg_len >> 8) & 0xFF) as u8);
            prefix.push((seg_len & 0xFF) as u8);
            prefix.extend_from_slice(&payload);
        }
        prefix.extend_from_slice(&base[2..]);
        prefix
    }

    #[test]
    fn png_rgb_without_iccp_returns_rgb_no_profile() {
        let png = synth_png_rgb_no_iccp();
        let sniff = sniff_png(&png).expect("PNG IHDR sniff");
        assert_eq!(sniff.class, SourceColorClass::Rgb);
        assert!(sniff.embedded_icc.is_none(), "no iCCP present");
        // Issue 358 — chunk-free PNG: no colour-management hints.
        assert_eq!(sniff.gama, None);
        assert_eq!(sniff.chrm, None);
        assert!(!sniff.srgb);
    }

    /// Issue 358 — `gAMA` / `cHRM` / `sRGB` chunks parse into the
    /// sniff verbatim (values pinned), and a zero `gAMA` is treated
    /// as chunk-absent (invalid per PNG 1.2 §11.3.3.2).
    #[test]
    fn issue_358_gama_chrm_srgb_chunks_parse() {
        let base = synth_png_rgb_no_iccp();
        let idat_off = find_chunk_offset(&base, b"IDAT").expect("IDAT");
        let splice = |chunks: &[(&[u8; 4], Vec<u8>)]| -> Vec<u8> {
            let mut spliced = Vec::new();
            for (ty, body) in chunks {
                spliced.extend_from_slice(&(body.len() as u32).to_be_bytes());
                spliced.extend_from_slice(*ty);
                spliced.extend_from_slice(body);
                let mut crc_in = Vec::new();
                crc_in.extend_from_slice(*ty);
                crc_in.extend_from_slice(body);
                spliced.extend_from_slice(&crc32(&crc_in).to_be_bytes());
            }
            let mut out = Vec::new();
            out.extend_from_slice(&base[..idat_off - 8]);
            out.extend_from_slice(&spliced);
            out.extend_from_slice(&base[idat_off - 8..]);
            out
        };
        let mut chrm_body = Vec::new();
        for v in [
            31_270u32, 32_900, 68_000, 32_000, 26_500, 69_000, 15_000, 6_000,
        ] {
            chrm_body.extend_from_slice(&v.to_be_bytes());
        }
        let png = splice(&[
            (b"gAMA", 100_000u32.to_be_bytes().to_vec()),
            (b"cHRM", chrm_body),
            (b"sRGB", vec![0]),
        ]);
        let sniff = sniff_png(&png).expect("sniff");
        assert_eq!(sniff.gama, Some(100_000));
        assert_eq!(
            sniff.chrm,
            Some([31_270, 32_900, 68_000, 32_000, 26_500, 69_000, 15_000, 6_000])
        );
        assert!(sniff.srgb);
        // Invalid zero gamma → dropped.
        let png_zero = splice(&[(b"gAMA", 0u32.to_be_bytes().to_vec())]);
        let sniff_zero = sniff_png(&png_zero).expect("sniff");
        assert_eq!(sniff_zero.gama, None, "gAMA = 0 is invalid → ignored");
    }

    #[test]
    fn png_gray_without_iccp_returns_gray_no_profile() {
        let png = synth_png_gray_no_iccp();
        let sniff = sniff_png(&png).expect("PNG IHDR sniff");
        assert_eq!(sniff.class, SourceColorClass::Gray);
        assert!(sniff.embedded_icc.is_none());
    }

    #[test]
    fn png_iccp_zlib_payload_round_trips() {
        let payload: &[u8] = b"this is not a real ICC, just a marker";
        let png = synth_png_with_iccp_payload(payload);
        let sniff = sniff_png(&png).expect("PNG sniff");
        let icc = sniff.embedded_icc.expect("iCCP must round-trip");
        assert_eq!(icc, payload, "zlib-decoded iCCP payload mismatch");
    }

    #[test]
    fn jpeg_rgb_without_icc_returns_rgb_no_profile() {
        let jpeg = synth_jpeg_rgb_no_icc();
        let sniff = sniff_jpeg(&jpeg).expect("JPEG SOF sniff");
        assert_eq!(sniff.class, SourceColorClass::Rgb);
        assert!(sniff.embedded_icc.is_none());
    }

    #[test]
    fn jpeg_single_app2_icc_segment_extracts_profile() {
        let profile: &[u8] = b"a-mini-icc-blob";
        let jpeg = synth_jpeg_with_app2(profile);
        let sniff = sniff_jpeg(&jpeg).expect("JPEG sniff");
        let icc = sniff.embedded_icc.expect("APP2 ICC must be detected");
        assert_eq!(icc, profile);
    }

    #[test]
    fn jpeg_multi_app2_segments_concat_in_seq_order() {
        let part1: &[u8] = b"AAAA";
        let part2: &[u8] = b"BBBBB";
        let jpeg = synth_jpeg_with_two_app2_out_of_order(part1, part2);
        let sniff = sniff_jpeg(&jpeg).expect("JPEG sniff");
        let icc = sniff.embedded_icc.expect("multi-APP2 ICC must be detected");
        // seq=1 then seq=2 — even though the emit order was reversed.
        let mut expected = Vec::new();
        expected.extend_from_slice(part1);
        expected.extend_from_slice(part2);
        assert_eq!(icc, expected);
    }
    // ---------------------------------------------------------------
    // GH #50 — WebP `ICCP`
    // ---------------------------------------------------------------

    /// 2×3 opaque WebP, VP8L lossless, *simple* container: `RIFF` +
    /// `WEBP` + a single `VP8L` chunk. This is exactly what the
    /// `image` crate's WebP encoder emits — it has no extended-format
    /// writer — so it doubles as the "real encoder output" case.
    fn synth_webp_simple() -> Vec<u8> {
        use image::{ImageBuffer, Rgb};
        let img = ImageBuffer::from_pixel(2, 3, Rgb([10u8, 200, 30]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::WebP)
            .unwrap();
        out
    }

    /// One RIFF chunk: 4-byte tag, little-endian `u32` size, payload,
    /// and the pad byte an odd size requires. `pad` = false omits the
    /// padding, which is the malformed shape the walker must survive.
    fn riff_chunk(tag: &[u8; 4], body: &[u8], pad: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len() + 1);
        out.extend_from_slice(tag);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if pad && body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    /// Wrap a chunk stream in the 12-byte `RIFF`/`WEBP` header with a
    /// correct size field.
    fn riff_webp(chunks: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + chunks.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((chunks.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(chunks);
        out
    }

    /// The 10-byte `VP8X` body: a feature-flag byte, 3 reserved
    /// bytes, then canvas width−1 and height−1 as 24-bit
    /// little-endian. `0x20` is the ICC-profile flag bit.
    fn vp8x_body(flags: u8, w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![flags, 0, 0, 0];
        b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        b
    }

    /// Re-wrap the simple-container WebP above as an *extended*
    /// (`VP8X`) file carrying `icc` in an `ICCP` chunk — the shape
    /// `cwebp -metadata icc` produces. The bitstream chunk is lifted
    /// verbatim out of the simple file, so the pixels are unchanged.
    fn synth_webp_with_iccp(icc: &[u8]) -> Vec<u8> {
        let simple = synth_webp_simple();
        // The simple file's single chunk starts at offset 12.
        let bitstream = &simple[12..];
        let mut chunks = riff_chunk(b"VP8X", &vp8x_body(0x20, 2, 3), true);
        chunks.extend_from_slice(&riff_chunk(b"ICCP", icc, true));
        chunks.extend_from_slice(bitstream);
        riff_webp(&chunks)
    }

    #[test]
    fn webp_iccp_payload_is_returned_verbatim() {
        // Odd length on purpose: the chunk needs a pad byte, and the
        // profile must come back without it.
        let profile: &[u8] = b"a-mini-icc-blob-odd";
        assert_eq!(profile.len() % 2, 1);
        let webp = synth_webp_with_iccp(profile);
        let sniff = sniff_webp(&webp).expect("ICCP must be detected");
        assert_eq!(sniff.class, SourceColorClass::Rgb);
        assert_eq!(
            sniff.embedded_icc.as_deref(),
            Some(profile),
            "ICCP payload must survive verbatim — RIFF payloads are uncompressed",
        );
        // WebP has no PNG-style colour-management chunks.
        assert_eq!(sniff.gama, None);
        assert_eq!(sniff.chrm, None);
        assert!(!sniff.srgb);
        // The extended container the helper built must still be a
        // WebP the engine decodes, or the fixture would be proving
        // nothing about real files.
        assert!(crate::is_webp(&webp));
        crate::decode(&webp).expect("VP8X + ICCP + VP8L must decode");
    }

    /// A chunk after `ICCP` must not disturb the result — the walk
    /// returns at the first `ICCP` it sees.
    #[test]
    fn webp_iccp_found_before_the_bitstream_chunk() {
        let profile: &[u8] = b"even-length-icc!";
        assert_eq!(profile.len() % 2, 0);
        let webp = synth_webp_with_iccp(profile);
        assert_eq!(
            sniff_webp(&webp).and_then(|s| s.embedded_icc).as_deref(),
            Some(profile),
        );
    }

    /// The regression that matters most: GH #33's fixtures are all
    /// untagged, and a WebP without an `ICCP` must sniff to `None` so
    /// the caller's bundled-sRGB fallback runs exactly as before.
    #[test]
    fn webp_without_iccp_sniffs_to_none() {
        // Simple container — a lossy/lossless file with no VP8X.
        assert!(sniff_webp(&synth_webp_simple()).is_none());
        // Extended container, ICC flag clear, no ICCP chunk.
        let simple = synth_webp_simple();
        let mut chunks = riff_chunk(b"VP8X", &vp8x_body(0x00, 2, 3), true);
        chunks.extend_from_slice(&simple[12..]);
        assert!(sniff_webp(&riff_webp(&chunks)).is_none());
    }

    /// Non-WebP bytes never sniff — including a RIFF file that is not
    /// a WebP at all (a WAVE), which the `is_webp` guard also refuses.
    #[test]
    fn webp_sniff_refuses_non_webp_containers() {
        assert!(sniff_webp(&synth_png_rgb_no_iccp()).is_none());
        assert!(sniff_webp(&synth_jpeg_rgb_no_icc()).is_none());
        assert!(sniff_webp(b"").is_none());
        assert!(sniff_webp(b"RIFF").is_none());
        let mut wave = Vec::from(*b"RIFF\x24\x00\x00\x00WAVEfmt ");
        wave.extend_from_slice(&[0u8; 16]);
        assert!(sniff_webp(&wave).is_none());
    }

    /// Malformed RIFF must return `None`, never panic — this parser
    /// is fed by untrusted files.
    #[test]
    fn webp_malformed_riff_returns_none_without_panicking() {
        let profile: &[u8] = b"icc-payload-here";
        let good = synth_webp_with_iccp(profile);

        // 1. Truncated mid-chunk: every prefix of a valid file either
        //    finds the profile whole or gives up.
        for cut in 0..good.len() {
            let got = sniff_webp(&good[..cut]);
            if let Some(s) = got {
                assert_eq!(s.embedded_icc.as_deref(), Some(profile));
            }
        }

        // 2. `ICCP` whose declared size runs past EOF.
        let mut past_eof = riff_chunk(b"VP8X", &vp8x_body(0x20, 2, 3), true);
        past_eof.extend_from_slice(b"ICCP");
        past_eof.extend_from_slice(&u32::MAX.to_le_bytes());
        past_eof.extend_from_slice(b"only-a-few-bytes");
        assert!(sniff_webp(&riff_webp(&past_eof)).is_none());

        // 3. An odd-length chunk ahead of `ICCP` that omits its pad
        //    byte: the walk desynchronises and must bail rather than
        //    hand back whatever the shifted read produced.
        let mut unpadded = riff_chunk(b"VP8X", &vp8x_body(0x20, 2, 3), true);
        unpadded.extend_from_slice(&riff_chunk(b"EXIF", b"odd", false));
        unpadded.extend_from_slice(&riff_chunk(b"ICCP", profile, true));
        assert!(sniff_webp(&riff_webp(&unpadded)).is_none());

        // 4. A lossy `VP8 ` file with no `VP8X` at all — a valid
        //    simple-format file that definitively carries no profile.
        let mut lossy = riff_chunk(b"VP8 ", &[0u8; 16], true);
        lossy.extend_from_slice(&riff_chunk(b"ICCP", profile, true));
        assert!(
            sniff_webp(&riff_webp(&lossy)).is_none(),
            "the simple container has no metadata section; a trailing ICCP is not one",
        );

        // 5. A RIFF size field far larger than the buffer must not
        //    let the walk read past the slice.
        let mut lying = good.clone();
        lying[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let _ = sniff_webp(&lying);

        // 6. Declared-but-empty `ICCP`.
        let mut empty = riff_chunk(b"VP8X", &vp8x_body(0x20, 2, 3), true);
        empty.extend_from_slice(&riff_chunk(b"ICCP", b"", true));
        assert!(sniff_webp(&riff_webp(&empty)).is_none());

        // 7. Byte-flip sweep over a valid file: no input may panic.
        for pos in 0..good.len() {
            let mut mutated = good.clone();
            mutated[pos] ^= 0xFF;
            let _ = sniff_webp(&mutated);
        }
    }
}
