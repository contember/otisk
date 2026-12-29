//! The CSS `<color>` value types: [`Rgb`], [`CmykMode`] and [`Color`].
//!
//! `otisk-style` parses into these and every later pass carries them. The
//! conversions that need an ICC profile ([`Color::resolve_named_against`]
//! here, [`crate::collapse_to_rgb`] and [`crate::convert_color`] in
//! `convert`) sit next to the profile types in this crate.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::icc::{IccProfile, ProfileSpace};
use crate::naive::{naive_cmyk_to_rgb, unit_to_byte};

/// 32-bit sRGB triple-plus-alpha. The Phase 1 cascade originally kept
/// colours opaque (alpha was dropped on the floor at parse time); Issue
/// 275 widened the representation to carry the alpha channel end-to-end
/// so `rgba(R, G, B, A)` / `rgb(R G B / A)` / hex `#rrggbbaa` survive the
/// cascade and reach the PDF emit pass.
///
/// Channels stored as `u8` in 0..=255. `a == 255` is fully opaque (the
/// default and the byte-identity baseline for every pre-Issue-275
/// fixture — the PDF emitter only writes the `/ca` + `/CA` ExtGState
/// when `a < 255`, so opaque colours produce byte-identical output).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// Alpha channel — `255` = fully opaque (PDF default, no ExtGState
    /// emitted), `0` = fully transparent. Issue 275.
    pub a: u8,
}

impl Rgb {
    /// Construct an opaque sRGB triple (alpha = 255). Use [`Self::new_rgba`]
    /// for alpha-bearing values.
    #[must_use]
    pub fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Issue 275 — construct an sRGB triple with an explicit alpha
    /// channel (0..=255). Used by the `rgba()` / `rgb()` 4-arg parsers
    /// and the `#rrggbbaa` hex parser.
    #[must_use]
    pub fn new_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Issue 275 — `true` iff this colour is fully opaque (alpha = 255).
    /// The PDF emit path skips writing the `/ca` + `/CA` ExtGState dict
    /// when this returns `true`, preserving byte-identity for the
    /// pre-Issue-275 WASM-parity baseline.
    #[must_use]
    pub fn is_opaque(self) -> bool {
        self.a == 255
    }
}

/// CMYK rendering intent (CSS Color 5 §6.6 / §6.7).
///
/// `Managed` is `cmyk(...)` — values are nominally device-independent and
/// should round-trip through an ICC output profile at emit time
/// (Issue 73 / 74). `Device` is `device-cmyk(...)` — bytes are emitted to
/// the PDF `DeviceCMYK` colour space verbatim, no profile-managed
/// conversion.
///
/// Phase 4 Issue 70 captures the *intent* so the cascade and computed
/// style can tell the two apart; the actual divergence at emit time
/// lands in Issue 73 (managed conversion) and Issue 74 (DeviceCMYK
/// content-stream operators).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CmykMode {
    /// `cmyk(...)` — ICC-aware. Will be converted via the configured
    /// output profile at emit time (Issue 73).
    Managed,
    /// `device-cmyk(...)` — unmanaged. Will be emitted as `DeviceCMYK`
    /// verbatim (Issue 74).
    Device,
}

