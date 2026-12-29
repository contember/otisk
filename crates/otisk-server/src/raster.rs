//! Issue 469 — encoding one rasterised page into the bytes `POST /render`
//! answers with.
//!
//! The engine hands back an RGBA8 buffer ([`otisk::page::raster::RasterPage`])
//! produced by the **same** layout the PDF path uses, so print and raster
//! geometry agree by construction. Everything here is the last step after
//! that: RGBA → PNG or JPEG.
//!
//! GH #199: every image carries the sRGB ICC profile. The pixels are sRGB
//! already (the rasteriser collapses CMYK and spot colours to sRGB), and an
//! untagged file leaves each viewer and social network to guess; embedding
//! the profile (3 KB) states it.
//!
//! Deliberately thin. The `image` crate's encoders are already in the graph
//! (`otisk-page` pulls exactly this version + feature set under
//! `raster-preview`), so this module is a buffer-shape adapter and an error
//! mapping, not a codec.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

use otisk::page::raster::RasterPage;

use crate::error::ApiError;
use crate::routes::render::RasterFormat;

/// Encode `page` in `format`, returning the response bytes.
///
/// # Errors
///
/// [`ApiError::Internal`] if the encoder fails. There is no *input* that
/// should reach it — the dimensions were bounded before the buffer was
/// allocated and the buffer length is the engine's own — so a failure here is
/// a bug or an allocation failure, not a client error, and it is reported as
/// one.
pub(crate) fn encode(
    page: &RasterPage,
    format: RasterFormat,
    jpeg_quality: u8,
) -> Result<Vec<u8>, ApiError> {
    match format {
        RasterFormat::Png => encode_png(page),
        RasterFormat::Jpeg => encode_jpeg(page, jpeg_quality),
    }
}

/// The bundled sRGB IEC 61966-2.1 profile, the one PDF output intents use.
fn srgb_icc() -> Vec<u8> {
    otisk::color::IccProfile::srgb().bytes().to_vec()
}

/// RGBA8 → PNG, alpha preserved.
fn encode_png(page: &RasterPage) -> Result<Vec<u8>, ApiError> {
    let mut out = Vec::new();
    let mut encoder = PngEncoder::new(&mut out);
    encoder
        .set_icc_profile(srgb_icc())
        .map_err(|e| ApiError::Internal {
            message: format!("PNG encoder refused the sRGB profile: {e}"),
        })?;
    encoder
        .write_image(
            &page.rgba,
            page.width_px,
            page.height_px,
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| ApiError::Internal {
            message: format!("PNG encode failed: {e}"),
        })?;
    Ok(out)
}

/// RGBA8 → JPEG, alpha composited onto white first.
///
/// JPEG has no alpha channel. Handing the encoder a 4-channel buffer would
/// either fail or silently reinterpret the bytes, so the composite is not
/// optional — it is what "convert this page to JPEG" has to mean.
fn encode_jpeg(page: &RasterPage, quality: u8) -> Result<Vec<u8>, ApiError> {
    let rgb = composite_on_white(&page.rgba);
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .set_icc_profile(srgb_icc())
        .map_err(|e| ApiError::Internal {
            message: format!("JPEG encoder refused the sRGB profile: {e}"),
        })?;
    encoder
        .write_image(&rgb, page.width_px, page.height_px, ExtendedColorType::Rgb8)
        .map_err(|e| ApiError::Internal {
            message: format!("JPEG encode failed: {e}"),
        })?;
    Ok(out)
}

/// Flatten straight (non-premultiplied) RGBA8 onto an opaque white ground,
/// dropping the alpha channel.
///
/// White because that is the paper the raster backend already seeds every
/// page with — the preview is a proof of what a press puts on stock, and the
/// unpainted areas of a JPEG must read as the same paper the PNG shows, not
/// as black.
///
/// In practice the backend fills the pixmap opaque white before painting, so
/// every sample arrives with `a == 255` and this is the identity. It is
/// written as the general composite anyway: the alternative is a function
/// that is correct only because of an invariant two crates away, and which
/// would produce garbage rather than a wrong-but-obvious result if that
/// invariant ever moved.
fn composite_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for px in rgba.as_chunks::<4>().0 {
        let a = u32::from(px[3]);
        let inv = 255 - a;
        for channel in &px[..3] {
            // `c * a + 255 * (1 - a)` in 0..=255 fixed point, rounded.
            let v = (u32::from(*channel) * a + 255 * inv + 127) / 255;
            rgb.push(u8::try_from(v.min(255)).unwrap_or(255));
        }
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_pixels_survive_the_white_composite_unchanged() {
        // The live case: the raster backend seeds the pixmap opaque white, so
        // every sample reaches the JPEG encoder with a == 255. If the
        // composite altered those, every JPEG this server produces would be
        // subtly wrong in colour.
        let rgba = [10, 200, 255, 255, 0, 0, 0, 255];
        assert_eq!(composite_on_white(&rgba), vec![10, 200, 255, 0, 0, 0]);
    }

    #[test]
    fn transparency_flattens_towards_white_not_black() {
        // The defensive case. A fully transparent pixel must become paper,
        // and a half-transparent black must land midway — the failure this
        // guards is a JPEG whose unpainted margins come out black.
        let rgba = [0, 0, 0, 0, 0, 0, 0, 128];
        let rgb = composite_on_white(&rgba);
        assert_eq!(&rgb[0..3], &[255, 255, 255], "transparent → paper white");
        // `0 × 128/255 + 255 × 127/255` is exactly 127 — the midpoint of the
        // range, since alpha 128 leaves 127/255 of the white ground showing.
        assert_eq!(rgb[3], 127, "half-alpha black → mid grey");
    }

    #[test]
    fn png_and_jpeg_carry_their_magic_bytes() {
        // ACCEPTANCE (469): the response must be a real image of the
        // requested type. Magic bytes are what a caller sniffs, and what
        // Issue 468 showed nobody should have to.
        let page = RasterPage {
            width_px: 2,
            height_px: 2,
            rgba: vec![255; 2 * 2 * 4],
        };
        let png = encode(&page, RasterFormat::Png, 85).expect("png encodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let jpeg = encode(&page, RasterFormat::Jpeg, 85).expect("jpeg encodes");
        assert_eq!(&jpeg[..2], b"\xff\xd8", "JPEG SOI marker");
        assert_eq!(&jpeg[jpeg.len() - 2..], b"\xff\xd9", "JPEG EOI marker");
    }

    #[test]
    fn png_and_jpeg_carry_the_srgb_profile() {
        // GH #199: a social network reading an untagged image guesses its
        // colour space; the profile says sRGB, which is what the pixels are.
        let page = RasterPage {
            width_px: 1,
            height_px: 1,
            rgba: vec![255; 4],
        };
        let png = encode(&page, RasterFormat::Png, 85).expect("png encodes");
        assert!(
            png.windows(4).any(|w| w == b"iCCP"),
            "PNG carries an iCCP chunk"
        );
        let jpeg = encode(&page, RasterFormat::Jpeg, 85).expect("jpeg encodes");
        assert!(
            jpeg.windows(12).any(|w| w == b"ICC_PROFILE\0"),
            "JPEG carries an APP2 ICC_PROFILE segment"
        );
    }
}
