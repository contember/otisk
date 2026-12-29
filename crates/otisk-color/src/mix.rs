//! Issue 99 — `color-mix()` interpolation (CSS Color 5 §17).
//!
//! Implements ICC-aware mixing in a target interpolation space. The
//! parser at `crate::style::css::parse::parse_color_mix_function`
//! recognises the `color-mix(in <space>, <color> [<pct>], <color>
//! [<pct>])` grammar and constructs an [`InterpolationSpace`] tag; the
//! mix itself runs here so it can re-use the
//! [`crate::IccTransform`] cache that powers every other
//! typed-Color conversion in Phase 5.
//!
//! ## Supported interpolation spaces — Phase 5 + Phase 6 (Issue 132)
//!
//! | Token in `<space>` | Variant                            | Path                                                                                                  |
//! |--------------------|------------------------------------|-------------------------------------------------------------------------------------------------------|
//! | `srgb`             | [`InterpolationSpace::Srgb`]       | Convert both args to sRGB via ICC, linear-interpolate the byte triple, return `Color::Rgb`.           |
//! | `srgb-linear`      | [`InterpolationSpace::SrgbLinear`] | Convert both args to sRGB, gamma-linearise, interpolate, re-encode to sRGB byte triple.               |
//! | `cmyk`             | [`InterpolationSpace::Cmyk`]       | Convert both args to managed CMYK via the configured output profile, interpolate the four components. |
//! | `device-cmyk`      | [`InterpolationSpace::DeviceCmyk`] | Skip ICC; if an arg isn't already `Color::Cmyk { Device }`, collapse via the naïve `(1-c)(1-k)` inverse.|
//! | `display-p3`       | [`InterpolationSpace::DisplayP3`]  | **Issue 132**: linear-Display-P3 interpolation via the CSS Color 4 §17.4 matrix; back-convert to sRGB.|
//! | `oklab`            | [`InterpolationSpace::Oklab`]      | **Issue 132**: Björn Ottosson OkLab forward/inverse; interp `(L, a, b)` rectangularly.                |
//! | `oklch`            | [`InterpolationSpace::Oklch`]      | **Issue 132 + 133**: OkLab → polar `(L, C, h)`; linear `L` & `C`, parameterised hue policy on `h`.    |
//! | `xyz` / `xyz-d65`  | [`InterpolationSpace::XyzD65`]     | **Issue 132**: linear-sRGB → XYZ D65, interp `(X, Y, Z)`, back-convert. Default `xyz` is D65.         |
//! | `xyz-d50`          | [`InterpolationSpace::XyzD50`]     | **Issue 132**: as above, with Bradford D65 ↔ D50 chromatic adaptation.                                |
//!
//! ## Percentage policy (CSS Color 5 §17)
//!
//! The grammar permits each colour argument to carry an optional
//! `<percentage>`. The Phase 5 mixer honours:
//!
//! * Both percentages present and summing to **exactly 100%** — the
//!   spec's common case. Each component is interpolated at the declared
//!   ratio.
//! * One percentage present — the other is `100% - <present>` per spec.
//! * Neither percentage present — each is **50%** per spec.
//! * Both present but summing to **< 100%** — Issue 133 honours the
//!   CSS Color 5 §17 alpha-multiplication rule: `t = pct_b / (pct_a +
//!   pct_b)` for component interpolation, and the result's alpha is
//!   multiplied by `(pct_a + pct_b) / 100`. Issue 427 — [`Color::Rgb`]
//!   carries an alpha channel since Issue 275, and the `alpha_scale`
//!   from [`compute_color_mix_weight`] is now threaded through
//!   [`mix_colors`] and applied to the interpolated result alpha.
//! * Both present and summing to **> 100%** — equivalent to clamping
//!   the percentages, the mixer normalises and `alpha_scale` clamps to
//!   `1.0`.
//!
//! ## Alpha — premultiplied interpolation (Issue 427)
//!
//! CSS Color 4 §12.3 (via CSS Color 5 §17) interpolates colours with
//! **premultiplied alpha**: every non-hue component is multiplied by
//! its endpoint's alpha before the lerp, the result alpha is the lerp
//! of the endpoint alphas, and the mixed components are un-premultiplied
//! (divided by the result alpha) afterwards. The result alpha is then
//! scaled by `alpha_scale`. Endpoint alpha comes from the resolved
//! sRGB form's [`Rgb::a`] channel (Issue 275); variants without an
//! inherent alpha (CMYK / Named / Spot) mix as fully opaque. Alpha
//! `1.0` premultiplication is the exact identity in `f32` (`x * 1.0 ==
//! x`, `x / 1.0 == x`, and `ratio_a + (1 - ratio_a)` rounds to `1.0`),
//! so opaque mixes are byte-identical to the pre-427 output.
//!
//! CMYK working spaces are an engine extension with no CSS premultiply
//! semantics; the mixer mirrors the sRGB policy (premultiply the four
//! components, un-premultiply after) but the result [`Color::Cmyk`]
//! carries no alpha channel, so the interpolated alpha (and the
//! `alpha_scale`) is dropped — the print pipeline flattens transparency
//! anyway. With opaque endpoints this is the identity, preserving every
//! existing CMYK golden.
//!
//! ## Determinism
//!
//! Interpolation is `f32` linear-combination over the same arithmetic
//! the rest of [`crate::convert`] uses; identical inputs produce
//! identical outputs on every Tier-1 target. The native ↔ WASM byte-
//! parity contract (Issue 31) is preserved — `mix_colors` does not
//! reach for any platform intrinsic that diverges.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::naive::{naive_rgb_to_cmyk_guarded, round_milli, unit_to_byte};
use crate::wide_gamut::{
    interp_hue_shorter, linear_p3_to_xyz_d65, linear_srgb_to_oklab, linear_srgb_to_xyz_d65,
    linear_to_p3, linear_to_srgb, oklab_to_linear_srgb, oklab_to_oklch, oklch_to_oklab,
    p3_to_linear, srgb_to_linear, xyz_d50_to_d65, xyz_d65_to_d50, xyz_d65_to_linear_p3,
    xyz_d65_to_linear_srgb,
};
use crate::{convert_color, ColorSpaceKind, IccProfileRegistry};
use crate::{CmykMode, Color, Rgb};

/// Issue 133 — hue-rotation policy for polar interpolation spaces
/// (CSS Color 4 §12.4 / CSS Color 5 §17).
///
/// Only [`InterpolationSpace::Oklch`] consumes this today; HSL / HWB
/// aren't in the engine's grammar yet. For rectangular spaces (sRGB,
/// OkLab, XYZ, …) the policy is meaningless and the parser silently
/// accepts and discards the keywords per the CSS spec.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub enum HueInterpolationMethod {
    /// `shorter hue` — take the shorter arc between the two hues
    /// (default per CSS Color 4 §12.4).
    #[default]
    Shorter,
    /// `longer hue` — take the longer arc (the spec's "go the long
    /// way around" option).
    Longer,
    /// `increasing hue` — always rotate in the positive direction,
    /// adding 360° to the second hue when it would otherwise decrease.
    Increasing,
    /// `decreasing hue` — always rotate in the negative direction,
    /// adding 360° to the first hue when needed.
    Decreasing,
}

/// Target interpolation space for [`mix_colors`].
///
/// One variant per `<space>` token accepted by the Phase 5 `color-mix()`
/// parser. See module-level docs for the per-variant arithmetic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterpolationSpace {
    /// `in srgb` — gamma-encoded sRGB byte interpolation.
    Srgb,
    /// `in srgb-linear` — interpolate in linear-sRGB, re-encode to sRGB.
    SrgbLinear,
    /// `in cmyk` — otisk extension. Interpolate four CMYK
    /// components in the configured output profile space.
    Cmyk,
    /// `in device-cmyk` — interpolate four CMYK components without
    /// any ICC conversion. The author opted out of profile management
    /// (same `device-cmyk()` semantics as Issue 70).
    DeviceCmyk,
    /// `in display-p3` — **Issue 132**: interpolate in linear
    /// Display-P3, re-encode and convert back to sRGB for emit.
    DisplayP3,
    /// `in oklab` — **Issue 132**: Björn Ottosson's perceptual Lab
    /// coordinates. Rectangular interpolation of `(L, a, b)`.
    Oklab,
    /// `in oklch [<policy> hue]` — **Issue 132 + 133**: polar OkLab.
    /// Linear `L` and `C`; the [`HueInterpolationMethod`] payload
    /// drives the `h` policy (default [`HueInterpolationMethod::Shorter`]
    /// per CSS Color 4 §12.4).
    Oklch(HueInterpolationMethod),
    /// `in xyz` / `in xyz-d65` — **Issue 132**: CIE XYZ D65, the
    /// canonical CSS Color 4 connection space.
    XyzD65,
    /// `in xyz-d50` — **Issue 132**: CIE XYZ D50, via Bradford
    /// chromatic adaptation from the D65 working space.
    XyzD50,
}

