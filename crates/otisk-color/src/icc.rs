//! ICC profile parsing + a deterministic, pure-Rust sRGB ↔ CMYK transform.
//!
//! This module is the **single** colour-transform implementation that
//! both native and WASM builds use. See the `color` module docstring for
//! the rationale and `SPECIFICATION.md` §4.4 / §6.3 for the spec wording
//! on why CMYK is "RGB approximation" in v1.
//!
//! ## What we actually parse
//!
//! We only inspect the **ICC profile header** (128 bytes at the start of
//! every v2 / v4 profile, per ICC.1:2010 §7.2):
//!
//! ```text
//!   off  len  field                meaning
//!   ---  ---  -------------------  ------------------------------------
//!     0    4  profile size         big-endian u32, total byte count
//!     4    4  preferred CMM type
//!     8    4  version              first byte = major version (2 or 4)
//!    12    4  device class         "scnr" | "mntr" | "prtr" | …
//!    16    4  data colour space    "RGB " | "CMYK" | "GRAY" | "Lab " …
//!    20    4  PCS (profile conn)   "XYZ " | "Lab "
//!    24   12  date/time            yyyy-mm-dd hh:mm:ss, big-endian u16s
//!    36    4  magic                MUST be "acsp"  (0x61 0x63 0x73 0x70)
//!    64    4  rendering intent     u32 BE — 0..3
//! ```
//!
//! That's enough to validate the profile, decide how many components a
//! sample of this colour space has (RGB = 3, CMYK = 4, GRAY = 1), and
//! emit a sensible error for malformed bytes. The full A2B / B2A LUT
//! walk that would let us do colorimetrically-correct transforms lives
//! behind a future ticket (Issue 73 / 74) — the `convert` method here
//! is the naïve GCR approximation, documented as such.
//!
//! ## Determinism / WASM parity
//!
//! All arithmetic in `IccTransform::convert` is pure `f32` with no
//! platform intrinsics, no `fma`, and no LUT-based rounding. Identical
//! source bytes ⇒ identical output bytes on every Tier-1 target
//! (verified by `tests/wasm_parity.rs` when CMYK content lands in a
//! fixture — Phase 4 follow-up).

use core::fmt;
use std::borrow::Cow;

use otisk_asset::data::{self, DataItem};

/// Errors returned by [`IccProfile::load`].
///
/// Variants are intentionally minimal — we only validate the bits we
/// actually use. A future LUT-aware loader (Issue 73 follow-up) will
/// extend this enum; it's not `#[non_exhaustive]` because it's a private
/// module type today, but we keep the variant set small on purpose so
/// the parser stays auditable.
#[derive(Debug, PartialEq, Eq)]
pub enum IccError {
    /// Fewer than 128 header bytes were supplied — the header alone is
    /// 128 B per ICC.1:2010 §7.2, so any shorter input is malformed.
    TooShort,
    /// The declared profile size (header bytes 0..4) does not match the
    /// length of the supplied buffer. Real ICC files always agree.
    SizeMismatch {
        /// What the header claimed.
        declared: usize,
        /// What we actually got.
        actual: usize,
    },
    /// Header bytes 36..40 are not the four ASCII characters `acsp`.
    BadMagic,
    /// Data colour-space signature (header bytes 16..20) is one we
    /// don't yet support — the engine currently understands `RGB `,
    /// `CMYK` and `GRAY`. We surface the raw four-char tag so callers
    /// can log it for diagnostics.
    UnsupportedSpace([u8; 4]),
}

impl fmt::Display for IccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("ICC profile too short (need ≥ 128-byte header)"),
            Self::SizeMismatch { declared, actual } => write!(
                f,
                "ICC profile size mismatch: header declares {declared} bytes, buffer has {actual}"
            ),
            Self::BadMagic => f.write_str("ICC profile missing `acsp` magic at byte 36"),
            Self::UnsupportedSpace(tag) => {
                write!(
                    f,
                    "ICC profile colour-space `{}` not supported (need RGB / CMYK / GRAY)",
                    String::from_utf8_lossy(tag)
                )
            }
        }
    }
}

impl std::error::Error for IccError {}

