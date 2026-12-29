//! Issue 73 — central colour-space conversion utility.
//!
//! This module turns the per-colour values produced by the cascade
//! ([`Color::Rgb`], [`Color::Cmyk`], [`Color::Named`]) into a single
//! target colour space at emit time. Phase 4 ships the **RGB target**
//! path (so the PDF emit pass keeps writing `rg` / `RG` operators) and
//! the **CMYK target** path is ready for Issue 74 to consume.
//!
//! ## Why a separate module
//!
//! Issue 70 took a pragmatic shortcut: CMYK values were collapsed to
//! sRGB at the cascade boundary via [`Color::to_rgb_fallback`], using
//! the naïve `r = (1-c)·(1-k)` formula. That is *not* colorimetrically
//! correct — the same `cmyk(0.2, 0.6, 0.4, 0.1)` author rule lands on a
//! visibly different RGB depending on the output profile (FOGRA39 vs
//! SWOP v2 differ by ~5 ΔE on mid-tones).
//!
//! Issue 73 introduces this module so that:
//!
//! 1. Conversion runs **once per colour**, at a single seam (the
//!    cascade → fragment boundary today; the PDF emit pass for Issue 74
//!    when it lands the `DeviceCMYK` operator path).
//! 2. The transform is profile-aware — `cmyk(...)` (Managed) is converted
//!    via the configured CMYK output profile; `device-cmyk(...)` bypasses
//!    ICC entirely and emits as-is.
//! 3. `color(--name <components>)` (Issue 72) is resolved against the
//!    document's `IccProfileRegistry`, walking the named profile's
//!    transform to the target.
//!
//! ## Determinism
//!
//! The underlying [`IccTransform::convert`] is pure-Rust `f32`
//! arithmetic with no platform intrinsics and no `fma`; identical
//! inputs ⇒ identical outputs on every Tier-1 target. The native + WASM
//! parity contract (Issue 31, `tests/wasm_parity.rs`) holds.
//!
//! ## Precision policy
//!
//! Per the issue brief: components are clamped to `[0, 1]` and the
//! final `Color::Rgb` byte tuple is rounded to nearest (banker-free,
//! `f32::round`). The CMYK target preserves 3 decimal places (`0.001`
//! step) — the same precision the parser stores on input, so a CMYK →
//! CMYK round-trip through the same profile is bit-exact.
//!
//! ## Scope
//!
//! Out of scope for Issue 73 (deferred):
//!
//! * Spot colour conversion to RGB / CMYK — Issue 76.
//! * Lab / xyY / OKLab colour spaces — Phase 6.
//! * Multi-component (>4) colour spaces — Phase 6.
//! * Per-component rounding policy beyond 0.001 precision.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::icc::{IccProfile, IccTransform, ProfileSpace, RenderingIntent};
use crate::naive::{naive_cmyk_to_rgb, round_milli, unit_to_byte};
use crate::{CmykMode, Color, Rgb};

/// Target colour space for [`convert_color`].
///
/// Phase 4 ships the `Rgb` target (the PDF emit pass writes `rg` / `RG`);
/// `Cmyk` is the forward-looking target Issue 74 will exercise when the
/// `DeviceCMYK` content-stream operators land. `Spot` is a placeholder
/// for Phase 4 Issue 76; today it round-trips to `Rgb` and is documented
/// as a deviation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpaceKind {
    /// sRGB target. The default for the Phase 1+ PDF emit pass.
    Rgb,
    /// Managed CMYK target via the document's preferred output profile.
    Cmyk,
    /// Spot colour target. Today a no-op forward to RGB — Issue 76.
    Spot,
}

/// A `(src_profile_id, dst_profile_id, intent)` cache key for transforms.
///
/// The "id" is a stable string handle — for bundled profiles it is one of
/// the literals `"srgb"`, `"fogra39"`, `"swop_v2"`; for user-registered
/// `@color-profile` entries it is the bare profile name (the same string
/// used in `color(--name ...)` references). Using a string rather than a
/// pointer keeps the cache hashable + serialisable for future work and
/// avoids tying lifetimes to the registry's `BTreeMap` slot addresses.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TransformKey {
    src: String,
    dst: String,
    intent: u8,
}

impl TransformKey {
    fn new(src: &str, dst: &str, intent: RenderingIntent) -> Self {
        Self {
            src: src.to_owned(),
            dst: dst.to_owned(),
            intent: intent as u8,
        }
    }
}