impl InterpolationSpace {
    /// Decode the `<space>` keyword (or canonical multi-word form
    /// produced by Issue 133's parser) into a typed variant.
    ///
    /// The accepted forms are:
    ///
    /// * Plain space tokens: `srgb`, `srgb-linear`, `cmyk`,
    ///   `device-cmyk`, `display-p3`, `oklab`, `oklch`, `xyz`,
    ///   `xyz-d65`, `xyz-d50`.
    /// * **Issue 133** — OkLCH with an explicit hue-policy trailer:
    ///   `oklch shorter hue`, `oklch longer hue`, `oklch increasing
    ///   hue`, `oklch decreasing hue`. Bare `oklch` resolves to
    ///   [`HueInterpolationMethod::Shorter`] (the CSS Color 4 §12.4
    ///   default).
    ///
    /// Returns `None` for unknown tokens — the cascade falls back to
    /// [`Self::Srgb`] and the parser surface logs a one-shot warning.
    ///
    /// Aliases: `xyz` resolves to [`Self::XyzD65`] per CSS Color 4 §12
    /// ("xyz is an alias of xyz-d65").
    #[must_use]
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        // Normalise internal whitespace so authors writing
        // `oklch  longer  hue` or with stray separators still hit the
        // canonical lowercase form. The parser already ASCII-lowers
        // each ident before joining, but be defensive.
        let trimmed = keyword.trim();
        let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        match collapsed.as_str() {
            "srgb" => Some(Self::Srgb),
            "srgb-linear" => Some(Self::SrgbLinear),
            "cmyk" => Some(Self::Cmyk),
            "device-cmyk" => Some(Self::DeviceCmyk),
            "display-p3" => Some(Self::DisplayP3),
            "oklab" => Some(Self::Oklab),
            "oklch" | "oklch shorter hue" => Some(Self::Oklch(HueInterpolationMethod::Shorter)),
            "oklch longer hue" => Some(Self::Oklch(HueInterpolationMethod::Longer)),
            "oklch increasing hue" => Some(Self::Oklch(HueInterpolationMethod::Increasing)),
            "oklch decreasing hue" => Some(Self::Oklch(HueInterpolationMethod::Decreasing)),
            "xyz" | "xyz-d65" => Some(Self::XyzD65),
            "xyz-d50" => Some(Self::XyzD50),
            _ => None,
        }
    }

    /// The canonical lower-cased token used inside `Color::Mix.space`.
    /// Mirrors [`Self::from_keyword`] — every variant round-trips.
    /// `xyz` is emitted as the canonical `xyz-d65`. OkLCH with the
    /// default `shorter hue` policy round-trips as bare `oklch`.
    #[must_use]
    pub fn as_keyword(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::SrgbLinear => "srgb-linear",
            Self::Cmyk => "cmyk",
            Self::DeviceCmyk => "device-cmyk",
            Self::DisplayP3 => "display-p3",
            Self::Oklab => "oklab",
            Self::Oklch(HueInterpolationMethod::Shorter) => "oklch",
            Self::Oklch(HueInterpolationMethod::Longer) => "oklch longer hue",
            Self::Oklch(HueInterpolationMethod::Increasing) => "oklch increasing hue",
            Self::Oklch(HueInterpolationMethod::Decreasing) => "oklch decreasing hue",
            Self::XyzD65 => "xyz-d65",
            Self::XyzD50 => "xyz-d50",
        }
    }
}

/// Issue 99 — interpolate two typed [`Color`]s in the target
/// [`InterpolationSpace`].
///
/// `ratio_a` is the weight applied to `a` in `[0, 1]`; the weight on
/// `b` is `1.0 - ratio_a`. The parser is responsible for resolving the
/// CSS Color 5 §17 percentage policy (default / single-percentage /
/// summing-to-100%) into a clean `[0, 1]` ratio before calling this
/// helper.
///
/// `alpha_scale` is the CSS Color 5 §17 alpha multiplier produced by
/// [`compute_color_mix_weight`] (percentages summing below 100% scale
/// the result alpha by `sum / 100`); pass `1.0` when no scaling
/// applies. Issue 427 — interpolation is premultiplied-alpha per CSS
/// Color 4 §12.3 (see module docs).
///
/// ## Dispatch
///
/// 1. Resolve `display-p3` → `srgb` (with a one-shot warning).
/// 2. Convert both args to the target space via
///    [`convert_color`] using the same registry-aware path the
///    PDF emit pass uses. For `device-cmyk` this is the naïve `(1-c)(1-k)`
///    fallback when an arg isn't already `Device` CMYK; `Managed` CMYK
///    is forced to `Device` (the author asked for unmanaged mixing).
/// 3. Linear-interpolate components and return a fresh `Color` in the
///    target space.
///
/// Spot colours collapse to their declared fallback before mixing —
/// preserving the spot identity through interpolation would require a
/// CMYK device-link transform on the fallback for every channel, and
/// that's a Phase 6 follow-up.
#[must_use]
pub fn mix_colors(
    a: &Color,
    b: &Color,
    space: InterpolationSpace,
    ratio_a: f32,
    alpha_scale: f32,
    registry: &IccProfileRegistry,
) -> Color {
    let ratio_a = ratio_a.clamp(0.0, 1.0);
    let ratio_b = (1.0 - ratio_a).clamp(0.0, 1.0);
    let alpha_scale = alpha_scale.clamp(0.0, 1.0);
    let w = MixWeights {
        ratio_a,
        ratio_b,
        alpha_scale,
    };

    match space {
        InterpolationSpace::Srgb => mix_in_srgb(a, b, w, registry, false),
        InterpolationSpace::SrgbLinear => mix_in_srgb(a, b, w, registry, true),
        InterpolationSpace::Cmyk => mix_in_cmyk(a, b, w, registry, CmykMode::Managed),
        InterpolationSpace::DeviceCmyk => mix_in_cmyk(a, b, w, registry, CmykMode::Device),
        InterpolationSpace::DisplayP3 => mix_in_display_p3(a, b, w, registry),
        InterpolationSpace::Oklab => mix_in_oklab(a, b, w, registry),
        InterpolationSpace::Oklch(method) => mix_in_oklch(a, b, w, registry, method),
        InterpolationSpace::XyzD65 => mix_in_xyz(a, b, w, registry, false),
        InterpolationSpace::XyzD50 => mix_in_xyz(a, b, w, registry, true),
    }
}

/// Issue 427 — the resolved interpolation weights threaded through
/// every per-space mixer: component weights `(ratio_a, ratio_b)` plus
/// the CSS Color 5 §17 `alpha_scale` multiplier on the result alpha.
#[derive(Clone, Copy)]
struct MixWeights {
    ratio_a: f32,
    ratio_b: f32,
    alpha_scale: f32,
}

impl MixWeights {
    /// Premultiplied-alpha lerp of `n` components (CSS Color 4 §12.3):
    /// multiply each component by its endpoint alpha, lerp, lerp the
    /// alphas, un-premultiply by the mixed alpha, and scale the result
    /// alpha by `alpha_scale`. Returns `(components, alpha)`.
    ///
    /// With both alphas `1.0` every step is the exact `f32` identity
    /// (`x * 1.0 == x`, `x / 1.0 == x`, and `ratio_a + ratio_b` rounds
    /// to `1.0` since `ratio_b = 1.0 - ratio_a`), so opaque mixes stay
    /// byte-identical to the pre-Issue-427 straight lerp.
    fn lerp_premultiplied<const N: usize>(
        self,
        comps_a: [f32; N],
        alpha_a: f32,
        comps_b: [f32; N],
        alpha_b: f32,
    ) -> ([f32; N], f32) {
        let mixed_alpha = alpha_a * self.ratio_a + alpha_b * self.ratio_b;
        let mut mixed = [0.0_f32; N];
        for ((m, ca), cb) in mixed.iter_mut().zip(comps_a).zip(comps_b) {
            let premixed = ca * alpha_a * self.ratio_a + cb * alpha_b * self.ratio_b;
            // Un-premultiply. A fully-transparent mix has no colour
            // information — keep the components at zero.
            *m = if mixed_alpha > 0.0 {
                premixed / mixed_alpha
            } else {
                0.0
            };
        }
        (mixed, mixed_alpha * self.alpha_scale)
    }
}

/// Mix two colours in sRGB (`linearise = false`) or linear-sRGB
/// (`linearise = true`). For the linear variant we gamma-linearise the
/// two byte triples, interpolate the floats, then re-encode via the
/// inverse transfer function — matching CSS Color 5 §17.4 for the
/// `srgb-linear` working space. Issue 427 — the lerp is premultiplied-
/// alpha (in the working space, i.e. after linearisation for the
/// `srgb-linear` variant) per CSS Color 4 §12.3.
fn mix_in_srgb(
    a: &Color,
    b: &Color,
    w: MixWeights,
    registry: &IccProfileRegistry,
    linearise: bool,
) -> Color {
    let (ra, alpha_a) = color_to_srgb_unit(a, registry);
    let (rb, alpha_b) = color_to_srgb_unit(b, registry);

    let (ra, rb) = if linearise {
        (
            [
                srgb_to_linear(ra[0]),
                srgb_to_linear(ra[1]),
                srgb_to_linear(ra[2]),
            ],
            [
                srgb_to_linear(rb[0]),
                srgb_to_linear(rb[1]),
                srgb_to_linear(rb[2]),
            ],
        )
    } else {
        (ra, rb)
    };

    let (mixed, alpha) = w.lerp_premultiplied(ra, alpha_a, rb, alpha_b);

    let encoded = if linearise {
        [
            linear_to_srgb(mixed[0]),
            linear_to_srgb(mixed[1]),
            linear_to_srgb(mixed[2]),
        ]
    } else {
        mixed
    };

    Color::Rgb(Rgb::new_rgba(
        unit_to_byte(encoded[0]),
        unit_to_byte(encoded[1]),
        unit_to_byte(encoded[2]),
        unit_to_byte(alpha),
    ))
}

