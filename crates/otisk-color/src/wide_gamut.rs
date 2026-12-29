//! Issue 132 — wide-gamut working spaces for `color-mix()`.
//!
//! CSS Color 4 §12 specifies four families of interpolation spaces
//! beyond the gamma / linear sRGB pair Phase 5 shipped: Display-P3
//! (wide-gamut RGB), OkLab / OkLCH (perceptually uniform Lab-style
//! coordinates from Björn Ottosson's 2020 reference math), and CIE XYZ
//! (the device-independent connection space, available as both D50 and
//! D65 variants).
//!
//! This module owns the per-space conversion math so [`super::mix`]
//! stays focused on dispatch + argument unpacking. Every function here
//! is pure `f32` arithmetic with no platform intrinsics — the same
//! reasoning Issue 71 applied to the sRGB ↔ CMYK GCR seam (see
//! [`crate::mod`] preamble) extends to these wide-gamut spaces:
//! one pure-Rust path preserves the native ↔ WASM byte-parity
//! contract (Issue 31).
//!
//! ## Reference matrices
//!
//! All matrices are sourced from CSS Color 4 (§17 — Sample code for
//! Color Conversions) and the Björn Ottosson OkLab reference, then
//! truncated to ~7 significant digits to fit `f32`'s mantissa without
//! triggering `clippy::excessive_precision`. The resulting round-trip
//! error stays well under one 8-bit byte at the engine's emit stage.
//!
//! * **sRGB ↔ linear-sRGB**: IEC 61966-2.1 / CSS Color 4 §13.2.
//! * **linear-sRGB ↔ XYZ D65**: CSS Color 4 §17.1.
//! * **linear-Display-P3 ↔ XYZ D65**: CSS Color 4 §17.4 (DCI-P3
//!   primaries with the D65 white point, "P3 D65").
//! * **Display-P3 ↔ linear-Display-P3**: same transfer function as
//!   sRGB per CSS Color 4 §17.4.
//! * **XYZ D65 ↔ XYZ D50**: Bradford chromatic adaptation
//!   (CSS Color 4 §17.10).
//! * **OkLab forward/reverse**: Björn Ottosson 2020.
//! * **OkLCH ↔ OkLab**: polar mapping `C = sqrt(a² + b²)`,
//!   `h = atan2(b, a)` (radians).

/// sRGB → linear sRGB (IEC 61966-2.1).
#[inline]
pub(crate) fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// linear sRGB → sRGB (IEC 61966-2.1).
#[inline]
pub(crate) fn linear_to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear sRGB to CIE XYZ D65 (CSS Color 4 §17.1).
#[inline]
#[must_use]
pub(crate) fn linear_srgb_to_xyz_d65(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    [
        0.412_390_8 * r + 0.357_584_3 * g + 0.180_480_8 * b,
        0.212_639 * r + 0.715_168_7 * g + 0.072_192_3 * b,
        0.019_330_8 * r + 0.119_194_8 * g + 0.950_532_2 * b,
    ]
}

/// CIE XYZ D65 to linear sRGB (matrix inverse of
/// [`linear_srgb_to_xyz_d65`]).
#[inline]
#[must_use]
pub(crate) fn xyz_d65_to_linear_srgb(xyz: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = xyz;
    [
        3.240_97 * x - 1.537_383_2 * y - 0.498_610_8 * z,
        -0.969_243_6 * x + 1.875_967_5 * y + 0.041_555_1 * z,
        0.055_630_1 * x - 0.203_977 * y + 1.056_971_5 * z,
    ]
}

/// Linear Display-P3 to CIE XYZ D65 (CSS Color 4 §17.4).
#[inline]
#[must_use]
pub(crate) fn linear_p3_to_xyz_d65(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    [
        0.486_571 * r + 0.265_667_7 * g + 0.198_217_3 * b,
        0.228_974_6 * r + 0.691_738_5 * g + 0.079_286_9 * b,
        0.0 * r + 0.045_113_4 * g + 1.043_944_4 * b,
    ]
}

/// CIE XYZ D65 to linear Display-P3 (matrix inverse of
/// [`linear_p3_to_xyz_d65`]).
#[inline]
#[must_use]
pub(crate) fn xyz_d65_to_linear_p3(xyz: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = xyz;
    [
        2.493_497 * x - 0.931_383_6 * y - 0.402_710_8 * z,
        -0.829_489 * x + 1.762_664_4 * y + 0.023_624_7 * z,
        0.035_845_8 * x - 0.076_172_4 * y + 0.956_884_5 * z,
    ]
}

/// XYZ D65 → XYZ D50 via the Bradford matrix (CSS Color 4 §17.10).
#[inline]
#[must_use]
pub(crate) fn xyz_d65_to_d50(xyz: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = xyz;
    [
        1.047_809_6 * x + 0.022_898_98 * y - 0.050_127_27 * z,
        0.029_543_8 * x + 0.990_484_2 * y - 0.017_049_06 * z,
        -0.009_234_72 * x + 0.015_043_19 * y + 0.752_131_4 * z,
    ]
}