/// The data colour space encoded in an ICC profile header
/// (ICC.1:2010 §7.2.6, "data colour space field").
///
/// We expose this as an enum rather than the raw 4-char tag so callers
/// can `match` on it without spelling the magic constants. The enum is
/// the *parsed* answer; the raw signature is recoverable via
/// [`IccProfile::space_tag`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSpace {
    /// `"RGB "` — three-component additive colour, 3-element samples.
    Rgb,
    /// `"CMYK"` — four-component subtractive colour, 4-element samples.
    Cmyk,
    /// `"GRAY"` — single-component luminance, 1-element samples.
    Gray,
}

impl ProfileSpace {
    /// How many `f32` components a sample in this colour space carries.
    ///
    /// Used by [`IccTransform::convert`] to size its output buffer and
    /// by callers (Issue 73 will read it off the source-fragment colour
    /// type) to choose the matching PDF colour operator.
    #[must_use]
    pub const fn n_components(self) -> usize {
        match self {
            Self::Rgb => 3,
            Self::Cmyk => 4,
            Self::Gray => 1,
        }
    }
}

/// PDF / ICC rendering intent (ICC.1:2010 §7.2.15, "rendering intent
/// field"). The PDF spec mirrors these four values in the
/// `/Intent` entry of an ExtGState (PDF 32000-1:2008 §11.7.6).
///
/// The naïve transform in [`IccTransform::convert`] is intent-blind
/// today — the field is here so the API shape matches the issue spec
/// and so the LUT-aware Issue 73 follow-up can route on it without an
/// API break. The value is still recorded inside the transform so a
/// future PDF tagger can read it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderingIntent {
    /// ICC code 0 — preserve overall appearance, compress gamut.
    Perceptual,
    /// ICC code 1 — preserve in-gamut colours, clip out-of-gamut.
    RelativeColorimetric,
    /// ICC code 2 — preserve saturation, distort hue/lightness.
    Saturation,
    /// ICC code 3 — preserve absolute colorimetry incl. media white.
    AbsoluteColorimetric,
}

/// A loaded ICC profile.
///
/// Holds the raw bytes, which PDF emit streams into the
/// `DestOutputProfile` dictionary, plus the small handful of parsed
/// header fields we use to drive the rest of the pipeline.
///
/// A bundled profile borrows its bytes from the binary, so loading and
/// cloning one copies nothing. A profile loaded from a document owns its
/// bytes, and cloning it copies them.
#[derive(Clone, Debug)]
pub struct IccProfile {
    /// The full ICC byte stream as supplied to [`Self::load`]. Used by
    /// PDF emit (`pdf::emit::write_output_intent`) to stream the bytes
    /// straight into a `/DestOutputProfile` flate-compressed stream.
    bytes: Cow<'static, [u8]>,
    /// Parsed data colour space (header bytes 16..20).
    space: ProfileSpace,
    /// The raw 4-char data colour-space signature, kept around for
    /// diagnostics / round-tripping into the PDF `/N` entry.
    space_tag: [u8; 4],
    /// ICC version major (header byte 8). v2 and v4 are both common in
    /// the wild; we accept either.
    version_major: u8,
}

impl IccProfile {
    /// Parse an ICC profile from raw bytes.
    ///
    /// Validates:
    ///
    /// * the buffer is at least 128 bytes (the ICC header is fixed-size);
    /// * the declared profile size matches the buffer length;
    /// * the `acsp` magic at byte 36;
    /// * the data colour-space tag is one we recognise (RGB / CMYK /
    ///   GRAY — extend in `parse_space` when adding more).
    ///
    /// Does **not** parse the tag table or the A2B/B2A LUTs — those
    /// land in a future ticket. The result is enough to drive the
    /// pipeline at the Phase 4 seam: identify the profile, know how
    /// many components a sample carries, embed the bytes in a PDF.
    ///
    /// # Errors
    ///
    /// Returns [`IccError`] for any of the validation failures above.
    pub fn load(bytes: &[u8]) -> Result<Self, IccError> {
        Self::parse(Cow::Owned(bytes.to_vec()))
    }

