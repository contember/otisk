//! Issue 358: honour PNG `gAMA` / `cHRM` / `sRGB` chunks + gray `iCCP`
//! profiles by deterministic sample conversion at decode time.
//!
//! ## Why convert samples instead of synthesising a profile
//!
//! The engine tags untagged decoded PNGs with the bundled sRGB v2
//! profile (`box_tree::build::assign_icc_pool_slot`). Before this
//! issue a gamma-1.0 (linear) PNG therefore had its linear samples
//! *interpreted* as sRGB-encoded — a severe, silent tone shift in
//! PDF/X-4 output. Of the two viable fixes (issue 358 design (a):
//! convert samples to sRGB at decode; design (b): synthesise a
//! matching ICC profile), design (a) is implemented: it keeps the
//! profile writer untouched, the decoded image then *truthfully*
//! carries the sRGB fallback profile, and every downstream byte
//! (deflate stream, XObject dict, ICC pool) flows through existing
//! code paths.
//!
//! ## Precedence (PNG 1.2 §4.2 + §11.3.3)
//!
//! `iCCP` > `sRGB` > `gAMA`/`cHRM` > untagged-sRGB-fallback:
//!
//! * `iCCP` present → no conversion; the embedded profile is honoured
//!   verbatim downstream (Issue 79/103) — **except** a Gray-space
//!   profile on a gray PNG, which cannot tag the always-RGB-expanded
//!   XObject (the emitter's `/N == 3` guard). For those the gray TRC
//!   is applied here (gray → linear → sRGB-encoded neutral) so the
//!   sRGB tag downstream is truthful; see [`PngColorTreatment::GrayIccpTrc`].
//! * `sRGB` chunk present → samples are already sRGB; no conversion
//!   (the chunk is now *explicitly* honoured rather than relying on
//!   the fallback coincidence).
//! * `gAMA` / `cHRM` present and differing from their sRGB-equivalent
//!   values beyond the documented tolerance → convert: γ-decode →
//!   (optionally) RGB→XYZ via the cHRM primaries → Bradford-adapt to
//!   D65 → XYZ→linear-sRGB → sRGB-encode.
//! * Untagged → no conversion (fallback IS sRGB; byte-identical to
//!   the pre-358 output).
//!
//! ## Tolerance
//!
//! The PNG spec recommends writers tag sRGB-encoded images with
//! `gAMA = 45455` and the sRGB chromaticities. Converting such images
//! through an exact 1/2.2 power and back through the piecewise sRGB
//! curve would *change* bytes for images that are already correct, so
//! conversion is gated:
//!
//! * `gAMA` within ±[`GAMA_TOLERANCE`] (500 = 1.1 %) of
//!   [`GAMA_SRGB`] (45455) is treated as sRGB transfer — no
//!   conversion, and the piecewise sRGB EOTF is used for
//!   linearisation when a differing `cHRM` still forces the matrix
//!   path.
//! * each `cHRM` coordinate within ±[`CHRM_TOLERANCE`] (500 =
//!   0.005 chromaticity) of the sRGB primaries/white is treated as
//!   sRGB primaries.
//!
//! Both tolerances absorb the rounding variants real encoders write
//! (45454 vs 45455, 31269 vs 31270, …) while catching every
//! intentionally different encoding (linear γ=1.0 → 100000, Mac
//! γ=1.8 → 55556, Display-P3 / BT.2020 primaries).
//!
//! ## Determinism / WASM parity (the risk item)
//!
//! All conversion math uses **only** IEEE-754 `f64` add / sub / mul /
//! div, comparisons, `floor`, `clamp` and `to_bits`/`from_bits` — no
//! `std` transcendentals (`powf` / `ln` / `exp` round differently
//! across libm implementations). The two power steps go through
//! [`det_pow01`], a fixed-order software pow (`exp2(y·log2(x))` with
//! Horner-evaluated polynomial kernels). Basic f64 arithmetic is
//! bit-exact on every Tier-1 target *including*
//! `wasm32-unknown-unknown` (the WASM spec mandates IEEE-754
//! semantics for `f64.add/sub/mul/div/floor`), Rust never
//! auto-contracts to FMA, and the evaluation order is fixed by the
//! source — so the 256-entry γ-LUTs, the 65536-entry encode LUT and
//! the 3×3 matrices are generated bit-identically at runtime on
//! native and WASM. Per-pixel work is integer LUT indexing plus a
//! fixed-order 3×3 multiply, hence byte-identical output everywhere.

use crate::icc_detect::{IccSniff, SourceColorClass};

/// `gAMA` value the PNG spec recommends for sRGB-encoded samples
/// (file gamma 1/2.2 × 100 000).
pub const GAMA_SRGB: u32 = 45_455;

/// Tolerance around [`GAMA_SRGB`] inside which a `gAMA` chunk is
/// treated as declaring sRGB transfer (no conversion). 500 ≈ 1.1 % in
/// gamma — far below a visible tone shift, wide enough for every
/// rounding variant encoders write (45454, 45455, 45460, 45000).
pub const GAMA_TOLERANCE: u32 = 500;

/// sRGB chromaticities in `cHRM` chunk order and units (× 100 000):
/// white-x, white-y, red-x, red-y, green-x, green-y, blue-x, blue-y.
pub const SRGB_CHRM: [u32; 8] = [
    31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
];

/// Per-coordinate tolerance around [`SRGB_CHRM`] inside which a
/// `cHRM` chunk is treated as declaring sRGB primaries. 0.005 in
/// chromaticity is visually negligible and absorbs encoder rounding;
/// wide-gamut primaries (Display-P3 red-x = 0.680 vs sRGB 0.640)
/// differ by ≥ 0.015 — well past the gate.
pub const CHRM_TOLERANCE: u32 = 500;