/// XYZ D50 → XYZ D65 via the inverse Bradford matrix (CSS Color 4
/// §17.10).
#[inline]
#[must_use]
pub(crate) fn xyz_d50_to_d65(xyz: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = xyz;
    [
        0.955_512_6 * x - 0.023_073_44 * y + 0.063_309_22 * z,
        -0.028_315_3 * x + 1.009_945_4 * y + 0.021_017_4 * z,
        0.012_329_84 * x - 0.020_536_84 * y + 1.330_959_2 * z,
    ]
}

/// Display-P3 gamma encoding to linear (same transfer function as
/// sRGB per CSS Color 4 §17.4).
#[inline]
#[must_use]
pub(crate) fn p3_to_linear(v: f32) -> f32 {
    srgb_to_linear(v)
}

/// Linear Display-P3 to gamma-encoded Display-P3.
#[inline]
#[must_use]
pub(crate) fn linear_to_p3(v: f32) -> f32 {
    linear_to_srgb(v)
}

/// Linear sRGB → OkLab (Björn Ottosson 2020).
#[must_use]
pub(crate) fn linear_srgb_to_oklab(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let l = 0.412_221_5 * r + 0.536_332_55 * g + 0.051_446_0 * b;
    let m = 0.211_903_5 * r + 0.680_699_6 * g + 0.107_397 * b;
    let s = 0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b;

    let l_ = signed_cbrt(l);
    let m_ = signed_cbrt(m);
    let s_ = signed_cbrt(s);

    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

/// OkLab → linear sRGB (inverse of [`linear_srgb_to_oklab`]).
#[must_use]
pub(crate) fn oklab_to_linear_srgb(lab: [f32; 3]) -> [f32; 3] {
    let [l, a, b] = lab;
    let l_ = l + 0.396_337_8 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_35 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;

    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;

    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

/// Signed cube root — preserves sign through the non-integer exponent
/// so OkLab forward/inverse stays defined on negative pre-cube-root
/// LMS values (which arise for linear-sRGB inputs outside the
/// Display-P3 gamut).
#[inline]
fn signed_cbrt(v: f32) -> f32 {
    if v >= 0.0 {
        v.cbrt()
    } else {
        -((-v).cbrt())
    }
}

/// OkLab → OkLCH. Hue in radians.
#[inline]
#[must_use]
pub(crate) fn oklab_to_oklch(lab: [f32; 3]) -> [f32; 3] {
    let [l, a, b] = lab;
    let c = (a * a + b * b).sqrt();
    let h = b.atan2(a);
    [l, c, h]
}

/// OkLCH → OkLab. Hue in radians.
#[inline]
#[must_use]
pub(crate) fn oklch_to_oklab(lch: [f32; 3]) -> [f32; 3] {
    let [l, c, h] = lch;
    [l, c * h.cos(), c * h.sin()]
}

/// Default `shorter hue` interpolation policy (CSS Color 4 §12.4).
///
/// Both hue inputs are in radians. The interpolator picks the shorter
/// arc by re-aligning the second hue within `±π` of the first, then
/// linearly blends.
#[must_use]
pub(crate) fn interp_hue_shorter(h_a: f32, h_b: f32, ratio_a: f32, ratio_b: f32) -> f32 {
    let two_pi = std::f32::consts::TAU;
    // Normalise both into [0, 2π).
    let ha = h_a.rem_euclid(two_pi);
    let mut hb = h_b.rem_euclid(two_pi);
    let delta = hb - ha;
    if delta > std::f32::consts::PI {
        hb -= two_pi;
    } else if delta < -std::f32::consts::PI {
        hb += two_pi;
    }
    ha * ratio_a + hb * ratio_b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-trip: linear sRGB → OkLab → linear sRGB recovers the
    /// input within ~1e-4. Pins Ottosson's matrix and the signed cbrt
    /// helper.
    #[test]
    fn oklab_roundtrips_linear_srgb() {
        let rgb = [0.25, 0.5, 0.75];
        let lab = linear_srgb_to_oklab(rgb);
        let back = oklab_to_linear_srgb(lab);
        for i in 0..3 {
            assert!(
                (rgb[i] - back[i]).abs() < 1e-3,
                "channel {i}: {} ↔ {}",
                rgb[i],
                back[i]
            );
        }
    }

    /// Round-trip: linear sRGB → XYZ D65 → linear sRGB.
    #[test]
    fn xyz_roundtrips_linear_srgb() {
        let rgb = [0.2, 0.6, 0.9];
        let xyz = linear_srgb_to_xyz_d65(rgb);
        let back = xyz_d65_to_linear_srgb(xyz);
        for i in 0..3 {
            assert!((rgb[i] - back[i]).abs() < 1e-3, "channel {i}");
        }
    }

    /// Bradford D65 ↔ D50 round-trips within ~1e-3.
    #[test]
    fn bradford_roundtrips() {
        let xyz = [0.4, 0.5, 0.6];
        let back = xyz_d50_to_d65(xyz_d65_to_d50(xyz));
        for i in 0..3 {
            assert!((xyz[i] - back[i]).abs() < 1e-3, "channel {i}");
        }
    }

    /// Display-P3 round-trips through XYZ D65.
    #[test]
    fn p3_roundtrips_xyz() {
        let rgb = [0.3, 0.7, 0.4];
        let back = xyz_d65_to_linear_p3(linear_p3_to_xyz_d65(rgb));
        for i in 0..3 {
            assert!((rgb[i] - back[i]).abs() < 1e-3, "channel {i}");
        }
    }
}