    /// [`Self::load`] over bytes that are either owned or bundled. A
    /// bundled profile stays borrowed: every render builds a registry of
    /// all three, and copying FOGRA39 alone would cost 1 MiB each time.
    fn parse(bytes: Cow<'static, [u8]>) -> Result<Self, IccError> {
        if bytes.len() < 128 {
            return Err(IccError::TooShort);
        }
        // Header byte 0..4 is the profile size, big-endian. Mismatch
        // ⇒ buffer was truncated or has trailing junk — either way the
        // profile is malformed.
        let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if declared != bytes.len() {
            return Err(IccError::SizeMismatch {
                declared,
                actual: bytes.len(),
            });
        }
        // The `acsp` magic at byte 36 is the canonical "is this an ICC
        // profile?" check — every v2 / v4 profile carries it.
        if &bytes[36..40] != b"acsp" {
            return Err(IccError::BadMagic);
        }
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&bytes[16..20]);
        let space = parse_space(tag)?;
        let version_major = bytes[8];
        Ok(Self {
            bytes,
            space,
            space_tag: tag,
            version_major,
        })
    }

    /// The sRGB IEC 61966-2.1 reference profile (HP/Microsoft 1998).
    ///
    /// Same 3144-byte blob Phase 1 FU4 baked into the PDF/X-4
    /// `DestOutputProfile`; see `crates/otisk/assets/icc/README.md`
    /// for provenance and license.
    ///
    /// # Panics
    ///
    /// Panics if the bundled bytes fail [`Self::load`]. That can only
    /// happen if the file on disk has been corrupted; the build would
    /// have failed at `include_bytes!` time otherwise.
    #[must_use]
    pub fn srgb() -> Self {
        Self::parse(Cow::Borrowed(SRGB_ICC)).expect("bundled sRGB.icc must parse")
    }

    /// "Coated FOGRA39" — basICColor's ISO Coated v2 300% profile
    /// (1.05 MB). The de-facto European CMYK print standard, mirrored
    /// from the Scribus distribution under zlib/libpng terms.
    ///
    /// # Panics
    ///
    /// Same contract as [`Self::srgb`] — only fires on a corrupted
    /// build artefact.
    ///
    /// In a build that leaves its data out ([`otisk_asset::data`]) and has
    /// not been given the profile, this is a stand-in that knows what the
    /// header says and has no bytes. Colour conversion needs only the
    /// header; [`Self::bytes`] records that the file is missing.
    #[must_use]
    pub fn fogra39() -> Self {
        match data::bytes(DataItem::Fogra39, COATED_FOGRA39_ICC) {
            Some(bytes) => {
                Self::parse(Cow::Borrowed(bytes)).expect("bundled CoatedFOGRA39.icc must parse")
            }
            None => Self::fogra39_stand_in(),
        }
    }

    fn fogra39_stand_in() -> Self {
        Self {
            bytes: Cow::Borrowed(&[]),
            space: ProfileSpace::Cmyk,
            space_tag: *b"CMYK",
            version_major: 2,
        }
    }

    /// "U.S. Web Coated SWOP v2" — saucecontrol/Compact-ICC-Profiles'
    /// CGATS 001-2009 compatibility CMYK profile (8.4 KB, CC0). See
    /// deviation 71.X in `assets/icc/README.md` for why we ship the
    /// compact CGATS001 profile rather than Adobe's original SWOP v2:
    /// licensing on the original Adobe blob is unclear, and CGATS001 is
    /// the dataset SWOP v2 is built from.
    ///
    /// # Panics
    ///
    /// Same contract as [`Self::srgb`].
    #[must_use]
    pub fn swop_v2() -> Self {
        Self::parse(Cow::Borrowed(US_WEB_COATED_SWOP_ICC))
            .expect("bundled USWebCoatedSWOP.icc must parse")
    }

    /// Raw profile bytes — used by `pdf::emit::write_output_intent` to
    /// stream the profile straight into the PDF `DestOutputProfile`.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        // Only the FOGRA39 stand-in is empty: `parse` refuses fewer than
        // 128 bytes.
        if self.bytes.is_empty() {
            data::record_missing(DataItem::Fogra39);
        }
        &self.bytes
    }

    /// [`Self::bytes`] for a caller that may never use them: empty, and not
    /// recorded, when the file is missing. Whoever then does use them checks
    /// for empty and records it.
    #[must_use]
    pub fn bytes_or_empty(&self) -> &[u8] {
        &self.bytes
    }

    /// The parsed data colour-space.
    #[must_use]
    pub fn profile_space(&self) -> ProfileSpace {
        self.space
    }

    /// The raw 4-char data colour-space signature, e.g. `b"CMYK"`.
    #[must_use]
    pub fn space_tag(&self) -> [u8; 4] {
        self.space_tag
    }

    /// ICC version major (typically 2 or 4).
    #[must_use]
    pub fn version_major(&self) -> u8 {
        self.version_major
    }

    /// Number of components a sample in this profile's colour space
    /// carries — convenience wrapper around `profile_space().n_components()`.
    #[must_use]
    pub fn n_components(&self) -> usize {
        self.space.n_components()
    }
}