/// What `decode_png` will do to the decoded samples, derived
/// deterministically from the sniffed PNG metadata. Both the decoder
/// (`crate::decode_png`) and the ICC-pool assignment
/// (`box_tree::build::assign_icc_pool_slot`) call
/// [`treatment_for_png`] on the same sniff, so the two stages always
/// agree on whether the samples were converted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PngColorTreatment {
    /// No sample conversion. Covers: untagged PNGs, `sRGB`-chunk
    /// PNGs, `gAMA`/`cHRM` within tolerance of sRGB, and PNGs whose
    /// embedded `iCCP` profile is honoured verbatim downstream.
    Passthrough,
    /// `gAMA` differs from sRGB (primaries are sRGB): per-channel
    /// 256-entry LUT — γ-decode (pure power `100000/gama`) then
    /// sRGB-encode.
    GammaLut {
        /// The raw `gAMA` chunk value (file gamma × 100 000).
        gama: u32,
    },
    /// `cHRM` differs from sRGB: full per-pixel conversion —
    /// linearise, 3×3 matrix (RGB→XYZ via the declared primaries,
    /// Bradford-adapt declared white → D65, XYZ→linear-sRGB), clamp,
    /// sRGB-encode.
    ChrmMatrix {
        /// `Some(g)` when the PNG also declared a `gAMA` that differs
        /// from sRGB beyond tolerance — linearisation uses the pure
        /// power `100000/g`. `None` → linearisation uses the
        /// piecewise sRGB EOTF (the declared-or-assumed transfer is
        /// sRGB).
        gama: Option<u32>,
        /// The raw `cHRM` chunk values (validated: a finite,
        /// non-degenerate conversion matrix exists).
        chrm: [u32; 8],
    },
    /// Gray PNG with an embedded Gray-space `iCCP` profile whose TRC
    /// parses (`curv` / `para`): the TRC is applied at decode (gray →
    /// relative luminance → sRGB-encoded neutral), because the
    /// `/N 1` profile cannot tag the RGB-expanded XObject. The pool
    /// assignment substitutes the bundled sRGB profile — truthful
    /// after this conversion, so the profile's tonal intent is
    /// preserved rather than silently dropped (the pre-358 defect).
    GrayIccpTrc,
    /// Gray PNG with an embedded Gray-space `iCCP` profile whose TRC
    /// could **not** be parsed (missing `kTRC` tag or an unsupported
    /// curve type). Samples pass through unconverted and the pool
    /// assignment substitutes sRGB — same visual output as pre-358,
    /// but the caller surfaces a `W0026` diagnostic instead of
    /// dropping the profile silently.
    GrayIccpUnsupported,
}

/// Derive the sample treatment for a sniffed PNG. See the module docs
/// for the precedence rules. Pure function of the sniff — calling it
/// twice (decode + pool assignment) always agrees.
#[must_use]
pub fn treatment_for_png(sniff: &IccSniff) -> PngColorTreatment {
    if let Some(icc) = &sniff.embedded_icc {
        // iCCP precedence: the embedded profile wins over sRGB /
        // gAMA / cHRM. Gray-space profiles on gray PNGs are the
        // exception — they cannot survive the forced RGB expansion,
        // so their TRC is consumed here (see the enum docs).
        if sniff.class == SourceColorClass::Gray && is_gray_icc(icc) {
            return if parse_gray_trc(icc).is_some() {
                PngColorTreatment::GrayIccpTrc
            } else {
                PngColorTreatment::GrayIccpUnsupported
            };
        }
        return PngColorTreatment::Passthrough;
    }
    if sniff.srgb {
        // Explicit sRGB declaration — samples are already in the
        // fallback space; gAMA/cHRM are informational per the spec.
        return PngColorTreatment::Passthrough;
    }
    let gama = sniff.gama.filter(|g| gama_differs_from_srgb(*g));
    let chrm = sniff
        .chrm
        .filter(|c| chrm_differs_from_srgb(c) && chrm_to_srgb_matrix(c).is_some());
    match (gama, chrm) {
        (g, Some(c)) => PngColorTreatment::ChrmMatrix { gama: g, chrm: c },
        (Some(g), None) => PngColorTreatment::GammaLut { gama: g },
        (None, None) => PngColorTreatment::Passthrough,
    }
}

/// `true` when `g` (a `gAMA` value) falls outside the sRGB tolerance
/// window — i.e. conversion is required.
#[must_use]
pub fn gama_differs_from_srgb(g: u32) -> bool {
    g.abs_diff(GAMA_SRGB) > GAMA_TOLERANCE
}

/// `true` when any `cHRM` coordinate falls outside the sRGB tolerance
/// window — i.e. matrix conversion is required.
#[must_use]
pub fn chrm_differs_from_srgb(c: &[u32; 8]) -> bool {
    c.iter()
        .zip(SRGB_CHRM.iter())
        .any(|(a, b)| a.abs_diff(*b) > CHRM_TOLERANCE)
}

// ---------------------------------------------------------------------
// Deterministic f64 math kernel (no libm transcendentals).
// ---------------------------------------------------------------------

/// Deterministic `log2(x)` for finite normal `x > 0`.
///
/// Decomposes `x = m·2^e` via the IEEE bit pattern (`m ∈ [1, 2)`,
/// folded into `[√2/2, √2)` to centre the series argument), then
/// evaluates `ln(m) = 2·atanh(u)` with `u = (m−1)/(m+1)` via a
/// fixed-order 14-term odd polynomial (Horner). `|u| ≤ 0.1716` so the
/// truncation error is below 4·10⁻¹⁹ — sub-ULP for our domain. Only
/// basic IEEE ops in a source-fixed order → bit-identical on every
/// target.
fn det_log2(x: f64) -> f64 {
    debug_assert!(x > 0.0 && x.is_finite());
    let bits = x.to_bits();
    let mut e = (((bits >> 52) & 0x7FF) as i64) - 1023;
    let mut m = f64::from_bits((bits & 0x000F_FFFF_FFFF_FFFF) | (1023u64 << 52));
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let u = (m - 1.0) / (m + 1.0);
    let u2 = u * u;
    // atanh series coefficients 1/(2k+1), k = 13 … 0, Horner.
    let mut s = 1.0 / 27.0;
    s = s * u2 + 1.0 / 25.0;
    s = s * u2 + 1.0 / 23.0;
    s = s * u2 + 1.0 / 21.0;
    s = s * u2 + 1.0 / 19.0;
    s = s * u2 + 1.0 / 17.0;
    s = s * u2 + 1.0 / 15.0;
    s = s * u2 + 1.0 / 13.0;
    s = s * u2 + 1.0 / 11.0;
    s = s * u2 + 1.0 / 9.0;
    s = s * u2 + 1.0 / 7.0;
    s = s * u2 + 1.0 / 5.0;
    s = s * u2 + 1.0 / 3.0;
    s = s * u2 + 1.0;
    let ln_m = 2.0 * u * s;
    (e as f64) + ln_m * core::f64::consts::LOG2_E
}

