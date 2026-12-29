//! Image decoding: turns the bytes an asset resolver returned for an
//! `<img src="...">` into a [`DecodedImage`] the PDF emitter (otisk-pdf)
//! can write directly and the raster preview can draw.
//!
//! * **JPEG passthrough.** The raw JPEG bytes go into the PDF stream
//!   with `/Filter /DCTDecode`; they are not decoded and re-encoded.
//!   Decoding would (a) lose information by re-quantising, (b) bloat the
//!   file, and (c) cost CPU per image, while PDF readers ingest JPEG
//!   directly. The SOF marker is still parsed for the intrinsic
//!   `(width, height)`, and the EXIF orientation is read.
//! * **PNG decode → DeviceRGB + optional SMask.** PNG cannot be embedded
//!   verbatim (its IDAT stream is *almost* `/FlateDecode`, but the PNG
//!   filter prelude needs a `/Predictor` entry, and a PNG may carry
//!   chunks PDF rejects). It is decoded via the `image` crate to RGB8 /
//!   RGBA8 and re-emitted as a `/DeviceRGB` image XObject; RGBA splits
//!   into a colour plane + an alpha-only `/DeviceGray` soft mask.
//!   Two shapes are kept at their source form instead: colour-type-3
//!   (paletted) PNGs embed as `/Indexed` with their PLTE palette, and
//!   1/2/4-bit grayscale as `/DeviceGray` at the source bit depth (see
//!   [`DecodedImage::Indexed`] / [`DecodedImage::LowBitGray`]).
//!   16-bit-per-channel PNGs are converted to 8-bit at decode time.
//! * **WebP decode → DeviceRGB + optional SMask.** WebP has no PDF
//!   filter of its own, so it takes the PNG route. Lossy (VP8) and
//!   lossless (VP8L) are both accepted; an **animated** WebP decodes to
//!   its FIRST frame, which is what a print engine can honestly do with
//!   a timeline.
//! * **SVG** is sniffed here but needs the HTML cascade and the
//!   document's fonts, so [`decode`] refuses it and the box-tree builder
//!   calls [`decode_svg`] instead, which produces a
//!   [`DecodedImage::Svg`] via otisk-svg.
//! * **PDF** (`<img src="logo.pdf">`) goes through [`decode_pdf`] and
//!   otisk-pdfsrc.
//!
//! An embedded ICC profile (PNG `iCCP`, JPEG APP2, WebP `ICCP`) is found
//! by [`icc_detect`] and embedded verbatim; an untagged image gets the
//! bundled sRGB profile. TIFF, AVIF, BMP and GIF fail the codec sniff
//! and surface `W0011 ImageLoadFailed`.
//!
//! ## Determinism
//!
//! Every decode path is integer arithmetic: PNG filters, and in
//! `image-webp` the arithmetic coder, VP8 IDCT and loop filter, VP8L
//! transforms and the YUV→RGB conversion (libwebp's fixed-point form).
//! The only floating point in `image-webp` outside tests is the
//! animation compositor, plain IEEE-754 `+ * /` that `wasm32` evaluates
//! identically. JPEG bytes pass through unmodified. So the same bytes
//! produce the same payload on every target, including
//! `wasm32-unknown-unknown`; `wasm_parity` covers WebP with the
//! `webp_photo` fixture.

use std::io::Cursor;

use thiserror::Error;

pub mod cache;
pub mod icc_detect;
pub mod png_color;
pub mod rgba;
mod svg_cache;

pub use icc_detect::{IccSniff, SourceColorClass};
/// The output-intent colour family [`decode_pdf`] checks a placed page
/// against, re-exported so callers need not depend on `otisk-pdfsrc`.
pub use otisk_pdfsrc::IntentSpace;
pub use png_color::{treatment_for_png, PngColorTreatment};
// Issue 234 (M3) — the straight-RGBA8 decode and the one CSS Masking 1
// coverage collapse both mask backends share. Re-exported at the crate
// root because `otisk-page` (raster preview) and `otisk-pdf` (soft-mask
// emit) are peers: neither may own it, and a `use otisk_image::…` in both
// is the proof they call the same function.
pub use rgba::{
    composite_coverage, coverage_of, coverage_plane, decode_to_rgba8, GrayPlane, MaskComposite,
    MaskCoverage, Rgba8Plane,
};

/// Maximum image dimension we'll accept. Defensive cap so a hostile
/// PNG header (`width = 0x7FFFFFFF`) cannot push the allocator into
/// gigabytes. 8192 px is well above any print-DPI image at A0 (the
/// 100-DPI A0 = 3370 × 4677 px upper bound on professional print).
/// PNGs above this cap fail decode with [`DecodeError::TooLarge`];
/// callers surface it as a non-fatal warning and skip the image.
pub const MAX_IMAGE_DIM: u32 = 8192;

/// PDF-ready decoded image — either a JPEG passthrough byte slice or
/// a decoded RGB/RGBA pixel buffer.
///
/// The variant tag picks the emit path:
///
/// * [`Self::Jpeg`] → `/Filter /DCTDecode`, stream body = `bytes`
///   verbatim. The width / height come from sniffing the JPEG SOF
///   marker — no full decode.
/// * [`Self::RgbDeviceRgb`] → `/Filter /FlateDecode`,
///   `/ColorSpace /DeviceRGB`, `/BitsPerComponent 8`. Optional
///   `smask_bytes` references an alpha-only `/DeviceGray` companion
///   stream when the source PNG had a non-trivial alpha channel.
/// * [`Self::Indexed`] (Issue 360) → `/Filter /FlateDecode`,
///   `/ColorSpace [/Indexed <base> <hival> <palette>]`,
///   `/BitsPerComponent` = the source bit depth (1/2/4/8). The
///   colour-type-3 PNG's index plane embeds verbatim — no palette
///   expansion, so an 8-bit paletted logo stays 1 byte/pixel
///   pre-flate instead of 3.
/// * [`Self::LowBitGray`] (Issue 360) → `/Filter /FlateDecode`,
///   `/ColorSpace /DeviceGray`, `/BitsPerComponent` = 1/2/4. A 1-bit
///   scan stays 1 bit/pixel instead of expanding to 24 bpp.
#[derive(Clone, Debug)]
pub enum DecodedImage {
    /// JPEG passthrough — the raw JPEG bytes are embedded with
    /// `/Filter /DCTDecode` so the PDF reader does the actual decode
    /// at viewing time. This is the load-bearing perf optimisation
    /// of the issue brief; decoding + re-encoding would be slow AND
    /// lossy.
    Jpeg {
        /// Verbatim JPEG bytes (begin with `FF D8 FF`).
        bytes: Vec<u8>,
        /// Intrinsic width in pixels — sniffed from the SOF marker.
        /// This is the **stored** (pre-orientation) sample width, i.e.
        /// the width of the JPEG raster as encoded. The
        /// orientation-corrected *display* width is exposed via
        /// [`DecodedImage::width`], which swaps the axes for the
        /// 90°/270° EXIF cases (orientations 5–8).
        width: u32,
        /// Intrinsic height in pixels — the **stored** sample height
        /// (see [`Self::Jpeg::width`]).
        height: u32,
        /// Issue 367 — EXIF Orientation tag value (1–8) read from the
        /// JPEG APP1/TIFF-IFD, or `1` (identity) when the segment is
        /// absent or malformed. Drives both the intrinsic-dimension
        /// swap ([`DecodedImage::width`] / [`DecodedImage::height`])
        /// and the paint-time placement CTM. The JPEG bytes themselves
        /// stay byte-for-byte passthrough — orientation is a placement
        /// transform, never a re-encode.
        orientation: u8,
    },
    /// Decoded RGB pixel plane embedded as `/DeviceRGB`. The
    /// `smask_bytes` field, when `Some`, is the alpha-only soft mask
    /// to embed as a sibling `/DeviceGray` image referenced from the
    /// parent's `/SMask` field — same pattern as the blurred-shadow
    /// path.
    RgbDeviceRgb {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Flate-compressed RGB samples (3 bytes/pixel, row-major).
        rgb_bytes: Vec<u8>,
        /// Optional flate-compressed alpha plane (1 byte/pixel) for
        /// transparent PNGs. `None` means the source had no alpha
        /// channel (8-bit RGB PNG) or the alpha was uniformly 255
        /// (in which case the optimiser still elides the SMask).
        smask_bytes: Option<Vec<u8>>,
    },
    /// Issue 360 — colour-type-3 (paletted) PNG kept in its source
    /// indexed form. The PLTE palette plus the packed index plane
    /// travel to the emitter, which writes
    /// `/ColorSpace [/Indexed <base> <hival> <palette-string>]` with
    /// `<base>` either the pooled `/ICCBased` profile (embedded
    /// `iCCP`, else the bundled sRGB fallback) or `/DeviceRGB`.
    ///
    /// PNGs with a `tRNS` chunk do NOT take this variant — alpha
    /// needs an `/SMask` companion, so they fall back to the
    /// RGBA-expansion path ([`Self::RgbDeviceRgb`]); see
    /// `decode_png_direct` for the documented v1 choice.
    ///
    /// Issue 358 interplay: when the PNG declares `gAMA` / `cHRM`
    /// chunks requiring sample conversion, the conversion is applied
    /// to the PALETTE ENTRIES (palette lookup is exact, so converting
    /// the ≤ 256 triples is raster-identical to converting every
    /// expanded pixel — and integer-LUT deterministic).
    Indexed {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Source bit depth — 1, 2, 4 or 8 bits per index.
        bits_per_component: u8,
        /// Raw RGB palette triples (`3 × (hival + 1)` bytes,
        /// `hival ≤ 255`). Issue 358 sample conversion (gAMA / cHRM)
        /// is already applied here when the source declared it.
        palette: Vec<u8>,
        /// Flate-compressed packed index plane. Row layout matches
        /// the PDF image-XObject expectation exactly: indices packed
        /// big-endian within each byte, every row padded to a byte
        /// boundary (the PNG scanline layout, minus filter bytes).
        index_bytes: Vec<u8>,
    },
    /// Issue 360 — low-bit (1/2/4) grayscale PNG kept at its source
    /// bit depth and embedded as `/DeviceGray`. 8-/16-bit grayscale
    /// stays on the RGBA-expansion path (byte-identical to pre-360
    /// output; revisit under a Phase-4 gray-ICC item).
    ///
    /// Only `Passthrough`-treatment sources take this variant —
    /// a gray PNG whose chunks demand Issue 358 sample conversion
    /// (`gAMA` / `cHRM` / gray `iCCP` TRC) falls back to the
    /// expansion path where the converter applies (packed sub-byte
    /// samples cannot index the 8-bit conversion LUTs losslessly).
    LowBitGray {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Source bit depth — 1, 2 or 4 bits per sample.
        bits_per_component: u8,
        /// Flate-compressed packed gray plane (same row layout
        /// contract as [`Self::Indexed::index_bytes`]).
        gray_bytes: Vec<u8>,
    },
    /// Issue 252 (Phase 8) — parsed SVG document.
    ///
    /// Carries a [`otisk_svg::SvgDocument`] (which owns the
    /// `usvg::Tree`). The PDF Form-XObject conversion is deferred to
    /// Issue 253+: this variant exists today so the codec sniff
    /// accepts SVG without surfacing `E0011 ImageLoadFailed`, and so
    /// the box-tree builder can route `<img src="*.svg">` through the
    /// standard dedup cache. The surface code that actually emits PDF
    /// content (Issue 253) will pattern-match on this variant and
    /// produce a Form XObject via `svg2pdf::to_chunk`.
    Svg(otisk_svg::SvgDocument),
    /// GH #79 — a **source PDF page**, placed as a Form XObject.
    ///
    /// The sibling of [`Self::Svg`]: vector, resolution-independent, and
    /// spliced into the output rather than rasterised. A brand manual
    /// ships its logo this way, which is why `<img src="logo.pdf">` has to
    /// work; see [`otisk_pdfsrc`] for the reader and
    /// `otisk_pdf::pdfimg_emit` for the splice.
    ///
    /// The raster-preview backend has no PDF rasteriser and none is
    /// available under `wasm32-unknown-unknown`, so the preview paints a
    /// placeholder instead — a **documented** degradation, listed in
    /// `docs/raster-preview.md`, never a silent one.
    Pdf(PdfCarrier),
}

/// A placed source-PDF page plus the page selection that produced it.
///
/// `Arc` so `DecodedImage: Clone` stays cheap — the placed page owns its
/// whole copied resource graph.
#[derive(Clone, Debug)]
pub struct PdfCarrier {
    /// The resolved page: box, `/Rotate`, resource graph, audit.
    pub placed: std::sync::Arc<otisk_pdfsrc::PlacedPage>,
    /// 0-based index of the page that was placed.
    pub page_index: usize,
    /// How many pages the source document has.
    pub page_count: usize,
}