/// Document-scoped registry of every ICC profile available for colour
/// conversion.
///
/// The registry bundles three always-available profiles (sRGB, FOGRA39,
/// SWOP v2 substitute) plus any user-registered `@color-profile` rules
/// (Issue 72). A [`Mutex<BTreeMap>`] caches built [`IccTransform`]s so
/// repeated `convert_color` calls inside the page-assembler don't pay
/// the (trivial-but-non-zero) construction cost on every glyph.
///
/// The struct is **not** `Clone` — it's built once at the top of
/// `pipeline::render` and threaded by reference through the rest of the
/// pipeline. The cache stays warm for the duration of one render.
#[derive(Debug)]
pub struct IccProfileRegistry {
    /// User-registered profiles from `@color-profile` rules. Keyed on the
    /// bare profile name (no leading `--`).
    profiles: BTreeMap<String, IccProfile>,
    /// Bundled sRGB IEC 61966-2.1 — the working RGB profile.
    srgb: IccProfile,
    /// Bundled Coated FOGRA39 — European print CMYK reference.
    fogra39: IccProfile,
    /// Bundled CGATS001 (SWOP v2 substitute) — US print CMYK reference.
    swop_v2: IccProfile,
    /// Which bundled CMYK profile is the document's preferred output.
    /// Defaults to FOGRA39; Issue 74 will plumb this through
    /// `RenderOptions::output_intent` so authors can pin SWOP v2.
    default_cmyk: BundledCmyk,
    /// Cached transforms — built lazily on first use, reused across the
    /// rest of the render. Behind a lock because `convert_color` takes the
    /// registry by shared reference, and a deeply nested document is painted
    /// on a thread of its own.
    transform_cache: Mutex<BTreeMap<TransformKey, IccTransform>>,
}

/// Which bundled CMYK profile is the document's preferred output.
///
/// Internal-only — exposed via [`IccProfileRegistry::set_default_cmyk`]
/// once Issue 74 lands the `RenderOptions` plumbing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundledCmyk {
    /// Coated FOGRA39 (the Phase 1 FU4 / Phase 4 default).
    Fogra39,
    /// US Web Coated SWOP v2 substitute (CGATS001).
    SwopV2,
}

impl Default for IccProfileRegistry {
    fn default() -> Self {
        Self::new(BTreeMap::new())
    }
}

impl IccProfileRegistry {
    /// Build the registry from an `@color-profile` rule map.
    ///
    /// `profiles` is the engine `color_bridge::build_color_profile_registry`
    /// output; the bundled sRGB / FOGRA39 / SWOP v2 profiles are loaded
    /// in addition. The cache starts empty — transforms are built on
    /// first use of each `(src, dst, intent)` triple.
    #[must_use]
    pub fn new(profiles: BTreeMap<String, IccProfile>) -> Self {
        Self {
            profiles,
            srgb: IccProfile::srgb(),
            fogra39: IccProfile::fogra39(),
            swop_v2: IccProfile::swop_v2(),
            default_cmyk: BundledCmyk::Fogra39,
            transform_cache: Mutex::new(BTreeMap::new()),
        }
    }

    /// Override the document's preferred output CMYK profile.
    ///
    /// Issue 74 will call this when the caller supplies a non-default
    /// output intent. Phase 4 keeps FOGRA39 as the default (European
    /// print is the spec's primary target — `SPECIFICATION.md` §4.4).
    pub fn set_default_cmyk(&mut self, choice: BundledCmyk) {
        self.default_cmyk = choice;
    }

    /// Shared reference to the bundled sRGB profile.
    #[must_use]
    pub fn srgb(&self) -> &IccProfile {
        &self.srgb
    }

    /// Shared reference to the bundled FOGRA39 profile.
    #[must_use]
    pub fn fogra39(&self) -> &IccProfile {
        &self.fogra39
    }

    /// Shared reference to the bundled SWOP v2 substitute profile.
    #[must_use]
    pub fn swop_v2(&self) -> &IccProfile {
        &self.swop_v2
    }

    /// The document's preferred output CMYK profile, resolved to the
    /// actual bundled [`IccProfile`].
    #[must_use]
    pub fn default_cmyk_profile(&self) -> &IccProfile {
        match self.default_cmyk {
            BundledCmyk::Fogra39 => &self.fogra39,
            BundledCmyk::SwopV2 => &self.swop_v2,
        }
    }