/// Deterministic `2^t`. Splits `t = n + f` (`n = ⌊t⌋`, `f ∈ [0, 1)`),
/// evaluates `e^(f·ln2)` with a fixed-order 17-term Taylor Horner
/// scheme (truncation < 6·10⁻¹⁸), then scales by `2^n` via exact bit
/// construction. Inputs far outside the representable exponent range
/// saturate to `0` / `+∞`.
fn det_exp2(t: f64) -> f64 {
    if t < -1_100.0 {
        return 0.0;
    }
    if t > 1_100.0 {
        return f64::INFINITY;
    }
    let n = t.floor();
    let f = t - n;
    let z = f * core::f64::consts::LN_2;
    // e^z, k = 17 … 1, Horner: s = s·z/k + 1.
    let mut s = 1.0;
    let mut k = 17.0;
    while k >= 1.0 {
        s = s * z / k + 1.0;
        k -= 1.0;
    }
    // Scale by 2^n in two exact halves so each factor stays inside
    // the normal-exponent range even when the result is subnormal.
    let ni = n as i64;
    let a = ni / 2;
    let b = ni - a;
    s * exact_pow2(a) * exact_pow2(b)
}

/// `2^n` for `n ∈ [−1022, 1023]`, constructed exactly from the IEEE
/// exponent bits.
fn exact_pow2(n: i64) -> f64 {
    debug_assert!((-1022..=1023).contains(&n));
    f64::from_bits(((n + 1023) as u64) << 52)
}

/// Deterministic `x^y` for the conversion domain: `x ∈ [0, 1]`,
/// `y > 0`. `x ≤ 0 → 0`, `x ≥ 1 → 1` (our sample values are
/// normalised, and TRC parameter noise above 1 clamps harmlessly).
fn det_pow01(x: f64, y: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    det_exp2(y * det_log2(x))
}

/// Piecewise sRGB OETF (linear → encoded), IEC 61966-2-1.
fn srgb_encode(c: f64) -> f64 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * det_pow01(c, 1.0 / 2.4) - 0.055
    }
}

/// Piecewise sRGB EOTF (encoded → linear), IEC 61966-2-1.
fn srgb_decode(c: f64) -> f64 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        det_pow01((c + 0.055) / 1.055, 2.4)
    }
}

/// Quantise a linear-domain `[0, 1]` value to `u8` with explicit
/// round-half-up: `⌊c·255 + 0.5⌋`. The `as` cast truncates toward
/// zero (= floor for non-negative) and is IEEE-deterministic.
fn quantize8(c: f64) -> u8 {
    let c = c.clamp(0.0, 1.0);
    (c * 255.0 + 0.5) as u8
}

// ---------------------------------------------------------------------
// LUT + matrix builders.
// ---------------------------------------------------------------------

/// 256-entry per-channel LUT for the [`PngColorTreatment::GammaLut`]
/// path: encoded-with-file-gamma → sRGB-encoded.
///
/// `lut[v] = round(255·srgb_encode((v/255)^(100000/gama)))`.
#[must_use]
pub fn gamma_to_srgb_lut(gama: u32) -> [u8; 256] {
    let exp = 100_000.0 / f64::from(gama);
    let mut lut = [0u8; 256];
    for (v, out) in lut.iter_mut().enumerate() {
        let lin = det_pow01(v as f64 / 255.0, exp);
        *out = quantize8(srgb_encode(lin));
    }
    lut
}

/// 256-entry f64 linearisation LUT for the matrix path. `gama =
/// Some(g)` → pure power `100000/g`; `None` → piecewise sRGB EOTF
/// (see [`PngColorTreatment::ChrmMatrix::gama`]).
#[must_use]
fn linearize_lut(gama: Option<u32>) -> [f64; 256] {
    let mut lut = [0.0f64; 256];
    match gama {
        Some(g) => {
            let exp = 100_000.0 / f64::from(g);
            for (v, out) in lut.iter_mut().enumerate() {
                *out = det_pow01(v as f64 / 255.0, exp);
            }
        }
        None => {
            for (v, out) in lut.iter_mut().enumerate() {
                *out = srgb_decode(v as f64 / 255.0);
            }
        }
    }
    lut
}

/// 65536-entry linear→sRGB-encoded `u8` LUT for the matrix path's
/// output stage: `enc[i] = round(255·srgb_encode(i/65535))`.
///
/// Quantising the linear value to 16 bits before encoding introduces
/// at most `12.92/65535 ≈ 2·10⁻⁴` encoded-domain error (`≈ 0.05` of
/// one 8-bit step) — far below half an output LSB, and fully
/// deterministic (integer indexing into a deterministically generated
/// table).
#[must_use]
fn srgb_encode_lut16() -> Vec<u8> {
    let mut lut = vec![0u8; 65_536];
    for (i, out) in lut.iter_mut().enumerate() {
        *out = quantize8(srgb_encode(i as f64 / 65_535.0));
    }
    lut
}