/// Mix two colours in CMYK — managed or device per `mode`.
///
/// Managed CMYK runs both args through the configured output profile
/// (`registry.default_cmyk_profile`), then interpolates the four
/// components and returns a `Color::Cmyk { Managed }`. Device CMYK
/// skips the ICC transform; any non-CMYK arg falls through the naïve
/// `(1-c)(1-k)` inverse (or `Color::Rgb` → naïve forward GCR).
///
/// Issue 427 — alpha policy: CMYK is an engine extension with no CSS
/// premultiply semantics. The mixer mirrors the sRGB path — the four
/// components are premultiplied by the endpoint alpha (from the
/// argument's [`Rgb::a`] when it carries one; CMYK args are inherently
/// opaque), lerped, and un-premultiplied — but the result
/// [`Color::Cmyk`] has no alpha channel, so the interpolated alpha and
/// the `alpha_scale` are dropped: the print pipeline flattens
/// transparency anyway. With opaque endpoints this is the exact
/// identity, so every pre-427 CMYK golden is unchanged.
fn mix_in_cmyk(
    a: &Color,
    b: &Color,
    w: MixWeights,
    registry: &IccProfileRegistry,
    mode: CmykMode,
) -> Color {
    let ca = color_to_cmyk_components(a, registry, mode);
    let cb = color_to_cmyk_components(b, registry, mode);
    let (mixed, _alpha) = w.lerp_premultiplied(ca, inherent_alpha(a), cb, inherent_alpha(b));
    Color::Cmyk {
        c: round_milli(mixed[0]),
        m: round_milli(mixed[1]),
        y: round_milli(mixed[2]),
        k: round_milli(mixed[3]),
        mode,
    }
}

/// Issue 427 — the alpha an argument brings to the mix, in `[0, 1]`.
/// Only [`Color::Rgb`] carries an inherent alpha channel (Issue 275);
/// every other variant (CMYK / Named / Spot / sentinels) mixes as
/// fully opaque.
fn inherent_alpha(c: &Color) -> f32 {
    match c {
        Color::Rgb(rgb) => f32::from(rgb.a) / 255.0,
        _ => 1.0,
    }
}

/// Convert a typed [`Color`] to a `([r, g, b], alpha)` tuple in `[0, 1]`
/// sRGB, using the registry-aware [`convert_color`] path so a CMYK arg
/// goes through the configured CMYK profile. Issue 427 — the alpha is
/// the resolved [`Rgb::a`] channel (`1.0` for variants without one).
fn color_to_srgb_unit(c: &Color, registry: &IccProfileRegistry) -> ([f32; 3], f32) {
    let resolved = convert_color(c, ColorSpaceKind::Rgb, registry);
    let rgb = match resolved {
        Color::Rgb(rgb) => rgb,
        // Defensive — convert_color with Rgb target always returns Rgb;
        // fall through to the naïve fallback if a future change
        // changes that contract.
        other => other.to_rgb_fallback(),
    };
    (
        [
            f32::from(rgb.r) / 255.0,
            f32::from(rgb.g) / 255.0,
            f32::from(rgb.b) / 255.0,
        ],
        f32::from(rgb.a) / 255.0,
    )
}

/// Convert a typed [`Color`] to a `[c, m, y, k]` quad in `[0, 1]` for
/// the target mix mode. For `Managed`, run through the ICC transform;
/// for `Device`, force the unmanaged path so a `Color::Cmyk { Managed }`
/// arg is taken as-is (its components are nominal `[0, 1]` already, the
/// `mode` is the only difference at the cascade boundary).
fn color_to_cmyk_components(c: &Color, registry: &IccProfileRegistry, mode: CmykMode) -> [f32; 4] {
    match mode {
        CmykMode::Managed => {
            // Issue 99 — managed mix takes the registry-aware
            // `convert_color` path for every input variant.
            let resolved = convert_color(c, ColorSpaceKind::Cmyk, registry);
            match resolved {
                Color::Cmyk { c, m, y, k, .. } => [c, m, y, k],
                // Should not happen — Cmyk target always returns Cmyk.
                other => fallback_cmyk_quad(&other),
            }
        }
        CmykMode::Device => fallback_cmyk_quad(c),
    }
}

/// Naïve sRGB → CMYK GCR for the `Device` mix path; for a `Color::Cmyk`
/// arg, returns the components verbatim regardless of `mode`.
fn fallback_cmyk_quad(c: &Color) -> [f32; 4] {
    match c {
        Color::Cmyk { c, m, y, k, .. } => [
            c.clamp(0.0, 1.0),
            m.clamp(0.0, 1.0),
            y.clamp(0.0, 1.0),
            k.clamp(0.0, 1.0),
        ],
        Color::Rgb(rgb) => {
            let r = f32::from(rgb.r) / 255.0;
            let g = f32::from(rgb.g) / 255.0;
            let b = f32::from(rgb.b) / 255.0;
            // Canonical COMPUTE-tier policy: epsilon black-guard + clamp
            // all four, no rounding. Owned by
            // `crate::naive::naive_rgb_to_cmyk_guarded`. NOTE: mix
            // historically used a strict `|1 - k| < 1e-6` band; the
            // canonical wrapper uses icc's inclusive `k >= 1.0 - F32_EPS`.
            // The two differ only for a `k` landing exactly on the
            // `1.0 - 1e-6` boundary — harmonised here onto the inclusive
            // `>=` form.
            let (cc, mm, yy, k) = naive_rgb_to_cmyk_guarded(r, g, b);
            [cc, mm, yy, k]
        }
        // For Named / Spot / CurrentColor, recurse on the fallback /
        // sRGB black sentinel via `to_rgb_fallback` (the warning
        // surface is already there).
        _ => fallback_cmyk_quad(&Color::Rgb(c.to_rgb_fallback())),
    }
}

// -- Issue 132 wide-gamut working spaces ------------------------------

/// Convert a typed [`Color`] to a `([r, g, b], alpha)` tuple in linear
/// sRGB `[0, 1]`. Goes through the registry-aware sRGB conversion first
/// so CMYK / `color(--name …)` args route through their declared ICC
/// transform before the wide-gamut math sees them. The alpha channel is
/// not gamma-encoded and passes through untouched (Issue 427).
fn color_to_linear_srgb(c: &Color, registry: &IccProfileRegistry) -> ([f32; 3], f32) {
    let (rgb, alpha) = color_to_srgb_unit(c, registry);
    (
        [
            srgb_to_linear(rgb[0]),
            srgb_to_linear(rgb[1]),
            srgb_to_linear(rgb[2]),
        ],
        alpha,
    )
}

/// Encode a linear-sRGB triple back to an opaque [`Color::Rgb`]
/// (gamma-encoded byte triple), clamping any out-of-gamut wide-gamut
/// excursion. Production callers thread the mixed alpha through
/// [`linear_srgb_to_color_rgba`] since Issue 427; this opaque shorthand
/// is kept for the test fixtures that build endpoints from OkLCH /
/// OkLab coordinates.
#[cfg(test)]
fn linear_srgb_to_color_rgb(lin: [f32; 3]) -> Color {
    linear_srgb_to_color_rgba(lin, 1.0)
}

/// Issue 427 — alpha-carrying variant of [`linear_srgb_to_color_rgb`].
/// `alpha` is the already-mixed (and `alpha_scale`-multiplied) result
/// alpha in `[0, 1]`.
fn linear_srgb_to_color_rgba(lin: [f32; 3], alpha: f32) -> Color {
    let encoded = [
        linear_to_srgb(lin[0].clamp(0.0, 1.0)),
        linear_to_srgb(lin[1].clamp(0.0, 1.0)),
        linear_to_srgb(lin[2].clamp(0.0, 1.0)),
    ];
    Color::Rgb(Rgb::new_rgba(
        unit_to_byte(encoded[0]),
        unit_to_byte(encoded[1]),
        unit_to_byte(encoded[2]),
        unit_to_byte(alpha),
    ))
}

/// Issue 132 — `in display-p3` mix.
///
/// Both args are converted to linear sRGB via the registry-aware path,
/// then rotated into linear Display-P3 via XYZ D65 (CSS Color 4 §17.4
/// matrices). Components are linear-interpolated in the Display-P3
/// working space, and the result is converted back to sRGB for the
/// engine's final `Color::Rgb` emit. The intermediate gamma is the same
/// sRGB transfer function (per the CSS spec), so the gamma step is the
/// helper from [`crate::wide_gamut`].
fn mix_in_display_p3(a: &Color, b: &Color, w: MixWeights, registry: &IccProfileRegistry) -> Color {
    let (lin_srgb_a, alpha_a) = color_to_linear_srgb(a, registry);
    let (lin_srgb_b, alpha_b) = color_to_linear_srgb(b, registry);

    // linear sRGB → XYZ D65 → linear Display-P3, then re-encode through
    // the P3 transfer function so the interpolation runs in the
    // gamma-encoded P3 space (matches CSS Color 4 §12 "in display-p3"
    // — gamma-encoded, not linear).
    let p3_a = xyz_d65_to_linear_p3(linear_srgb_to_xyz_d65(lin_srgb_a));
    let p3_b = xyz_d65_to_linear_p3(linear_srgb_to_xyz_d65(lin_srgb_b));
    let p3_gamma_a = [
        linear_to_p3(p3_a[0]),
        linear_to_p3(p3_a[1]),
        linear_to_p3(p3_a[2]),
    ];
    let p3_gamma_b = [
        linear_to_p3(p3_b[0]),
        linear_to_p3(p3_b[1]),
        linear_to_p3(p3_b[2]),
    ];

    // Issue 427 — premultiplied lerp in the gamma-encoded P3 working
    // space (CSS Color 4 §12.3 premultiplies in the interpolation
    // space's own coordinates).
    let (mixed_gamma, alpha) = w.lerp_premultiplied(p3_gamma_a, alpha_a, p3_gamma_b, alpha_b);

    // gamma-encoded P3 → linear P3 → XYZ D65 → linear sRGB → sRGB byte triple.
    let mixed_lin = [
        p3_to_linear(mixed_gamma[0]),
        p3_to_linear(mixed_gamma[1]),
        p3_to_linear(mixed_gamma[2]),
    ];
    let lin_srgb = xyz_d65_to_linear_srgb(linear_p3_to_xyz_d65(mixed_lin));
    linear_srgb_to_color_rgba(lin_srgb, alpha)
}

