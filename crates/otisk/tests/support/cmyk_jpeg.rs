//! Writes small four-component JPEGs: four vertical bands of known ink.
//!
//! No encoder in the dependency tree writes CMYK, and a generated file can
//! vary exactly what the tests are about: the `Adobe` segment, the YCCK
//! transform and an embedded ICC profile. Every 8 x 8 block is one flat
//! colour, so a block is a DC coefficient and nothing else, and with a
//! quantisation step of 1 the samples come back exact (within a rounding step
//! of the colour transform for YCCK).
//!
//! Shared through `#[path]`, so not every includer uses every item.
#![allow(dead_code)]

/// The ink of the bands from left to right: C, M, Y, K, 255 for full ink.
/// Orange red, blue, green, yellow.
pub const BANDS: [[u8; 4]; 4] = [
    [0, 158, 203, 31],
    [178, 102, 0, 85],
    [173, 0, 48, 117],
    [0, 48, 204, 13],
];

/// Width of one band in pixels. The image is square.
pub const BAND: usize = 32;

/// How the samples are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// No `Adobe` segment, 255 is full ink.
    Plain,
    /// `Adobe` segment with transform 0, 255 is no ink.
    AdobeCmyk,
    /// `Adobe` segment with transform 2, 255 is no ink, CMY as YCbCr.
    AdobeYcck,
}

/// All three ways to store the picture.
pub const ALL: [Stored; 3] = [Stored::Plain, Stored::AdobeCmyk, Stored::AdobeYcck];

/// The uncalibrated sRGB colour of a band: `255 * (1 - ink)(1 - black)`.
pub fn rgb_of(band: usize) -> [u8; 3] {
    let [c, m, y, k] = BANDS[band].map(f64::from);
    [c, m, y].map(|ink| ((255.0 - ink) * (255.0 - k) / 255.0).round() as u8)
}

/// The picture as a JPEG, with `icc` in APP2 segments when there is one.
pub fn cmyk_jpeg(stored: Stored, icc: Option<&[u8]>) -> Vec<u8> {
    let side = BAND * BANDS.len();
    let mut out = vec![0xFF, 0xD8];
    if stored != Stored::Plain {
        // "Adobe", version, two flag words, transform.
        let transform = u8::from(stored == Stored::AdobeYcck) * 2;
        let mut adobe = b"Adobe\0\x64\0\0\0\0".to_vec();
        adobe.push(transform);
        segment(&mut out, 0xEE, &adobe);
    }
    if let Some(icc) = icc {
        let chunks: Vec<&[u8]> = icc.chunks(65_000).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let mut body = b"ICC_PROFILE\0".to_vec();
            body.extend([i as u8 + 1, chunks.len() as u8]);
            body.extend(*chunk);
            segment(&mut out, 0xE2, &body);
        }
    }
    // One quantisation table of ones.
    let mut dqt = vec![0];
    dqt.extend([1; 64]);
    segment(&mut out, 0xDB, &dqt);
    // SOF0: 8 bits, height, width, four components without subsampling.
    let [hi, lo] = (side as u16).to_be_bytes();
    let mut sof = vec![8, hi, lo, hi, lo, 4];
    for id in 1..=4 {
        sof.extend([id, 0x11, 0]);
    }
    segment(&mut out, 0xC0, &sof);
    // DC table: the categories 0 to 11, each a code of four bits.
    let mut dc = vec![0x00];
    dc.extend([0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    dc.extend(0..12);
    segment(&mut out, 0xC4, &dc);
    // AC table: end of block, the single bit 0.
    let mut ac = vec![0x10];
    ac.extend([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    ac.push(0);
    segment(&mut out, 0xC4, &ac);
    // SOS: four components, all on table 0.
    segment(&mut out, 0xDA, &[4, 1, 0, 2, 0, 3, 0, 4, 0, 0, 63, 0]);

    let mut bits = Bits::default();
    let mut previous = [0_i32; 4];
    for _row in 0..side / 8 {
        for column in 0..side / 8 {
            let samples = samples_of(BANDS[column * 8 / BAND], stored);
            for (sample, previous) in samples.into_iter().zip(&mut previous) {
                // A flat block: DC is 8 * (sample - 128).
                let dc = (f64::from(sample) - 128.0) * 8.0;
                let dc = dc.round() as i32;
                let difference = dc - *previous;
                *previous = dc;
                let category = 32 - difference.unsigned_abs().leading_zeros();
                bits.push(category, 4);
                let value = if difference < 0 {
                    (difference - 1) as u32
                } else {
                    difference as u32
                };
                bits.push(value, category);
                bits.push(0, 1);
            }
        }
    }
    out.extend(bits.finish());
    out.extend([0xFF, 0xD9]);
    out
}

/// What the file stores for one pixel of `ink`.
fn samples_of(ink: [u8; 4], stored: Stored) -> [f32; 4] {
    match stored {
        Stored::Plain => ink.map(f32::from),
        Stored::AdobeCmyk => ink.map(|v| f32::from(255 - v)),
        Stored::AdobeYcck => {
            // YCCK is the YCbCr of 255 minus the stored CMY, which for
            // inverted samples is the ink itself. K stays as it is.
            let [r, g, b, k] = ink.map(f32::from);
            [
                0.299 * r + 0.587 * g + 0.114 * b,
                128.0 - 0.168_736 * r - 0.331_264 * g + 0.5 * b,
                128.0 + 0.5 * r - 0.418_688 * g - 0.081_312 * b,
                255.0 - k,
            ]
        }
    }
}

fn segment(out: &mut Vec<u8>, code: u8, payload: &[u8]) {
    out.extend([0xFF, code]);
    out.extend((payload.len() as u16 + 2).to_be_bytes());
    out.extend(payload);
}

/// Entropy-coded bits, most significant first, with 0xFF bytes stuffed.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    pending: u32,
    count: u32,
}

impl Bits {
    fn push(&mut self, value: u32, length: u32) {
        for i in (0..length).rev() {
            self.pending = self.pending << 1 | (value >> i & 1);
            self.count += 1;
            if self.count == 8 {
                let byte = self.pending as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0);
                }
                self.pending = 0;
                self.count = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while self.count != 0 {
            self.push(1, 1);
        }
        self.out
    }
}