/// 3×3 matrix: linear source-RGB (per the `cHRM` primaries + white)
/// → linear sRGB, including Bradford chromatic adaptation of the
/// declared white point to sRGB's D65.
///
/// Returns `None` for degenerate chromaticities (zero `y`
/// coordinates, collinear primaries, out-of-range values) — the
/// caller then ignores the `cHRM` chunk, mirroring how a corrupt
/// chunk degrades.
#[must_use]
pub fn chrm_to_srgb_matrix(chrm: &[u32; 8]) -> Option<[[f64; 3]; 3]> {
    // Plausibility: chromaticity coordinates live in [0, 1]; permit
    // a little slack but reject garbage that would explode the
    // matrix solve. All y coordinates must be non-zero (division).
    if chrm.iter().any(|&v| v > 200_000) {
        return None;
    }
    if chrm[1] == 0 || chrm[3] == 0 || chrm[5] == 0 || chrm[7] == 0 {
        return None;
    }
    let m_src = rgb_to_xyz_matrix(chrm)?;
    let m_srgb = rgb_to_xyz_matrix(&SRGB_CHRM)?;
    let w_src = white_xyz(chrm);
    let w_d65 = white_xyz(&SRGB_CHRM);
    // Bradford adaptation src-white → D65.
    let cone_src = mat_vec(&BRADFORD, &w_src);
    let cone_dst = mat_vec(&BRADFORD, &w_d65);
    if cone_src.contains(&0.0) {
        return None;
    }
    let diag = [
        [cone_dst[0] / cone_src[0], 0.0, 0.0],
        [0.0, cone_dst[1] / cone_src[1], 0.0],
        [0.0, 0.0, cone_dst[2] / cone_src[2]],
    ];
    let bradford_inv = inv3(&BRADFORD)?;
    let adapt = mat_mul(&bradford_inv, &mat_mul(&diag, &BRADFORD));
    let m_srgb_inv = inv3(&m_srgb)?;
    let m = mat_mul(&m_srgb_inv, &mat_mul(&adapt, &m_src));
    if m.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    Some(m)
}

/// Bradford cone-response matrix (Lam 1985; the values every ICC
/// implementation uses).
const BRADFORD: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// White-point XYZ (Y = 1) from the chunk's white chromaticity.
fn white_xyz(chrm: &[u32; 8]) -> [f64; 3] {
    let wx = f64::from(chrm[0]) / 100_000.0;
    let wy = f64::from(chrm[1]) / 100_000.0;
    [wx / wy, 1.0, (1.0 - wx - wy) / wy]
}

/// RGB→XYZ matrix from chromaticities: per-primary XYZ columns scaled
/// so the white point maps to the declared white XYZ (the standard
/// derivation, e.g. SMPTE RP 177).
fn rgb_to_xyz_matrix(chrm: &[u32; 8]) -> Option<[[f64; 3]; 3]> {
    let col = |x: u32, y: u32| -> [f64; 3] {
        let x = f64::from(x) / 100_000.0;
        let y = f64::from(y) / 100_000.0;
        [x / y, 1.0, (1.0 - x - y) / y]
    };
    let r = col(chrm[2], chrm[3]);
    let g = col(chrm[4], chrm[5]);
    let b = col(chrm[6], chrm[7]);
    let p = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let p_inv = inv3(&p)?;
    let s = mat_vec(&p_inv, &white_xyz(chrm));
    let m = [
        [p[0][0] * s[0], p[0][1] * s[1], p[0][2] * s[2]],
        [p[1][0] * s[0], p[1][1] * s[1], p[1][2] * s[2]],
        [p[2][0] * s[0], p[2][1] * s[1], p[2][2] * s[2]],
    ];
    if m.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    Some(m)
}