impl PdfCarrier {
    /// Intrinsic width in CSS pixels.
    ///
    /// A PDF page box is in **points** (1/72 in) and a CSS pixel is
    /// 1/96 in, so the box is scaled by 96/72 — unlike SVG, where an
    /// unitless `width` attribute already means pixels. The result is
    /// rounded to an integer because the box tree stores intrinsic
    /// dimensions as `u32`; the aspect ratio layout derives from the pair
    /// is therefore quantised, exactly as it already is for
    /// `<img src="*.svg">`.
    #[must_use]
    pub fn pixel_width(&self) -> u32 {
        pt_to_css_px(self.placed.width_pt)
    }

    /// Intrinsic height in CSS pixels — see [`Self::pixel_width`].
    #[must_use]
    pub fn pixel_height(&self) -> u32 {
        pt_to_css_px(self.placed.height_pt)
    }
}

/// PDF points → CSS pixels, clamped to a usable integer.
fn pt_to_css_px(pt: f64) -> u32 {
    let px = pt * (96.0 / 72.0);
    if !px.is_finite() || px < 1.0 {
        return 1;
    }
    // `min` before the cast: an `as` cast from a float above `u32::MAX`
    // saturates rather than wrapping, but being explicit keeps the bound
    // visible next to `MAX_IMAGE_DIM`.
    px.round().min(f64::from(u32::MAX)) as u32
}

impl DecodedImage {
    /// Orientation-corrected **display** width in pixels — what layout
    /// must size the image box from.
    ///
    /// Issue 367: for a JPEG carrying an EXIF Orientation in the
    /// 90°/270° family (5–8) the stored sample axes are swapped, so the
    /// upright display width is the *stored height*. All other variants
    /// and orientations 1–4 return the stored width unchanged.
    #[must_use]
    pub fn width(&self) -> u32 {
        match self {
            DecodedImage::Jpeg {
                width,
                height,
                orientation,
                ..
            } => {
                if exif_orientation_swaps_axes(*orientation) {
                    *height
                } else {
                    *width
                }
            }
            DecodedImage::RgbDeviceRgb { width, .. }
            | DecodedImage::Indexed { width, .. }
            | DecodedImage::LowBitGray { width, .. } => *width,
            DecodedImage::Svg(doc) => doc.pixel_width(),
            DecodedImage::Pdf(carrier) => carrier.pixel_width(),
        }
    }

    /// Orientation-corrected **display** height in pixels (see
    /// [`Self::width`] for the Issue 367 axis-swap rule).
    #[must_use]
    pub fn height(&self) -> u32 {
        match self {
            DecodedImage::Jpeg {
                width,
                height,
                orientation,
                ..
            } => {
                if exif_orientation_swaps_axes(*orientation) {
                    *width
                } else {
                    *height
                }
            }
            DecodedImage::RgbDeviceRgb { height, .. }
            | DecodedImage::Indexed { height, .. }
            | DecodedImage::LowBitGray { height, .. } => *height,
            DecodedImage::Svg(doc) => doc.pixel_height(),
            DecodedImage::Pdf(carrier) => carrier.pixel_height(),
        }
    }

    /// Issue 367 — the source EXIF Orientation tag (1–8) for a JPEG
    /// carrier, or `1` (identity) for every other variant. The PDF
    /// emit pass folds this into the placement CTM when the CSS
    /// `image-orientation` is `from-image` (the initial value).
    #[must_use]
    pub fn exif_orientation(&self) -> u8 {
        match self {
            DecodedImage::Jpeg { orientation, .. } => *orientation,
            _ => 1,
        }
    }

    /// GH #83: the encoded sample planes this image holds. Empty for SVG
    /// and PDF, which are vector and carry none.
    ///
    /// The planes alone do not fix the pixels (the same flate stream reads
    /// as 100 x 200 or 200 x 100), so a cache keyed on them also keys on
    /// [`Self::sample_header`].
    #[must_use]
    pub fn sample_parts(&self) -> Vec<&[u8]> {
        match self {
            Self::Jpeg { bytes, .. } => vec![bytes],
            Self::RgbDeviceRgb {
                rgb_bytes,
                smask_bytes,
                ..
            } => {
                let mut parts = vec![rgb_bytes.as_slice()];
                parts.extend(smask_bytes.as_deref());
                parts
            }
            Self::Indexed {
                palette,
                index_bytes,
                ..
            } => vec![palette, index_bytes],
            Self::LowBitGray { gray_bytes, .. } => vec![gray_bytes],
            Self::Svg(_) | Self::Pdf(_) => Vec::new(),
        }
    }

    /// GH #83: everything besides [`Self::sample_parts`] that decides the
    /// pixels: variant, stored width and height, and bit depth.
    #[must_use]
    pub fn sample_header(&self) -> [u8; 10] {
        let (tag, w, h, bits) = match self {
            Self::Jpeg { width, height, .. } => (0, *width, *height, 8),
            Self::RgbDeviceRgb { width, height, .. } => (1, *width, *height, 8),
            Self::Indexed {
                width,
                height,
                bits_per_component,
                ..
            } => (2, *width, *height, *bits_per_component),
            Self::LowBitGray {
                width,
                height,
                bits_per_component,
                ..
            } => (3, *width, *height, *bits_per_component),
            Self::Svg(_) => (4, 0, 0, 0),
            Self::Pdf(_) => (5, 0, 0, 0),
        };
        let mut out = [0; 10];
        out[0] = tag;
        out[1..5].copy_from_slice(&w.to_le_bytes());
        out[5..9].copy_from_slice(&h.to_le_bytes());
        out[9] = bits;
        out
    }

    /// GH #83: total length of [`Self::sample_parts`], the weight a cached
    /// copy is charged.
    #[must_use]
    pub fn payload_len(&self) -> usize {
        self.sample_parts().iter().map(|p| p.len()).sum()
    }
}

/// True when an EXIF Orientation value (1–8) rotates the image by a
/// quarter-turn (90° or 270°), so the stored sample axes are swapped
/// relative to the upright display orientation. Issue 367.
///
/// Cases 5–8 are the transpose / 90° CW / transverse / 270° CW family;
/// 1–4 are identity / mirror / 180° / mirror-180° (no axis swap).
#[must_use]
pub fn exif_orientation_swaps_axes(orientation: u8) -> bool {
    matches!(orientation, 5..=8)
}

/// Error returned from [`decode`] when the bytes are not a recognised /
/// supported image.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum DecodeError {
    /// Magic-byte sniff did not match any supported format (PNG, JPEG,
    /// WebP, SVG, PDF). TIFF / AVIF / BMP / GIF still surface as this
    /// error.
    #[error("unsupported image format (engine supports PNG + JPEG + WebP + SVG + PDF)")]
    UnsupportedFormat,
    /// PNG / JPEG / WebP decode failed at the codec level — malformed
    /// bytes, unsupported colour type (e.g. 16-bit CMYK PNG),
    /// truncated stream.
    #[error("image decode failed: {0}")]
    DecodeFailed(String),
    /// Image dimensions exceeded the defensive [`MAX_IMAGE_DIM`] cap.
    #[error(
        "image too large: {width}×{height} exceeds {MAX_IMAGE_DIM}-pixel cap on at least one axis"
    )]
    TooLarge {
        /// Source width in pixels.
        width: u32,
        /// Source height in pixels.
        height: u32,
    },
    /// Issue 252 (Phase 8) — usvg rejected the SVG source. Surfaces as
    /// `E0020 SvgParseError` at the diagnostic boundary. The carrier
    /// preserves the inner usvg `Display` string so authors can see the
    /// underlying parse failure (e.g. "unsupported feature: filter
    /// region <X>", "ElementsLimitReached", …).
    #[error("SVG parse failed: {0}")]
    SvgParseFailed(String),
    /// GH #79 — the source PDF could not be read, or reading it would
    /// break the output's ISO conformance.
    ///
    /// Held as the reader's own error so the diagnostic can name the
    /// reason: encrypted, malformed, out-of-range page, optional content.
    /// Surfaces as `W0011 ImageLoadFailed`.
    #[error("PDF source rejected: {0}")]
    PdfSourceRejected(#[from] otisk_pdfsrc::PdfSourceError),
    /// GH #79 — the source PDF is readable but placing it would make the
    /// output non-conformant: a font in the placed page is not embedded.
    ///
    /// Refused rather than warned about. ISO 15930-7 §6.2.11 and ISO
    /// 19005-2 §6.3.5 both require every font to be embedded, the engine
    /// cannot retrofit one into a foreign page, and its own self-preflight
    /// is a byte-grep that never recurses into an XObject's resources — so
    /// nothing downstream would catch it. Shipping a silently
    /// non-conformant file is worse than not showing the logo.
    #[error("PDF source would break {profile} conformance: {reason}")]
    PdfSourceNonConformant {
        /// The conformance profile the output claims.
        profile: &'static str,
        /// What about the source breaks it.
        reason: String,
    },
}

/// Sniff `bytes` and produce a PDF-ready [`DecodedImage`].
///
/// * **JPEG** (magic `FF D8 FF`): passthrough. We parse just enough of
///   the JPEG markers to extract the intrinsic `(width, height)`; the
///   bytes are returned verbatim for embedding via `/DCTDecode`.
/// * **PNG** (magic `89 50 4E 47 0D 0A 1A 0A`): full decode via the
///   `image` crate's PNG codec. The result is split into an RGB plane
///   plus an optional alpha plane (SMask) and flate-compressed by the
///   same [`otisk_deflate`] helper the rest of the emitter uses,
///   so the output bytes are byte-deterministic across runs.
/// * **WebP** (magic `RIFF....WEBP`, GH #33): full decode via the
///   `image` crate's WebP codec onto the same RGB + SMask split PNG
///   takes. Lossy, lossless and lossless-with-alpha all land here; an
///   animated source contributes its first frame.
/// * Everything else returns [`DecodeError::UnsupportedFormat`].
///
/// # Errors
///
/// Returns [`DecodeError`] when the bytes are unrecognised, malformed,
/// or larger than [`MAX_IMAGE_DIM`].
pub fn decode(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    if is_jpeg(bytes) {
        let (w, h) = read_jpeg_dimensions(bytes)
            .ok_or_else(|| DecodeError::DecodeFailed("JPEG SOF marker not found".to_owned()))?;
        // A zero-dimension frame header is malformed input, not an
        // oversize image — keep `TooLarge` for the cap overflow only
        // (Issue 430).
        if w == 0 || h == 0 {
            return Err(DecodeError::DecodeFailed(format!(
                "JPEG SOF declares zero dimension ({w}x{h})"
            )));
        }
        if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
            return Err(DecodeError::TooLarge {
                width: w,
                height: h,
            });
        }
        return Ok(DecodedImage::Jpeg {
            bytes: bytes.to_vec(),
            width: w,
            height: h,
            orientation: read_jpeg_exif_orientation(bytes),
        });
    }
    if is_png(bytes) {
        return decode_cached(bytes, decode_png);
    }
    // GH #33 — WebP. Sniffed after PNG/JPEG (the common print inputs)
    // and before the SVG fall-through, so the ordering of the sniff
    // chain still costs one magic-byte compare per format.
    if is_webp(bytes) {
        return decode_cached(bytes, decode_webp);
    }
    // Issue 252 — SVG is sniffed here but decode() (the raster-only
    // entry point) cannot complete it: SVG needs the HTML cascade
    // (font-family, font-size, currentColor) and the engine's
    // fontdb projection, neither of which is in scope at this layer.
    // The codec dispatch surfaces `UnsupportedFormat` so the caller
    // routes through `decode_svg` instead — see
    // `crate::box_tree::build::fetch_and_register_image`.
    Err(DecodeError::UnsupportedFormat)
}

/// GH #83: budget of [`DECODE_CACHE`]. The values are flate-compressed
/// planes, a few MB for a full-frame photo, so this holds a document's worth.
pub const DECODE_CACHE_BUDGET: usize = 64 << 20;

/// GH #83: PNG and WebP decode results, kept across renders.
///
/// Those two codecs decode to pixels and re-compress them for the PDF, the
/// costliest step of building the box tree (about 60 ms native for a
/// 2880 x 2160 PNG, several times that in wasm). JPEG is not cached: its
/// "decode" is a header sniff and a copy, cheaper than the lookup's compare.
/// See [`cache`] for the key and eviction rules.
static DECODE_CACHE: cache::DecodeCache<std::sync::Arc<DecodedImage>> =
    cache::DecodeCache::new(DECODE_CACHE_BUDGET);

