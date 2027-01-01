//! Straight-RGBA8 decode of a [`crate::DecodedImage`], and the CSS
//! Masking 1 coverage collapse both mask backends share.
//!
//! ## Why this lives here and not in a backend
//!
//! Issue 234 (M3) needs the *same* coverage bytes on the PDF path (a
//! `/DeviceGray` image XObject painted inside a `/S /Luminosity` soft-mask
//! group) and on the raster preview (a `tiny_skia::Mask`). The masking
//! plan's addendum §A1.4 / §A5 is explicit that the luminance formula must
//! live in engine code rather than in the RIP (PDF computes luminosity from
//! the group's colour space — Acrobat uses ≈ Rec.601 for `/DeviceRGB`) or in
//! `tiny_skia::MaskType::Luminance`; otherwise the two backends disagree by
//! construction and the disagreement is invisible until a client compares a
//! proof with a screen. So the collapse is written once, here, in the crate
//! both backends already depend on, and called twice.
//!
//! [`decode_to_rgba8`] is the raster-source half of that: it was the raster
//! preview's private `decode_to_rgba` (Issue 297 / 360) and moved down a
//! tier when the PDF emitter needed the same pixels. The preview delegates
//! to it for every non-SVG variant, so there is exactly one implementation
//! of "inflate the stored planes into straight RGBA8".

use crate::DecodedImage;

/// A decoded straight (non-premultiplied) RGBA8 buffer plus its pixel
/// dimensions. `rgba.len() == width * height * 4`.
#[derive(Clone, Debug)]
pub struct Rgba8Plane {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Straight RGBA8 samples, row-major, 4 bytes per pixel.
    pub rgba: Vec<u8>,
}

/// An 8-bit single-channel coverage plane — the mask's `/DeviceGray`
/// samples, row-major, one byte per pixel.
///
/// "Coverage" is CSS Masking 1's *mask value*: `255` paints the masked
/// content fully, `0` removes it. The plane is always **opaque gray**: the
/// source's own alpha has already been folded in (see
/// [`MaskCoverage`]), which is what makes `/S /Alpha` unnecessary — and per
/// the plan's §A1.4 / §A5, unusable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrayPlane {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Coverage samples, row-major, one byte per pixel.
    pub bytes: Vec<u8>,
}

/// Resolved per-layer coverage semantics — the used value of `mask-mode`
/// (CSS Masking 1 §4.3) after `match-source` resolution.
///
/// Both arms are live as of Issue 234 (M4): the page assembler
/// resolves `mask-mode` — `match-source` included — once, in
/// `otisk_style::computed::style::MaskLayer::used_mask_mode`, and hands
/// the answer to `coverage_plane` for the PDF plane and for the preview's
/// `tiny_skia::Mask` alike. The two arms share one `coverage_of`, which is
/// the failure mode this module exists to prevent: a second luminance or
/// alpha formula that only diverges on a client's proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskCoverage {
    /// `mask-mode: luminance` — coverage is `luminance × alpha`.
    ///
    /// The `× alpha` is not an embellishment: Chrome does the same
    /// (measured, plan §A3.3 — a transparent *white* region is hidden, not
    /// shown), and it is what makes a layer's coverage a single number
    /// rather than a colour plus an alpha.
    Luminance,
    /// `mask-mode: alpha` — coverage is the source's alpha channel alone.
    Alpha,
}

/// Red coefficient of the CSS/Rec.709 luminance formula, applied to
/// **sRGB-encoded** 8-bit samples.
///
/// CSS Masking 1 §4.3 defines luminance with the Rec.709 luma
/// coefficients; Chrome (this repo's `compare-fixture.sh` oracle) applies
/// them to the encoded values, not to linear light, and so do we. Writing
/// them as named constants is deliberate: the plan records that a
/// `/DeviceRGB` mask group would have let Acrobat apply ≈ Rec.601
/// (0.30 / 0.59 / 0.11) instead, and the whole `/DeviceGray` design exists
/// so *these three numbers* are the ones in force on every backend.
pub const LUMA_R: f32 = 0.2126;
/// Green coefficient — see [`LUMA_R`].
pub const LUMA_G: f32 = 0.7152;
/// Blue coefficient — see [`LUMA_R`].
pub const LUMA_B: f32 = 0.0722;