/// 3×3 inverse via the adjugate, fixed evaluation order. `None` when
/// the determinant is (near-)zero — degenerate primaries.
fn inv3(m: &[[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let ca = e * i - f * h;
    let cb = -(d * i - f * g);
    let cc = d * h - e * g;
    let cd = -(b * i - c * h);
    let ce = a * i - c * g;
    let cf = -(a * h - b * g);
    let cg = b * f - c * e;
    let ch = -(a * f - c * d);
    let ci = a * e - b * d;
    let det = a * ca + b * cb + c * cc;
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    Some([
        [ca / det, cd / det, cg / det],
        [cb / det, ce / det, ch / det],
        [cc / det, cf / det, ci / det],
    ])
}

/// `m · v`, fixed left-to-right accumulation order.
fn mat_vec(m: &[[f64; 3]; 3], v: &[f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// `a · b`, fixed accumulation order.
fn mat_mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0f64; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

// ---------------------------------------------------------------------
// Gray iCCP TRC (kTRC tag: curv / para).
// ---------------------------------------------------------------------

/// `true` when the ICC header declares the GRAY colour space and the
/// `acsp` magic — i.e. the profile is a monochrome profile whose
/// `/N` would be 1.
#[must_use]
pub fn is_gray_icc(icc: &[u8]) -> bool {
    icc.len() >= 132 && &icc[36..40] == b"acsp" && &icc[16..20] == b"GRAY"
}

/// Parsed gray tone-reproduction curve (ICC `kTRC` tag).
#[derive(Clone, Debug)]
enum GrayTrc {
    /// `curv` with zero entries — identity (linear).
    Identity,
    /// `curv` with one entry — pure power, exponent in u8Fixed8.
    Gamma(f64),
    /// `curv` with ≥ 2 entries — sampled curve, linear interpolation.
    Table(Vec<u16>),
    /// `para` — parametricCurveType, function types 0-4.
    Para { ftype: u16, params: Vec<f64> },
}

/// Extract the `kTRC` curve from a GRAY ICC profile. `None` when the
/// tag is absent, truncated, or an unsupported curve type — the
/// caller degrades to [`PngColorTreatment::GrayIccpUnsupported`].
fn parse_gray_trc(icc: &[u8]) -> Option<GrayTrc> {
    if !is_gray_icc(icc) {
        return None;
    }
    let read_u32 = |o: usize| -> Option<u32> {
        icc.get(o..o + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let read_u16 =
        |o: usize| -> Option<u16> { icc.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]])) };
    let tag_count = read_u32(128)? as usize;
    // Defensive cap — a real profile has a handful of tags.
    if tag_count > 1024 {
        return None;
    }
    let mut trc_range: Option<(usize, usize)> = None;
    for t in 0..tag_count {
        let entry = 132 + t * 12;
        let sig = icc.get(entry..entry + 4)?;
        if sig == b"kTRC" {
            let off = read_u32(entry + 4)? as usize;
            let size = read_u32(entry + 8)? as usize;
            let end = off.checked_add(size)?;
            if end > icc.len() || size < 12 {
                return None;
            }
            trc_range = Some((off, end));
            break;
        }
    }
    let (off, end) = trc_range?;
    let type_sig = icc.get(off..off + 4)?;
    match type_sig {
        b"curv" => {
            let n = read_u32(off + 8)? as usize;
            match n {
                0 => Some(GrayTrc::Identity),
                1 => {
                    let g = f64::from(read_u16(off + 12)?) / 256.0;
                    if g <= 0.0 {
                        None
                    } else {
                        Some(GrayTrc::Gamma(g))
                    }
                }
                _ => {
                    if off + 12 + n * 2 > end {
                        return None;
                    }
                    let mut table = Vec::with_capacity(n);
                    for k in 0..n {
                        table.push(read_u16(off + 12 + k * 2)?);
                    }
                    Some(GrayTrc::Table(table))
                }
            }
        }
        b"para" => {
            let ftype = read_u16(off + 8)?;
            let n_params = match ftype {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => return None,
            };
            if off + 12 + n_params * 4 > end {
                return None;
            }
            let mut params = Vec::with_capacity(n_params);
            for k in 0..n_params {
                // s15Fixed16Number.
                let raw = read_u32(off + 12 + k * 4)? as i32;
                params.push(f64::from(raw) / 65_536.0);
            }
            Some(GrayTrc::Para { ftype, params })
        }
        _ => None,
    }
}

/// Evaluate the TRC: encoded gray `x ∈ [0, 1]` → linear luminance,
/// clamped to `[0, 1]`. Fixed-order f64 ops only.
fn eval_gray_trc(trc: &GrayTrc, x: f64) -> f64 {
    let y = match trc {
        GrayTrc::Identity => x,
        GrayTrc::Gamma(g) => det_pow01(x, *g),
        GrayTrc::Table(t) => {
            if t.len() == 1 {
                f64::from(t[0]) / 65_535.0
            } else {
                let pos = x * (t.len() - 1) as f64;
                let i = pos.floor();
                let frac = pos - i;
                let i = i as usize;
                let a = f64::from(t[i]) / 65_535.0;
                let b = f64::from(t[(i + 1).min(t.len() - 1)]) / 65_535.0;
                a + (b - a) * frac
            }
        }
        GrayTrc::Para { ftype, params } => match ftype {
            0 => det_pow01(x, params[0]),
            1 => {
                let (g, a, b) = (params[0], params[1], params[2]);
                if a * x + b >= 0.0 {
                    det_pow01(a * x + b, g)
                } else {
                    0.0
                }
            }
            2 => {
                let (g, a, b, c) = (params[0], params[1], params[2], params[3]);
                if a * x + b >= 0.0 {
                    det_pow01(a * x + b, g) + c
                } else {
                    c
                }
            }
            3 => {
                let (g, a, b, c, d) = (params[0], params[1], params[2], params[3], params[4]);
                if x >= d {
                    det_pow01(a * x + b, g)
                } else {
                    c * x
                }
            }
            4 => {
                let (g, a, b, c, d, e, f) = (
                    params[0], params[1], params[2], params[3], params[4], params[5], params[6],
                );
                if x >= d {
                    det_pow01(a * x + b, g) + e
                } else {
                    c * x + f
                }
            }
            _ => x,
        },
    };
    y.clamp(0.0, 1.0)
}

/// 256-entry LUT for the [`PngColorTreatment::GrayIccpTrc`] path:
/// profile-encoded gray → sRGB-encoded gray.
/// `lut[v] = round(255·srgb_encode(TRC(v/255)))`. `None` when the
/// profile carries no parsable `kTRC`.
#[must_use]
pub fn gray_iccp_to_srgb_lut(icc: &[u8]) -> Option<[u8; 256]> {
    let trc = parse_gray_trc(icc)?;
    let mut lut = [0u8; 256];
    for (v, out) in lut.iter_mut().enumerate() {
        let lin = eval_gray_trc(&trc, v as f64 / 255.0);
        *out = quantize8(srgb_encode(lin));
    }
    Some(lut)
}

// ---------------------------------------------------------------------
// Decode-side sample converter.
// ---------------------------------------------------------------------

/// Runtime converter built from a [`PngColorTreatment`] — the shape
/// `decode_png` drives per pixel. Construction is deterministic (see
/// the module docs); application is LUT indexing + fixed-order f64.
pub(crate) enum SampleConverter {
    /// No-op (passthrough treatments).
    Identity,
    /// Per-channel 256-entry LUT (γ-only and gray-TRC paths).
    Lut(Box<[u8; 256]>),
    /// Per-pixel matrix path: linearise via `dec`, 3×3 multiply,
    /// clamp, encode via the 16-bit `enc` LUT.
    Matrix {
        dec: Box<[f64; 256]>,
        m: [[f64; 3]; 3],
        enc: Vec<u8>,
    },
}

impl SampleConverter {
    /// Build the converter for a treatment. `sniff` supplies the
    /// embedded ICC bytes for the gray-TRC path. Treatments whose
    /// prerequisites vanished (defensive) degrade to `Identity`.
    pub(crate) fn build(treatment: PngColorTreatment, sniff: &IccSniff) -> Self {
        match treatment {
            PngColorTreatment::Passthrough | PngColorTreatment::GrayIccpUnsupported => {
                SampleConverter::Identity
            }
            PngColorTreatment::GammaLut { gama } => {
                SampleConverter::Lut(Box::new(gamma_to_srgb_lut(gama)))
            }
            PngColorTreatment::GrayIccpTrc => match sniff
                .embedded_icc
                .as_deref()
                .and_then(gray_iccp_to_srgb_lut)
            {
                Some(lut) => SampleConverter::Lut(Box::new(lut)),
                None => SampleConverter::Identity,
            },
            PngColorTreatment::ChrmMatrix { gama, chrm } => match chrm_to_srgb_matrix(&chrm) {
                Some(m) => SampleConverter::Matrix {
                    dec: Box::new(linearize_lut(gama)),
                    m,
                    enc: srgb_encode_lut16(),
                },
                None => SampleConverter::Identity,
            },
        }
    }

    /// `true` for the no-op converter — lets the decode loop skip the
    /// per-pixel dispatch entirely on the (overwhelmingly common)
    /// passthrough path.
    pub(crate) fn is_identity(&self) -> bool {
        matches!(self, SampleConverter::Identity)
    }

    /// Convert one RGB sample triple. Alpha is never touched (`gAMA`
    /// applies to colour samples only, PNG 1.2 §13.13).
    pub(crate) fn rgb(&self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        match self {
            SampleConverter::Identity => (r, g, b),
            SampleConverter::Lut(lut) => (
                lut[usize::from(r)],
                lut[usize::from(g)],
                lut[usize::from(b)],
            ),
            SampleConverter::Matrix { dec, m, enc } => {
                let lr = dec[usize::from(r)];
                let lg = dec[usize::from(g)];
                let lb = dec[usize::from(b)];
                let or = m[0][0] * lr + m[0][1] * lg + m[0][2] * lb;
                let og = m[1][0] * lr + m[1][1] * lg + m[1][2] * lb;
                let ob = m[2][0] * lr + m[2][1] * lg + m[2][2] * lb;
                let q = |c: f64| -> u8 {
                    let c = c.clamp(0.0, 1.0);
                    let idx = (c * 65_535.0 + 0.5) as usize;
                    enc[idx.min(65_535)]
                };
                (q(or), q(og), q(ob))
            }
        }
    }
}

/// Test-only ICC synthesiser shared with `crate::tests` — builds a
/// minimal ICC blob: 128-byte header (size, `acsp` magic, declared
/// colour space) + tag table with the given entries appended after
/// the count.
#[cfg(test)]
pub(crate) fn synth_icc_with_tags(space: [u8; 4], tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    // Layout: header(128) + count(4) + entries(12·n) + data.
    let n = tags.len();
    let data_start = 132 + 12 * n;
    let mut data = Vec::new();
    let mut entries = Vec::new();
    for (sig, body) in tags {
        let off = data_start + data.len();
        entries.extend_from_slice(*sig);
        entries.extend_from_slice(&(off as u32).to_be_bytes());
        entries.extend_from_slice(&(body.len() as u32).to_be_bytes());
        data.extend_from_slice(body);
    }
    let total = data_start + data.len();
    let mut icc = vec![0u8; 128];
    icc[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    icc[8] = 2; // version major
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(&space);
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    icc.extend_from_slice(&(n as u32).to_be_bytes());
    icc.extend_from_slice(&entries);
    icc.extend_from_slice(&data);
    icc
}

/// Test-only `curv` tag body with the given entries.
#[cfg(test)]
pub(crate) fn synth_curv_body(entries: &[u16]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"curv");
    b.extend_from_slice(&[0, 0, 0, 0]);
    b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for e in entries {
        b.extend_from_slice(&e.to_be_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pin the deterministic pow kernel against independently
    /// computed references (`python3`, IEEE f64). Tolerance 1e-12
    /// relative — the kernel's design accuracy is ~1e-15.
    #[test]
    fn det_pow01_matches_reference() {
        let cases: &[(f64, f64, f64)] = &[
            (0.5, 2.2, 0.217_637_640_824_031),
            (0.501_960_784_313_725_5, 1.0 / 2.4, 0.750_376_248_295_343_1),
            (0.25, 2.4, 0.035_896_823_593_657_35),
            (
                0.003_921_568_627_450_98,
                0.416_666_666_666_666_7,
                0.099_374_492_744_087_88,
            ),
            (0.9, 1.8, 0.827_249_506_956_109_4),
        ];
        for &(x, y, want) in cases {
            let got = det_pow01(x, y);
            let rel = ((got - want) / want).abs();
            assert!(
                rel < 1e-12,
                "pow({x}, {y}) = {got}, want {want} (rel {rel})"
            );
        }
        assert_eq!(det_pow01(0.0, 2.2), 0.0);
        assert_eq!(det_pow01(1.0, 2.2), 1.0);
    }

    /// LUT generation is bit-deterministic: two builds are identical.
    /// (Cross-target identity follows from the all-basic-IEEE-ops
    /// argument in the module docs; this pins same-target stability.)
    #[test]
    fn lut_generation_is_deterministic() {
        assert_eq!(gamma_to_srgb_lut(100_000), gamma_to_srgb_lut(100_000));
        assert_eq!(gamma_to_srgb_lut(55_556), gamma_to_srgb_lut(55_556));
        let a = srgb_encode_lut16();
        let b = srgb_encode_lut16();
        assert_eq!(a, b);
        let m1 = chrm_to_srgb_matrix(&P3_CHRM).unwrap();
        let m2 = chrm_to_srgb_matrix(&P3_CHRM).unwrap();
        assert_eq!(m1, m2);
    }

    /// Gamma-1.0 (linear) LUT — the audit's headline defect. Pins the
    /// converted sample values: linear v/255 → sRGB-encoded.
    /// References computed independently (round(255·srgb_oetf(v/255))).
    #[test]
    fn gamma_1_0_lut_pins_converted_samples() {
        let lut = gamma_to_srgb_lut(100_000);
        let pins: &[(usize, u8)] = &[
            (0, 0),
            (1, 13),
            (13, 64),
            (32, 99),
            (64, 137),
            (128, 188),
            (192, 225),
            (200, 229),
            (255, 255),
        ];
        for &(v, want) in pins {
            assert_eq!(lut[v], want, "lut[{v}]");
        }
    }

    /// Mac-gamma 1.8 (gAMA = 55556) pins.
    #[test]
    fn gamma_1_8_lut_pins_converted_samples() {
        let lut = gamma_to_srgb_lut(55_556);
        for &(v, want) in &[(0usize, 0u8), (64, 81), (128, 146), (192, 203), (255, 255)] {
            assert_eq!(lut[v], want, "lut[{v}]");
        }
    }

    /// sRGB-equivalent gAMA values are inside the tolerance gate; the
    /// real-world differing encodings are outside it.
    #[test]
    fn gama_tolerance_gate() {
        for v in [45_455u32, 45_454, 45_460, 45_000, 45_955] {
            assert!(!gama_differs_from_srgb(v), "{v} must be treated as sRGB");
        }
        for v in [100_000u32, 55_556, 40_000, 50_000, 1] {
            assert!(gama_differs_from_srgb(v), "{v} must trigger conversion");
        }
    }

    /// Display-P3 chromaticities in cHRM units.
    const P3_CHRM: [u32; 8] = [
        31_270, 32_900, 68_000, 32_000, 26_500, 69_000, 15_000, 6_000,
    ];

    /// cHRM tolerance gate: sRGB(±rounding) passes through; P3 and
    /// BT.2020 convert.
    #[test]
    fn chrm_tolerance_gate() {
        assert!(!chrm_differs_from_srgb(&SRGB_CHRM));
        let mut rounded = SRGB_CHRM;
        rounded[2] = 64_300; // red-x off by 0.003 — encoder rounding
        assert!(!chrm_differs_from_srgb(&rounded));
        assert!(chrm_differs_from_srgb(&P3_CHRM));
        let bt2020: [u32; 8] = [
            31_270, 32_900, 70_800, 29_200, 17_000, 79_700, 13_100, 4_600,
        ];
        assert!(chrm_differs_from_srgb(&bt2020));
    }

    /// Wide-gamut (Display-P3) matrix math pins. The matrix maps
    /// linear P3 → linear sRGB; first row pinned against an
    /// independent reference computation (Bradford-adapted SMPTE RP
    /// 177 derivation). With white == D65 the adaptation is the
    /// identity up to f64 rounding.
    #[test]
    fn chrm_p3_matrix_pins() {
        let m = chrm_to_srgb_matrix(&P3_CHRM).expect("P3 matrix");
        let want = [
            [1.224_940_176_3, -0.224_940_176_3, 0.0],
            [-0.042_056_954_7, 1.042_056_954_7, 0.0],
            [-0.019_637_554_6, -0.078_636_045_6, 1.098_273_600_1],
        ];
        for i in 0..3 {
            for j in 0..3 {
                assert!(
                    (m[i][j] - want[i][j]).abs() < 1e-9,
                    "m[{i}][{j}] = {} want {}",
                    m[i][j],
                    want[i][j]
                );
            }
        }
        // Rows sum to ~1: white (1,1,1) maps to white (1,1,1).
        for row in &m {
            let sum: f64 = row[0] + row[1] + row[2];
            assert!((sum - 1.0).abs() < 1e-9, "row sum {sum}");
        }
    }

    /// End-to-end P3 sample conversion pins (sRGB transfer
    /// linearisation, matrix, clamp, encode). Reference values
    /// computed independently with the same documented algorithm.
    #[test]
    fn chrm_p3_sample_conversion_pins() {
        let sniff = IccSniff {
            class: SourceColorClass::Rgb,
            embedded_icc: None,
            gama: None,
            chrm: Some(P3_CHRM),
            srgb: false,
        };
        let t = treatment_for_png(&sniff);
        assert_eq!(
            t,
            PngColorTreatment::ChrmMatrix {
                gama: None,
                chrm: P3_CHRM
            }
        );
        let conv = SampleConverter::build(t, &sniff);
        // P3 red is outside the sRGB gamut → clamps to sRGB red.
        assert_eq!(conv.rgb(255, 0, 0), (255, 0, 0));
        // Neutrals are preserved exactly (white point unchanged).
        assert_eq!(conv.rgb(128, 128, 128), (128, 128, 128));
        assert_eq!(conv.rgb(0, 0, 0), (0, 0, 0));
        assert_eq!(conv.rgb(255, 255, 255), (255, 255, 255));
        // In-gamut wide-gamut samples: red channel boosted, green
        // clipped — the pinned numbers ARE the matrix math.
        assert_eq!(conv.rgb(200, 30, 60), (218, 0, 54));
        assert_eq!(conv.rgb(50, 180, 90), (0, 183, 78));
    }

    /// BT.2020 + linear gAMA combine: gamma decode is the pure power,
    /// then the 2020 matrix. Linear 2020 red clamps to sRGB red.
    #[test]
    fn chrm_bt2020_with_linear_gamma() {
        let chrm: [u32; 8] = [
            31_270, 32_900, 70_800, 29_200, 17_000, 79_700, 13_100, 4_600,
        ];
        let sniff = IccSniff {
            class: SourceColorClass::Rgb,
            embedded_icc: None,
            gama: Some(100_000),
            chrm: Some(chrm),
            srgb: false,
        };
        let t = treatment_for_png(&sniff);
        assert_eq!(
            t,
            PngColorTreatment::ChrmMatrix {
                gama: Some(100_000),
                chrm
            }
        );
        let conv = SampleConverter::build(t, &sniff);
        assert_eq!(conv.rgb(255, 0, 0), (255, 0, 0));
        // Linear mid-gray through the 2020 matrix stays neutral and
        // gets sRGB-encoded: 0.50196 linear → 188.
        assert_eq!(conv.rgb(128, 128, 128), (188, 188, 188));
    }

    /// Degenerate cHRM (collinear primaries / zero y) is rejected →
    /// no matrix, chunk ignored.
    #[test]
    fn chrm_degenerate_rejected() {
        // All three primaries identical — singular matrix.
        let degenerate: [u32; 8] = [
            31_270, 32_900, 30_000, 30_000, 30_000, 30_000, 30_000, 30_000,
        ];
        assert!(chrm_to_srgb_matrix(&degenerate).is_none());
        // Zero y coordinate — division guard.
        let zero_y: [u32; 8] = [31_270, 32_900, 64_000, 0, 30_000, 60_000, 15_000, 6_000];
        assert!(chrm_to_srgb_matrix(&zero_y).is_none());
        // Out-of-range garbage.
        let garbage: [u32; 8] = [
            31_270, 32_900, 4_000_000, 33_000, 30_000, 60_000, 15_000, 6_000,
        ];
        assert!(chrm_to_srgb_matrix(&garbage).is_none());
        // Through the treatment: degenerate cHRM + differing gAMA
        // degrades to the gamma-only LUT.
        let sniff = IccSniff {
            class: SourceColorClass::Rgb,
            embedded_icc: None,
            gama: Some(100_000),
            chrm: Some(degenerate),
            srgb: false,
        };
        assert_eq!(
            treatment_for_png(&sniff),
            PngColorTreatment::GammaLut { gama: 100_000 }
        );
    }

    /// Precedence matrix (PNG 1.2 §4.2): iCCP > sRGB > gAMA/cHRM >
    /// fallback.
    #[test]
    fn precedence_matrix() {
        let base = |icc: Option<Vec<u8>>, srgb: bool, gama: Option<u32>| IccSniff {
            class: SourceColorClass::Rgb,
            embedded_icc: icc,
            gama,
            chrm: None,
            srgb,
        };
        // Untagged → passthrough.
        assert_eq!(
            treatment_for_png(&base(None, false, None)),
            PngColorTreatment::Passthrough
        );
        // gAMA alone (differing) → convert.
        assert_eq!(
            treatment_for_png(&base(None, false, Some(100_000))),
            PngColorTreatment::GammaLut { gama: 100_000 }
        );
        // sRGB chunk beats a contradictory gAMA → passthrough.
        assert_eq!(
            treatment_for_png(&base(None, true, Some(100_000))),
            PngColorTreatment::Passthrough
        );
        // sRGB-equivalent gAMA → passthrough (byte-identity gate).
        assert_eq!(
            treatment_for_png(&base(None, false, Some(45_455))),
            PngColorTreatment::Passthrough
        );
        // iCCP (RGB profile) beats gAMA → passthrough (profile is
        // honoured verbatim downstream).
        let rgb_icc = synth_gray_icc_header(*b"RGB ", &[]);
        assert_eq!(
            treatment_for_png(&base(Some(rgb_icc), false, Some(100_000))),
            PngColorTreatment::Passthrough
        );
    }

    use super::{synth_curv_body as curv_body, synth_icc_with_tags as synth_gray_icc_header};

    /// Gray iCCP with a linear (identity) TRC: kTRC curv count 0.
    /// Decoded samples must be sRGB-encoded — same pins as the
    /// gamma-1.0 LUT.
    #[test]
    fn gray_iccp_linear_trc_lut_pins() {
        let icc = synth_gray_icc_header(*b"GRAY", &[(b"kTRC", curv_body(&[]))]);
        assert!(is_gray_icc(&icc));
        let lut = gray_iccp_to_srgb_lut(&icc).expect("identity TRC parses");
        assert_eq!(lut[0], 0);
        assert_eq!(lut[128], 188);
        assert_eq!(lut[255], 255);
        assert_eq!(
            lut,
            gamma_to_srgb_lut(100_000),
            "identity TRC == linear gamma"
        );
    }

    /// Gray iCCP with a u8Fixed8 gamma-2.2 TRC (curv count 1, value
    /// 0x0233 = 2.19921875): close to sRGB, so the LUT is near (but
    /// not exactly) the identity.
    #[test]
    fn gray_iccp_gamma_trc_lut_pins() {
        let icc = synth_gray_icc_header(*b"GRAY", &[(b"kTRC", curv_body(&[0x0233]))]);
        let lut = gray_iccp_to_srgb_lut(&icc).expect("gamma TRC parses");
        assert_eq!(lut[0], 0);
        assert_eq!(lut[255], 255);
        // 2.19921875 vs sRGB's effective ~2.2: mid-tones move by ≤ 2.
        assert!(lut[128].abs_diff(128) <= 2, "lut[128] = {}", lut[128]);
    }

    /// Gray profile without kTRC → unsupported (diagnostic path, no
    /// silent drop).
    #[test]
    fn gray_iccp_without_ktrc_is_unsupported() {
        let icc = synth_gray_icc_header(*b"GRAY", &[]);
        assert!(is_gray_icc(&icc));
        assert!(gray_iccp_to_srgb_lut(&icc).is_none());
        let sniff = IccSniff {
            class: SourceColorClass::Gray,
            embedded_icc: Some(icc),
            gama: None,
            chrm: None,
            srgb: false,
        };
        assert_eq!(
            treatment_for_png(&sniff),
            PngColorTreatment::GrayIccpUnsupported
        );
    }

    /// Gray PNG + gray profile with parsable TRC → GrayIccpTrc, and
    /// a contradictory gAMA is ignored (iCCP precedence).
    #[test]
    fn gray_iccp_trc_beats_gama() {
        let icc = synth_gray_icc_header(*b"GRAY", &[(b"kTRC", curv_body(&[]))]);
        let sniff = IccSniff {
            class: SourceColorClass::Gray,
            embedded_icc: Some(icc),
            gama: Some(45_455),
            chrm: None,
            srgb: false,
        };
        assert_eq!(treatment_for_png(&sniff), PngColorTreatment::GrayIccpTrc);
    }

    /// para (parametricCurveType) type-3 sRGB-style curve parses and
    /// evaluates: with the exact sRGB constants the LUT is the
    /// identity for every entry (encode ∘ decode == id).
    #[test]
    fn gray_iccp_para_type3_srgb_roundtrip() {
        // sRGB as para type 3: g=2.4, a=1/1.055, b=0.055/1.055,
        // c=1/12.92, d=0.04045 — s15Fixed16.
        let fx = |v: f64| -> [u8; 4] { (((v * 65_536.0) + 0.5) as i32).to_be_bytes() };
        let mut body = Vec::new();
        body.extend_from_slice(b"para");
        body.extend_from_slice(&[0, 0, 0, 0]);
        body.extend_from_slice(&3u16.to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
            body.extend_from_slice(&fx(v));
        }
        let icc = synth_gray_icc_header(*b"GRAY", &[(b"kTRC", body)]);
        let lut = gray_iccp_to_srgb_lut(&icc).expect("para TRC parses");
        // s15Fixed16 quantisation of the constants keeps every entry
        // within 1 of the identity; the curve shape is preserved.
        for (v, &out) in lut.iter().enumerate() {
            assert!(
                out.abs_diff(v as u8) <= 1,
                "para sRGB roundtrip lut[{v}] = {out}"
            );
        }
    }
}