/// Issue 132 — `in oklab` mix.
///
/// Both args → linear sRGB → OkLab (Björn Ottosson). `(L, a, b)` are
/// linear-interpolated rectangularly. Back-convert via the matrix
/// inverse and re-encode through the sRGB transfer function.
fn mix_in_oklab(a: &Color, b: &Color, w: MixWeights, registry: &IccProfileRegistry) -> Color {
    let (lin_a, alpha_a) = color_to_linear_srgb(a, registry);
    let (lin_b, alpha_b) = color_to_linear_srgb(b, registry);
    let lab_a = linear_srgb_to_oklab(lin_a);
    let lab_b = linear_srgb_to_oklab(lin_b);
    // Issue 427 — rectangular spaces premultiply every component
    // (CSS Color 4 §12.3: `L`, `a`, `b` are all alpha-premultiplied).
    let (mixed, alpha) = w.lerp_premultiplied(lab_a, alpha_a, lab_b, alpha_b);
    linear_srgb_to_color_rgba(oklab_to_linear_srgb(mixed), alpha)
}

/// Issue 427 — chroma threshold below which an OkLCH endpoint counts
/// as achromatic and its hue is **powerless** (CSS Color 4 §12.2).
///
/// White / black / grey round-tripped through the f32 OkLab matrices
/// land at chroma ~1e-7..1e-5 (atan2 of matrix noise — the computed
/// hue is meaningless); the smallest perceptible OkLab chroma is on
/// the order of 1e-3. `1e-4` sits safely between the two.
const OKLCH_POWERLESS_CHROMA_EPS: f32 = 1e-4;

/// Issue 132 + 133 — `in oklch [<policy> hue]` mix.
///
/// Both args → linear sRGB → OkLab → OkLCH (polar). `L` and `C` are
/// linear-interpolated (alpha-premultiplied per Issue 427); `h` follows
/// the [`HueInterpolationMethod`] policy via [`mix_hue`]. Back-convert
/// through OkLab → linear sRGB → sRGB. Issue 132 hard-coded `shorter
/// hue`; Issue 133 parameterises.
///
/// Issue 427 — powerless hue (CSS Color 4 §12.2): an achromatic
/// endpoint (chroma below [`OKLCH_POWERLESS_CHROMA_EPS`]) has a
/// meaningless hue (atan2 of near-zero `a`, `b` — matrix noise), so
/// its hue is treated as *missing* and carries the other endpoint's
/// hue. Both endpoints achromatic → hue `0` (the result is achromatic
/// anyway, chroma interpolates between two ~zeros). The substitution
/// happens before the policy dispatch so the `Shorter` fast path
/// ([`interp_hue_shorter`]) and the [`mix_hue`] policies agree.
fn mix_in_oklch(
    a: &Color,
    b: &Color,
    w: MixWeights,
    registry: &IccProfileRegistry,
    method: HueInterpolationMethod,
) -> Color {
    let (lin_a, alpha_a) = color_to_linear_srgb(a, registry);
    let (lin_b, alpha_b) = color_to_linear_srgb(b, registry);
    let lch_a = oklab_to_oklch(linear_srgb_to_oklab(lin_a));
    let lch_b = oklab_to_oklch(linear_srgb_to_oklab(lin_b));

    // Issue 427 — CSS Color 4 §12.2: powerless hue on achromatic
    // endpoints carries the other endpoint's hue.
    let a_powerless = lch_a[1] < OKLCH_POWERLESS_CHROMA_EPS;
    let b_powerless = lch_b[1] < OKLCH_POWERLESS_CHROMA_EPS;
    let (h_a, h_b) = match (a_powerless, b_powerless) {
        (true, true) => (0.0, 0.0),
        (true, false) => (lch_b[2], lch_b[2]),
        (false, true) => (lch_a[2], lch_a[2]),
        (false, false) => (lch_a[2], lch_b[2]),
    };

    // For the default `Shorter` policy we route through the radian-
    // domain helper Issue 132 already vetted (byte-parity baseline);
    // the three Issue 133 policies live in [`mix_hue`] which operates
    // on degrees per the CSS Color 4 §12.4 reference algorithm.
    let h_mixed = match method {
        HueInterpolationMethod::Shorter => interp_hue_shorter(h_a, h_b, w.ratio_a, w.ratio_b),
        other => mix_hue(h_a.to_degrees(), h_b.to_degrees(), w.ratio_b, other).to_radians(),
    };
    // Issue 427 — premultiply the non-hue components only (CSS Color 4
    // §12.3: the polar hue angle is never premultiplied).
    let ([l_mixed, c_mixed], alpha) =
        w.lerp_premultiplied([lch_a[0], lch_a[1]], alpha_a, [lch_b[0], lch_b[1]], alpha_b);
    let mixed = [l_mixed, c_mixed, h_mixed];
    linear_srgb_to_color_rgba(oklab_to_linear_srgb(oklch_to_oklab(mixed)), alpha)
}