/// Map a 4-char ICC colour-space signature to the enum. Trailing
/// spaces in the ICC tag (e.g. `RGB ` ⇒ "RGB" + 0x20) are part of the
/// signature — we match the raw 4-byte form rather than trimming.
fn parse_space(tag: [u8; 4]) -> Result<ProfileSpace, IccError> {
    match &tag {
        b"RGB " => Ok(ProfileSpace::Rgb),
        b"CMYK" => Ok(ProfileSpace::Cmyk),
        b"GRAY" => Ok(ProfileSpace::Gray),
        _ => Err(IccError::UnsupportedSpace(tag)),
    }
}

/// A configured (src, dst, intent) colour transform.
///
/// Today this is a thin wrapper around the pair of profile spaces — the
/// actual numerics live in [`Self::convert`] and dispatch on the
/// (source, destination) pair. The struct stores the [`RenderingIntent`]
/// so Issue 73's LUT-aware extension can route on it without an API
/// break; the naïve GCR / Demichel formulas implemented here are
/// intent-blind.
#[derive(Clone, Copy, Debug)]
pub struct IccTransform {
    src: ProfileSpace,
    dst: ProfileSpace,
    intent: RenderingIntent,
}

impl IccTransform {
    /// Build a new transform.
    ///
    /// Takes profile references rather than owned profiles so the
    /// caller can keep the loaded profile around (it's also what
    /// `pdf::emit` will want to do with the `DestOutputProfile` blob).
    /// The transform itself is cheap to clone — it carries only three
    /// small enum values.
    #[must_use]
    pub fn new(src: &IccProfile, dst: &IccProfile, intent: RenderingIntent) -> Self {
        Self {
            src: src.profile_space(),
            dst: dst.profile_space(),
            intent,
        }
    }

    /// Source profile space the transform was built against.
    #[must_use]
    pub fn src_space(&self) -> ProfileSpace {
        self.src
    }

    /// Destination profile space the transform was built against.
    #[must_use]
    pub fn dst_space(&self) -> ProfileSpace {
        self.dst
    }

    /// Rendering intent the transform was built with. Today this is
    /// only metadata (see the module docstring); future LUT-aware
    /// implementations will switch on it.
    #[must_use]
    pub fn intent(&self) -> RenderingIntent {
        self.intent
    }

