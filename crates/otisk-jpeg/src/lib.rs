//! Four-component JPEGs (CMYK and YCCK): how the ink values are stored, and
//! the decode to RGBA.
//!
//! ## Two conventions, told apart by one marker
//!
//! A JPEG stores samples, not their meaning. Adobe's applications write CMYK
//! inverted, 255 for no ink, and sign the file with an `Adobe` APP14 segment;
//! a file without that segment stores ink as ink, 255 for full. Pillow,
//! img2pdf and MuPDF tell the two apart the same way.
//!
//! The PDF `DCTDecode` filter only undoes the YCCK transform. It hands over
//! the samples as stored (ISO 32000-1 §7.4.8), so an image dictionary has to
//! say `/Decode [1 0 1 0 1 0 1 0]` for an inverted file.
//!
//! [`cmyk_samples`] answers the question for every path that draws or embeds
//! a JPEG, and [`decode_cmyk`] is the only decode of such a file to pixels.

use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

/// How a four-component JPEG stores its ink values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmykSamples {
    /// 255 is full ink. The file has no `Adobe` segment.
    Plain,
    /// 255 is no ink. The file has an `Adobe` segment.
    Inverted,
}

/// Opaque RGBA8 pixels, row by row, `width * height * 4` bytes.
#[derive(Clone, Debug)]
pub struct RgbaPixels {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The samples; alpha is always 255.
    pub rgba: Vec<u8>,
}

/// How `jpeg` stores its ink values, or `None` when it does not have four
/// components (or is no JPEG at all).
///
/// Reads the segments before the first scan only. Like libjpeg and
/// `zune-jpeg` it skips stray bytes between segments.
#[must_use]
pub fn cmyk_samples(jpeg: &[u8]) -> Option<CmykSamples> {
    let mut rest = jpeg.strip_prefix(&[0xFF, 0xD8])?;
    let mut components = None;
    let mut samples = CmykSamples::Plain;
    while let Some(marker) = rest.iter().position(|&b| b == 0xFF) {
        rest = &rest[marker..];
        // Any number of 0xFF fill bytes may precede the code.
        let Some(code_at) = rest.iter().position(|&b| b != 0xFF) else {
            break;
        };
        let code = rest[code_at];
        rest = &rest[code_at + 1..];
        match code {
            // A stuffed byte, TEM, RSTn and SOI have no length.
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            // The end of the image, or the first scan.
            0xD9 | 0xDA => break,
            _ => {}
        }
        let Some(&[hi, lo]) = rest.first_chunk::<2>() else {
            break;
        };
        // The length counts its own two bytes.
        let length = usize::from(u16::from_be_bytes([hi, lo]));
        let Some(payload) = rest.get(2..length) else {
            break;
        };
        match code {
            // DHT, JPG and DAC share the range of the frame headers.
            0xC4 | 0xC8 | 0xCC => {}
            // Precision (1), height (2), width (2), number of components.
            0xC0..=0xCF => components = payload.get(5).copied(),
            0xEE if payload.len() >= 12 && payload.starts_with(b"Adobe") => {
                samples = CmykSamples::Inverted;
            }
            _ => {}
        }
        rest = &rest[length..];
    }
    (components == Some(4)).then_some(samples)
}

/// Decode a four-component JPEG to RGBA.
///
/// The colours are the uncalibrated `R = (1 - C)(1 - K)`: a profile in the
/// file is not applied. `None` when the file does not have four components or
/// does not decode. Allocates one buffer of `width * height * 4` bytes next to
/// what the decoder itself needs, and refuses sides over 16384 pixels.
#[must_use]
pub fn decode_cmyk(jpeg: &[u8]) -> Option<RgbaPixels> {
    let samples = cmyk_samples(jpeg)?;
    // To RGB `zune-jpeg` takes every CMYK file for an inverted one, so a plain
    // file is asked for as stored and converted here. Never ask it for RGBA:
    // for four-component input it fills the RGBA rows at the width of RGB ones.
    let stored = match samples {
        CmykSamples::Inverted => ColorSpace::RGB,
        CmykSamples::Plain => ColorSpace::CMYK,
    };
    let options = DecoderOptions::default().jpeg_set_out_colorspace(stored);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    let pixels = width.checked_mul(height)?;
    let mut rgba = vec![0; pixels.checked_mul(4)?];
    decoder.decode_into(&mut rgba).ok()?;
    match samples {
        // The RGB triples fill the first three quarters. Spread them from the
        // end, where no write reaches a triple that is still to be read.
        CmykSamples::Inverted => {
            for i in (0..pixels).rev() {
                let (r, g, b) = (rgba[i * 3], rgba[i * 3 + 1], rgba[i * 3 + 2]);
                rgba[i * 4..i * 4 + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        CmykSamples::Plain => {
            for pixel in rgba.as_chunks_mut::<4>().0 {
                let [c, m, y, k] = *pixel;
                *pixel = [without(c, k), without(m, k), without(y, k), 255];
            }
        }
    }
    Some(RgbaPixels {
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        rgba,
    })
}

/// `255 * (1 - ink)(1 - black)`, rounded.
fn without(ink: u8, black: u8) -> u8 {
    let product = u16::from(255 - ink) * u16::from(255 - black);
    ((u32::from(product) + 127) / 255) as u8
}