    /// Stable id for the document's preferred CMYK profile (for cache
    /// keying).
    fn default_cmyk_id(&self) -> &'static str {
        match self.default_cmyk {
            BundledCmyk::Fogra39 => "fogra39",
            BundledCmyk::SwopV2 => "swop_v2",
        }
    }

    /// Look up an `@color-profile`–registered profile by name.
    ///
    /// Returns `None` if the registry has no entry for `name`; callers
    /// (`convert_color` for the [`Color::Named`] branch) then fall back
    /// to the declared `/ <fallback>` clause.
    #[must_use]
    pub fn get_named(&self, name: &str) -> Option<&IccProfile> {
        self.profiles.get(name)
    }

    /// Issue 96 — borrow the underlying `@color-profile` map so callers
    /// outside this module (the cascade pass, the PDF emit pass) can
    /// invoke [`crate::Color::resolve_named_against`]
    /// without copying the map. The returned reference is bound to
    /// `self`'s lifetime; the map is keyed on the bare profile name
    /// (sans the `--` prefix), same as [`Self::get_named`].
    #[must_use]
    pub fn profiles_view(&self) -> &BTreeMap<String, IccProfile> {
        &self.profiles
    }

    /// Lazily build (or return cached) [`IccTransform`] from `src_id`
    /// (named in [`Self::profile_by_id`]) to `dst_id`, with the given
    /// rendering intent.
    fn transform(&self, src_id: &str, dst_id: &str, intent: RenderingIntent) -> IccTransform {
        let key = TransformKey::new(src_id, dst_id, intent);
        let cached = self.cached_transforms().get(&key).copied();
        if let Some(transform) = cached {
            return transform;
        }
        // Cache miss: build the transform with the lock released.
        let src = self.profile_by_id(src_id);
        let dst = self.profile_by_id(dst_id);
        let transform = IccTransform::new(src, dst, intent);
        self.cached_transforms().insert(key, transform);
        transform
    }

    /// The cache under its lock. Every entry is complete once inserted, so
    /// a panic elsewhere while the lock was held leaves nothing half-done.
    fn cached_transforms(&self) -> MutexGuard<'_, BTreeMap<TransformKey, IccTransform>> {
        self.transform_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Resolve a profile id to the underlying [`IccProfile`]. The id
    /// space is: `"srgb"` / `"fogra39"` / `"swop_v2"` for bundled
    /// profiles, otherwise an `@color-profile` name.
    ///
    /// Panics if the id is unknown — the only callers are inside this
    /// module and construct ids exclusively from [`Self::ids_for_color`]
    /// / [`Self::default_cmyk_id`] / `"srgb"`, so the panic is
    /// unreachable in well-formed code.
    fn profile_by_id(&self, id: &str) -> &IccProfile {
        match id {
            "srgb" => &self.srgb,
            "fogra39" => &self.fogra39,
            "swop_v2" => &self.swop_v2,
            other => self.profiles.get(other).expect(
                "convert_color: unknown profile id; caller built the id outside the module",
            ),
        }
    }
}