fn decode_cached(
    bytes: &[u8],
    decode: fn(&[u8]) -> Result<DecodedImage, DecodeError>,
) -> Result<DecodedImage, DecodeError> {
    let mut error = None;
    let hit = DECODE_CACHE.get_or_insert_with(&[bytes], || match decode(bytes) {
        Ok(img) => {
            let weight = img.payload_len();
            Some((std::sync::Arc::new(img), weight))
        }
        Err(e) => {
            error = Some(e);
            None
        }
    });
    match (hit, error) {
        (Some(img), _) => Ok(DecodedImage::clone(&img)),
        (None, Some(e)) => Err(e),
        (None, None) => unreachable!("produce either decodes or records the error"),
    }
}

/// Issue 252 (Phase 8) — SVG codec entry point.
///
/// Detects SVG bytes (XML detection + leading `<svg` scan) and routes
/// through [`otisk_svg::decode`] with the engine's font registry +
/// HTML cascade context plumbed through. Returns a
/// [`DecodedImage::Svg`] on success; the carrier holds a parsed
/// `usvg::Tree` ready for Issue 253+'s Form-XObject emit.
///
/// `cascade` is plumbed straight to `usvg::Options.font_family /
/// font_size`; the [`otisk_svg::SvgCascade`] type's defaults match
/// `usvg`'s, so a caller without cascade context can pass
/// `SvgCascade::default()`.
///
/// `fontdb` is the engine's font registry projected through
/// `crate::text::FontCache::to_fontdb`. SVG `<text>` font lookups
/// hit this database; the projection is one `Vec<u8>` clone per
/// registered face so callers should hoist the projection to once
/// per render (Issue 253's surface integration will do exactly that).
///
/// # Errors
///
/// Returns:
/// * [`DecodeError::UnsupportedFormat`] if `bytes` are not SVG (no
///   `<svg` substring within the first 1 KiB after stripping the
///   XML prolog).
/// * [`DecodeError::SvgParseFailed`] when usvg rejects the bytes;
///   the pipeline turns this into an `E0020 SvgParseError`
///   diagnostic and drops the `<img>` from the box tree.
pub fn decode_svg(
    bytes: &[u8],
    cascade: &otisk_svg::SvgCascade,
    fontdb: fontdb::Database,
) -> Result<DecodedImage, DecodeError> {
    decode_svg_with_resolver(bytes, cascade, fontdb, None)
}

/// Issue 465 — [`decode_svg`] with an [`otisk_asset::AssetResolver`] so a
/// nested `<image href="url">` resolves through the same resolver an HTML
/// `<img>` uses. Passing `None` is byte-identical to [`decode_svg`].
///
/// GH #92: with a resolver, the parsed document is kept across calls and
/// handed back while the markup, cascade, fonts and every resolved href are
/// unchanged (see `svg_cache`), so a live preview stops re-parsing an SVG
/// nobody edited.
///
/// # Errors
///
/// Same as [`decode_svg`].
pub fn decode_svg_with_resolver(
    bytes: &[u8],
    cascade: &otisk_svg::SvgCascade,
    fontdb: fontdb::Database,
    resolver: Option<&dyn otisk_asset::AssetResolver>,
) -> Result<DecodedImage, DecodeError> {
    if !otisk_svg::is_svg(bytes) {
        return Err(DecodeError::UnsupportedFormat);
    }
    match resolver {
        Some(resolver) => svg_cache::decode_cached(bytes, cascade, fontdb, resolver, |db, r| {
            parse_svg(bytes, cascade, db, Some(r))
        }),
        None => parse_svg(bytes, cascade, fontdb, None),
    }
}

/// The uncached body of [`decode_svg_with_resolver`].
fn parse_svg(
    bytes: &[u8],
    cascade: &otisk_svg::SvgCascade,
    fontdb: fontdb::Database,
    resolver: Option<&dyn otisk_asset::AssetResolver>,
) -> Result<DecodedImage, DecodeError> {
    let doc = otisk_svg::decode_with_resolver(bytes, cascade, fontdb, resolver)
        .map_err(|e| DecodeError::SvgParseFailed(e.to_string()))?;
    // Defensive cap: refuse SVGs whose declared viewport blows past
    // the engine's raster cap on either axis. usvg already clamps
    // internally for raster rendering, but the engine's box-tree
    // layout uses the intrinsic dims as `u32` so we want a sane
    // upper bound (mirroring the PNG / JPEG path).
    let w = doc.pixel_width();
    let h = doc.pixel_height();
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(DecodeError::TooLarge {
            width: w,
            height: h,
        });
    }
    Ok(DecodedImage::Svg(doc))
}

/// GH #79 — decode a **source PDF** into a placeable carrier.
///
/// `page_index` is 0-based; `<img src="logo.pdf">` uses page 0 and
/// `<img src="logo.pdf#page=2">` uses page 1 (see
/// [`otisk_pdfsrc::split_page_fragment`]).
///
/// ## The conformance gate lives here
///
/// A placed page's fonts, colour spaces and transparency become part of a
/// file that claims PDF/X-4 or PDF/A-2b, and the engine's own
/// self-preflight is a flat byte-grep that never decompresses a stream nor
/// recurses into an XObject's resources. Nothing downstream will notice a
/// non-embedded font inside a placed logo — so this function refuses one
/// outright rather than shipping a silently non-conformant file.
///
/// Refused: encrypted sources, malformed or truncated bytes, an
/// out-of-range page, optional content (OCG layers), and any page whose
/// transitive resource graph contains a font with no embedded font
/// program. Everything else is accepted and the
/// [`otisk_pdfsrc::Audit`] rides along on the carrier for the emit tier.
///
/// `intent` is the colour family of the document's output intent. With
/// `Some`, a page that paints in an unmanaged device space the intent does
/// not back is refused. `None` skips that check: a caller with no output
/// intent (a unit test, a tool that only inspects the page) has nothing to
/// be conformant against. The render pipeline always passes `Some`.
///
/// # Errors
///
/// [`DecodeError::UnsupportedFormat`] when `bytes` are not a PDF,
/// [`DecodeError::PdfSourceRejected`] for a read failure, and
/// [`DecodeError::PdfSourceNonConformant`] for a conformance refusal.
pub fn decode_pdf(
    bytes: &[u8],
    page_index: usize,
    intent: Option<IntentSpace>,
) -> Result<DecodedImage, DecodeError> {
    if !otisk_pdfsrc::is_pdf(bytes) {
        return Err(DecodeError::UnsupportedFormat);
    }
    let source = otisk_pdfsrc::PdfSource::parse(bytes)?;
    let page_count = source.page_count();
    let placed = source.place(page_index)?;

    if placed.audit.has_unembedded_font {
        let reason = placed
            .audit
            .findings
            .iter()
            .filter_map(|f| match f {
                otisk_pdfsrc::AuditFinding::FontNotEmbedded { base_font, subtype } => {
                    Some(format!("{base_font} ({subtype})"))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(DecodeError::PdfSourceNonConformant {
            profile: "PDF/X-4 and PDF/A-2b",
            reason: format!("font not embedded: {reason}"),
        });
    }

    // The colour gate. Measured with veraPDF 1.30 against the PDF/X-4
    // lane (`xtask/verapdf.sh`): placing a DeviceRGB page under a FOGRA39
    // intent adds failed rule **6.2.4.3/2** — "DeviceRGB shall only be
    // used if ... the OutputIntent contains an 'RGB ' destination
    // profile" — which is outside the gate's allow-list, so the whole
    // document stops being PDF/X-4. The same page under an sRGB intent is
    // clean. The mirror case (DeviceCMYK under sRGB) is the same ISO
    // 15930-7 §6.2.4 violation; veraPDF's PDF/A-4 proxy happens to fold it
    // into the already-allow-listed 6.2.4.3/3, so the gate does not catch
    // it — which is exactly why it is refused here rather than left to a
    // downstream check that provably cannot see it.
    //
    // DeviceGray passes under either intent; see `unbacked_device_space`.
    if let Some(intent) = intent {
        if let Some(space) = otisk_pdfsrc::unbacked_device_space(&placed.audit, intent) {
            let profile = match intent {
                IntentSpace::Cmyk => "a CMYK output intent",
                IntentSpace::Rgb => "an RGB output intent",
            };
            return Err(DecodeError::PdfSourceNonConformant {
                profile: "PDF/X-4",
                reason: format!(
                    "the page paints in {} under {profile}; ISO 15930-7 §6.2.4 backs an \
                     unmanaged device space only when the output intent is in that family. \
                     Render with a matching --color-profile, or re-export the artwork in \
                     the intent's space",
                    space.as_str()
                ),
            });
        }
    }

    let w = pt_to_css_px(placed.width_pt);
    let h = pt_to_css_px(placed.height_pt);
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(DecodeError::TooLarge {
            width: w,
            height: h,
        });
    }

    Ok(DecodedImage::Pdf(PdfCarrier {
        placed: std::sync::Arc::new(placed),
        page_index,
        page_count,
    }))
}

/// True if `bytes` carries the JPEG magic `FF D8 FF`. Three bytes is
/// sufficient — every conformant JPEG starts with `FF D8` (SOI) and
/// follows it with another marker prefix `FF` (the first segment's
/// header).
#[must_use]
pub fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
}

/// True if `bytes` carries the PNG signature
/// `89 50 4E 47 0D 0A 1A 0A` (8 bytes).
#[must_use]
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
}

/// GH #33 — true if `bytes` carries the WebP container signature: the
/// RIFF magic `52 49 46 46` at offset 0 and the `WEBP` form type at
/// offset 8 (the four bytes between them are the RIFF chunk size,
/// which we do not trust and do not read).
///
/// Both halves are required. `RIFF` alone also fronts WAVE and AVI, so
/// sniffing it on its own would route an audio file into the WebP
/// decoder and turn an honest `UnsupportedFormat` into a codec-level
/// `DecodeFailed`. This mirrors the sniff `otisk_svg`'s nested-`<image>`
/// resolver uses, so an HTML `<img>` and an SVG `<image href>` classify
/// the same bytes identically.
#[must_use]
pub fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

/// Walk the JPEG marker chain looking for an `SOF0`/`SOF1`/`SOF2`
/// frame-header (or other start-of-frame variants) and return the
/// declared `(width, height)`. Returns `None` if no SOF marker is
/// reached before EOI or before the bytes run out.
///
/// JPEG segment layout (ITU-T Rec. T.81 §B.1.1.4):
///
/// * `FF <code>` is a marker.
/// * Markers in `D0..=D9` (RST0–RST7, SOI, EOI) and `01` have no
///   payload.
/// * Every other marker is followed by `<len_hi> <len_lo>` and a
///   `len-2`-byte payload (the `len` field counts itself).
/// * `SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15` (`C0..CF`
///   excluding `C4` (DHT), `C8` (JPG reserved), `CC` (DAC)) carry the
///   frame parameters; the first three bytes of the payload are
///   `<precision> <height_hi> <height_lo> <width_hi> <width_lo>` —
///   our two-byte big-endian width / height.
#[must_use]
fn read_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !is_jpeg(bytes) {
        return None;
    }
    let mut i = 2; // skip SOI (FF D8)
    while i + 1 < bytes.len() {
        // Markers are `FF <code>`. Multiple `FF` fill bytes are
        // permitted; skip them.
        if bytes[i] != 0xFF {
            return None;
        }
        // Skip 0xFF fill bytes.
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        // Stand-alone markers (no length field, no payload).
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            // SOI was already skipped; EOI (D9) means the chain is over.
            if marker == 0xD9 {
                return None;
            }
            continue;
        }
        // SOS (FF DA) starts entropy-coded data where `FF xx` byte
        // pairs are not markers — scanning past it can misparse a
        // stray pair as a fake SOF. SOF always precedes SOS, so stop
        // here (mirrors `find_jpeg_app1_exif`; Issue 430).
        if marker == 0xDA {
            return None;
        }
        // Read segment length.
        if i + 1 >= bytes.len() {
            return None;
        }
        let seg_len = ((bytes[i] as usize) << 8) | bytes[i + 1] as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        // SOF markers — C0..CF except the non-SOF holes (C4, C8, CC).
        let is_sof =
            (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if is_sof {
            // Payload: precision (1) + height (2) + width (2) + ...
            if seg_len < 7 {
                return None;
            }
            let payload = &bytes[i + 2..];
            // payload[0] = precision, [1..3] = height, [3..5] = width
            let height = ((payload[1] as u32) << 8) | payload[2] as u32;
            let width = ((payload[3] as u32) << 8) | payload[4] as u32;
            return Some((width, height));
        }
        i += seg_len;
    }
    None
}