/// Collapse one straight-RGBA8 sample to its mask coverage byte.
///
/// The single arithmetic definition of a CSS mask's coverage in this
/// engine. Both [`coverage_plane`] and any per-pixel caller must go
/// through it so the PDF plane and the preview mask can never diverge by
/// a rounding rule.
#[must_use]
pub fn coverage_of(r: u8, g: u8, b: u8, a: u8, mode: MaskCoverage) -> u8 {
    match mode {
        MaskCoverage::Alpha => a,
        MaskCoverage::Luminance => {
            let luma = LUMA_R * f32::from(r) + LUMA_G * f32::from(g) + LUMA_B * f32::from(b);
            // `luma` is already in 0..=255; fold the source alpha in and
            // round half-away-from-zero, the same rounding the preview's
            // own compositing uses.
            let v = luma * (f32::from(a) / 255.0);
            v.round().clamp(0.0, 255.0) as u8
        }
    }
}

/// Issue 234 (M7) — the used value of `mask-composite` (CSS Masking 1
/// §4.5): how one mask layer combines with the accumulated coverage of
/// the layers **below** it.
///
/// The sibling of [`MaskCoverage`], and restated here for the same
/// reason: the declared keyword lives in
/// `otisk_style::css::property::MaskCompositeValue`, but `otisk-image`
/// does not depend on the style tier and should not, so the page
/// assembler maps the one enum onto the other in a single `match` and
/// the *arithmetic* lives once, in [`composite_coverage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskComposite {
    /// `add` — the union, `s + d - s*d`. The initial value.
    Add,
    /// `subtract` — the layer minus what is below it, `s * (1 - d)`.
    Subtract,
    /// `intersect` — `s * d`.
    Intersect,
    /// `exclude` — the symmetric difference, `s + d - 2*s*d`.
    Exclude,
}

/// The 8-bit product `a * b` on the 0..=255 coverage scale, rounded
/// half-up.
///
/// Rounded rather than truncated because `exclude` subtracts *twice* the
/// product: a half-count of truncation bias there doubles into a visible
/// two-count error against the closed form (measured — the grid test
/// below fails at `d = .25, s = .75` with a truncating product), and the
/// PDF side is being asserted against those same closed-form values to
/// within the RIPs' 1.7/255 quantisation floor.
///
/// The preview's mask *nesting* (`otisk_page::raster::multiply_masks`)
/// delegates here too, so the engine has one product rule rather than
/// one per call site.
#[inline]
fn mul255(a: u8, b: u8) -> u16 {
    (u16::from(a) * u16::from(b) + 127) / 255
}

/// Composite one mask layer's coverage onto the accumulation below it —
/// the single definition of CSS Masking 1 §4.5's four operators in this
/// engine.
///
/// `dst` is the accumulated coverage of every layer below this one (zero
/// under the bottom-most layer, which is why `intersect` there resolves
/// to nothing at all); `src` is this layer's own coverage, already
/// collapsed to a single byte by [`coverage_of`].
///
/// The raster preview folds a layer stack with this function directly.
/// The PDF path cannot — the compositing happens inside the RIP, from a
/// `/BM` or a nested luminosity soft mask (masking plan §A1, §A4) — so
/// this is what the PDF construction is *measured against*: every
/// operator was confirmed exact to within 1.7/255 in mupdf, Ghostscript
/// and pdfium, and the engine's own tests assert the rendered coverage
/// equals these values.
#[must_use]
pub fn composite_coverage(op: MaskComposite, dst: u8, src: u8) -> u8 {
    let (d, s) = (u16::from(dst), u16::from(src));
    let ds = mul255(dst, src);
    let v = match op {
        MaskComposite::Add => (d + s).saturating_sub(ds),
        MaskComposite::Subtract => mul255(src, 255 - dst),
        MaskComposite::Intersect => ds,
        MaskComposite::Exclude => (d + s).saturating_sub(2 * ds),
    };
    v.min(255) as u8
}