/// Convert a single declared [`Color`] into the target colour space.
///
/// Dispatch table:
///
/// | source                              | target                | path                                                                |
/// |-------------------------------------|-----------------------|---------------------------------------------------------------------|
/// | [`Color::Rgb`]                       | [`ColorSpaceKind::Rgb`]  | identity                                                            |
/// | [`Color::Rgb`]                       | [`ColorSpaceKind::Cmyk`] | sRGB → default CMYK via [`IccTransform::convert`]                   |
/// | [`Color::Cmyk`] (`Managed`)          | [`ColorSpaceKind::Rgb`]  | default CMYK → sRGB via [`IccTransform::convert`]                   |
/// | [`Color::Cmyk`] (`Managed`)          | [`ColorSpaceKind::Cmyk`] | identity (assumes same output profile; deviation 73.A)             |
/// | [`Color::Cmyk`] (`Device`)           | any                   | bypass ICC; for RGB target use naïve `(1-c)(1-k)`                   |
/// | [`Color::Named`] (profile present)   | matches profile space | identity-cast over the named components                            |
/// | [`Color::Named`] (profile present)   | other                 | named profile → target via [`IccTransform::convert`]                |
/// | [`Color::Named`] (profile missing)   | any                   | recurse on the declared fallback                                    |
/// | any                                 | [`ColorSpaceKind::Spot`] | forward to `Rgb` for v1 — deviation 73.B (Issue 76 will widen)      |
///
/// The output is always a fully-resolved [`Color`] — `Color::Rgb` for
/// `Rgb` target, `Color::Cmyk { mode: Managed | Device, … }` for `Cmyk`
/// target.
///
/// ## Determinism
///
/// `convert_color` is referentially transparent for a given registry +
/// input pair; calling it twice on the same input from two threads /
/// platforms produces bit-identical output (subject to the module-level
/// caveats on `f32`).
#[must_use]
pub fn convert_color(
    color: &Color,
    target: ColorSpaceKind,
    registry: &IccProfileRegistry,
) -> Color {
    // Phase 4 deviation 73.B — Spot target collapses to RGB. Issue 76
    // will add a dedicated path. We log nothing here; the caller (Issue
    // 76's spot emitter) is the right place for a single eprintln.
    let target = match target {
        ColorSpaceKind::Spot => ColorSpaceKind::Rgb,
        other => other,
    };

    match color {
        Color::Rgb(rgb) => convert_from_rgb(*rgb, target, registry),
        Color::Cmyk { c, m, y, k, mode } => {
            convert_from_cmyk(*c, *m, *y, *k, *mode, target, registry)
        }
        Color::Named {
            name,
            components,
            fallback,
        } => convert_from_named(name, components, fallback, target, registry),
        // Issue 76 — `spot-color(--name [, tint])`. The conversion table
        // collapses to the fallback (preview) colour for `Rgb` and
        // `Cmyk` targets; the spot identity is preserved by the cascade
        // and consumed by the PDF emit path via the side-channel on the
        // page (which sees `Color::Spot` directly off the computed
        // style). Recursing on `fallback` keeps the conversion total —
        // a spot whose fallback is itself a `Named` chains back through
        // the named-profile arm.
        Color::Spot { fallback, .. } => convert_color(fallback, target, registry),
        // Issue 99 — `currentColor` is a parse-time sentinel; reaching
        // it in `convert_color` means the cascade leaked an unresolved
        // sentinel through to the emit pass. Fall through to sRGB black
        // (the CSS-defined initial value of `color`) so we stay total.
        Color::CurrentColor => convert_color(&Color::Rgb(Rgb::new(0, 0, 0)), target, registry),
        // Issue 99 — `color-mix(...)` should have been resolved at
        // cascade-apply time via `crate::mix::mix_colors`. The
        // defensive fall-through evaluates the mix here (with the
        // current registry) and recurses on the result so the
        // conversion stays total.
        Color::Mix {
            space,
            a,
            b,
            ratio_a,
            alpha_scale,
        } => {
            let resolved_space = crate::mix::InterpolationSpace::from_keyword(space)
                .unwrap_or(crate::mix::InterpolationSpace::Srgb);
            let mixed =
                crate::mix::mix_colors(a, b, resolved_space, *ratio_a, *alpha_scale, registry);
            convert_color(&mixed, target, registry)
        }
    }
}

/// `Color::Rgb` → target.
fn convert_from_rgb(rgb: Rgb, target: ColorSpaceKind, registry: &IccProfileRegistry) -> Color {
    match target {
        ColorSpaceKind::Rgb => Color::Rgb(rgb),
        ColorSpaceKind::Cmyk => {
            let xform = registry.transform(
                "srgb",
                registry.default_cmyk_id(),
                RenderingIntent::RelativeColorimetric,
            );
            let cmyk = xform.convert(&[
                f32::from(rgb.r) / 255.0,
                f32::from(rgb.g) / 255.0,
                f32::from(rgb.b) / 255.0,
            ]);
            // The transform always returns 4 components for the CMYK
            // destination; `n_components() == 4` is enforced by
            // `IccTransform::convert`.
            Color::Cmyk {
                c: round_milli(cmyk[0]),
                m: round_milli(cmyk[1]),
                y: round_milli(cmyk[2]),
                k: round_milli(cmyk[3]),
                mode: CmykMode::Managed,
            }
        }
        ColorSpaceKind::Spot => unreachable!("normalised above"),
    }
}