/// Issue 367 — read the EXIF Orientation tag (1–8) from a JPEG's
/// APP1/Exif segment by walking the embedded TIFF IFD by hand. Returns
/// `1` (the identity orientation) whenever the segment is absent,
/// truncated, or otherwise malformed — exactly the graceful-degradation
/// contract every photo viewer follows.
///
/// Layout walked (no allocation, integer-only so native↔WASM is
/// byte-identical):
///
/// 1. Scan the JPEG marker chain (same rules as
///    [`read_jpeg_dimensions`]) for an `APP1` (`FF E1`) segment whose
///    payload begins with the `Exif\0\0` identifier.
/// 2. The rest of the payload is a TIFF file: an 8-byte header
///    (`II`/`MM` byte-order, magic `42`, IFD0 offset) followed by
///    IFD0.
/// 3. IFD0 is a `u16` entry count then 12-byte entries; the
///    Orientation tag is `0x0112` with type SHORT (3) and the value is
///    the first two bytes of the entry's value field, read in the
///    file's declared endianness.
///
/// Only IFD0 is consulted (the Orientation tag canonically lives
/// there); the EXIF sub-IFD and thumbnail IFD1 are not walked. Offsets
/// are bounds-checked against the segment so a hostile pointer can
/// never read past the APP1 payload.
#[must_use]
fn read_jpeg_exif_orientation(bytes: &[u8]) -> u8 {
    let Some(app1) = find_jpeg_app1_exif(bytes) else {
        return 1;
    };
    parse_exif_orientation(app1).unwrap_or(1)
}

/// Locate the APP1/Exif payload (the bytes *after* the `Exif\0\0`
/// identifier, i.e. the start of the TIFF header) within a JPEG marker
/// chain. Returns `None` if no such segment exists.
fn find_jpeg_app1_exif(bytes: &[u8]) -> Option<&[u8]> {
    if !is_jpeg(bytes) {
        return None;
    }
    const EXIF_ID: &[u8] = b"Exif\0\0";
    let mut i = 2; // skip SOI (FF D8)
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            if marker == 0xD9 {
                return None; // EOI
            }
            continue;
        }
        if i + 1 >= bytes.len() {
            return None;
        }
        let seg_len = ((bytes[i] as usize) << 8) | bytes[i + 1] as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        let payload = &bytes[i + 2..i + seg_len];
        // APP1 = FF E1. EXIF is identified by the `Exif\0\0` prefix
        // (XMP also rides APP1 but uses a URL prefix, so the identifier
        // check disambiguates).
        if marker == 0xE1 && payload.len() > EXIF_ID.len() && payload.starts_with(EXIF_ID) {
            return Some(&payload[EXIF_ID.len()..]);
        }
        // SOS (FF DA) starts entropy-coded data — no metadata beyond.
        if marker == 0xDA {
            return None;
        }
        i += seg_len;
    }
    None
}

/// Parse the Orientation tag out of a TIFF block (`tiff` = the bytes
/// starting at the TIFF header, i.e. `II`/`MM`...). Returns the value
/// only when it is a valid `1..=8`; any structural problem yields
/// `None` (the caller maps that to identity).
fn parse_exif_orientation(tiff: &[u8]) -> Option<u8> {
    // TIFF header: 2-byte byte-order, 2-byte magic (42), 4-byte IFD0
    // offset — 8 bytes minimum.
    if tiff.len() < 8 {
        return None;
    }
    let big_endian = match &tiff[0..2] {
        b"II" => false, // Intel / little-endian
        b"MM" => true,  // Motorola / big-endian
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b = tiff.get(off..off + 2)?;
        Some(if big_endian {
            (u16::from(b[0]) << 8) | u16::from(b[1])
        } else {
            (u16::from(b[1]) << 8) | u16::from(b[0])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b = tiff.get(off..off + 4)?;
        Some(if big_endian {
            (u32::from(b[0]) << 24)
                | (u32::from(b[1]) << 16)
                | (u32::from(b[2]) << 8)
                | u32::from(b[3])
        } else {
            (u32::from(b[3]) << 24)
                | (u32::from(b[2]) << 16)
                | (u32::from(b[1]) << 8)
                | u32::from(b[0])
        })
    };
    // Magic number 42 confirms a valid TIFF byte-order match.
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0_off = read_u32(4)? as usize;
    let count = read_u16(ifd0_off)? as usize;
    // Each entry is 12 bytes; the entries start right after the count.
    let entries_start = ifd0_off + 2;
    for n in 0..count {
        let e = entries_start + n * 12;
        let tag = read_u16(e)?;
        if tag != 0x0112 {
            continue;
        }
        // Orientation: type SHORT(3), count 1. The value lives inline
        // in the entry's value field (offset +8) because it fits in
        // 4 bytes; for a SHORT it is the first 2 bytes in file order.
        let ty = read_u16(e + 2)?;
        if ty != 3 {
            // Tolerate the rare LONG-typed encoder by reading 4 bytes.
            if ty == 4 {
                let v = read_u32(e + 8)?;
                return (1..=8).contains(&v).then_some(v as u8);
            }
            return None;
        }
        let v = read_u16(e + 8)?;
        return (1..=8).contains(&v).then_some(v as u8);
    }
    None
}

/// Decode `bytes` as PNG via the `image` crate's PNG codec, then split
/// the result into a `/DeviceRGB` plane plus an optional alpha plane.
/// Flate-compresses both before returning so the emitter's only job is
/// to wrap them in image-XObject metadata.
///
/// Issue 358 — PNGs whose `gAMA` / `cHRM` chunks (or gray `iCCP`
/// TRC) declare a non-sRGB sample encoding are converted to
/// sRGB-encoded samples here, so the bundled-sRGB fallback profile
/// the pool assignment tags them with downstream is truthful. The
/// treatment derivation + the deterministic conversion math live in
/// [`png_color`]; `sRGB`-chunk-only and untagged PNGs take the
/// `Passthrough` arm and produce byte-identical output to the
/// pre-358 decoder.
fn decode_png(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    use image::ImageReader;

    // Issue 360 — colour-type-3 (paletted) and low-bit (1/2/4)
    // grayscale PNGs keep their compact source representation: the
    // direct `png`-crate path below preserves the palette + packed
    // sample plane instead of expanding to 8-bit RGBA. Ineligible
    // sources (every other colour type, tRNS-carrying files, gray
    // PNGs needing Issue 358 sample conversion) return `None` and
    // take the byte-identical pre-360 expansion path.
    if let Some(direct) = decode_png_direct(bytes)? {
        return Ok(direct);
    }

    let reader = ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let dynamic = reader
        .decode()
        .map_err(|e| DecodeError::DecodeFailed(format!("PNG decode: {e}")))?;
    let (width, height) = (dynamic.width(), dynamic.height());
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(DecodeError::TooLarge { width, height });
    }
    // Issue 358 — sniff the colour-management chunks and build the
    // sample converter (identity for the overwhelmingly common
    // sRGB/untagged case). The sniff is a pure metadata read over the
    // same bytes the codec just validated.
    let converter = match icc_detect::sniff_png(bytes) {
        Some(sniff) => {
            let treatment = png_color::treatment_for_png(&sniff);
            png_color::SampleConverter::build(treatment, &sniff)
        }
        None => png_color::SampleConverter::Identity,
    };
    // Promote every supported colour type to 8-bit RGBA. The `image`
    // crate handles every PNG colour type we accept (Grayscale,
    // GrayscaleAlpha, Rgb8, Rgba8, plus 16-bit variants converted down)
    // and gives us a uniform output shape.
    let rgba = dynamic.to_rgba8();
    Ok(split_rgba8(width, height, rgba.as_raw(), &converter))
}

/// GH #33 — decode `bytes` as WebP via the `image` crate's WebP codec
/// and split the result onto the same `/DeviceRGB` + optional `/SMask`
/// pair [`decode_png`] produces.
///
/// WebP has no PDF filter of its own (unlike JPEG's `/DCTDecode`), so
/// passthrough is not an option the way it is for JPEG: the pixels have
/// to be decoded here and re-emitted as a flate-compressed sample
/// plane. That is the same cost PNG already pays, and it reuses the
/// same [`split_rgba8`] tail, so a WebP `<img>` and the identical photo
/// saved as PNG produce structurally identical PDF output.
///
/// What the `image` crate hands us, and therefore what we accept:
///
/// * **lossy (VP8)** — 8-bit YUV 4:2:0 promoted to RGB by
///   `image-webp`'s fixed-point conversion;
/// * **lossless (VP8L)** — exact RGB(A);
/// * **either, with an `ALPH` chunk** — the alpha plane becomes the
///   `/SMask`, elided when uniformly opaque;
/// * **animated (`ANIM`/`ANMF`)** — the FIRST frame. `image-webp`'s
///   still-image entry point documents this, and it is the honest
///   answer for a print engine: a page is one instant. This is a
///   deliberate, tested behaviour, not undefined territory — see
///   `animated_webp_decodes_to_its_first_frame`.
///
/// The dimension cap is checked from the container header **before**
/// the pixel buffer is allocated, so a WebP whose canvas header claims
/// 16383×16383 (the format's own maximum, twice [`MAX_IMAGE_DIM`]) is
/// refused without ever reserving a gigabyte.
///
/// No sample conversion applies: WebP carries no `gAMA` / `cHRM`
/// equivalent, and its samples are sRGB-encoded by definition, so the
/// converter is [`png_color::SampleConverter::Identity`] and the tail
/// takes its fast path. GH #50's `ICCP` handling does not change that
/// — an embedded profile is preserved as a *tag* on the emitted
/// XObject (see [`icc_detect::sniff_webp`]), never applied to the
/// samples here.
fn decode_webp(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    use image::ImageReader;

    let (width, height) = ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::WebP)
        .into_dimensions()
        .map_err(|e| DecodeError::DecodeFailed(format!("WebP decode: {e}")))?;
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(DecodeError::TooLarge { width, height });
    }
    let dynamic = ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::WebP)
        .decode()
        .map_err(|e| DecodeError::DecodeFailed(format!("WebP decode: {e}")))?;
    // Re-read from the decoded image rather than trusting the header
    // pair above: the two agree for every conformant file, and if they
    // ever disagree the buffer we actually hold is the truth.
    let (width, height) = (dynamic.width(), dynamic.height());
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(DecodeError::TooLarge { width, height });
    }
    let rgba = dynamic.to_rgba8();
    Ok(split_rgba8(
        width,
        height,
        rgba.as_raw(),
        &png_color::SampleConverter::Identity,
    ))
}

/// Split an 8-bit RGBA plane into the flate-compressed `/DeviceRGB`
/// colour plane plus the optional alpha-only `/SMask` companion that
/// [`DecodedImage::RgbDeviceRgb`] carries.
///
/// Extracted from `decode_png` (GH #33) so the WebP path lands on the
/// exact same bytes rather than a second implementation that could
/// drift from it. `converter` is Issue 358's sample conversion; every
/// caller but a `gAMA`/`cHRM`-declaring PNG passes
/// [`png_color::SampleConverter::Identity`], which skips the per-pixel
/// conversion entirely.
fn split_rgba8(
    width: u32,
    height: u32,
    pixels: &[u8],
    converter: &png_color::SampleConverter,
) -> DecodedImage {
    let pixel_count = (width as usize) * (height as usize);
    debug_assert_eq!(pixels.len(), pixel_count * 4);

    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut alpha = Vec::with_capacity(pixel_count);
    let mut any_translucent = false;
    let convert = !converter.is_identity();
    for chunk in pixels.as_chunks::<4>().0 {
        if convert {
            // Issue 358 — colour samples only; alpha is untouched
            // (gAMA applies to colour, PNG 1.2 §13.13).
            let (r, g, b) = converter.rgb(chunk[0], chunk[1], chunk[2]);
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        } else {
            rgb.push(chunk[0]);
            rgb.push(chunk[1]);
            rgb.push(chunk[2]);
        }
        alpha.push(chunk[3]);
        if chunk[3] != 255 {
            any_translucent = true;
        }
    }
    let rgb_bytes = otisk_deflate::encode(&rgb);
    let smask_bytes = if any_translucent {
        Some(otisk_deflate::encode(&alpha))
    } else {
        // All-opaque image — elide the SMask entirely. The emitter
        // then writes only the RGB XObject, which keeps the PDF
        // small and lets readers fast-path the composite.
        None
    };
    DecodedImage::RgbDeviceRgb {
        width,
        height,
        rgb_bytes,
        smask_bytes,
    }
}