/// Issue 133 — interpolate two hue angles in **degrees** by the
/// CSS Color 4 §12.4 / CSS Color 5 §17 reference algorithm.
///
/// `h_a` and `h_b` are degrees in any range — the helper normalises
/// each into `[0, 360)` and then re-aligns them according to
/// [`HueInterpolationMethod`]:
///
/// * `Shorter` — pick the shorter arc (re-align `b` within `±180°` of
///   `a`). This is the CSS default.
/// * `Longer`  — pick the longer arc (the complement of `Shorter`).
/// * `Increasing` — always rotate in the positive direction; `b` is
///   bumped by `360°` when it would otherwise decrease.
/// * `Decreasing` — always rotate in the negative direction; `a` is
///   bumped by `360°` when it would otherwise decrease.
///
/// `t` is the mix weight on the **second** hue in `[0, 1]`. The result
/// is wrapped back into `[0, 360)`.
#[must_use]
pub fn mix_hue(h_a: f32, h_b: f32, t: f32, method: HueInterpolationMethod) -> f32 {
    let (mut a, mut b) = (h_a.rem_euclid(360.0), h_b.rem_euclid(360.0));
    match method {
        HueInterpolationMethod::Shorter => {
            let diff = b - a;
            if diff > 180.0 {
                a += 360.0;
            } else if diff < -180.0 {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Longer => {
            // CSS Color 4 §12.4 exact inequalities: `0° < θ₂ − θ₁ <
            // 180°` → `θ₁ += 360°`; `−180° ≤ θ₂ − θ₁ ≤ 0°` → `θ₂ +=
            // 360°`. Issue 427 — `diff == 0` belongs to the second
            // branch, so the degenerate equal-hue case rotates the
            // full 360° in the positive direction.
            let diff = b - a;
            if diff > 0.0 && diff < 180.0 {
                a += 360.0;
            } else if (-180.0..=0.0).contains(&diff) {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Increasing => {
            if b < a {
                b += 360.0;
            }
        }
        HueInterpolationMethod::Decreasing => {
            if a < b {
                a += 360.0;
            }
        }
    }
    ((1.0 - t) * a + t * b).rem_euclid(360.0)
}

/// Issue 132 — `in xyz-d65` (default for `in xyz`) and `in xyz-d50`.
///
/// Both args → linear sRGB → XYZ D65 (and Bradford → D50 when
/// `to_d50`). Linear-interpolate `(X, Y, Z)`. Back-convert (D50 →
/// D65 inverse Bradford when needed) → linear sRGB → sRGB byte.
fn mix_in_xyz(
    a: &Color,
    b: &Color,
    w: MixWeights,
    registry: &IccProfileRegistry,
    to_d50: bool,
) -> Color {
    let (lin_a, alpha_a) = color_to_linear_srgb(a, registry);
    let (lin_b, alpha_b) = color_to_linear_srgb(b, registry);
    let xyz_a = {
        let v = linear_srgb_to_xyz_d65(lin_a);
        if to_d50 {
            xyz_d65_to_d50(v)
        } else {
            v
        }
    };
    let xyz_b = {
        let v = linear_srgb_to_xyz_d65(lin_b);
        if to_d50 {
            xyz_d65_to_d50(v)
        } else {
            v
        }
    };
    // Issue 427 — premultiplied lerp of the rectangular XYZ triple.
    let (mixed, alpha) = w.lerp_premultiplied(xyz_a, alpha_a, xyz_b, alpha_b);
    let xyz_d65 = if to_d50 { xyz_d50_to_d65(mixed) } else { mixed };
    linear_srgb_to_color_rgba(xyz_d65_to_linear_srgb(xyz_d65), alpha)
}

/// One-shot guard for the "percentages don't sum to 100%" parse warning.
/// Surfaced by [`crate::style::css::parse`] when the author writes both
/// percentages and they sum to a value other than 100%. The mixer
/// normalises and proceeds; the warning is informational only.
///
/// Issue 133 — the warning now mentions that the engine honours the
/// alpha-multiplication math (see [`compute_color_mix_weight`]); the
/// note about Phase 6 follow-up has been retired.
pub fn warn_percentage_sum_once(sum_pct: f32) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "otisk: color-mix() percentages sum to {sum_pct:.1}% (not 100%); \
             component mix is normalised against the declared sum and the \
             result's alpha is scaled by sum/100 per CSS Color 5 §17 \
             (Issues 133 + 427)."
        );
    }
}

/// Issue 133 — resolve a parsed `(pct_a, pct_b)` pair into the pair
/// `(ratio_a, alpha_scale)` mandated by CSS Color 5 §17.
///
/// `ratio_a` is the component-interpolation weight on the **first**
/// argument in `[0, 1]`; `alpha_scale` is the post-mix alpha multiplier
/// in `[0, 1]`:
///
/// * Both `None` — symmetric default. `ratio_a = 0.5`, `alpha_scale =
///   1.0`.
/// * Only `pct_a` — `ratio_a = pct_a / 100`, `alpha_scale = 1.0` (the
///   missing percentage is implicitly `100 - pct_a`).
/// * Only `pct_b` — mirror of the above.
/// * Both present — `ratio_a = pct_a / (pct_a + pct_b)` and
///   `alpha_scale = min(1.0, (pct_a + pct_b) / 100)`. When the sum is
///   `100%` the `alpha_scale` is `1.0`; sub-100% sums scale the result
///   alpha down (CSS §17 alpha-multiplication); super-100% sums clamp
///   to `1.0`.
///
/// **Engine note** (Issue 427): [`Color::Rgb`] carries an alpha
/// channel since Issue 275, and the `alpha_scale` is now plumbed
/// end-to-end — the parser stores it on the `Color::Mix` sentinel and
/// [`mix_colors`] multiplies it onto the interpolated result alpha
/// (dropped only for CMYK working spaces, whose result variant has no
/// alpha channel; see [`mix_colors`]'s module docs).
#[must_use]
pub fn compute_color_mix_weight(pct_a: Option<f32>, pct_b: Option<f32>) -> (f32, f32) {
    match (pct_a, pct_b) {
        (None, None) => (0.5, 1.0),
        (Some(a), None) => ((a / 100.0).clamp(0.0, 1.0), 1.0),
        (None, Some(b)) => ((1.0 - b / 100.0).clamp(0.0, 1.0), 1.0),
        (Some(a), Some(b)) => {
            let sum = a + b;
            if sum < 1e-3 {
                // Pathological — both zero. Fall back to 50/50 with
                // alpha_scale = 0 (the spec's degenerate case).
                return (0.5, 0.0);
            }
            let ratio_a = (a / sum).clamp(0.0, 1.0);
            let alpha_scale = (sum / 100.0).min(1.0);
            (ratio_a, alpha_scale)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled() -> IccProfileRegistry {
        IccProfileRegistry::default()
    }

    /// Acceptance #1 — `color-mix(in cmyk, cmyk(0,1,0,0) 50%, cmyk(1,0,0,0) 50%)`
    /// produces `Color::Cmyk { c: 0.5, m: 0.5, y: 0, k: 0, mode: Managed }`.
    /// This is the spec's headline acceptance bullet for Issue 99.
    #[test]
    fn issue99_mix_cmyk_magenta_cyan_managed() {
        let reg = bundled();
        let a = Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 0.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let b = Color::Cmyk {
            c: 1.0,
            m: 0.0,
            y: 0.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let out = mix_colors(&a, &b, InterpolationSpace::Cmyk, 0.5, 1.0, &reg);
        match out {
            Color::Cmyk { c, m, y, k, mode } => {
                assert!((c - 0.5).abs() < 1e-3, "c: got {c}, want 0.5");
                assert!((m - 0.5).abs() < 1e-3, "m: got {m}, want 0.5");
                assert!(y.abs() < 1e-3, "y: got {y}, want 0");
                assert!(k.abs() < 1e-3, "k: got {k}, want 0");
                assert_eq!(mode, CmykMode::Managed);
            }
            other => panic!("expected Color::Cmyk, got {other:?}"),
        }
    }

    /// Acceptance #3 — `color-mix(in srgb, cmyk(...) 50%, rgb(...) 50%)`
    /// converts the CMYK arg to sRGB via ICC before mixing. We can't
    /// inspect the ICC convert pixel-exactly here (it's profile data),
    /// but we can pin the shape: the result must be `Color::Rgb` and
    /// fall within the reasonable midpoint between the two args'
    /// converted sRGB values.
    #[test]
    fn issue99_mix_srgb_cmyk_arg_converts_first() {
        let reg = bundled();
        let cmyk = Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let rgb = Color::Rgb(Rgb::new(0, 0, 255)); // pure blue
        let out = mix_colors(&cmyk, &rgb, InterpolationSpace::Srgb, 0.5, 1.0, &reg);
        match out {
            Color::Rgb(_) => {}
            other => panic!("expected Color::Rgb, got {other:?}"),
        }
    }

    /// Linear-sRGB interpolates in the linear working space — mixing
    /// `#000000` and `#ffffff` at 50/50 yields a darker midpoint than
    /// the gamma-encoded sRGB mix (the curve is non-linear).
    #[test]
    fn issue99_mix_srgb_linear_is_darker_than_gamma() {
        let reg = bundled();
        let black = Color::Rgb(Rgb::new(0, 0, 0));
        let white = Color::Rgb(Rgb::new(255, 255, 255));

        let gamma = mix_colors(&black, &white, InterpolationSpace::Srgb, 0.5, 1.0, &reg);
        let linear = mix_colors(
            &black,
            &white,
            InterpolationSpace::SrgbLinear,
            0.5,
            1.0,
            &reg,
        );

        let Color::Rgb(g) = gamma else {
            panic!("expected Rgb")
        };
        let Color::Rgb(l) = linear else {
            panic!("expected Rgb")
        };
        // Gamma-encoded sRGB mix lands at ~128; linear mix encodes back
        // to a brighter mid-grey (~188) because the curve is concave
        // on the dark side. Confirm linear > gamma to pin the policy.
        assert!(
            l.r > g.r,
            "srgb-linear midpoint should be brighter than gamma-encoded midpoint: \
             linear.r={}, gamma.r={}",
            l.r,
            g.r
        );
    }

    /// Device-CMYK mix bypasses ICC. Two `cmyk(...)` args with `Device`
    /// mode interpolate component-wise without going through the
    /// configured output profile.
    #[test]
    fn issue99_mix_device_cmyk_bypasses_icc() {
        let reg = bundled();
        let a = Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.1,
            mode: CmykMode::Device,
        };
        let b = Color::Cmyk {
            c: 0.8,
            m: 0.0,
            y: 0.2,
            k: 0.3,
            mode: CmykMode::Device,
        };
        let out = mix_colors(&a, &b, InterpolationSpace::DeviceCmyk, 0.5, 1.0, &reg);
        match out {
            Color::Cmyk { c, m, y, k, mode } => {
                assert!((c - 0.5).abs() < 1e-3, "c: got {c}, want 0.5");
                assert!((m - 0.2).abs() < 1e-3, "m: got {m}, want 0.2");
                assert!((y - 0.4).abs() < 1e-3, "y: got {y}, want 0.4");
                assert!((k - 0.2).abs() < 1e-3, "k: got {k}, want 0.2");
                assert_eq!(mode, CmykMode::Device);
            }
            other => panic!("expected Color::Cmyk, got {other:?}"),
        }
    }

    /// Ratio policy: `ratio_a = 0.0` returns `b`'s converted form;
    /// `ratio_a = 1.0` returns `a`'s converted form. The mixer is the
    /// identity at the endpoints (modulo the round-trip through the
    /// target colour space).
    #[test]
    fn issue99_mix_endpoint_ratios_pick_one_arg() {
        let reg = bundled();
        let cyan = Color::Cmyk {
            c: 1.0,
            m: 0.0,
            y: 0.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let yellow = Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let pick_a = mix_colors(&cyan, &yellow, InterpolationSpace::Cmyk, 1.0, 1.0, &reg);
        let pick_b = mix_colors(&cyan, &yellow, InterpolationSpace::Cmyk, 0.0, 1.0, &reg);
        assert_eq!(pick_a, cyan);
        assert_eq!(pick_b, yellow);
    }

    // `issue99_display_p3_falls_back_to_srgb` was retired by Issue 132
    // (Phase 6) — `in display-p3` now performs the real wide-gamut
    // mix per CSS Color 4 §17.4 instead of collapsing to sRGB. The
    // replacement assertion lives in
    // `issue_132_display_p3_midpoint_no_longer_falls_back` below.

    /// Determinism — mixing the same two colours twice in the same
    /// space produces bit-identical output.
    #[test]
    fn issue99_mix_is_deterministic() {
        let reg = bundled();
        let a = Color::Cmyk {
            c: 0.1,
            m: 0.3,
            y: 0.5,
            k: 0.2,
            mode: CmykMode::Managed,
        };
        let b = Color::Rgb(Rgb::new(120, 240, 60));
        let x = mix_colors(&a, &b, InterpolationSpace::Cmyk, 0.3, 1.0, &reg);
        let y = mix_colors(&a, &b, InterpolationSpace::Cmyk, 0.3, 1.0, &reg);
        assert_eq!(x, y);
    }

    // -- Issue 132 ---------------------------------------------------

    /// Issue 132 acceptance: `color-mix(in oklch, oklch(0.7 0.08 30deg),
    /// oklch(0.7 0.08 90deg))` produces a polar midpoint at the shorter
    /// hue arc (`L = 0.7`, `C = 0.08`, `h ≈ 60deg`). The CSS authors
    /// type `oklch(...)` literals, but the engine currently has no
    /// `Color::Oklch` variant — Phase 6 input is always rectangular
    /// sRGB. So we construct the test by reverse-engineering the
    /// matching sRGB triples (OkLab → linear sRGB → sRGB byte) and
    /// confirming the mix lands at the OkLab equivalent of the
    /// expected midpoint.
    ///
    /// `L=0.7, C=0.08` is well inside the sRGB gamut for these hues,
    /// so the 8-bit round-trip doesn't gamut-clip the endpoints and
    /// the polar interpolation lands close to the analytical midpoint.
    /// Expected midpoint in OkLab: `L=0.7`, `a=0.08·cos(60°)=0.04`,
    /// `b=0.08·sin(60°)≈0.0693`.
    #[test]
    fn issue_132_oklch_midpoint_matches_reference() {
        use crate::wide_gamut::{linear_srgb_to_oklab, oklab_to_linear_srgb, oklch_to_oklab};
        let reg = bundled();

        // Build the two endpoints from their OkLCH coordinates.
        let endpoint_oklab = |h_deg: f32| -> Color {
            let lch = [0.7, 0.08, h_deg.to_radians()];
            let lin = oklab_to_linear_srgb(oklch_to_oklab(lch));
            linear_srgb_to_color_rgb(lin)
        };
        let a = endpoint_oklab(30.0);
        let b = endpoint_oklab(90.0);

        let out = mix_colors(
            &a,
            &b,
            InterpolationSpace::Oklch(HueInterpolationMethod::Shorter),
            0.5,
            1.0,
            &reg,
        );
        let Color::Rgb(rgb) = out else {
            panic!("expected Color::Rgb, got {out:?}");
        };

        // Round-trip the output back to OkLab.
        let lin = [
            super::srgb_to_linear(f32::from(rgb.r) / 255.0),
            super::srgb_to_linear(f32::from(rgb.g) / 255.0),
            super::srgb_to_linear(f32::from(rgb.b) / 255.0),
        ];
        let lab = linear_srgb_to_oklab(lin);

        // Expected midpoint at h=60°: L=0.7, a=0.04, b≈0.0693.
        // Tolerance accounts for the 8-bit sRGB round-trip after the
        // matrix-based encode.
        assert!(
            (lab[0] - 0.7).abs() < 0.01,
            "L: got {}, want 0.7 (out=rgb({},{},{}))",
            lab[0],
            rgb.r,
            rgb.g,
            rgb.b
        );
        assert!((lab[1] - 0.04).abs() < 0.01, "a: got {}, want 0.04", lab[1]);
        assert!(
            (lab[2] - 0.069_282).abs() < 0.01,
            "b: got {}, want ~0.069",
            lab[2]
        );
    }

    /// Issue 132 acceptance: OkLab mix is rectangular — interpolating
    /// two OkLab-aligned sRGB endpoints lands at the OkLab midpoint
    /// (`L, a, b` linear).
    #[test]
    fn issue_132_oklab_midpoint_matches_reference() {
        use crate::wide_gamut::{linear_srgb_to_oklab, oklab_to_linear_srgb};
        let reg = bundled();

        let endpoint = |l: f32, a: f32, b: f32| -> Color {
            linear_srgb_to_color_rgb(oklab_to_linear_srgb([l, a, b]))
        };
        let a = endpoint(0.4, -0.05, 0.0);
        let b = endpoint(0.8, 0.05, 0.1);
        let out = mix_colors(&a, &b, InterpolationSpace::Oklab, 0.5, 1.0, &reg);
        let Color::Rgb(rgb) = out else {
            panic!("expected Color::Rgb, got {out:?}");
        };
        let lin = [
            super::srgb_to_linear(f32::from(rgb.r) / 255.0),
            super::srgb_to_linear(f32::from(rgb.g) / 255.0),
            super::srgb_to_linear(f32::from(rgb.b) / 255.0),
        ];
        let lab = linear_srgb_to_oklab(lin);
        assert!((lab[0] - 0.6).abs() < 0.01, "L: got {}, want 0.6", lab[0]);
        assert!((lab[1] - 0.0).abs() < 0.01, "a: got {}, want 0", lab[1]);
        assert!((lab[2] - 0.05).abs() < 0.01, "b: got {}, want 0.05", lab[2]);
    }

    /// Issue 132: `in display-p3` no longer falls back to `in srgb`.
    /// Mixing two sRGB-primary corners (pure red and pure blue) in
    /// linear Display-P3 produces a different result than the sRGB
    /// mix because the P3 primaries and gamma path don't match the
    /// sRGB ones bit-for-bit.
    ///
    /// We pick endpoints where the divergence is observable at the
    /// 8-bit byte level — sRGB pure red `#ff0000` and sRGB pure blue
    /// `#0000ff`, both of which sit just inside the sRGB gamut and
    /// well inside the P3 gamut. The P3-path midpoint encodes
    /// differently because the gamut-encoded P3 representation of
    /// `#ff0000` is not at the P3 (255, 0, 0) corner.
    #[test]
    fn issue_132_display_p3_midpoint_no_longer_falls_back() {
        let reg = bundled();
        let a = Color::Rgb(Rgb::new(255, 0, 0));
        let b = Color::Rgb(Rgb::new(0, 0, 255));
        let p3 = mix_colors(&a, &b, InterpolationSpace::DisplayP3, 0.5, 1.0, &reg);
        let srgb = mix_colors(&a, &b, InterpolationSpace::Srgb, 0.5, 1.0, &reg);
        assert_ne!(
            p3, srgb,
            "Phase 6 should diverge from the Phase 5 sRGB fallback: \
             p3={p3:?} srgb={srgb:?}",
        );
    }

    /// Issue 132: `in xyz-d65` (default for `in xyz`) mid-point round-
    /// trips through XYZ. Mixing pure black and pure white at 50/50
    /// in linear XYZ produces a linear-gray midpoint (luminance ≈ 0.5
    /// in linear sRGB), which re-encodes to `~188` in 8-bit sRGB —
    /// the same as the linear-sRGB working space, since XYZ D65 with
    /// the sRGB primaries is a linear rotation.
    #[test]
    fn issue_132_xyz_d65_midpoint() {
        let reg = bundled();
        let black = Color::Rgb(Rgb::new(0, 0, 0));
        let white = Color::Rgb(Rgb::new(255, 255, 255));

        let xyz = mix_colors(&black, &white, InterpolationSpace::XyzD65, 0.5, 1.0, &reg);
        let linear = mix_colors(
            &black,
            &white,
            InterpolationSpace::SrgbLinear,
            0.5,
            1.0,
            &reg,
        );
        // XYZ D65 and linear sRGB are related by a linear rotation,
        // so a 50/50 grayscale mix should land at the same point
        // (modulo `1` byte of 8-bit rounding).
        let Color::Rgb(x) = xyz else {
            panic!("expected Rgb")
        };
        let Color::Rgb(l) = linear else {
            panic!("expected Rgb")
        };
        let dr = i16::from(x.r) - i16::from(l.r);
        let dg = i16::from(x.g) - i16::from(l.g);
        let db = i16::from(x.b) - i16::from(l.b);
        assert!(
            dr.abs() <= 1 && dg.abs() <= 1 && db.abs() <= 1,
            "xyz-d65 vs srgb-linear midpoint diverged: xyz=({},{},{}) linear=({},{},{})",
            x.r,
            x.g,
            x.b,
            l.r,
            l.g,
            l.b
        );
        // And the midpoint must NOT match the gamma-sRGB mix — that
        // would be ~`128` instead of ~`188`.
        assert!(
            x.r > 150,
            "xyz-d65 midpoint should be linear-gray (~188), got {}",
            x.r
        );
    }

    /// Issue 132: `in xyz-d50` goes through the Bradford chromatic
    /// adaptation and back. Mixing pure black + pure white at 50/50
    /// still lands near the same linear-gray midpoint (the chromatic
    /// adaptation matrices are invertible).
    #[test]
    fn issue_132_xyz_d50_midpoint() {
        let reg = bundled();
        let black = Color::Rgb(Rgb::new(0, 0, 0));
        let white = Color::Rgb(Rgb::new(255, 255, 255));
        let d50 = mix_colors(&black, &white, InterpolationSpace::XyzD50, 0.5, 1.0, &reg);
        let d65 = mix_colors(&black, &white, InterpolationSpace::XyzD65, 0.5, 1.0, &reg);
        let Color::Rgb(d50_rgb) = d50 else {
            panic!("expected Rgb")
        };
        let Color::Rgb(d65_rgb) = d65 else {
            panic!("expected Rgb")
        };
        let dr = i16::from(d50_rgb.r) - i16::from(d65_rgb.r);
        let dg = i16::from(d50_rgb.g) - i16::from(d65_rgb.g);
        let db = i16::from(d50_rgb.b) - i16::from(d65_rgb.b);
        // Linear grayscale endpoints — D50 and D65 should agree to
        // within a couple of 8-bit byte values after the Bradford
        // round-trip.
        assert!(
            dr.abs() <= 2 && dg.abs() <= 2 && db.abs() <= 2,
            "xyz-d50 vs xyz-d65 midpoint diverged: d50=({},{},{}) d65=({},{},{})",
            d50_rgb.r,
            d50_rgb.g,
            d50_rgb.b,
            d65_rgb.r,
            d65_rgb.g,
            d65_rgb.b
        );
    }

    /// Issue 132: `xyz` is an alias for `xyz-d65` per CSS Color 4 §12.
    /// Both keywords round-trip through `from_keyword` to the same
    /// variant and produce identical output for the same args.
    #[test]
    fn issue_132_xyz_is_xyz_d65_alias() {
        assert_eq!(
            InterpolationSpace::from_keyword("xyz"),
            Some(InterpolationSpace::XyzD65)
        );
        assert_eq!(
            InterpolationSpace::from_keyword("xyz-d65"),
            Some(InterpolationSpace::XyzD65)
        );
    }

    // -- Issue 133 ---------------------------------------------------

    /// Issue 133 — `mix_hue` honours the four CSS Color 4 §12.4 / CSS
    /// Color 5 §17 policies. Endpoints at hue `10°` and `350°` make
    /// the four arcs unambiguous:
    ///
    /// * `Shorter` — wraps via `0°` (the short way), so the `t=0.5`
    ///   midpoint is `0°`.
    /// * `Longer` — goes the long way around via `180°`, so the
    ///   midpoint is `180°`.
    /// * `Increasing` — always increases the hue; from `10°` to `350°`
    ///   is a `+340°` arc, midpoint `180°`.
    /// * `Decreasing` — always decreases; from `10°` to `350°` requires
    ///   bumping `a` to `370°`, midpoint `0°`.
    #[test]
    fn issue_133_mix_hue_all_four_policies() {
        let cases = [
            (HueInterpolationMethod::Shorter, 0.0_f32),
            (HueInterpolationMethod::Longer, 180.0_f32),
            (HueInterpolationMethod::Increasing, 180.0_f32),
            (HueInterpolationMethod::Decreasing, 0.0_f32),
        ];
        for (method, expected) in cases {
            let got = mix_hue(10.0, 350.0, 0.5, method);
            // `mix_hue` returns degrees in `[0, 360)`; treat `360`
            // and `0` as the same point.
            let normalised = if (got - 360.0).abs() < 1e-3 { 0.0 } else { got };
            assert!(
                (normalised - expected).abs() < 1e-3,
                "method={method:?}: got {got}, want {expected}"
            );
        }
    }

    /// Issue 133 acceptance: `color-mix(in oklch longer hue,
    /// oklch(0.5 0.2 10), oklch(0.5 0.2 350))` traverses through hue
    /// 180° (the long way) rather than 0° (the short way).
    ///
    /// We can't inspect the polar coordinates directly off `Color::Rgb`
    /// — the engine round-trips through OkLab → linear sRGB → 8-bit
    /// sRGB — so we compare the midpoint output against the `Shorter`
    /// policy on the same args. The two byte triples must differ
    /// because the two policies pick opposite arcs.
    ///
    /// `(L=0.5, C=0.2)` at hues 10° / 180° / 350° is well outside the
    /// sRGB gamut for some hues; we keep chroma low enough that both
    /// endpoints survive the round-trip, and assert only that the two
    /// policies produce *different* byte triples.
    #[test]
    fn issue_133_oklch_longer_hue_takes_opposite_arc_from_shorter() {
        use crate::wide_gamut::{oklab_to_linear_srgb, oklch_to_oklab};
        let reg = bundled();

        let endpoint = |h_deg: f32| -> Color {
            let lch = [0.6, 0.08, h_deg.to_radians()];
            let lin = oklab_to_linear_srgb(oklch_to_oklab(lch));
            linear_srgb_to_color_rgb(lin)
        };
        let a = endpoint(10.0);
        let b = endpoint(350.0);

        let shorter = mix_colors(
            &a,
            &b,
            InterpolationSpace::Oklch(HueInterpolationMethod::Shorter),
            0.5,
            1.0,
            &reg,
        );
        let longer = mix_colors(
            &a,
            &b,
            InterpolationSpace::Oklch(HueInterpolationMethod::Longer),
            0.5,
            1.0,
            &reg,
        );
        assert_ne!(
            shorter, longer,
            "longer-hue midpoint must differ from shorter-hue: \
             shorter={shorter:?}, longer={longer:?}"
        );
    }

    /// Issue 133 — `compute_color_mix_weight` returns
    /// `(ratio_a, alpha_scale)` for the CSS Color 5 §17 cases. The
    /// `(30%, 30%)` case is the spec's headline alpha-multiplication
    /// example: `ratio_a = 0.5`, `alpha_scale = 0.6`.
    #[test]
    fn issue_133_compute_color_mix_weight_alpha_multiplication() {
        let (r, a) = compute_color_mix_weight(Some(30.0), Some(30.0));
        assert!(
            (r - 0.5).abs() < 1e-6,
            "ratio_a: got {r}, want 0.5 (alpha-mult sub-100% case)"
        );
        assert!(
            (a - 0.6).abs() < 1e-6,
            "alpha_scale: got {a}, want 0.6 (sub-100% sum -> alpha-multiplied)"
        );

        // 100% sum is the common case: alpha_scale = 1.0.
        let (r, a) = compute_color_mix_weight(Some(20.0), Some(80.0));
        assert!((r - 0.2).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);

        // Super-100% sum clamps alpha_scale to 1.0 and normalises the
        // ratio against the declared sum.
        let (r, a) = compute_color_mix_weight(Some(60.0), Some(60.0));
        assert!((r - 0.5).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    /// Issue 133 — bare `oklch` round-trips through `from_keyword`/
    /// `as_keyword` to the default `Shorter` policy; the three
    /// explicit `<policy> hue` forms each decode to their typed
    /// variant and re-encode to the canonical multi-word string.
    /// Hue policy on a non-polar space (`srgb`) is silently dropped
    /// per CSS Color 4 §13 — the parser surface emits the bare space
    /// keyword and `from_keyword` succeeds.
    #[test]
    fn issue_133_oklch_hue_policy_roundtrips() {
        // Bare `oklch` → default Shorter, round-trips to `"oklch"`.
        let parsed = InterpolationSpace::from_keyword("oklch").unwrap();
        assert_eq!(
            parsed,
            InterpolationSpace::Oklch(HueInterpolationMethod::Shorter)
        );
        assert_eq!(parsed.as_keyword(), "oklch");

        // Each explicit policy decodes and re-encodes verbatim.
        for (input, method) in [
            ("oklch shorter hue", HueInterpolationMethod::Shorter),
            ("oklch longer hue", HueInterpolationMethod::Longer),
            ("oklch increasing hue", HueInterpolationMethod::Increasing),
            ("oklch decreasing hue", HueInterpolationMethod::Decreasing),
        ] {
            let p = InterpolationSpace::from_keyword(input).unwrap();
            assert_eq!(p, InterpolationSpace::Oklch(method), "decode {input}");
            // Shorter re-encodes to bare `"oklch"`; the others
            // canonicalise to the multi-word form.
            let expected_kw = match method {
                HueInterpolationMethod::Shorter => "oklch",
                HueInterpolationMethod::Longer => "oklch longer hue",
                HueInterpolationMethod::Increasing => "oklch increasing hue",
                HueInterpolationMethod::Decreasing => "oklch decreasing hue",
            };
            assert_eq!(p.as_keyword(), expected_kw, "encode {input}");
        }

        // Bare `srgb` is unaffected (no policy applies).
        assert_eq!(
            InterpolationSpace::from_keyword("srgb"),
            Some(InterpolationSpace::Srgb)
        );
    }

    /// Issue 133 — `increasing` and `decreasing` policies pick
    /// monotone arcs that should produce mirror-image midpoints from a
    /// pair of `(10°, 350°)` endpoints (the short arc is via `0°`, the
    /// long arc is via `180°`). The two policies must produce
    /// different byte triples because they rotate in opposite
    /// directions.
    #[test]
    fn issue_133_oklch_increasing_vs_decreasing_diverge() {
        use crate::wide_gamut::{oklab_to_linear_srgb, oklch_to_oklab};
        let reg = bundled();
        let endpoint = |h_deg: f32| -> Color {
            let lch = [0.6, 0.08, h_deg.to_radians()];
            let lin = oklab_to_linear_srgb(oklch_to_oklab(lch));
            linear_srgb_to_color_rgb(lin)
        };
        let a = endpoint(10.0);
        let b = endpoint(350.0);
        let inc = mix_colors(
            &a,
            &b,
            InterpolationSpace::Oklch(HueInterpolationMethod::Increasing),
            0.5,
            1.0,
            &reg,
        );
        let dec = mix_colors(
            &a,
            &b,
            InterpolationSpace::Oklch(HueInterpolationMethod::Decreasing),
            0.5,
            1.0,
            &reg,
        );
        assert_ne!(
            inc, dec,
            "increasing vs decreasing must diverge for (10°, 350°) endpoints: \
             inc={inc:?}, dec={dec:?}"
        );
    }

    // -- Issue 427 ---------------------------------------------------

    /// Issue 427 (a) — `color-mix(in srgb, rgb(255 0 0 / .5),
    /// rgb(0 0 255 / .5))` carries the endpoint alpha through the mix
    /// with premultiplied interpolation. Equal alphas: the alphas
    /// cancel in the un-premultiply, so the components match the
    /// straight lerp and the result alpha is the endpoints' alpha —
    /// the CSS Color 4 reference is `rgb(127.5 0 127.5 / 0.5)`, i.e.
    /// bytes `(128, 0, 128, 128)`. Pre-427 the engine returned the
    /// fully-opaque `(128, 0, 128, 255)`.
    #[test]
    fn issue_427_srgb_mix_carries_alpha_premultiplied() {
        let reg = bundled();
        let a = Color::Rgb(Rgb::new_rgba(255, 0, 0, 128));
        let b = Color::Rgb(Rgb::new_rgba(0, 0, 255, 128));
        let out = mix_colors(&a, &b, InterpolationSpace::Srgb, 0.5, 1.0, &reg);
        assert_eq!(out, Color::Rgb(Rgb::new_rgba(128, 0, 128, 128)));
    }

    /// Issue 427 (a) — asymmetric alphas pin the *premultiplied* lerp:
    /// a fully-transparent endpoint contributes NO colour, so a 50/50
    /// mix of opaque red and transparent blue keeps red's components
    /// and halves the alpha — `rgb(255 0 0 / 0.5)`. A straight
    /// non-premultiplied lerp would (wrongly) land at `(128, 0, 128)`.
    #[test]
    fn issue_427_transparent_endpoint_contributes_no_colour() {
        let reg = bundled();
        let opaque_red = Color::Rgb(Rgb::new(255, 0, 0));
        let transparent_blue = Color::Rgb(Rgb::new_rgba(0, 0, 255, 0));
        let out = mix_colors(
            &opaque_red,
            &transparent_blue,
            InterpolationSpace::Srgb,
            0.5,
            1.0,
            &reg,
        );
        assert_eq!(out, Color::Rgb(Rgb::new_rgba(255, 0, 0, 128)));
    }

    /// Issue 427 (b) — `color-mix(in srgb, red 30%, blue 30%)`:
    /// percentages summing to 60% normalise the component ratio to
    /// 0.5 and scale the result alpha by `0.6` per CSS Color 5 §17
    /// alpha-multiplication — `rgb(127.5 0 127.5 / 0.6)`, bytes
    /// `(128, 0, 128, 153)`.
    #[test]
    fn issue_427_alpha_scale_applies_to_result_alpha() {
        let reg = bundled();
        let red = Color::Rgb(Rgb::new(255, 0, 0));
        let blue = Color::Rgb(Rgb::new(0, 0, 255));
        let (ratio_a, alpha_scale) = compute_color_mix_weight(Some(30.0), Some(30.0));
        let out = mix_colors(
            &red,
            &blue,
            InterpolationSpace::Srgb,
            ratio_a,
            alpha_scale,
            &reg,
        );
        assert_eq!(out, Color::Rgb(Rgb::new_rgba(128, 0, 128, 153)));
    }

    /// Issue 427 (c) — powerless hue per CSS Color 4 §12.2:
    /// `color-mix(in oklch, white, blue)` must hold blue's hue at every
    /// weight (white is achromatic — its OkLCH hue is atan2 noise and
    /// must be treated as missing). Pinned at t = 0.25 / 0.5 / 0.75
    /// against a reference that lerps `L`/`C` and carries blue's hue
    /// through the same shorter-hue/encode path the mixer uses, so
    /// gamut clamping cancels out and the comparison is byte-exact.
    #[test]
    fn issue_427_oklch_powerless_hue_carries_chromatic_endpoint() {
        use crate::wide_gamut::{linear_srgb_to_oklab, oklab_to_linear_srgb};
        let reg = bundled();
        let white = Color::Rgb(Rgb::new(255, 255, 255));
        let blue = Color::Rgb(Rgb::new(0, 0, 255));
        let lch_w = oklab_to_oklch(linear_srgb_to_oklab([1.0, 1.0, 1.0]));
        let lch_b = oklab_to_oklch(linear_srgb_to_oklab([0.0, 0.0, 1.0]));
        assert!(
            lch_w[1] < OKLCH_POWERLESS_CHROMA_EPS,
            "white must classify as achromatic: chroma {}",
            lch_w[1]
        );
        assert!(
            lch_b[1] > OKLCH_POWERLESS_CHROMA_EPS,
            "blue must classify as chromatic: chroma {}",
            lch_b[1]
        );
        for ratio_white in [0.25_f32, 0.5, 0.75] {
            let ratio_blue = 1.0 - ratio_white;
            let out = mix_colors(
                &white,
                &blue,
                InterpolationSpace::Oklch(HueInterpolationMethod::Shorter),
                ratio_white,
                1.0,
                &reg,
            );
            let expected = linear_srgb_to_color_rgb(oklab_to_linear_srgb(oklch_to_oklab([
                lch_w[0] * ratio_white + lch_b[0] * ratio_blue,
                lch_w[1] * ratio_white + lch_b[1] * ratio_blue,
                interp_hue_shorter(lch_b[2], lch_b[2], ratio_white, ratio_blue),
            ])));
            assert_eq!(
                out, expected,
                "t={ratio_white}: white's noise hue must not bend the ramp off \
                 blue's hue line"
            );
        }
    }

    /// Issue 427 (c) — the powerless-hue rule applies to the explicit
    /// `mix_hue` policies too (the substitution happens before the
    /// policy dispatch), and both endpoints achromatic stays
    /// achromatic: `color-mix(in oklch, white, black)` lands on a
    /// neutral grey (r == g == b within encode rounding).
    #[test]
    fn issue_427_oklch_both_achromatic_stays_achromatic() {
        let reg = bundled();
        let white = Color::Rgb(Rgb::new(255, 255, 255));
        let black = Color::Rgb(Rgb::new(0, 0, 0));
        let out = mix_colors(
            &white,
            &black,
            InterpolationSpace::Oklch(HueInterpolationMethod::Shorter),
            0.5,
            1.0,
            &reg,
        );
        let Color::Rgb(rgb) = out else {
            panic!("expected Rgb, got {out:?}");
        };
        assert!(
            i16::from(rgb.r).abs_diff(i16::from(rgb.g)) <= 1
                && i16::from(rgb.g).abs_diff(i16::from(rgb.b)) <= 1,
            "white/black oklch midpoint must be neutral grey, got \
             ({}, {}, {})",
            rgb.r,
            rgb.g,
            rgb.b
        );
    }

    /// Issue 427 (d) — `longer hue` with equal endpoint hues: CSS
    /// Color 4 §12.4 puts `θ₂ − θ₁ == 0` in the `θ₂ += 360°` branch,
    /// so the degenerate case sweeps the full circle in the positive
    /// direction. At `t = 0.25` the result is `h + 90°`.
    #[test]
    fn issue_427_mix_hue_longer_equal_hues_rotates_positive() {
        let got = mix_hue(50.0, 50.0, 0.25, HueInterpolationMethod::Longer);
        assert!(
            (got - 140.0).abs() < 1e-3,
            "longer/diff==0 must take the θ₂+360 branch: got {got}, want 140"
        );
        // And the t=0.5 antipode for completeness.
        let mid = mix_hue(50.0, 50.0, 0.5, HueInterpolationMethod::Longer);
        assert!((mid - 230.0).abs() < 1e-3, "got {mid}, want 230");
    }

    /// Issue 427 (e) — opaque endpoints: alpha-1.0 premultiplication
    /// is the exact `f32` identity, so every working space returns a
    /// fully-opaque result and the sRGB bytes match the pre-427
    /// straight lerp (`#ff0000` + `#0000ff` at 50/50 → `(128, 0,
    /// 128)`).
    #[test]
    fn issue_427_opaque_mix_stays_opaque_and_byte_identical() {
        let reg = bundled();
        let red = Color::Rgb(Rgb::new(255, 0, 0));
        let blue = Color::Rgb(Rgb::new(0, 0, 255));
        for space in [
            InterpolationSpace::Srgb,
            InterpolationSpace::SrgbLinear,
            InterpolationSpace::DisplayP3,
            InterpolationSpace::Oklab,
            InterpolationSpace::Oklch(HueInterpolationMethod::Shorter),
            InterpolationSpace::XyzD65,
            InterpolationSpace::XyzD50,
        ] {
            let out = mix_colors(&red, &blue, space, 0.5, 1.0, &reg);
            let Color::Rgb(rgb) = out else {
                panic!("{space:?}: expected Rgb, got {out:?}");
            };
            assert_eq!(rgb.a, 255, "{space:?}: opaque mix must stay opaque");
        }
        let out = mix_colors(&red, &blue, InterpolationSpace::Srgb, 0.5, 1.0, &reg);
        assert_eq!(out, Color::Rgb(Rgb::new(128, 0, 128)));
    }
}