    /// Convert a single colour sample.
    ///
    /// Input length must match `src_space().n_components()`; output
    /// length is `dst_space().n_components()`. Each component is in
    /// `[0.0, 1.0]`; out-of-range inputs are clamped at the seam so a
    /// rogue caller can't produce NaNs.
    ///
    /// The implemented transforms are:
    ///
    /// * RGB → RGB, CMYK → CMYK, GRAY → GRAY — identity (we assume
    ///   the profiles share the same encoding curve; for v1 this is
    ///   acceptable since the PDF emit pass tags the resulting samples
    ///   with the destination profile anyway).
    /// * RGB → CMYK — naïve GCR (gray-component replacement):
    ///   `K = 1 - max(R,G,B)`, `C = (1-R-K)/(1-K)`, etc. This is the
    ///   formula every textbook prints for "approximate CMYK"; see
    ///   e.g. ISO 12647-2 §B.2 for the print-side reference.
    /// * CMYK → RGB — the inverse:
    ///   `R = (1-C)·(1-K)`, `G = (1-M)·(1-K)`, `B = (1-Y)·(1-K)`.
    /// * GRAY ↔ RGB — replicate / average. Useful for the
    ///   `<color-profile>` follow-up (Issue 72).
    /// * Anything else — returns a zero-filled output of the right
    ///   length. We never panic on a malformed sample length; we just
    ///   produce a deterministic default.
    ///
    /// # Panics
    ///
    /// Does not panic. Sample-length mismatches are tolerated by
    /// reading up to `min(samples.len(), expected)` and zero-padding;
    /// this matches the contract in the issue brief ("naïve transform
    /// is good enough for Phase 4") and keeps callers simple.
    #[must_use]
    pub fn convert(&self, samples: &[f32]) -> Vec<f32> {
        let n_in = self.src.n_components();
        let mut input = [0.0_f32; 4];
        for (slot, &v) in input.iter_mut().zip(samples.iter()).take(n_in) {
            *slot = v.clamp(0.0, 1.0);
        }
        match (self.src, self.dst) {
            (ProfileSpace::Rgb, ProfileSpace::Rgb)
            | (ProfileSpace::Cmyk, ProfileSpace::Cmyk)
            | (ProfileSpace::Gray, ProfileSpace::Gray) => input[..n_in].to_vec(),
            (ProfileSpace::Rgb, ProfileSpace::Cmyk) => {
                let (r, g, b) = (input[0], input[1], input[2]);
                // Canonical COMPUTE-tier policy: epsilon black-guard
                // (`k >= 1.0 - F32_EPS`) + clamp all four, no rounding.
                // Owned by `crate::naive::naive_rgb_to_cmyk_guarded`;
                // this is exactly icc's historical policy, now shared.
                let (c, m, y, k) = crate::naive::naive_rgb_to_cmyk_guarded(r, g, b);
                vec![c, m, y, k]
            }
            (ProfileSpace::Cmyk, ProfileSpace::Rgb) => {
                let (r, g, b) =
                    crate::naive::naive_cmyk_to_rgb(input[0], input[1], input[2], input[3]);
                vec![r, g, b]
            }
            (ProfileSpace::Rgb, ProfileSpace::Gray) => {
                // Rec.709 luma (the same coefficients libtiff /
                // ImageMagick use for grayscale-from-sRGB). Pure-Rust
                // f32; identical on native + WASM.
                let (r, g, b) = (input[0], input[1], input[2]);
                vec![(0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0)]
            }
            (ProfileSpace::Gray, ProfileSpace::Rgb) => {
                let g = input[0];
                vec![g, g, g]
            }
            (ProfileSpace::Cmyk, ProfileSpace::Gray) => {
                // Go via RGB to keep the path consistent with the
                // CMYK → RGB → GRAY chain Issue 73 will follow when it
                // emits soft-proof preview thumbnails.
                let (r, g, b) =
                    crate::naive::naive_cmyk_to_rgb(input[0], input[1], input[2], input[3]);
                vec![(0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0)]
            }
            (ProfileSpace::Gray, ProfileSpace::Cmyk) => {
                // Inverse of the CMYK→GRAY chain: replicate the gray
                // channel into RGB and re-separate.
                let g = input[0];
                let k = 1.0 - g;
                vec![0.0, 0.0, 0.0, k.clamp(0.0, 1.0)]
            }
        }
    }
}

// The bundled profiles are `static`, not `const`: a static exists once in
// the binary, while every crate that evaluates a `const` holding bytes gets
// its own copy. FOGRA39 is 1 MiB; a second copy cost the `@otisk/preview`
// bundle 794 KB gzip. Other crates read these through `IccProfile`.

/// Bundled sRGB IEC 61966-2.1 ICC v2 profile (HP/Microsoft 1998, 3144 B).
static SRGB_ICC: &[u8] = include_bytes!("../assets/icc/sRGB.icc");

/// Bundled Coated FOGRA39 (basICColor's "ISO Coated v2 300%"). 1 052 612 B.
static COATED_FOGRA39_ICC: &[u8] = include_bytes!("../assets/icc/CoatedFOGRA39.icc");

/// Bundled CGATS001 compatibility profile, SWOP v2 substitute. 8464 B.
static US_WEB_COATED_SWOP_ICC: &[u8] = include_bytes!("../assets/icc/USWebCoatedSWOP.icc");

#[cfg(test)]
mod tests {
    use super::*;

