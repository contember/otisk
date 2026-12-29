//! Colour management: the CSS `<color>` value types, ICC profile loading,
//! colour-space conversion, `color-mix()`, and spot inks.
//!
//! * [`value`]: [`Color`], [`Rgb`], [`CmykMode`], the values the cascade
//!   produces.
//! * [`icc`]: ICC profile parsing and validation ([`IccProfile`]) and the
//!   sRGB ↔ CMYK [`IccTransform`].
//! * [`convert`]: turns a cascaded colour into the output colour space at
//!   emit time.
//! * [`naive`]: the single implementation of the naïve GCR formula and
//!   the rounding helper every caller shares.
//! * [`mix`]: `color-mix()` (CSS Color 5).
//! * [`spot`]: spot inks and the registry `@spot-color` rules fill.
//!
//! ## One pure-Rust implementation, native and WASM alike
//!
//! **No production crate links `lcms2`, on any target**; this crate is
//! the only colour engine. `lcms2-sys` does not link for
//! `wasm32-unknown-unknown` (no libc), and two implementations (lcms2
//! native, something else in WASM) would diverge bit-for-bit, while the
//! `wasm_parity` test demands SHA-256 equality of the rendered PDF on
//! both targets. So the same code runs everywhere.
//!
//! The price is accuracy: the transform is the naïve sRGB ↔ CMYK GCR
//! formula (`K = 1 - max(R,G,B); C = (1-R-K)/(1-K); …`), which spec §4.4
//! calls "RGB approximation for CMYK content", not a walk of the
//! profile's A2B/B2A tables. A colorimetric transform would extend this
//! seam with a pure-Rust LUT walk, which stays WASM-safe.
//!
//! ## Bundled profiles
//!
//! Three ICC profiles ship in `crates/otisk-color/assets/icc/`:
//!
//! * `sRGB.icc`: IEC 61966-2.1 reference, HP/Microsoft 1998. 3144 B.
//!   Also the PDF/X-4 `DestOutputProfile` for sRGB output.
//! * `CoatedFOGRA39.icc`: basICColor's "ISO Coated v2 300%
//!   (basICColor)" profile, the FOGRA39 dataset. 1 052 612 B. zlib/
//!   libpng licensed.
//! * `USWebCoatedSWOP.icc`: saucecontrol/Compact-ICC-Profiles'
//!   `CGATS001Compat-v2-micro.icc`, the CGATS 001-2009 / SWOP v2
//!   compatibility profile. 8464 B. CC0-licensed.
//!
//! See `assets/icc/README.md` for provenance, licences and the note on
//! substitute profiles. All three are embedded with `include_bytes!`, so
//! the native and WASM artefacts carry the same colour data.

pub mod convert;
pub mod icc;
pub mod mix;
pub mod naive;
pub mod spot;
pub mod value;
pub(crate) mod wide_gamut;

pub use convert::{
    collapse_to_rgb, convert_color, BundledCmyk, ColorSpaceKind, IccProfileRegistry,
};
pub use icc::{IccError, IccProfile, IccTransform, ProfileSpace, RenderingIntent};
pub use mix::{mix_colors, warn_percentage_sum_once, InterpolationSpace};
pub use naive::{
    naive_cmyk_to_rgb, naive_cmyk_to_rgb_pdf, naive_rgb_to_cmyk, naive_rgb_to_cmyk_guarded,
    naive_rgb_to_cmyk_pdf, round_milli, unit_to_byte, F32_EPS,
};
pub use spot::{SeparationAlternate, SpotColorRegistry, SpotInk, SpotPaint};
pub use value::{CmykMode, Color, Rgb};