/// A declared `<color>` value.
///
/// Phase 1 only had sRGB triples (`Rgb`); Phase 4 Issue 70 introduces
/// `Cmyk` so authors can write `color: cmyk(0.2, 0.4, 0.6, 0.8)` and
/// `color: device-cmyk(...)`. Issue 72 adds [`Color::Named`] for the
/// `color(<name> <components> / <fallback>)` form against an
/// `@color-profile`–registered ICC profile (CSS Color 5 §6.2). Issue 76
/// adds [`Color::Spot`] for the `spot-color(<name>, <tint>?)` form
/// against an `@spot-color`–registered Separation ink.
/// Components are stored as `f32` in `[0, 1]` (clamped at parse time —
/// see `parse::parse_cmyk_function`).
///
/// The cascade and computed-style passes carry this enum verbatim; the
/// rasteriser / PDF emitter sees only `Rgb`. Bridging happens in
/// [`Color::to_rgb_fallback`] which applies a **temporary** naive
/// inversion until Issue 73 lands ICC-aware conversion. [`Color::Named`]
/// always carries its own declared fallback, used both when the profile
/// is unknown and when the PDF emit path cannot honour the named
/// reference (Issues 73 / 74 will resolve it through the loaded profile
/// instead).
#[derive(Clone, Debug, PartialEq)]
pub enum Color {
    /// 24-bit sRGB triple — the Phase 1 representation. Produced by hex
    /// (`#rrggbb`), named-colour keywords, and `rgb()` / `rgba()`.
    Rgb(Rgb),
    /// CMYK quadruple. Each component is in `[0, 1]`. `mode` records
    /// whether the author wrote `cmyk(...)` or `device-cmyk(...)`.
    Cmyk {
        c: f32,
        m: f32,
        y: f32,
        k: f32,
        mode: CmykMode,
    },
    /// `color(--name <components> [/ <fallback>])` — a reference to an
    /// `@color-profile` registration (CSS Color 5 §6.2 + Issue 72). The
    /// `name` is the bare ident (no leading `--`); `components` is the
    /// declared coordinate tuple in `[0, 1]` (clamped at parse time);
    /// `fallback` is the declared `/ <color>` clause or sRGB black when
    /// the author omitted it.
    Named {
        name: String,
        components: Vec<f32>,
        fallback: Box<Color>,
    },
    /// `spot-color(--name)` or `spot-color(--name, <tint>)` — Issue 76.
    ///
    /// References an `@spot-color` registration. The bare `name` (sans
    /// the leading `--`) keys the spot registry; the optional `tint`
    /// overrides the at-rule's default tint at the use site. `fallback`
    /// is the at-rule's declared fallback colour, resolved at parse-
    /// time-against-the-registry into a typed [`Color`]; the cascade
    /// carries the spot tag through, and the rasteriser collapses to
    /// the fallback when no Separation color space is available.
    Spot {
        name: String,
        tint: Option<f32>,
        fallback: Box<Color>,
    },
    /// `currentColor` keyword (CSS Color 5 §19). A **parse-time sentinel**
    /// that the cascade resolves to the inherited `color` property's
    /// typed value at the apply seam.
    ///
    /// Issue 99 — introduced so author-declared `currentColor` carries
    /// from parse → cascade → resolved style without collapsing to sRGB
    /// black. Before Issue 99 the parser dropped `currentcolor` idents
    /// on the floor (the colour parser surfaced an unexpected-token
    /// error) and a separate brittle `Color::Rgb(0,0,0)` sentinel inside
    /// `fixup_border_color` heuristically inherited `currentColor` —
    /// which incorrectly fired on author-declared `border-color:
    /// rgb(0,0,0)` and missed the `currentColor` longhand entirely.
    ///
    /// This variant must **never** survive into a `crate::page::Fragment`
    /// (engine) or the PDF emit pass. The cascade pass (and the parser
    /// surfaces for shorthands that store an `Option<Color>`) resolves it
    /// explicitly at the apply site by substituting the cascaded `color`
    /// property's typed value.
    CurrentColor,
    /// `color-mix(in <space>, <color> [<pct>], <color> [<pct>])` — CSS
    /// Color 5 §17. Issue 99.
    ///
    /// Carries the two unresolved args and the parser-resolved
    /// `(ratio_a, ratio_b)` pair (already normalised against the
    /// percentage policy described in the engine's `color::mix`). The mix
    /// itself runs at cascade-apply time so:
    ///
    /// 1. `Color::Named` / `Color::CurrentColor` inside the args
    ///    resolve against the document's registry / cascaded `color`,
    ///    not a parse-time placeholder, and
    /// 2. The `IccProfileRegistry` `mix_colors` consults is the
    ///    document-scope one with `@color-profile` rules applied.
    ///
    /// `space` is the parsed interpolation space (encoded by name here to
    /// keep this enum independent of the engine's `color` module's enum
    /// and avoid a cyclic re-export); the cascade decodes the string with
    /// the engine's `color::InterpolationSpace::from_keyword`.
    ///
    /// This variant must **never** survive into a fragment or the PDF
    /// emit pass. The cascade resolves it the same way it resolves
    /// [`Color::CurrentColor`] / [`Color::Named`].
    Mix {
        /// The `<space>` keyword as parsed (already lower-cased) —
        /// one of `srgb`, `srgb-linear`, `cmyk`, `device-cmyk`,
        /// `display-p3`. Stored as `String` rather than the typed
        /// interpolation-space enum to keep this enum free of
        /// cross-module dependencies; the cascade pass decodes via the
        /// engine's `color::InterpolationSpace::from_keyword`.
        space: String,
        /// Left argument — typed [`Color`].
        a: Box<Color>,
        /// Right argument — typed [`Color`].
        b: Box<Color>,
        /// Weight on `a` in `[0, 1]`. The weight on `b` is
        /// `1.0 - ratio_a`; the parser normalises against the CSS
        /// Color 5 §17 percentage policy so the cascade can treat
        /// the pair as `(ratio_a, 1 - ratio_a)` unconditionally.
        ratio_a: f32,
        /// Issue 427 — post-mix alpha multiplier in `[0, 1]` per the
        /// CSS Color 5 §17 alpha-multiplication rule: when both
        /// percentages are present and sum below `100%`, the result's
        /// alpha is scaled by `sum / 100`. `1.0` (the common case —
        /// percentages summing to ≥ 100% or not both present) leaves
        /// the interpolated alpha untouched, so pre-427 serialized
        /// forms stay byte-identical. Computed by the parser via the
        /// engine's `color::mix::compute_color_mix_weight`.
        alpha_scale: f32,
    },
}