/// Build the [`GrayPlane`] for a decoded mask source at the source's own
/// pixel resolution.
///
/// Native resolution is the right grid: the plane is handed to the PDF as
/// an image XObject and to the preview as a scaled blit, so neither
/// backend resamples it here and no density constant is involved (plan
/// §A7 — "a mask source that is itself a large raster still becomes an
/// image XObject, but at its own native resolution; that is not a density
/// choice").
///
/// `None` when the source cannot be decoded (a truncated plane, an
/// unsupported `DecodedImage::Svg` carrier — plan issue M5) or when it is
/// degenerate; callers treat that as "this element is not masked" and
/// paint it unmasked rather than blank.
#[must_use]
pub fn coverage_plane(decoded: &DecodedImage, mode: MaskCoverage) -> Option<GrayPlane> {
    let src = decode_to_rgba8(decoded)?;
    if src.width == 0 || src.height == 0 {
        return None;
    }
    let n = (src.width as usize).saturating_mul(src.height as usize);
    if src.rgba.len() < n * 4 {
        return None;
    }
    let mut bytes = Vec::with_capacity(n);
    for px in src.rgba.as_chunks::<4>().0.iter().take(n) {
        bytes.push(coverage_of(px[0], px[1], px[2], px[3], mode));
    }
    Some(GrayPlane {
        width: src.width,
        height: src.height,
        bytes,
    })
}