/// `Color::Cmyk` → target.
fn convert_from_cmyk(
    c: f32,
    m: f32,
    y: f32,
    k: f32,
    mode: CmykMode,
    target: ColorSpaceKind,
    registry: &IccProfileRegistry,
) -> Color {
    let (c, m, y, k) = (
        c.clamp(0.0, 1.0),
        m.clamp(0.0, 1.0),
        y.clamp(0.0, 1.0),
        k.clamp(0.0, 1.0),
    );
    match (target, mode) {
        // Identity — preserve CMYK components on the same managed
        // profile (acceptance #3: cmyk(0.5, 0.5, 0.5, 0.5) → CMYK
        // preserves verbatim). Device CMYK passes through with its
        // intent unchanged.
        (ColorSpaceKind::Cmyk, _) => Color::Cmyk {
            c: round_milli(c),
            m: round_milli(m),
            y: round_milli(y),
            k: round_milli(k),
            mode,
        },
        // Managed CMYK → sRGB via the configured CMYK profile.
        (ColorSpaceKind::Rgb, CmykMode::Managed) => {
            let xform = registry.transform(
                registry.default_cmyk_id(),
                "srgb",
                RenderingIntent::RelativeColorimetric,
            );
            let rgb = xform.convert(&[c, m, y, k]);
            Color::Rgb(Rgb::new(
                unit_to_byte(rgb[0]),
                unit_to_byte(rgb[1]),
                unit_to_byte(rgb[2]),
            ))
        }
        // Device CMYK bypasses ICC entirely — naïve `1-c*1-k` inversion
        // for the RGB preview. Authors who wrote `device-cmyk(...)`
        // opted out of profile-managed conversion; we honour that.
        (ColorSpaceKind::Rgb, CmykMode::Device) => {
            let (r, g, b) = naive_cmyk_to_rgb(c, m, y, k);
            Color::Rgb(Rgb::new(unit_to_byte(r), unit_to_byte(g), unit_to_byte(b)))
        }
        (ColorSpaceKind::Spot, _) => unreachable!("normalised above"),
    }
}

/// `Color::Named` → target.
fn convert_from_named(
    name: &str,
    components: &[f32],
    fallback: &Color,
    target: ColorSpaceKind,
    registry: &IccProfileRegistry,
) -> Color {
    let Some(profile) = registry.get_named(name) else {
        // Unknown profile — fall back to the declared fallback, which
        // may itself be a `Named` (the recursion is finite because the
        // parser only nests one level: the `/ <fallback>` clause cannot
        // contain another `color()` call per CSS Color 5 §6.2).
        return convert_color(fallback, target, registry);
    };
    let src_id = name; // bare profile name doubles as cache key
    match (profile.profile_space(), target) {
        // Same-space identity walk — pad / clamp components, return as
        // the matching Color variant. The same logic as
        // `Color::resolve_named_against` lives here so the conversion
        // utility is the single source of truth for named profile
        // semantics.
        (ProfileSpace::Rgb, ColorSpaceKind::Rgb) => {
            let mut q = [0.0_f32; 3];
            for (slot, val) in q.iter_mut().zip(components.iter()) {
                *slot = (*val).clamp(0.0, 1.0);
            }
            Color::Rgb(Rgb::new(
                unit_to_byte(q[0]),
                unit_to_byte(q[1]),
                unit_to_byte(q[2]),
            ))
        }
        (ProfileSpace::Cmyk, ColorSpaceKind::Cmyk) => {
            let mut q = [0.0_f32; 4];
            for (slot, val) in q.iter_mut().zip(components.iter()) {
                *slot = (*val).clamp(0.0, 1.0);
            }
            Color::Cmyk {
                c: round_milli(q[0]),
                m: round_milli(q[1]),
                y: round_milli(q[2]),
                k: round_milli(q[3]),
                mode: CmykMode::Managed,
            }
        }
        // Cross-space walk — build (or fetch cached) named-profile
        // transform, run, clamp, return.
        (ProfileSpace::Rgb, ColorSpaceKind::Cmyk) => {
            let xform = registry.transform(
                src_id,
                registry.default_cmyk_id(),
                RenderingIntent::RelativeColorimetric,
            );
            let mut q = [0.0_f32; 3];
            for (slot, val) in q.iter_mut().zip(components.iter()) {
                *slot = (*val).clamp(0.0, 1.0);
            }
            let cmyk = xform.convert(&q);
            Color::Cmyk {
                c: round_milli(cmyk[0]),
                m: round_milli(cmyk[1]),
                y: round_milli(cmyk[2]),
                k: round_milli(cmyk[3]),
                mode: CmykMode::Managed,
            }
        }
        (ProfileSpace::Cmyk, ColorSpaceKind::Rgb) => {
            let xform = registry.transform(src_id, "srgb", RenderingIntent::RelativeColorimetric);
            let mut q = [0.0_f32; 4];
            for (slot, val) in q.iter_mut().zip(components.iter()) {
                *slot = (*val).clamp(0.0, 1.0);
            }
            let rgb = xform.convert(&q);
            Color::Rgb(Rgb::new(
                unit_to_byte(rgb[0]),
                unit_to_byte(rgb[1]),
                unit_to_byte(rgb[2]),
            ))
        }
        // GRAY named profile — collapse to the grey-equivalent in the
        // target space. The PCS walk for v1 is just "replicate one
        // channel"; Issue 76 will widen.
        (ProfileSpace::Gray, _) => {
            let g = components.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
            match target {
                ColorSpaceKind::Rgb => {
                    let v = unit_to_byte(g);
                    Color::Rgb(Rgb::new(v, v, v))
                }
                ColorSpaceKind::Cmyk => Color::Cmyk {
                    c: 0.0,
                    m: 0.0,
                    y: 0.0,
                    k: round_milli(1.0 - g),
                    mode: CmykMode::Managed,
                },
                ColorSpaceKind::Spot => unreachable!("normalised above"),
            }
        }
        (_, ColorSpaceKind::Spot) => unreachable!("normalised above"),
    }
}