/// Issue 360 — direct PNG decode for sources whose compact on-disk
/// representation should survive into the PDF: colour-type-3
/// (paletted) and low-bit (1/2/4) grayscale. Drives the `png` crate
/// with [`png::Transformations::IDENTITY`], so the output plane is the
/// PNG's own packed scanline layout (indices / gray samples packed
/// big-endian within bytes, rows byte-aligned) — exactly what a PDF
/// image XObject with `/BitsPerComponent 1|2|4|8` expects.
///
/// Returns `Ok(None)` ("not eligible — use the expansion path") for:
///
/// * every other colour type (RGB / RGBA / gray+alpha / 8- & 16-bit
///   gray) — keeps the pre-360 output byte-identical;
/// * `tRNS`-carrying files. Transparency needs an `/SMask` companion
///   stream; the sanctioned v1 choice (issue task 2) is to fall back
///   to the existing RGBA expansion (the `image` crate's EXPAND maps
///   `tRNS` into the alpha plane and the established SMask plumbing
///   applies) rather than synthesise an SMask from the `tRNS` table
///   here. Pinned by `issue_360_indexed_trns_falls_back_to_rgba`.
/// * gray PNGs whose Issue 358 treatment is not `Passthrough`
///   (`gAMA` / `cHRM` / gray-`iCCP` TRC declared): the sample
///   conversion needs 8-bit samples, which only the expansion path
///   has. Paletted PNGs with such chunks DO stay on the direct path —
///   the conversion applies to the palette entries instead (lossless:
///   palette lookup is exact, so converting the ≤ 256 triples equals
///   converting every expanded pixel).
/// * malformed / oversized-stream files (defensive: the `image` crate
///   stays the validator of record on the fallback path).
///
/// ## Determinism
///
/// The `png` crate's decode is pure integer work (filters + bit
/// unpacking) and Adam7 deinterlacing is index arithmetic; palette
/// conversion reuses Issue 358's deterministic LUT/matrix kernel;
/// compression is the engine's own [`otisk_deflate`]. Same bytes in →
/// same bytes out on every target including `wasm32-unknown-unknown`.
fn decode_png_direct(bytes: &[u8]) -> Result<Option<DecodedImage>, DecodeError> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let Ok(mut reader) = decoder.read_info() else {
        // Header rejected — let the `image` crate produce the
        // canonical decode error on the fallback path.
        return Ok(None);
    };
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let bit_depth = info.bit_depth as u8;
    let color_type = info.color_type;
    let has_trns = info.trns.is_some();
    let eligible = match color_type {
        // Indexed PNGs are 1/2/4/8-bit per the PNG spec; anything
        // else is malformed and falls back to the validating decoder.
        png::ColorType::Indexed => matches!(bit_depth, 1 | 2 | 4 | 8),
        // 8-bit gray keeps the pre-360 RGB expansion (byte-identity
        // with existing fixtures); 16-bit gray is documented
        // out-of-scope truncation territory either way.
        png::ColorType::Grayscale => matches!(bit_depth, 1 | 2 | 4),
        _ => false,
    };
    if !eligible || has_trns {
        return Ok(None);
    }
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        // Same rejection the expansion path performs after decode —
        // surfacing it here avoids a pointless second header parse.
        return Err(DecodeError::TooLarge { width, height });
    }
    // Issue 358 — derive the sample treatment from the same sniff the
    // expansion path and the ICC-pool assignment use, so all stages
    // agree on whether (and where) samples were converted.
    let sniff = icc_detect::sniff_png(bytes);
    let treatment = sniff
        .as_ref()
        .map(png_color::treatment_for_png)
        .unwrap_or(png_color::PngColorTreatment::Passthrough);
    let mut palette: Vec<u8> = Vec::new();
    match color_type {
        png::ColorType::Indexed => {
            let Some(plte) = info.palette.as_deref() else {
                // PLTE is mandatory for colour type 3 — malformed
                // file; let the validating decoder reject it.
                return Ok(None);
            };
            if plte.is_empty() || plte.len() % 3 != 0 || plte.len() > 768 {
                return Ok(None);
            }
            palette = plte.to_vec();
            // Issue 358 interplay — apply the declared gAMA / cHRM
            // conversion to the palette entries (see the variant
            // docs). `Passthrough` (untagged / sRGB-chunk / honoured
            // iCCP) leaves the bytes verbatim. The Gray-iCCP
            // treatments cannot arise here (`treatment_for_png` gates
            // them on `class == Gray`; colour type 3 classifies Rgb).
            if let Some(s) = &sniff {
                let converter = png_color::SampleConverter::build(treatment, s);
                if !converter.is_identity() {
                    for triple in palette.as_chunks_mut::<3>().0 {
                        let (r, g, b) = converter.rgb(triple[0], triple[1], triple[2]);
                        triple[0] = r;
                        triple[1] = g;
                        triple[2] = b;
                    }
                }
            }
        }
        png::ColorType::Grayscale => {
            if treatment != png_color::PngColorTreatment::Passthrough {
                // Sample conversion required — expansion path applies
                // it at 8 bits (see the LowBitGray variant docs).
                return Ok(None);
            }
        }
        _ => unreachable!("eligibility check above"),
    }
    // Read the (de-interlaced, identity-transformed) packed plane.
    let Some(buf_size) = reader.output_buffer_size() else {
        return Ok(None);
    };
    let mut packed = vec![0u8; buf_size];
    let Ok(out) = reader.next_frame(&mut packed) else {
        // Truncated / corrupt pixel data — validating decoder's job.
        return Ok(None);
    };
    packed.truncate(out.buffer_size());
    let plane = otisk_deflate::encode(&packed);
    Ok(Some(match color_type {
        png::ColorType::Indexed => DecodedImage::Indexed {
            width,
            height,
            bits_per_component: bit_depth,
            palette,
            index_bytes: plane,
        },
        png::ColorType::Grayscale => DecodedImage::LowBitGray {
            width,
            height,
            bits_per_component: bit_depth,
            gray_bytes: plane,
        },
        _ => unreachable!("eligibility check above"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal 1×1 red opaque PNG (89 bytes) generated via
    /// `image::ImageBuffer::from_pixel + write_to`. Kept inline so the
    /// test is self-contained and runs without filesystem access.
    fn synth_png_opaque() -> Vec<u8> {
        // Build the bytes with the `image` crate (which is now a
        // production dep) so the test stays maintainable.
        use image::{ImageBuffer, Rgba};
        let img = ImageBuffer::from_pixel(2, 3, Rgba([255_u8, 0, 0, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn synth_png_with_alpha() -> Vec<u8> {
        use image::{ImageBuffer, Rgba};
        let mut img = ImageBuffer::from_pixel(2, 2, Rgba([0_u8, 255, 0, 128]));
        // One fully-transparent pixel to make the alpha plane non-trivial.
        img.put_pixel(0, 0, Rgba([255_u8, 255, 255, 0]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn synth_jpeg() -> Vec<u8> {
        use image::{ImageBuffer, Rgb};
        let img = ImageBuffer::from_pixel(4, 5, Rgb([100_u8, 150, 200]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    /// Issue 367 — build a synthetic JPEG carrying an EXIF Orientation
    /// tag with the given value, by hand-crafting a minimal APP1/Exif
    /// segment and splicing it in right after the SOI marker.
    ///
    /// **Provenance / determinism:** the base raster is `synth_jpeg`
    /// (a deterministic 4×5 solid fill via the `image` crate). The
    /// APP1 segment is built byte-by-byte here — a little-endian
    /// (`II`) TIFF header, an IFD0 with a single Orientation
    /// (tag `0x0112`, type SHORT) entry — so the fixture is fully
    /// reproducible with no new dependency and committable as code.
    /// The SOF (and thus the sniffed stored dims) is unchanged: still
    /// 4×5.
    fn synth_jpeg_with_orientation(orientation: u8) -> Vec<u8> {
        synth_jpeg_with_exif(&exif_app1_orientation(orientation, false))
    }

    /// Splice a pre-built APP1 segment (marker + length + payload —
    /// i.e. the full `FF E1 <len> ...` bytes) into `synth_jpeg`
    /// immediately after the 2-byte SOI.
    fn synth_jpeg_with_exif(app1_segment: &[u8]) -> Vec<u8> {
        let base = synth_jpeg();
        let mut out = Vec::with_capacity(base.len() + app1_segment.len());
        out.extend_from_slice(&base[0..2]); // SOI (FF D8)
        out.extend_from_slice(app1_segment);
        out.extend_from_slice(&base[2..]);
        out
    }

    /// Build a complete APP1/Exif segment (`FF E1 <len> Exif\0\0
    /// <TIFF>`) whose IFD0 holds one Orientation tag. `big_endian`
    /// selects the TIFF byte order so both code paths are exercisable.
    fn exif_app1_orientation(orientation: u8, big_endian: bool) -> Vec<u8> {
        // TIFF block: 8-byte header + IFD0 (count=1, one 12-byte
        // entry, next-IFD offset=0).
        let mut tiff = Vec::new();
        let u16b = |v: u16, be: bool| -> [u8; 2] {
            if be {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32b = |v: u32, be: bool| -> [u8; 4] {
            if be {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        tiff.extend_from_slice(if big_endian { b"MM" } else { b"II" });
        tiff.extend_from_slice(&u16b(42, big_endian)); // magic
        tiff.extend_from_slice(&u32b(8, big_endian)); // IFD0 at offset 8
        tiff.extend_from_slice(&u16b(1, big_endian)); // entry count
                                                      // Entry: tag=0x0112, type=SHORT(3), count=1, value (inline,
                                                      // padded to 4 bytes — for SHORT the value is in the first 2).
        tiff.extend_from_slice(&u16b(0x0112, big_endian));
        tiff.extend_from_slice(&u16b(3, big_endian));
        tiff.extend_from_slice(&u32b(1, big_endian));
        tiff.extend_from_slice(&u16b(u16::from(orientation), big_endian));
        tiff.extend_from_slice(&[0, 0]); // value-field padding
        tiff.extend_from_slice(&u32b(0, big_endian)); // next IFD = none

        let mut payload = Vec::new();
        payload.extend_from_slice(b"Exif\0\0");
        payload.extend_from_slice(&tiff);

        let mut seg = Vec::new();
        seg.extend_from_slice(&[0xFF, 0xE1]); // APP1 marker
        let len = (payload.len() + 2) as u16; // length counts itself
        seg.extend_from_slice(&len.to_be_bytes());
        seg.extend_from_slice(&payload);
        seg
    }

    #[test]
    fn jpeg_passthrough_preserves_bytes() {
        let jpeg = synth_jpeg();
        let decoded = decode(&jpeg).expect("decode JPEG");
        let DecodedImage::Jpeg {
            bytes,
            width,
            height,
            orientation,
        } = decoded
        else {
            panic!("expected JPEG passthrough variant");
        };
        assert_eq!(bytes, jpeg, "JPEG bytes must round-trip unmodified");
        assert_eq!(width, 4);
        assert_eq!(height, 5);
        // EXIF-less JPEG → identity orientation.
        assert_eq!(orientation, 1);
    }

    /// Issue 367 — an EXIF-carrying JPEG still passes its stream bytes
    /// through verbatim; orientation is a placement transform, never a
    /// re-encode. The embedded bytes must equal the spliced source.
    #[test]
    fn jpeg_with_exif_passthrough_preserves_bytes() {
        for ori in 1..=8 {
            let jpeg = synth_jpeg_with_orientation(ori);
            let decoded = decode(&jpeg).expect("decode JPEG");
            let DecodedImage::Jpeg {
                bytes, orientation, ..
            } = decoded
            else {
                panic!("expected JPEG passthrough variant");
            };
            assert_eq!(bytes, jpeg, "orientation-{ori} JPEG bytes must round-trip");
            assert_eq!(orientation, ori, "orientation-{ori} parsed wrong");
        }
    }

    /// Issue 367 — orientations 5–8 (the 90°/270° family) swap the
    /// intrinsic display dimensions; 1–4 leave them as-is. Stored SOF
    /// is 4×5 throughout.
    #[test]
    fn exif_orientation_swaps_intrinsic_dims() {
        // No-swap family: width/height stay 4×5.
        for ori in [1, 2, 3, 4] {
            let decoded = decode(&synth_jpeg_with_orientation(ori)).unwrap();
            assert_eq!(decoded.exif_orientation(), ori);
            assert_eq!((decoded.width(), decoded.height()), (4, 5), "ori {ori}");
        }
        // Swap family: display dims become 5×4.
        for ori in [5, 6, 7, 8] {
            let decoded = decode(&synth_jpeg_with_orientation(ori)).unwrap();
            assert_eq!(decoded.exif_orientation(), ori);
            assert_eq!((decoded.width(), decoded.height()), (5, 4), "ori {ori}");
        }
    }

    /// Issue 367 — the TIFF IFD walk handles both byte orders and
    /// degrades to orientation 1 on malformed input.
    #[test]
    fn exif_orientation_both_endiannesses_and_malformed() {
        // Big-endian (`MM`) IFD parses identically.
        let be = synth_jpeg_with_exif(&exif_app1_orientation(6, true));
        assert_eq!(decode(&be).unwrap().exif_orientation(), 6);
        let le = synth_jpeg_with_exif(&exif_app1_orientation(6, false));
        assert_eq!(decode(&le).unwrap().exif_orientation(), 6);

        // Truncated TIFF (only the `Exif\0\0` id + 3 bytes) → identity.
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&[0x49, 0x49, 0x2A]);
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        seg.extend_from_slice(&payload);
        let malformed = synth_jpeg_with_exif(&seg);
        assert_eq!(decode(&malformed).unwrap().exif_orientation(), 1);

        // Out-of-range orientation value (9) → identity.
        let bad = synth_jpeg_with_orientation(9);
        assert_eq!(decode(&bad).unwrap().exif_orientation(), 1);
    }

    #[test]
    fn png_opaque_emits_no_smask() {
        let png = synth_png_opaque();
        let decoded = decode(&png).expect("decode PNG");
        let DecodedImage::RgbDeviceRgb {
            width,
            height,
            smask_bytes,
            ..
        } = decoded
        else {
            panic!("expected RgbDeviceRgb variant");
        };
        assert_eq!(width, 2);
        assert_eq!(height, 3);
        assert!(
            smask_bytes.is_none(),
            "fully-opaque PNG must elide the SMask companion stream"
        );
    }

    #[test]
    fn png_with_alpha_emits_smask() {
        let png = synth_png_with_alpha();
        let decoded = decode(&png).expect("decode PNG");
        let DecodedImage::RgbDeviceRgb {
            width,
            height,
            smask_bytes,
            ..
        } = decoded
        else {
            panic!("expected RgbDeviceRgb variant");
        };
        assert_eq!(width, 2);
        assert_eq!(height, 2);
        assert!(
            smask_bytes.is_some(),
            "PNG with translucent pixel must emit an SMask"
        );
    }

    #[test]
    fn unsupported_format_returns_unsupported() {
        // GIF magic — we explicitly don't enable the GIF codec in Cargo.toml.
        let gif = b"GIF89a\x01\x00\x01\x00";
        let err = decode(gif).unwrap_err();
        assert!(
            matches!(err, DecodeError::UnsupportedFormat),
            "got: {err:?}"
        );
    }

    #[test]
    fn is_jpeg_magic_detection() {
        assert!(is_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!is_jpeg(&[0x89, 0x50, 0x4E, 0x47]));
        assert!(!is_jpeg(&[]));
        assert!(!is_jpeg(&[0xFF, 0xD8]));
    }

    #[test]
    fn is_png_magic_detection() {
        assert!(is_png(&[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00
        ]));
        assert!(!is_png(&[0xFF, 0xD8, 0xFF]));
        assert!(!is_png(b"short"));
    }

    #[test]
    fn jpeg_sof_dimensions_match_synthetic() {
        let jpeg = synth_jpeg();
        let (w, h) = read_jpeg_dimensions(&jpeg).expect("SOF found");
        assert_eq!((w, h), (4, 5));
    }

    /// Issue 430 — a malformed JPEG whose SOS appears before any SOF
    /// must yield `None`, never the garbage dimensions of a stray
    /// `FF C0` byte pair inside the entropy-coded data (past SOS,
    /// `FF xx` pairs are not markers).
    #[test]
    fn jpeg_scanner_stops_at_sos_never_reads_entropy_data() {
        let mut bytes: Vec<u8> = vec![0xFF, 0xD8]; // SOI
                                                   // SOS with a minimal 2-byte payload (len counts itself).
        bytes.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x00, 0x00]);
        // Entropy-coded data containing a fake SOF0 declaring
        // 0xFFFF x 0xFFFF — the pre-guard scanner misparsed this as a
        // real frame header.
        bytes.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x00, 0x00, 0x00,
        ]);
        assert_eq!(
            read_jpeg_dimensions(&bytes),
            None,
            "scanner must stop at SOS instead of misparsing entropy data"
        );

        // And a well-formed stream — SOF before SOS, with the same
        // hostile FF-pair after SOS — still returns the SOF dims.
        let mut good: Vec<u8> = vec![0xFF, 0xD8]; // SOI
        good.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x05, 0x00, 0x04, 0x01, 0x00, 0x00, 0x00,
        ]);
        good.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x00, 0x00]);
        good.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]);
        assert_eq!(read_jpeg_dimensions(&good), Some((4, 5)));
    }

    /// Issue 430 — a JPEG whose SOF declares a zero dimension is
    /// malformed input: `decode` must return `DecodeFailed`, not
    /// `TooLarge { width: 0, .. }`.
    #[test]
    fn jpeg_zero_dimension_returns_decode_failed() {
        let mut bytes: Vec<u8> = vec![0xFF, 0xD8]; // SOI
                                                   // SOF0 declaring height 5, width 0.
        bytes.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x05, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        ]);
        bytes.extend_from_slice(&[0xFF, 0xD9]); // EOI
        let err = decode(&bytes).unwrap_err();
        match err {
            DecodeError::DecodeFailed(msg) => {
                assert!(msg.contains("zero dimension"), "got: {msg}");
            }
            other => panic!("expected DecodeFailed for zero-dim JPEG; got {other:?}"),
        }
    }

    /// Issue 252 — well-formed SVG bytes flow through `decode_svg` and
    /// produce a `DecodedImage::Svg` carrier. This pins the
    /// codec-dispatch acceptance criterion in the spec.
    #[test]
    fn svg_well_formed_dispatches_to_svg_variant() {
        let svg = br#"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24" viewBox="0 0 32 24">
  <rect x="0" y="0" width="32" height="24" fill="blue"/>
</svg>"#;
        let cascade = otisk_svg::SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let decoded = decode_svg(svg, &cascade, fontdb).expect("decode SVG");
        let DecodedImage::Svg(doc) = decoded else {
            panic!("expected DecodedImage::Svg");
        };
        assert!((doc.width - 32.0).abs() < 0.5, "got width={}", doc.width);
        assert!((doc.height - 24.0).abs() < 0.5, "got height={}", doc.height);
    }

    /// Issue 252 — malformed SVG returns `DecodeError::SvgParseFailed`,
    /// preserving the usvg parse-error message for the diagnostic
    /// surface.
    #[test]
    fn svg_malformed_returns_svg_parse_failed() {
        let bad = b"<svg xmlns='http://www.w3.org/2000/svg'><rect></svg";
        let cascade = otisk_svg::SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let err = decode_svg(bad, &cascade, fontdb).unwrap_err();
        match err {
            DecodeError::SvgParseFailed(msg) => {
                assert!(!msg.is_empty(), "must carry inner usvg message");
            }
            other => panic!("expected SvgParseFailed; got {other:?}"),
        }
    }

    /// Issue 252 — non-SVG bytes (PNG) sent to `decode_svg` fall
    /// through to `UnsupportedFormat`, so the codec sniff is
    /// asymmetric in the right direction.
    #[test]
    fn svg_codec_rejects_png_bytes() {
        let png = synth_png_opaque();
        let cascade = otisk_svg::SvgCascade::default();
        let fontdb = fontdb::Database::new();
        let err = decode_svg(&png, &cascade, fontdb).unwrap_err();
        assert!(matches!(err, DecodeError::UnsupportedFormat));
    }

    // -----------------------------------------------------------------
    // Issue 358 — gAMA / cHRM / sRGB chunk handling at decode.
    // -----------------------------------------------------------------

    /// CRC-32 (IEEE 802.3) — the polynomial PNG uses. Test-only
    /// reference implementation for the chunk-splicing helpers.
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

    /// Splice an ancillary chunk immediately before the first IDAT —
    /// the position the PNG spec mandates for gAMA / cHRM / sRGB /
    /// iCCP. Builds the length + type + body + CRC framing.
    fn splice_chunk_before_idat(png: &[u8], chunk_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        // Find the IDAT chunk's length-field offset.
        let mut i = 8;
        let idat_start = loop {
            assert!(i + 8 <= png.len(), "synthetic PNG must contain IDAT");
            let len = u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]) as usize;
            if &png[i + 4..i + 8] == b"IDAT" {
                break i;
            }
            i = i + 8 + len + 4;
        };
        let mut chunk = Vec::with_capacity(12 + body.len());
        chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
        chunk.extend_from_slice(chunk_type);
        chunk.extend_from_slice(body);
        let mut crc_input = Vec::with_capacity(4 + body.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(body);
        chunk.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        let mut out = Vec::with_capacity(png.len() + chunk.len());
        out.extend_from_slice(&png[..idat_start]);
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&png[idat_start..]);
        out
    }

    /// 1×1 RGB PNG with the given pixel.
    fn synth_png_rgb_pixel(px: [u8; 3]) -> Vec<u8> {
        use image::{ImageBuffer, Rgb};
        let img = ImageBuffer::from_pixel(1, 1, Rgb(px));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// Decode and return the inflated 3-byte/pixel RGB plane.
    fn decoded_rgb_plane(png: &[u8]) -> Vec<u8> {
        let DecodedImage::RgbDeviceRgb { rgb_bytes, .. } = decode(png).expect("decode PNG") else {
            panic!("expected RgbDeviceRgb");
        };
        miniz_oxide::inflate::decompress_to_vec_zlib(&rgb_bytes).expect("inflate RGB plane")
    }

    /// Issue 358 — a gamma-1.0 (linear) PNG converts its samples to
    /// sRGB encoding at decode. Pins the DECODED SAMPLE VALUES (the
    /// acceptance criterion), matching the `png_color` LUT pins:
    /// linear 128 → 188, 64 → 137, 192 → 225.
    #[test]
    fn issue_358_png_gama_linear_converts_samples() {
        let png = splice_chunk_before_idat(
            &synth_png_rgb_pixel([128, 64, 192]),
            b"gAMA",
            &100_000u32.to_be_bytes(),
        );
        assert_eq!(decoded_rgb_plane(&png), vec![188, 137, 225]);
    }

    /// Issue 358 — an `sRGB` chunk (even alongside a contradictory
    /// linear gAMA — the spec's precedence) is a byte-identical
    /// no-op: same RGB plane as the chunk-free PNG.
    #[test]
    fn issue_358_png_srgb_chunk_is_byte_identical_noop() {
        let plain = synth_png_rgb_pixel([128, 64, 192]);
        let with_srgb = splice_chunk_before_idat(&plain, b"sRGB", &[0]);
        let with_both = splice_chunk_before_idat(&with_srgb, b"gAMA", &100_000u32.to_be_bytes());
        let baseline = decoded_rgb_plane(&plain);
        assert_eq!(baseline, vec![128, 64, 192], "untagged passthrough");
        assert_eq!(decoded_rgb_plane(&with_srgb), baseline);
        assert_eq!(decoded_rgb_plane(&with_both), baseline, "sRGB beats gAMA");
    }

    /// Issue 358 — gAMA = 45455 (the sRGB-equivalent value every
    /// encoder writes) stays inside the tolerance gate: byte-identical
    /// to the untagged decode.
    #[test]
    fn issue_358_png_gama_srgb_equivalent_is_noop() {
        let plain = synth_png_rgb_pixel([128, 64, 192]);
        let tagged = splice_chunk_before_idat(&plain, b"gAMA", &45_455u32.to_be_bytes());
        assert_eq!(decoded_rgb_plane(&tagged), decoded_rgb_plane(&plain));
    }

    /// Issue 358 — wide-gamut cHRM (Display-P3 primaries) routes
    /// through the matrix path; pins the converted sample values from
    /// the `png_color` matrix pins.
    #[test]
    fn issue_358_png_chrm_wide_gamut_converts_samples() {
        let mut chrm = Vec::new();
        for v in [
            31_270u32, 32_900, 68_000, 32_000, 26_500, 69_000, 15_000, 6_000,
        ] {
            chrm.extend_from_slice(&v.to_be_bytes());
        }
        let png = splice_chunk_before_idat(&synth_png_rgb_pixel([200, 30, 60]), b"cHRM", &chrm);
        assert_eq!(decoded_rgb_plane(&png), vec![218, 0, 54]);
    }

    /// Issue 358 — gray PNG with a Gray iCCP profile: the TRC is
    /// applied at decode (no silent profile drop). A linear TRC
    /// behaves exactly like gamma-1.0: gray 128 → sRGB 188, expanded
    /// to a neutral RGB triple.
    #[test]
    fn issue_358_png_gray_iccp_trc_applied_at_decode() {
        use image::{ImageBuffer, Luma};
        let img = ImageBuffer::from_pixel(1, 1, Luma([128u8]));
        let mut plain = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut Cursor::new(&mut plain), image::ImageFormat::Png)
            .unwrap();
        // Gray ICC with an identity (linear) kTRC.
        let icc =
            png_color::synth_icc_with_tags(*b"GRAY", &[(b"kTRC", png_color::synth_curv_body(&[]))]);
        let mut iccp_body = Vec::new();
        iccp_body.extend_from_slice(b"lin-gray\0\0"); // name + NUL + method 0
        iccp_body.extend_from_slice(&otisk_deflate::encode(&icc));
        let png = splice_chunk_before_idat(&plain, b"iCCP", &iccp_body);
        assert_eq!(decoded_rgb_plane(&png), vec![188, 188, 188]);
        // Sanity: without the profile the gray plane passes through.
        assert_eq!(decoded_rgb_plane(&plain), vec![128, 128, 128]);
    }

    /// Issue 358 — gray PNG whose Gray iCCP lacks a parsable kTRC:
    /// samples pass through unconverted (the diagnostic fires at the
    /// box-tree layer; here we pin the decode behaviour).
    #[test]
    fn issue_358_png_gray_iccp_unsupported_passes_through() {
        use image::{ImageBuffer, Luma};
        let img = ImageBuffer::from_pixel(1, 1, Luma([128u8]));
        let mut plain = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut Cursor::new(&mut plain), image::ImageFormat::Png)
            .unwrap();
        let icc = png_color::synth_icc_with_tags(*b"GRAY", &[]);
        let mut iccp_body = Vec::new();
        iccp_body.extend_from_slice(b"gray\0\0");
        iccp_body.extend_from_slice(&otisk_deflate::encode(&icc));
        let png = splice_chunk_before_idat(&plain, b"iCCP", &iccp_body);
        assert_eq!(decoded_rgb_plane(&png), vec![128, 128, 128]);
    }

    /// Issue 358 — alpha is never touched by the conversion (gAMA
    /// applies to colour samples only).
    #[test]
    fn issue_358_png_gama_conversion_leaves_alpha_untouched() {
        use image::{ImageBuffer, Rgba};
        let mut img = ImageBuffer::from_pixel(2, 1, Rgba([128u8, 64, 192, 200]));
        img.put_pixel(1, 0, Rgba([10u8, 20, 30, 0]));
        let mut plain = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut plain), image::ImageFormat::Png)
            .unwrap();
        let png = splice_chunk_before_idat(&plain, b"gAMA", &100_000u32.to_be_bytes());
        let DecodedImage::RgbDeviceRgb {
            rgb_bytes,
            smask_bytes,
            ..
        } = decode(&png).expect("decode PNG")
        else {
            panic!("expected RgbDeviceRgb");
        };
        let rgb = miniz_oxide::inflate::decompress_to_vec_zlib(&rgb_bytes).unwrap();
        let lut = png_color::gamma_to_srgb_lut(100_000);
        assert_eq!(
            rgb,
            vec![lut[128], lut[64], lut[192], lut[10], lut[20], lut[30]]
        );
        let alpha =
            miniz_oxide::inflate::decompress_to_vec_zlib(&smask_bytes.expect("smask")).unwrap();
        assert_eq!(alpha, vec![200, 0], "alpha plane must be unconverted");
    }

    /// Issue 358 — determinism: two decodes of a converting PNG are
    /// byte-identical (the LUT/matrix generation runs twice from
    /// scratch). Cross-target identity follows from the
    /// all-basic-IEEE-ops argument in `png_color`'s module docs and
    /// is enforced end-to-end by the wasm_parity gate.
    #[test]
    fn issue_358_converting_decode_is_deterministic() {
        let png = splice_chunk_before_idat(
            &synth_png_rgb_pixel([200, 30, 60]),
            b"gAMA",
            &55_556u32.to_be_bytes(),
        );
        assert_eq!(decoded_rgb_plane(&png), decoded_rgb_plane(&png));
    }

    // -----------------------------------------------------------------
    // Issue 360 — /Indexed palette + low-bit /DeviceGray embedding.
    // -----------------------------------------------------------------

    /// Build a colour-type-3 (paletted) PNG via the `png` crate's
    /// encoder. `packed` must already be in the PNG scanline layout
    /// for the given `depth` (indices packed big-endian within bytes,
    /// rows byte-aligned).
    fn synth_png_indexed(
        width: u32,
        height: u32,
        depth: u8,
        palette: &[u8],
        packed: &[u8],
        trns: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(match depth {
            1 => png::BitDepth::One,
            2 => png::BitDepth::Two,
            4 => png::BitDepth::Four,
            8 => png::BitDepth::Eight,
            other => panic!("unsupported test depth {other}"),
        });
        enc.set_palette(palette.to_vec());
        if let Some(t) = trns {
            enc.set_trns(t.to_vec());
        }
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(packed).unwrap();
        writer.finish().unwrap();
        out
    }

    /// Build a low-bit grayscale PNG (colour type 0) from packed rows.
    fn synth_png_gray_packed(width: u32, height: u32, depth: u8, packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(match depth {
            1 => png::BitDepth::One,
            2 => png::BitDepth::Two,
            4 => png::BitDepth::Four,
            other => panic!("unsupported test depth {other}"),
        });
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(packed).unwrap();
        writer.finish().unwrap();
        out
    }

    /// Unpack a packed sub-byte/8-bit plane (PNG scanline layout) into
    /// one `u8` per pixel — the test-side reference for the packed
    /// contract the emitter relies on.
    fn unpack_plane(packed: &[u8], width: u32, height: u32, depth: u8) -> Vec<u8> {
        let row_bytes = ((width as usize) * (depth as usize)).div_ceil(8);
        let mut out = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            let row = &packed[y * row_bytes..(y + 1) * row_bytes];
            for x in 0..width as usize {
                let bit = x * depth as usize;
                let byte = row[bit / 8];
                let shift = 8 - depth as usize - (bit % 8);
                out.push((byte >> shift) & ((1u16 << depth) - 1) as u8);
            }
        }
        out
    }

    /// 4-colour RGBW palette used across the Issue 360 pins.
    const PALETTE_4: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];

    /// Issue 360 — the synthetic 4-colour pin: a 4×2, 2-bit paletted
    /// PNG decodes to `DecodedImage::Indexed` with the PLTE bytes
    /// verbatim, hival 3 (= palette.len()/3 − 1, the value the
    /// emitter writes), the source bit depth, and the EXACT packed
    /// index plane (row 0 `[0,1,2,3]` → 0x1B, row 1 `[3,2,1,0]` →
    /// 0xE4 — big-endian in-byte packing, rows byte-aligned).
    #[test]
    fn issue_360_indexed_png_pins_palette_hival_and_packed_indices() {
        let png = synth_png_indexed(4, 2, 2, &PALETTE_4, &[0x1B, 0xE4], None);
        let DecodedImage::Indexed {
            width,
            height,
            bits_per_component,
            palette,
            index_bytes,
        } = decode(&png).expect("decode paletted PNG")
        else {
            panic!("expected DecodedImage::Indexed");
        };
        assert_eq!((width, height), (4, 2));
        assert_eq!(bits_per_component, 2);
        assert_eq!(palette, PALETTE_4.to_vec(), "PLTE must embed verbatim");
        assert_eq!(palette.len() / 3 - 1, 3, "hival pin");
        let plane = miniz_oxide::inflate::decompress_to_vec_zlib(&index_bytes).unwrap();
        assert_eq!(plane, vec![0x1B, 0xE4], "packed index plane pin");
    }

    /// Issue 360 — raster identity vs the expanded path, all four
    /// indexed depths: unpacking the direct path's index plane and
    /// looking up the palette must reproduce the `image` crate's
    /// EXPAND output pixel-for-pixel on the same bytes.
    #[test]
    fn issue_360_indexed_raster_identity_vs_expanded() {
        for depth in [1u8, 2, 4, 8] {
            let width = 7u32; // non-byte-aligned rows for depths 1/2/4
            let height = 3u32;
            let colors = 1usize << depth.min(4);
            let palette: Vec<u8> = (0..colors)
                .flat_map(|i| {
                    let v = (i * 255 / (colors - 1).max(1)) as u8;
                    [v, 255 - v, (i * 37 % 256) as u8]
                })
                .collect();
            // Deterministic pseudo-random indices, packed per row.
            let row_bytes = ((width as usize) * (depth as usize)).div_ceil(8);
            let mut packed = vec![0u8; row_bytes * height as usize];
            let mut indices = Vec::new();
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let idx = ((x * 5 + y * 11 + 3) % colors) as u8;
                    indices.push(idx);
                    let bit = x * depth as usize;
                    let shift = 8 - depth as usize - (bit % 8);
                    packed[y * row_bytes + bit / 8] |= idx << shift;
                }
            }
            let png = synth_png_indexed(width, height, depth, &palette, &packed, None);
            // Direct path.
            let DecodedImage::Indexed {
                bits_per_component,
                palette: got_palette,
                index_bytes,
                ..
            } = decode(&png).expect("decode")
            else {
                panic!("expected Indexed at depth {depth}");
            };
            assert_eq!(bits_per_component, depth);
            let plane = miniz_oxide::inflate::decompress_to_vec_zlib(&index_bytes).unwrap();
            let unpacked = unpack_plane(&plane, width, height, depth);
            assert_eq!(unpacked, indices, "index round-trip at depth {depth}");
            let direct_rgb: Vec<u8> = unpacked
                .iter()
                .flat_map(|&i| {
                    let o = usize::from(i) * 3;
                    [got_palette[o], got_palette[o + 1], got_palette[o + 2]]
                })
                .collect();
            // Expanded reference — the pre-360 path's decoder.
            let expanded = image::load_from_memory(&png).unwrap().to_rgba8();
            let expanded_rgb: Vec<u8> = expanded
                .as_raw()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            assert_eq!(
                direct_rgb, expanded_rgb,
                "raster identity vs EXPAND at depth {depth}"
            );
        }
    }

    /// Issue 360 — the documented tRNS choice: a paletted PNG with a
    /// tRNS chunk falls back to the RGBA expansion path (alpha needs
    /// an /SMask companion), producing `RgbDeviceRgb` with an SMask.
    #[test]
    fn issue_360_indexed_trns_falls_back_to_rgba() {
        // Entry 0 fully transparent, entry 1 opaque (tRNS is shorter
        // than the palette — remaining entries default to 255).
        let png = synth_png_indexed(4, 2, 2, &PALETTE_4, &[0x1B, 0xE4], Some(&[0]));
        let DecodedImage::RgbDeviceRgb {
            rgb_bytes,
            smask_bytes,
            ..
        } = decode(&png).expect("decode tRNS paletted PNG")
        else {
            panic!("tRNS paletted PNG must take the RGBA expansion path");
        };
        let smask = smask_bytes.expect("tRNS alpha must produce an SMask");
        let alpha = miniz_oxide::inflate::decompress_to_vec_zlib(&smask).unwrap();
        // Indices row0 [0,1,2,3], row1 [3,2,1,0]; only index 0 is
        // transparent per the 1-entry tRNS table.
        assert_eq!(alpha, vec![0, 255, 255, 255, 255, 255, 255, 0]);
        let rgb = miniz_oxide::inflate::decompress_to_vec_zlib(&rgb_bytes).unwrap();
        assert_eq!(&rgb[..6], &[255, 0, 0, 0, 255, 0], "palette still applied");
    }

    /// Issue 360 — 1/2/4-bit grayscale embeds at source depth as
    /// `LowBitGray` with the packed plane verbatim; 8-bit gray stays
    /// on the (byte-identical pre-360) RGBA expansion path.
    #[test]
    fn issue_360_low_bit_gray_kept_at_source_depth() {
        // 8×2 1-bit: row0 = 10101010, row1 = 01010101.
        let png1 = synth_png_gray_packed(8, 2, 1, &[0b1010_1010, 0b0101_0101]);
        let DecodedImage::LowBitGray {
            width,
            height,
            bits_per_component,
            gray_bytes,
        } = decode(&png1).expect("decode 1-bit gray")
        else {
            panic!("expected LowBitGray for 1-bit gray");
        };
        assert_eq!((width, height, bits_per_component), (8, 2, 1));
        let plane = miniz_oxide::inflate::decompress_to_vec_zlib(&gray_bytes).unwrap();
        assert_eq!(plane, vec![0b1010_1010, 0b0101_0101]);
        // 4-bit: 3×1 row [0xA, 0xB, 0xC] packs to AB C0.
        let png4 = synth_png_gray_packed(3, 1, 4, &[0xAB, 0xC0]);
        let DecodedImage::LowBitGray {
            bits_per_component, ..
        } = decode(&png4).expect("decode 4-bit gray")
        else {
            panic!("expected LowBitGray for 4-bit gray");
        };
        assert_eq!(bits_per_component, 4);
        // 8-bit gray control — stays on the expansion path.
        use image::{ImageBuffer, Luma};
        let img = ImageBuffer::from_pixel(2, 2, Luma([77u8]));
        let mut png8 = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut Cursor::new(&mut png8), image::ImageFormat::Png)
            .unwrap();
        assert!(
            matches!(
                decode(&png8).expect("decode 8-bit gray"),
                DecodedImage::RgbDeviceRgb { .. }
            ),
            "8-bit gray must keep the pre-360 RGB expansion (byte identity)"
        );
    }

    /// Issue 360 — raster identity for low-bit gray: unpacking the
    /// packed plane and scaling to 8 bits must match the `image`
    /// crate's EXPAND output.
    #[test]
    fn issue_360_low_bit_gray_raster_identity_vs_expanded() {
        for depth in [1u8, 2, 4] {
            let width = 5u32;
            let height = 2u32;
            let max = (1u16 << depth) - 1;
            let row_bytes = ((width as usize) * (depth as usize)).div_ceil(8);
            let mut packed = vec![0u8; row_bytes * height as usize];
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let v = ((x + 2 * y) as u16 % (max + 1)) as u8;
                    let bit = x * depth as usize;
                    let shift = 8 - depth as usize - (bit % 8);
                    packed[y * row_bytes + bit / 8] |= v << shift;
                }
            }
            let png = synth_png_gray_packed(width, height, depth, &packed);
            let DecodedImage::LowBitGray { gray_bytes, .. } = decode(&png).expect("decode") else {
                panic!("expected LowBitGray at depth {depth}");
            };
            let plane = miniz_oxide::inflate::decompress_to_vec_zlib(&gray_bytes).unwrap();
            let direct: Vec<u8> = unpack_plane(&plane, width, height, depth)
                .iter()
                .map(|&v| (u16::from(v) * 255 / max) as u8)
                .collect();
            let expanded = image::load_from_memory(&png).unwrap().to_rgba8();
            let expanded_gray: Vec<u8> = expanded
                .as_raw()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect();
            assert_eq!(direct, expanded_gray, "gray identity at depth {depth}");
        }
    }

    /// Issue 360 × Issue 358 — the pinned interplay choice for
    /// paletted PNGs: a `gAMA` chunk converts the PALETTE ENTRIES
    /// (LUT-identical to converting every expanded pixel) while the
    /// index plane embeds untouched, keeping the /Indexed size win.
    #[test]
    fn issue_360_indexed_gama_converts_palette_entries_only() {
        let palette = [128u8, 64, 192, 10, 20, 30, 0, 0, 0, 255, 255, 255];
        let plain = synth_png_indexed(4, 2, 2, &palette, &[0x1B, 0xE4], None);
        let png = splice_chunk_before_idat(&plain, b"gAMA", &100_000u32.to_be_bytes());
        let DecodedImage::Indexed {
            palette: got,
            index_bytes,
            ..
        } = decode(&png).expect("decode gAMA paletted PNG")
        else {
            panic!("gAMA paletted PNG must stay /Indexed");
        };
        let lut = png_color::gamma_to_srgb_lut(100_000);
        let expected: Vec<u8> = palette.iter().map(|&v| lut[usize::from(v)]).collect();
        assert_eq!(got, expected, "palette entries converted via the 358 LUT");
        // Matches the LUT pins from Issue 358: linear 128 → 188 etc.
        assert_eq!(&got[..3], &[188, 137, 225]);
        let plane = miniz_oxide::inflate::decompress_to_vec_zlib(&index_bytes).unwrap();
        assert_eq!(plane, vec![0x1B, 0xE4], "index plane untouched");
    }

    /// Issue 360 × Issue 358 — an embedded RGB iCCP profile keeps the
    /// palette verbatim (Passthrough treatment): the profile tags the
    /// /Indexed BASE colour space downstream, exactly like the
    /// expanded path tags its RGB plane.
    #[test]
    fn issue_360_indexed_iccp_keeps_palette_verbatim() {
        let plain = synth_png_indexed(4, 2, 2, &PALETTE_4, &[0x1B, 0xE4], None);
        let icc = png_color::synth_icc_with_tags(*b"RGB ", &[]);
        let mut iccp_body = Vec::new();
        iccp_body.extend_from_slice(b"p3ish\0\0");
        iccp_body.extend_from_slice(&otisk_deflate::encode(&icc));
        let png = splice_chunk_before_idat(&plain, b"iCCP", &iccp_body);
        let DecodedImage::Indexed { palette, .. } = decode(&png).expect("decode") else {
            panic!("iCCP paletted PNG must stay /Indexed");
        };
        assert_eq!(palette, PALETTE_4.to_vec(), "iCCP palette is passthrough");
    }

    /// Issue 360 × Issue 358 — a low-bit GRAY PNG that needs sample
    /// conversion (linear gAMA) falls back to the expansion path so
    /// the 8-bit converter applies; pins the converted samples.
    #[test]
    fn issue_360_low_bit_gray_gama_falls_back_to_expansion() {
        // 2×1, 4-bit gray: values [8, 15] → expanded 136, 255.
        let plain = synth_png_gray_packed(2, 1, 4, &[0x8F]);
        let png = splice_chunk_before_idat(&plain, b"gAMA", &100_000u32.to_be_bytes());
        let DecodedImage::RgbDeviceRgb { rgb_bytes, .. } =
            decode(&png).expect("decode gAMA low-bit gray")
        else {
            panic!("converting low-bit gray must take the expansion path");
        };
        let rgb = miniz_oxide::inflate::decompress_to_vec_zlib(&rgb_bytes).unwrap();
        let lut = png_color::gamma_to_srgb_lut(100_000);
        let expected = vec![lut[136], lut[136], lut[136], lut[255], lut[255], lut[255]];
        assert_eq!(rgb, expected);
        // Control: without the chunk the same file stays LowBitGray.
        assert!(matches!(
            decode(&plain).expect("decode"),
            DecodedImage::LowBitGray { .. }
        ));
    }

    /// Issue 360 — determinism: two decodes of the same paletted PNG
    /// produce byte-identical palette + compressed index plane (the
    /// wasm_parity argument is the all-integer pipeline; this pins
    /// run-to-run stability of the whole direct path).
    #[test]
    fn issue_360_indexed_decode_deterministic() {
        let png = synth_png_indexed(4, 2, 2, &PALETTE_4, &[0x1B, 0xE4], None);
        let (a, b) = (decode(&png).unwrap(), decode(&png).unwrap());
        match (a, b) {
            (
                DecodedImage::Indexed {
                    palette: p1,
                    index_bytes: i1,
                    ..
                },
                DecodedImage::Indexed {
                    palette: p2,
                    index_bytes: i2,
                    ..
                },
            ) => {
                assert_eq!(p1, p2);
                assert_eq!(i1, i2);
            }
            _ => panic!("expected Indexed × 2"),
        }
    }

    #[test]
    fn deterministic_decode_two_runs() {
        // Same bytes → byte-identical decoded payload.
        let png = synth_png_with_alpha();
        let a = decode(&png).unwrap();
        let b = decode(&png).unwrap();
        match (a, b) {
            (
                DecodedImage::RgbDeviceRgb {
                    rgb_bytes: r1,
                    smask_bytes: s1,
                    ..
                },
                DecodedImage::RgbDeviceRgb {
                    rgb_bytes: r2,
                    smask_bytes: s2,
                    ..
                },
            ) => {
                assert_eq!(r1, r2, "PNG RGB stream not deterministic");
                assert_eq!(s1, s2, "PNG SMask stream not deterministic");
            }
            _ => panic!("expected RgbDeviceRgb"),
        }
    }

    // ---------------------------------------------------------------
    // GH #33 — WebP.
    //
    // Provenance: every WebP in this module is synthesised at test time
    // by the `image` crate's own WebP encoder (VP8L lossless — the only
    // mode `image-webp` encodes), so the module stays self-contained and
    // filesystem-free like `synth_png_opaque` above. Lossy (VP8) and
    // animated (`ANMF`) sources cannot be synthesised here — no encoder
    // exists for either — so they are pinned end-to-end instead by
    // committed byte fixtures in `crates/otisk/tests/gh33_webp_image.rs`.
    // ---------------------------------------------------------------

    /// 2×3 opaque WebP, VP8L lossless.
    fn synth_webp_opaque() -> Vec<u8> {
        use image::{ImageBuffer, Rgba};
        let img = ImageBuffer::from_pixel(2, 3, Rgba([204_u8, 0, 153, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::WebP)
            .unwrap();
        out
    }

    /// 2×2 WebP with one fully-transparent pixel, VP8L lossless.
    fn synth_webp_with_alpha() -> Vec<u8> {
        use image::{ImageBuffer, Rgba};
        let mut img = ImageBuffer::from_pixel(2, 2, Rgba([0_u8, 255, 0, 255]));
        img.put_pixel(0, 0, Rgba([255_u8, 255, 255, 0]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::WebP)
            .unwrap();
        out
    }

    #[test]
    fn is_webp_needs_both_halves_of_the_riff_signature() {
        assert!(is_webp(&synth_webp_opaque()));
        assert!(!is_webp(&synth_png_opaque()));
        assert!(!is_webp(&synth_jpeg()));
        // RIFF, but a WAVE — sniffing `RIFF` alone would hand this to
        // the WebP decoder and downgrade an honest `UnsupportedFormat`
        // into a codec-level `DecodeFailed`.
        let mut wave = b"RIFF".to_vec();
        wave.extend_from_slice(&[0x24, 0, 0, 0]);
        wave.extend_from_slice(b"WAVEfmt ");
        assert!(!is_webp(&wave));
        assert!(matches!(decode(&wave), Err(DecodeError::UnsupportedFormat)));
        // Truncated container: 11 bytes cannot carry the form type.
        assert!(!is_webp(&synth_webp_opaque()[..11]));
    }

    #[test]
    fn webp_decodes_to_device_rgb_with_the_source_pixels() {
        let decoded = decode(&synth_webp_opaque()).expect("WebP decodes");
        let DecodedImage::RgbDeviceRgb {
            width,
            height,
            rgb_bytes,
            smask_bytes,
        } = decoded
        else {
            panic!("WebP must take the DeviceRGB carrier");
        };
        assert_eq!((width, height), (2, 3));
        // Fully opaque source — the SMask is elided exactly as it is
        // for an opaque PNG.
        assert!(smask_bytes.is_none(), "opaque WebP must elide the SMask");
        let rgb =
            miniz_oxide::inflate::decompress_to_vec_zlib(&rgb_bytes).expect("inflate RGB plane");
        assert_eq!(rgb.len(), 2 * 3 * 3);
        // `as_chunks::<3>()` (stable at the declared MSRV) rather than
        // `chunks_exact(3)`, per the Issue 482 precedent in
        // `otisk-style`: the assert above has established the length is
        // exactly `2 * 3 * 3`, so the remainder half of the tuple is
        // provably empty. Satisfies `clippy::chunks_exact_to_as_chunks`,
        // new in clippy 1.98.
        for px in rgb.as_chunks::<3>().0 {
            assert_eq!(
                px,
                &[204, 0, 153],
                "VP8L is lossless — expect exact samples"
            );
        }
    }

    #[test]
    fn webp_alpha_becomes_an_smask() {
        let decoded = decode(&synth_webp_with_alpha()).expect("WebP decodes");
        let DecodedImage::RgbDeviceRgb {
            smask_bytes: Some(smask),
            ..
        } = decoded
        else {
            panic!("a WebP with a transparent pixel must carry an SMask");
        };
        let alpha =
            miniz_oxide::inflate::decompress_to_vec_zlib(&smask).expect("inflate SMask plane");
        assert_eq!(alpha.len(), 4);
        assert_eq!(alpha[0], 0, "the transparent pixel must reach the SMask");
        assert_eq!(&alpha[1..], [255, 255, 255]);
    }

    #[test]
    fn webp_decode_is_deterministic_across_runs() {
        let bytes = synth_webp_with_alpha();
        let (a, b) = (decode(&bytes).unwrap(), decode(&bytes).unwrap());
        let (
            DecodedImage::RgbDeviceRgb {
                rgb_bytes: r1,
                smask_bytes: s1,
                ..
            },
            DecodedImage::RgbDeviceRgb {
                rgb_bytes: r2,
                smask_bytes: s2,
                ..
            },
        ) = (a, b)
        else {
            panic!("expected RgbDeviceRgb");
        };
        assert_eq!(r1, r2, "WebP RGB stream not deterministic");
        assert_eq!(s1, s2, "WebP SMask stream not deterministic");
    }

    #[test]
    fn oversize_webp_is_refused_by_the_dimension_cap() {
        use image::{ImageBuffer, Rgba};
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(MAX_IMAGE_DIM + 1, 1, Rgba([1_u8, 2, 3, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::WebP)
            .unwrap();
        assert!(matches!(
            decode(&bytes),
            Err(DecodeError::TooLarge { width, height })
                if width == MAX_IMAGE_DIM + 1 && height == 1
        ));
    }

    #[test]
    fn corrupt_webp_fails_loudly_rather_than_silently() {
        // A well-formed container header over garbage payload: the
        // sniff accepts it, the codec must not.
        let mut bytes = synth_webp_opaque();
        for b in bytes.iter_mut().skip(20) {
            *b = 0xAB;
        }
        let err = decode(&bytes).expect_err("corrupt WebP must not decode");
        assert!(
            matches!(err, DecodeError::DecodeFailed(_)),
            "expected DecodeFailed, got {err:?}"
        );
    }
}