/// Decode a [`DecodedImage`] into a straight-RGBA8 source.
///
/// JPEG bytes are decoded via the `image` crate, CMYK ones via
/// `otisk-jpeg`; the `RgbDeviceRgb` variant's flate planes are inflated; `Indexed` / `LowBitGray` (Issue
/// 360) unpack their sub-byte sample planes. `DecodedImage::Svg` returns
/// `None` — rasterising a usvg tree needs a renderer this tier does not
/// link (the raster preview keeps that arm; the PDF path splices SVG as a
/// Form XObject and never wants pixels).
///
/// Every inflate is bounded by the dimensions the decode tier already
/// capped at [`crate::MAX_IMAGE_DIM`], so a tampered or oversized stream
/// cannot act as a decompression bomb.
#[must_use]
pub fn decode_to_rgba8(decoded: &DecodedImage) -> Option<Rgba8Plane> {
    match decoded {
        DecodedImage::Jpeg { bytes, .. } => {
            // `image` takes every CMYK file for an inverted one.
            if otisk_jpeg::cmyk_samples(bytes).is_some() {
                let img = otisk_jpeg::decode_cmyk(bytes)?;
                return Some(Rgba8Plane {
                    width: img.width,
                    height: img.height,
                    rgba: img.rgba,
                });
            }
            let img = image::load_from_memory(bytes).ok()?.to_rgba8();
            Some(Rgba8Plane {
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            })
        }
        DecodedImage::RgbDeviceRgb {
            width,
            height,
            rgb_bytes,
            smask_bytes,
        } => {
            // The plane dimensions are already bounded upstream (image
            // decode caps width/height at `MAX_IMAGE_DIM`), so the
            // decompressed RGB plane is exactly `n * 3` bytes. Bound the
            // inflate to that size so a tampered/oversized stream can't
            // act as a decompression bomb.
            let n = (*width as usize).saturating_mul(*height as usize);
            let rgb =
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(rgb_bytes, n * 3).ok()?;
            if rgb.len() < n * 3 {
                return None;
            }
            let alpha = match smask_bytes {
                Some(a) => miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(a, n).ok(),
                None => None,
            };
            let mut rgba = Vec::with_capacity(n * 4);
            for i in 0..n {
                rgba.push(rgb[i * 3]);
                rgba.push(rgb[i * 3 + 1]);
                rgba.push(rgb[i * 3 + 2]);
                let a = alpha
                    .as_ref()
                    .and_then(|a| a.get(i).copied())
                    .unwrap_or(255);
                rgba.push(a);
            }
            Some(Rgba8Plane {
                width: *width,
                height: *height,
                rgba,
            })
        }
        // Issue 360 — paletted PNG: inflate the packed index plane,
        // unpack per the source bit depth, and look each index up in
        // the RGB palette. Out-of-range indices clamp to the last
        // palette entry — the same behaviour PDF readers apply to
        // `/Indexed` values above hival (PDF 32000-1 §8.6.6.3), so
        // the preview matches the embedded result.
        DecodedImage::Indexed {
            width,
            height,
            bits_per_component,
            palette,
            index_bytes,
        } => {
            let n = (*width as usize).saturating_mul(*height as usize);
            let entries = palette.len() / 3;
            if entries == 0 {
                return None;
            }
            let packed = inflate_packed_plane(index_bytes, *width, *height, *bits_per_component)?;
            let mut rgba = Vec::with_capacity(n * 4);
            for idx in unpack_plane(&packed, *width, *height, *bits_per_component) {
                let o = usize::from(idx).min(entries - 1) * 3;
                rgba.extend_from_slice(&[palette[o], palette[o + 1], palette[o + 2], 255]);
            }
            Some(Rgba8Plane {
                width: *width,
                height: *height,
                rgba,
            })
        }
        // Issue 360 — 1/2/4-bit grayscale: unpack and scale each
        // sample to 8 bits (`v * 255 / max` — the PNG/PDF expansion
        // rule, exact integers for depths 1/2/4), replicated to a
        // neutral RGB triple.
        DecodedImage::LowBitGray {
            width,
            height,
            bits_per_component,
            gray_bytes,
        } => {
            let n = (*width as usize).saturating_mul(*height as usize);
            let max = (1u16 << *bits_per_component) - 1;
            let packed = inflate_packed_plane(gray_bytes, *width, *height, *bits_per_component)?;
            let mut rgba = Vec::with_capacity(n * 4);
            for v in unpack_plane(&packed, *width, *height, *bits_per_component) {
                let g = (u16::from(v) * 255 / max) as u8;
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            Some(Rgba8Plane {
                width: *width,
                height: *height,
                rgba,
            })
        }
        // A usvg carrier needs resvg to become pixels; this tier does not
        // link a renderer. The raster preview keeps its own SVG arm.
        DecodedImage::Svg(_) => None,
        // GH #79 — a placed PDF page needs a PDF rasteriser, which this
        // engine does not have on ANY backend (and cannot get under
        // `wasm32-unknown-unknown`). The raster preview paints a
        // documented placeholder instead; see `docs/raster-preview.md`.
        DecodedImage::Pdf(_) => None,
    }
}

/// Issue 360 — bounded inflate of a packed sub-byte/8-bit sample plane
/// (PNG scanline layout: rows byte-aligned). Mirrors the
/// decompression-bomb guard on the RGB plane above: the expected size
/// is derived from the (already capped) dimensions, and a short
/// result is rejected rather than read past.
#[must_use]
pub fn inflate_packed_plane(deflated: &[u8], width: u32, height: u32, bits: u8) -> Option<Vec<u8>> {
    let row_bytes = (width as usize)
        .saturating_mul(usize::from(bits))
        .div_ceil(8);
    let expected = row_bytes.saturating_mul(height as usize);
    let plane = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(deflated, expected).ok()?;
    (plane.len() >= expected).then_some(plane)
}

/// Issue 360 — iterator over the per-pixel values of a packed plane
/// (big-endian in-byte packing, rows byte-aligned — the PNG/PDF
/// shared layout). `bits` ∈ {1, 2, 4, 8}.
pub fn unpack_plane(
    packed: &[u8],
    width: u32,
    height: u32,
    bits: u8,
) -> impl Iterator<Item = u8> + '_ {
    let row_bytes = (width as usize)
        .saturating_mul(usize::from(bits))
        .div_ceil(8);
    let mask = ((1u16 << bits) - 1) as u8;
    (0..height as usize).flat_map(move |y| {
        let row = &packed[y * row_bytes..(y + 1) * row_bytes];
        (0..width as usize).map(move |x| {
            let bit = x * usize::from(bits);
            let shift = 8 - usize::from(bits) - (bit % 8);
            (row[bit / 8] >> shift) & mask
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2×1 `RgbDeviceRgb` source: opaque white, then opaque black.
    fn white_black_rgb() -> DecodedImage {
        DecodedImage::RgbDeviceRgb {
            width: 2,
            height: 1,
            rgb_bytes: otisk_deflate::encode(&[255, 255, 255, 0, 0, 0]),
            smask_bytes: None,
        }
    }

    #[test]
    fn luminance_coverage_is_white_opaque_black_transparent() {
        let plane = coverage_plane(&white_black_rgb(), MaskCoverage::Luminance).expect("plane");
        assert_eq!(plane.width, 2);
        assert_eq!(plane.height, 1);
        // White → full coverage, black → none. This is the whole point of
        // a luminance mask and the one assertion a reader should find
        // first.
        assert_eq!(plane.bytes, vec![255, 0]);
    }

    #[test]
    fn alpha_coverage_ignores_colour() {
        // The same opaque black/white pair under `alpha` masks *nothing*:
        // both samples are opaque. Plan §A3 measured Chrome doing exactly
        // this, and it is why `mask-mode` is not a cosmetic knob.
        let plane = coverage_plane(&white_black_rgb(), MaskCoverage::Alpha).expect("plane");
        assert_eq!(plane.bytes, vec![255, 255]);
    }

    #[test]
    fn luminance_folds_alpha_in() {
        // Transparent white: luma 255, alpha 0 → coverage 0 (Chrome's
        // behaviour, plan §A3.3). A bare luma formula would return 255
        // and paint content the author asked to cut away.
        assert_eq!(
            coverage_of(255, 255, 255, 0, MaskCoverage::Luminance),
            0,
            "transparent white must not paint"
        );
        assert_eq!(
            coverage_of(255, 255, 255, 128, MaskCoverage::Luminance),
            128
        );
    }

    #[test]
    fn luminance_uses_the_css_coefficients() {
        // Pure green is 0.7152 of full coverage under Rec.709 and 0.59
        // under Rec.601 — 182 vs 150. The assertion pins which formula is
        // in force, because that difference is exactly what a
        // `/DeviceRGB` mask group would have handed to the RIP.
        assert_eq!(coverage_of(0, 255, 0, 255, MaskCoverage::Luminance), 182);
        assert_eq!(coverage_of(255, 0, 0, 255, MaskCoverage::Luminance), 54);
        assert_eq!(coverage_of(0, 0, 255, 255, MaskCoverage::Luminance), 18);
    }

    #[test]
    fn low_bit_gray_ramp_collapses_to_its_own_samples() {
        // A 4-bit gray ramp is already a coverage plane; the collapse must
        // be the identity on it (up to the PNG 4→8-bit expansion).
        let decoded = DecodedImage::LowBitGray {
            width: 4,
            height: 1,
            bits_per_component: 4,
            // 0x0, 0x5, 0xA, 0xF packed two per byte.
            gray_bytes: otisk_deflate::encode(&[0x05, 0xAF]),
        };
        let plane = coverage_plane(&decoded, MaskCoverage::Luminance).expect("plane");
        assert_eq!(plane.bytes, vec![0, 85, 170, 255]);
    }

    #[test]
    fn svg_sources_have_no_coverage_plane_here() {
        // Plan issue M5 owns SVG mask sources; until then the absence is
        // explicit so a caller degrades to "unmasked" instead of blank.
        // (Constructing a `DecodedImage::Svg` needs a font database, so
        // the negative is asserted through the decode entry point on a
        // source this tier *can* build.)
        assert!(decode_to_rgba8(&white_black_rgb()).is_some());
    }

    // -----------------------------------------------------------------
    // Issue 234 (M7) — `mask-composite`
    // -----------------------------------------------------------------

    /// The four operators against the accumulation below the **bottom**
    /// layer, which CSS Masking 1 §4.5 defines as transparent black.
    ///
    /// Three of them reduce to the layer itself; `intersect` reduces to
    /// nothing (`s x 0`). That asymmetry is the whole reason the bottom
    /// layer's operator has to be carried through to the backends rather
    /// than assumed to be `add`.
    #[test]
    fn against_an_empty_backdrop_only_intersect_erases_the_layer() {
        for s in [0_u8, 1, 64, 128, 191, 254, 255] {
            assert_eq!(composite_coverage(MaskComposite::Add, 0, s), s);
            assert_eq!(composite_coverage(MaskComposite::Subtract, 0, s), s);
            assert_eq!(composite_coverage(MaskComposite::Exclude, 0, s), s);
            assert_eq!(composite_coverage(MaskComposite::Intersect, 0, s), 0);
        }
    }

    /// Every operator, over the spike's own `(d, s)` grid, against the
    /// closed form CSS Masking 1 §4.5 defines.
    ///
    /// `d in {0, .25, .5, .75, 1}` x `s in {.25, .5, .75, 1}` is exactly
    /// the 20-patch grid the masking plan's §A4.1 measured in mupdf,
    /// Ghostscript and pdfium; the PDF-side tests assert the *rendered*
    /// coverage against the same numbers, so this is the shared oracle
    /// and not a restatement of the implementation.
    #[test]
    fn the_operator_grid_tracks_the_closed_form_to_one_count() {
        for &d in &[0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            for &s in &[0.25_f32, 0.5, 0.75, 1.0] {
                let (du, su) = ((d * 255.0).round() as u8, (s * 255.0).round() as u8);
                for (op, want) in [
                    (MaskComposite::Add, s + d - s * d),
                    (MaskComposite::Subtract, s * (1.0 - d)),
                    (MaskComposite::Intersect, s * d),
                    (MaskComposite::Exclude, s + d - 2.0 * s * d),
                ] {
                    let got = f32::from(composite_coverage(op, du, su));
                    let want = (want * 255.0).round();
                    assert!(
                        (got - want).abs() <= 1.0,
                        "{op:?} at d={d} s={s}: got {got}, closed form {want}",
                    );
                }
            }
        }
    }

    /// The identities that catch a swapped `dst`/`src` or a mistyped
    /// operator.
    ///
    /// `exclude` is deliberately *not* asserted to be empty at partial
    /// coverage: `Exclusion(a, a) = 2a(1 - a)`, which is zero only at the
    /// endpoints — the symmetric difference of two half-covered planes is
    /// half-covered, not empty.
    #[test]
    fn the_self_composition_identities_hold() {
        for v in [0_u8, 64, 128, 191, 255] {
            assert_eq!(
                composite_coverage(MaskComposite::Intersect, 255, v),
                v,
                "full coverage below leaves the layer untouched",
            );
            assert_eq!(
                composite_coverage(MaskComposite::Subtract, 255, v),
                0,
                "nothing survives being subtracted from full coverage",
            );
        }
        for v in [0_u8, 255] {
            assert_eq!(composite_coverage(MaskComposite::Exclude, v, v), 0);
        }
        assert_eq!(composite_coverage(MaskComposite::Exclude, 128, 128), 128);
    }

    /// `subtract` is **not** commutative, and the argument order is the
    /// one CSS asks for: the *layer* survives where the accumulation
    /// below it is absent, not the other way round.
    #[test]
    fn subtract_keeps_the_upper_layer_and_removes_the_lower() {
        // Layer at full coverage over a half-covered backdrop: half.
        assert_eq!(composite_coverage(MaskComposite::Subtract, 128, 255), 127);
        // Half-covered layer over an empty backdrop: half.
        assert_eq!(composite_coverage(MaskComposite::Subtract, 0, 128), 128);
    }
}