    /// Acceptance #1 — sRGB loads, header says RGB.
    #[test]
    fn srgb_profile_loads_as_rgb() {
        let p = IccProfile::srgb();
        assert_eq!(p.profile_space(), ProfileSpace::Rgb);
        assert_eq!(p.n_components(), 3);
        assert_eq!(&p.space_tag(), b"RGB ");
        // The Phase 1 FU4 bundle is v2; check it round-trips so the
        // parser doesn't silently re-encode the version byte.
        assert_eq!(p.version_major(), 2);
        // Bytes must match what `include_bytes!` saw — used by PDF emit
        // to stream the same blob into `DestOutputProfile`.
        assert_eq!(p.bytes().len(), 3144);
    }

    /// Acceptance #2 — FOGRA39 loads, header says CMYK.
    #[test]
    fn fogra39_profile_loads_as_cmyk() {
        let p = IccProfile::fogra39();
        assert_eq!(p.profile_space(), ProfileSpace::Cmyk);
        assert_eq!(p.n_components(), 4);
        assert_eq!(&p.space_tag(), b"CMYK");
        // basICColor blob is v2; ICC v2 was the de-facto print profile
        // version through ~2010 and is still the most common CMYK
        // version in the wild.
        assert_eq!(p.version_major(), 2);
        // Spot-check the size: the Scribus mirror ships 1 052 612 B.
        assert_eq!(p.bytes().len(), 1_052_612);
    }

    /// SWOP-v2 substitute also loads as CMYK.
    #[test]
    fn swop_v2_profile_loads_as_cmyk() {
        let p = IccProfile::swop_v2();
        assert_eq!(p.profile_space(), ProfileSpace::Cmyk);
        assert_eq!(p.n_components(), 4);
        assert_eq!(p.bytes().len(), 8464);
    }

    /// Acceptance #3 — converting pure-red sRGB through to FOGRA39
    /// produces a non-degenerate CMYK 4-tuple. With naïve GCR the
    /// expected output for `(1, 0, 0)` is exactly `[0, 1, 1, 0]`
    /// (max = 1 ⇒ K = 0; C = (1-1)/1 = 0; M = (1-0)/1 = 1; Y = 1).
    #[test]
    fn srgb_red_maps_to_cmyk_red_naive() {
        let src = IccProfile::srgb();
        let dst = IccProfile::fogra39();
        let xform = IccTransform::new(&src, &dst, RenderingIntent::Perceptual);
        let cmyk = xform.convert(&[1.0, 0.0, 0.0]);
        assert_eq!(cmyk.len(), 4);
        // Exact equality is fine for the naïve formula — no LUT, no
        // f32 drift past the first divide (1/1 = 1.0 exactly).
        let expect = [0.0_f32, 1.0, 1.0, 0.0];
        for (i, (got, want)) in cmyk.iter().zip(expect.iter()).enumerate() {
            assert!(
                (got - want).abs() < 1e-6,
                "component {i}: got {got}, want {want}"
            );
        }
    }

    /// Acceptance #4 — sRGB → FOGRA39 → sRGB of pure red recovers
    /// pure red. Naïve GCR is its own inverse for the primary corners
    /// of the cube, so the round-trip is bit-exact (no profile-
    /// dependent drift, since the same algorithm runs both ways).
    /// Tolerance: 0.02 per channel, per the issue brief.
    #[test]
    fn round_trip_rgb_cmyk_rgb_pure_red() {
        let srgb = IccProfile::srgb();
        let cmyk_profile = IccProfile::fogra39();
        let to_cmyk =
            IccTransform::new(&srgb, &cmyk_profile, RenderingIntent::RelativeColorimetric);
        let to_rgb = IccTransform::new(&cmyk_profile, &srgb, RenderingIntent::RelativeColorimetric);
        let cmyk = to_cmyk.convert(&[1.0, 0.0, 0.0]);
        let rgb = to_rgb.convert(&cmyk);
        assert_eq!(rgb.len(), 3);
        let expect = [1.0_f32, 0.0, 0.0];
        for (i, (got, want)) in rgb.iter().zip(expect.iter()).enumerate() {
            assert!(
                (got - want).abs() < 0.02,
                "channel {i}: got {got}, want ~{want}"
            );
        }
    }