/// One-shot guard so the CMYK→RGB fallback only logs once across the
/// process. Issue 70's emit-time fallback is deliberately ugly; we want
/// the warning visible during development but not in tight loops.
static CMYK_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

impl Color {
    /// Convenience constructor for sRGB triples (fully opaque).
    #[must_use]
    pub fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color::Rgb(Rgb::new(r, g, b))
    }

    /// Issue 275 — convenience constructor for `rgba()`-bearing sRGB
    /// triples with an explicit alpha channel.
    #[must_use]
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color::Rgb(Rgb::new_rgba(r, g, b, a))
    }

    /// Issue 275 — return the alpha channel in 0..=255, or `255`
    /// (fully opaque) when this colour variant has no inherent alpha
    /// (CMYK / Named / Spot today). `255` survives the
    /// `crate::pdf::content::opacity_gs_for_alpha` (engine) short-circuit
    /// so opaque values produce byte-identical output to the
    /// pre-Issue-275 baseline.
    ///
    /// `CurrentColor` / `Mix` are cascade-time sentinels — if they
    /// reach this surface, they're treated as opaque (defensive: the
    /// cascade should have resolved them before any paint pass).
    #[must_use]
    pub fn alpha_u8(&self) -> u8 {
        match self {
            Color::Rgb(rgb) => rgb.a,
            Color::Cmyk { .. } => 255,
            Color::Named { fallback, .. } | Color::Spot { fallback, .. } => fallback.alpha_u8(),
            Color::CurrentColor => 255,
            Color::Mix {
                a,
                b,
                ratio_a,
                alpha_scale,
                ..
            } => {
                // Linearly interpolate alpha across the mix and apply
                // the §17 alpha-multiplication scale (Issue 427). The
                // cascade normally resolves `Mix` before paint; this
                // fallback mirrors `to_rgb_fallback`'s defensive arm.
                let aa = f32::from(a.alpha_u8());
                let ba = f32::from(b.alpha_u8());
                let t = ratio_a.clamp(0.0, 1.0);
                let scale = alpha_scale.clamp(0.0, 1.0);
                ((aa * t + ba * (1.0 - t)) * scale)
                    .round()
                    .clamp(0.0, 255.0) as u8
            }
        }
    }

    /// Collapse this declared [`Color`] to an [`Rgb`] with a **temporary**
    /// naive inversion (no ICC round-trip). It exists only so authors
    /// writing `color: cmyk(...)` see *something* rendered until ICC-aware
    /// conversion lands. A one-shot `eprintln!` warns the first time we
    /// collapse a CMYK value.
    ///
    /// This is **not** colorimetrically correct — there is no ICC
    /// round-trip, no black-generation, no ink limits.
    /// [`crate::collapse_to_rgb`] is the colorimetric path.
    #[must_use]
    pub fn to_rgb_fallback(&self) -> Rgb {
        match self {
            Color::Rgb(rgb) => *rgb,
            Color::Cmyk { c, m, y, k, mode } => {
                if !CMYK_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "otisk: CMYK color (mode={:?}) collapsed to sRGB via naive \
                         inversion, without an ICC profile",
                        mode
                    );
                }
                let (r, g, b) = naive_cmyk_to_rgb(*c, *m, *y, *k);
                Rgb::new(unit_to_byte(r), unit_to_byte(g), unit_to_byte(b))
            }
            // Issue 72 — `color(--name …)`. Until Issues 73 / 74 wire an
            // ICC-aware path through the PDF emitter, the named profile
            // is unreachable at this layer: the registry is built by the
            // pipeline and not threaded down to the cascade /
            // compute / paint passes. Falling back to the declared
            // fallback (or sRGB black when the author omitted one) keeps
            // documents that use `color(…)` renderable today, with the
            // exact colour the author asked for as the fallback hint.
            Color::Named { fallback, .. } => fallback.to_rgb_fallback(),
            // Issue 76 — `spot-color(--name [, tint])`. The fallback
            // colour (declared on the matching `@spot-color` rule) is
            // what the cascade sees as an sRGB triple; the PDF emit
            // path picks up the spot tag from a side-channel on the
            // page and switches to a `/Separation` operator when the
            // ink is registered.
            Color::Spot { fallback, .. } => fallback.to_rgb_fallback(),
            // Issue 99 — `currentColor` is a parse-time sentinel that
            // the cascade resolves at the apply site. Reaching this
            // arm in `to_rgb_fallback` means an unresolved
            // `CurrentColor` leaked past the cascade — defensive
            // fall-back to sRGB black (the CSS-defined initial value
            // of `color`) and a one-shot warning so the leak is
            // visible during development.
            Color::CurrentColor => {
                if !CMYK_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "otisk: unresolved Color::CurrentColor reached \
                         to_rgb_fallback — falling back to sRGB black; \
                         the cascade should have resolved this at apply time"
                    );
                }
                Rgb::new(0, 0, 0)
            }
            // Issue 99 — `color-mix(...)` is a cascade-time call.
            // Reaching this arm means a Mix sentinel leaked past the
            // cascade; defensively interpolate the two args' RGB
            // collapses (no warning — this is rarely hit because the
            // cascade resolves Mix at apply time).
            Color::Mix { a, b, ratio_a, .. } => {
                let ra = a.to_rgb_fallback();
                let rb = b.to_rgb_fallback();
                let ratio_a = ratio_a.clamp(0.0, 1.0);
                let ratio_b = 1.0 - ratio_a;
                Rgb::new(
                    (f32::from(ra.r) * ratio_a + f32::from(rb.r) * ratio_b)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                    (f32::from(ra.g) * ratio_a + f32::from(rb.g) * ratio_b)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                    (f32::from(ra.b) * ratio_a + f32::from(rb.b) * ratio_b)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                )
            }
        }
    }

    /// Issue 99 — resolve a parse-time `currentColor` sentinel against the
    /// inherited cascaded `color`. Other variants pass through verbatim.
    ///
    /// This is the resolution seam every cascade-apply site uses when it
    /// reads an `Option<Color>` from a parser surface (shorthand
    /// `BorderShorthand.color`, `BoxShadowValue.color`, etc.) or a
    /// longhand `Property::*Color` that may carry [`Color::CurrentColor`].
    /// The substitution preserves the FULL typed parent colour (including
    /// `Color::Cmyk { Managed }` / `Color::Cmyk { Device }` /
    /// `Color::Named` / `Color::Spot`), so `currentColor` end-to-end works
    /// for every typed-Color carrier widened in Issues 96-98 — not just
    /// sRGB.
    #[must_use]
    pub fn resolve_current_color(self, current_color: &Color) -> Color {
        match self {
            Color::CurrentColor => current_color.clone(),
            other => other,
        }
    }

    /// Resolve a [`Color::Named`] reference against a profile registry,
    /// producing the concrete colour the PDF emit path will honour. Pure
    /// and idempotent; non-`Named` variants pass through verbatim.
    #[must_use]
    pub fn resolve_named_against(&self, registry: &BTreeMap<String, IccProfile>) -> Color {
        match self {
            Color::Rgb(_)
            | Color::Cmyk { .. }
            | Color::Spot { .. }
            | Color::CurrentColor
            | Color::Mix { .. } => self.clone(),
            Color::Named {
                name,
                components,
                fallback,
            } => {
                let Some(profile) = registry.get(name) else {
                    // Missing profile: return the declared fallback,
                    // recursing in case it is itself a `Named` (e.g.
                    // `color(--press 0 / color(--swop …))` chains).
                    return fallback.resolve_named_against(registry);
                };
                match profile.profile_space() {
                    ProfileSpace::Cmyk => {
                        // Pad / clamp to four components. CSS Color 5
                        // §6.2 specifies that under-supplied tuples
                        // implicitly trail with `0`; over-supplied
                        // tuples ignore the extras.
                        let mut q = [0.0_f32; 4];
                        for (slot, val) in q.iter_mut().zip(components.iter()) {
                            *slot = (*val).clamp(0.0, 1.0);
                        }
                        Color::Cmyk {
                            c: q[0],
                            m: q[1],
                            y: q[2],
                            k: q[3],
                            mode: CmykMode::Managed,
                        }
                    }
                    ProfileSpace::Rgb => {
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
                    ProfileSpace::Gray => {
                        let g = components.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
                        let v = unit_to_byte(g);
                        Color::Rgb(Rgb::new(v, v, v))
                    }
                }
            }
        }
    }
}

impl From<Rgb> for Color {
    fn from(rgb: Rgb) -> Self {
        Color::Rgb(rgb)
    }
}