/// Convenience: collapse any [`Color`] to an [`Rgb`] via the registry.
///
/// This is the seam Phase 4 page-assembler / PDF-emit code uses while
/// the `Fragment::Glyph` / `BorderSide` / `BoxShadow` carriers still
/// hold `Rgb`. Issue 73.X follow-ups will widen those carriers and the
/// helper becomes a no-op for the [`Color::Rgb`] branch.
#[must_use]
pub fn collapse_to_rgb(color: &Color, registry: &IccProfileRegistry) -> Rgb {
    match convert_color(color, ColorSpaceKind::Rgb, registry) {
        Color::Rgb(rgb) => rgb,
        // `convert_color(... Rgb, ...)` always returns `Color::Rgb` (see
        // the dispatch table). The remaining arms are unreachable in
        // well-formed code; we surface them via a fallback to keep the
        // function total.
        Color::Cmyk {
            c,
            m,
            y,
            k,
            mode: _,
        } => {
            // Should not happen with the dispatch above, but be defensive.
            let (r, g, b) = naive_cmyk_to_rgb(c, m, y, k);
            Rgb::new(unit_to_byte(r), unit_to_byte(g), unit_to_byte(b))
        }
        Color::Named { fallback, .. } => collapse_to_rgb(&fallback, registry),
        // Issue 76 — `spot-color(...)` collapses to its declared
        // fallback for the cascade-visible RGB. The spot itself is
        // re-acquired by the PDF emit side-channel.
        Color::Spot { fallback, .. } => collapse_to_rgb(&fallback, registry),
        // Issue 99 — unreachable in well-formed code; convert_color
        // resolves the CurrentColor branch to sRGB black before returning.
        Color::CurrentColor => Rgb::new(0, 0, 0),
        // Issue 99 — `color-mix(...)` defensive collapse; recurse via
        // the mixer's output.
        Color::Mix { .. } => {
            // `convert_color` with the `Rgb` target always returns Rgb;
            // re-enter the safe path so the variant arm is reachable
            // only on the recursion result.
            match convert_color(color, ColorSpaceKind::Rgb, registry) {
                Color::Rgb(rgb) => rgb,
                _ => Rgb::new(0, 0, 0),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IccProfile;

    /// Build a minimal registry containing only the bundled profiles.
    fn bundled_registry() -> IccProfileRegistry {
        IccProfileRegistry::new(BTreeMap::new())
    }

    /// Acceptance #1 — pure-red sRGB → CMYK lands on `c=0, m≈1, y≈1, k=0`
    /// (±0.01). The naïve GCR formula in `IccTransform::convert` gives
    /// exact `(0, 1, 1, 0)` on the cube corners; the 0.01 tolerance is
    /// the FOGRA39 ↔ sRGB primary-shift budget from the issue brief.
    #[test]
    fn convert_rgb_red_to_cmyk_red() {
        let reg = bundled_registry();
        let cmyk = convert_color(&Color::Rgb(Rgb::new(255, 0, 0)), ColorSpaceKind::Cmyk, &reg);
        match cmyk {
            Color::Cmyk { c, m, y, k, mode } => {
                assert!(c.abs() < 0.01, "cyan: got {c}, want ~0");
                assert!((m - 1.0).abs() < 0.01, "magenta: got {m}, want ~1");
                assert!((y - 1.0).abs() < 0.01, "yellow: got {y}, want ~1");
                assert!(k.abs() < 0.01, "black: got {k}, want ~0");
                assert_eq!(mode, CmykMode::Managed);
            }
            other => panic!("expected Color::Cmyk, got {other:?}"),
        }
    }

    /// Acceptance #2 — `cmyk(0, 1, 1, 0)` Managed → RGB lands on
    /// near-red. The naïve transform's inverse formula gives exact
    /// `(255, 0, 0)` on the cube corners (no profile drift since the
    /// same algorithm runs both ways).
    #[test]
    fn convert_cmyk_red_to_rgb_red() {
        let reg = bundled_registry();
        let rgb = convert_color(
            &Color::Cmyk {
                c: 0.0,
                m: 1.0,
                y: 1.0,
                k: 0.0,
                mode: CmykMode::Managed,
            },
            ColorSpaceKind::Rgb,
            &reg,
        );
        match rgb {
            Color::Rgb(Rgb { r, g, b, .. }) => {
                // Within 5/255 = ~2% of pure red — Phase 4 naïve GCR
                // round-trips primaries with sub-byte drift.
                assert!(r > 250, "red: got {r}, want >250");
                assert!(g < 5, "green: got {g}, want <5");
                assert!(b < 5, "blue: got {b}, want <5");
            }
            other => panic!("expected Color::Rgb, got {other:?}"),
        }
    }

    /// Acceptance #3 — `cmyk(0.5, 0.5, 0.5, 0.5)` Managed → CMYK
    /// preserves the four components verbatim (no double-conversion
    /// drift). Documents the "identity walk on the same profile" branch
    /// in [`convert_from_cmyk`].
    #[test]
    fn cmyk_to_cmyk_preserves_components() {
        let reg = bundled_registry();
        let src = Color::Cmyk {
            c: 0.5,
            m: 0.5,
            y: 0.5,
            k: 0.5,
            mode: CmykMode::Managed,
        };
        let out = convert_color(&src, ColorSpaceKind::Cmyk, &reg);
        match out {
            Color::Cmyk { c, m, y, k, mode } => {
                assert!((c - 0.5).abs() < 1e-6);
                assert!((m - 0.5).abs() < 1e-6);
                assert!((y - 0.5).abs() < 1e-6);
                assert!((k - 0.5).abs() < 1e-6);
                assert_eq!(mode, CmykMode::Managed);
            }
            other => panic!("expected Color::Cmyk, got {other:?}"),
        }
    }

    /// Acceptance #4 — a registered `@color-profile --press` resolves
    /// via that profile's transform. Here `--press` is the bundled
    /// FOGRA39 (any CMYK profile would do for shape); the components
    /// `(0, 1, 1, 0)` round-trip to near-red RGB.
    #[test]
    fn named_profile_resolves_via_registry() {
        let mut profiles = BTreeMap::new();
        profiles.insert("press".to_string(), IccProfile::fogra39());
        let reg = IccProfileRegistry::new(profiles);

        let named = Color::Named {
            name: "press".to_string(),
            components: vec![0.0, 1.0, 1.0, 0.0],
            fallback: Box::new(Color::rgb(0, 0, 0)),
        };
        let rgb = convert_color(&named, ColorSpaceKind::Rgb, &reg);
        match rgb {
            Color::Rgb(Rgb { r, g, b, .. }) => {
                // Naïve GCR inverse on a CMYK red corner.
                assert!(r > 250, "red: got {r}");
                assert!(g < 5, "green: got {g}");
                assert!(b < 5, "blue: got {b}");
            }
            other => panic!("expected Color::Rgb, got {other:?}"),
        }
    }

    /// Acceptance #5 — `device-cmyk(...)` bypasses ICC. The same input
    /// components go through the naïve `(1-c)·(1-k)` formula regardless
    /// of which profile is in the registry, because Device CMYK is the
    /// author's explicit opt-out from profile management.
    #[test]
    fn device_cmyk_bypasses_icc() {
        let reg = bundled_registry();
        // device-cmyk(0.2, 0.4, 0.6, 0.1) — pick a non-corner sample so
        // the multiplication actually runs.
        let src = Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.1,
            mode: CmykMode::Device,
        };
        let rgb = convert_color(&src, ColorSpaceKind::Rgb, &reg);
        // Expected via naïve formula:
        //   r = (1-0.2) * (1-0.1) = 0.8 * 0.9 = 0.72  → 184
        //   g = (1-0.4) * 0.9     = 0.6 * 0.9 = 0.54  → 138
        //   b = (1-0.6) * 0.9     = 0.4 * 0.9 = 0.36  → 92
        match rgb {
            Color::Rgb(Rgb { r, g, b, .. }) => {
                assert!((r as i16 - 184).abs() <= 1, "r: got {r}, want ~184");
                assert!((g as i16 - 138).abs() <= 1, "g: got {g}, want ~138");
                assert!((b as i16 - 92).abs() <= 1, "b: got {b}, want ~92");
            }
            other => panic!("expected Color::Rgb, got {other:?}"),
        }
    }

    /// `Color::Rgb` → RGB is the identity. Tests the no-op short-circuit
    /// the PDF emit hot path relies on (every sRGB author rule lands
    /// here).
    #[test]
    fn rgb_to_rgb_is_identity() {
        let reg = bundled_registry();
        let src = Color::rgb(123, 45, 67);
        let out = convert_color(&src, ColorSpaceKind::Rgb, &reg);
        assert_eq!(out, src);
    }

    /// Transform cache reuses the same `IccTransform` across calls.
    /// Side-effect-free check: convert the same colour twice, verify the
    /// second call doesn't re-grow the cache.
    #[test]
    fn transform_cache_reuses_entries() {
        let reg = bundled_registry();
        let red = Color::Rgb(Rgb::new(255, 0, 0));
        let _ = convert_color(&red, ColorSpaceKind::Cmyk, &reg);
        let size_after_first = reg.cached_transforms().len();
        let _ = convert_color(&red, ColorSpaceKind::Cmyk, &reg);
        let size_after_second = reg.cached_transforms().len();
        assert_eq!(size_after_first, size_after_second);
        assert_eq!(size_after_first, 1, "exactly one cached transform");
    }

    /// Unknown named profile falls back to the declared `/ <fallback>`.
    /// Acceptance shape — the Named path with no registry entry must
    /// not panic and must produce the fallback's resolved colour.
    #[test]
    fn unknown_named_profile_uses_fallback() {
        let reg = bundled_registry();
        let named = Color::Named {
            name: "no-such-profile".to_string(),
            components: vec![0.5, 0.5, 0.5, 0.5],
            fallback: Box::new(Color::rgb(123, 45, 67)),
        };
        let out = convert_color(&named, ColorSpaceKind::Rgb, &reg);
        assert_eq!(out, Color::rgb(123, 45, 67));
    }

    /// Determinism — repeated calls with the same input produce
    /// bit-identical output. Strengthens the WASM-parity contract: if
    /// any future change introduces a platform-dependent intrinsic, this
    /// test should be the first to catch it on the convert seam.
    #[test]
    fn convert_color_is_deterministic() {
        let reg = bundled_registry();
        let inputs = [
            Color::Rgb(Rgb::new(10, 200, 50)),
            Color::Cmyk {
                c: 0.13,
                m: 0.42,
                y: 0.71,
                k: 0.08,
                mode: CmykMode::Managed,
            },
            Color::Cmyk {
                c: 0.0,
                m: 0.0,
                y: 0.0,
                k: 0.0,
                mode: CmykMode::Device,
            },
        ];
        for src in &inputs {
            let a = convert_color(src, ColorSpaceKind::Cmyk, &reg);
            let b = convert_color(src, ColorSpaceKind::Cmyk, &reg);
            assert_eq!(a, b, "non-deterministic for {src:?}");
        }
    }

    /// Spot target collapses to RGB today — deviation 73.B. The shape
    /// keeps the API surface stable for Issue 76 (which will replace
    /// this branch with the real spot-channel emit path).
    #[test]
    fn spot_target_collapses_to_rgb() {
        let reg = bundled_registry();
        let src = Color::Rgb(Rgb::new(100, 150, 200));
        let out = convert_color(&src, ColorSpaceKind::Spot, &reg);
        match out {
            Color::Rgb(_) => {}
            other => panic!("Spot target should collapse to RGB, got {other:?}"),
        }
    }

    /// `collapse_to_rgb` helper drives the Phase 4 cascade → fragment
    /// seam. Verify it produces the same RGB byte tuple `convert_color`
    /// would.
    #[test]
    fn collapse_to_rgb_matches_convert_color() {
        let reg = bundled_registry();
        let src = Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        };
        let via_collapse = collapse_to_rgb(&src, &reg);
        let via_convert = match convert_color(&src, ColorSpaceKind::Rgb, &reg) {
            Color::Rgb(rgb) => rgb,
            other => panic!("expected RGB, got {other:?}"),
        };
        assert_eq!(via_collapse, via_convert);
    }
}