    /// Pure black RGB hits the K-saturated branch and emits the
    /// canonical `[0, 0, 0, 1]` rather than dividing by zero. Without
    /// the early return the naïve formula yields NaNs (1/0).
    #[test]
    fn srgb_black_to_cmyk_emits_pure_k() {
        let xform = IccTransform::new(
            &IccProfile::srgb(),
            &IccProfile::fogra39(),
            RenderingIntent::Perceptual,
        );
        let cmyk = xform.convert(&[0.0, 0.0, 0.0]);
        assert_eq!(cmyk, vec![0.0, 0.0, 0.0, 1.0]);
    }

    /// Malformed inputs are rejected with stable, matchable error
    /// variants. Used by Issue 72 (user-supplied ICCs) to translate
    /// the parse error into a user-facing diagnostic.
    #[test]
    fn malformed_profiles_are_rejected() {
        // Too short — the header alone is 128 B.
        assert!(matches!(
            IccProfile::load(&[0u8; 64]),
            Err(IccError::TooShort)
        ));
        // Right length, but no `acsp` magic.
        let mut bogus = vec![0u8; 256];
        bogus[0..4].copy_from_slice(&(256u32).to_be_bytes());
        assert!(matches!(IccProfile::load(&bogus), Err(IccError::BadMagic)));
        // Magic OK, but the colour-space tag is `Lab ` which we don't
        // yet support — surfaced as a typed error for diagnostics.
        let mut lab = vec![0u8; 256];
        lab[0..4].copy_from_slice(&(256u32).to_be_bytes());
        lab[16..20].copy_from_slice(b"Lab ");
        lab[36..40].copy_from_slice(b"acsp");
        assert!(matches!(
            IccProfile::load(&lab),
            Err(IccError::UnsupportedSpace(tag)) if &tag == b"Lab "
        ));
        // Declared size mismatch — header says 1024, buffer is 256.
        let mut mismatch = vec![0u8; 256];
        mismatch[0..4].copy_from_slice(&(1024u32).to_be_bytes());
        mismatch[36..40].copy_from_slice(b"acsp");
        assert!(matches!(
            IccProfile::load(&mismatch),
            Err(IccError::SizeMismatch {
                declared: 1024,
                actual: 256,
            })
        ));
    }

    /// Identity transform (sRGB → sRGB) is bit-exact.
    #[test]
    fn srgb_to_srgb_identity() {
        let p = IccProfile::srgb();
        let xform = IccTransform::new(&p, &p, RenderingIntent::Perceptual);
        let out = xform.convert(&[0.25, 0.5, 0.75]);
        assert_eq!(out, vec![0.25_f32, 0.5, 0.75]);
    }

    /// Determinism — repeated convert() calls with the same input
    /// produce bit-identical output. The wasm-parity contract relies
    /// on this; if the transform ever picks up a platform-dependent
    /// intrinsic this test should be the first place to catch it.
    #[test]
    fn transform_is_deterministic() {
        let xform = IccTransform::new(
            &IccProfile::srgb(),
            &IccProfile::fogra39(),
            RenderingIntent::Perceptual,
        );
        // A handful of arbitrary samples — none on the cube corners so
        // the divisions in the GCR path actually run.
        let samples: &[[f32; 3]] = &[
            [0.1, 0.2, 0.3],
            [0.7, 0.5, 0.2],
            [0.95, 0.05, 0.45],
            [0.33, 0.66, 0.99],
        ];
        for s in samples {
            let a = xform.convert(s);
            let b = xform.convert(s);
            assert_eq!(a, b, "non-deterministic transform for {s:?}");
        }
    }

    /// Intent is preserved on the transform — Issue 73 will read it
    /// back to choose the right `/Intent` ExtGState entry on the PDF
    /// content-stream side.
    #[test]
    fn transform_records_intent() {
        let p = IccProfile::srgb();
        for intent in [
            RenderingIntent::Perceptual,
            RenderingIntent::RelativeColorimetric,
            RenderingIntent::Saturation,
            RenderingIntent::AbsoluteColorimetric,
        ] {
            let xform = IccTransform::new(&p, &p, intent);
            assert_eq!(xform.intent(), intent);
        }
    }
}
