//! Issue 76 — spot-colour registry (PDF `/Separation` color spaces).
//!
//! `@spot-color <name> { … }` rules register one PDF `/Separation`
//! color space per registered ink. Each ink carries:
//!
//! * a CSS-side **bare name** (sans `--`) used as the registry key for
//!   `spot-color(<name>)` references;
//! * a **PDF ink name** (the `/Separation /<ink-name>` slot), author-
//!   supplied via the `ink-name:` descriptor (e.g. `"PANTONE 185 C"`);
//! * a **default tint** (`tint:` descriptor) applied when
//!   `spot-color(<name>)` is used without an explicit tint argument;
//! * a **fallback colour** (`fallback:` descriptor) the cascade /
//!   rasteriser uses for preview when the printer doesn't ship the
//!   spot ink, **and** which the PDF `/Separation` tint transform
//!   linearly interpolates against.
//!
//! ## Registry shape
//!
//! [`SpotColorRegistry`] is a `BTreeMap<String, SpotInk>` keyed on the
//! bare name. `BTreeMap` guarantees deterministic iteration order so
//! PDF resource registration is byte-stable across runs.
//!
//! ## Out of scope
//!
//! * **DeviceN** (multi-spot in a single operator) — Phase 6.
//! * **NChannel** (DeviceN + process colorant model) — Phase 6.
//! * **Custom tint-transform PDF functions** — Phase 5 (the current
//!   transform is a linear interpolation from `[0 0 0 0]` to the
//!   fallback CMYK).
//!
//! ## Determinism
//!
//! Registry build is a pure function of `Stylesheet::spot_color_rules`
//! (source-order list); no asset resolver fetches happen. The registry
//! is identical across native + WASM for the same input stylesheet.

use std::collections::BTreeMap;

use crate::{Color, Rgb};

/// Per-fragment spot-colour paint reference. Carries everything the
/// PDF emit pass needs without forcing it to consult the registry by
/// name. Mirrored from [`crate::page::fragment::SpotPaint`] so the
/// cascade-side carrier (`ComputedStyle::background_spot`) can be
/// constructed without an upward `page` import.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotPaint {
    /// Bare CSS spot name (sans `--`).
    pub name: String,
    /// PDF `/Separation` ink name.
    pub ink_name: String,
    /// Effective tint, in `[0, 1]`.
    pub tint: f32,
    /// Fallback CMYK quadruple for the linear tint transform.
    pub fallback_cmyk: [f32; 4],
}

/// One registered spot ink. Compiled from a [`ParsedSpotColor`] at
/// pipeline-build time; carries the resolved fallback in both RGB
/// (for the cascade / rasteriser preview) and CMYK (for the PDF
/// `/Separation` tint transform).
///
/// ## Determinism
///
/// Every field is value-typed; the CMYK conversion is the deterministic
/// ICC-aware `convert_color` walk (Issue 73) — no f64 / no FMA — so the
/// SHA-256 of the resulting PDF is identical on native + WASM.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotInk {
    /// CSS bare name (sans `--`) — the key the cascade looks up.
    pub name: String,
    /// PDF `/Separation` ink name — emitted via `pdf_writer::Name`,
    /// which handles the PDF 1.7 §7.3.5 escaping (spaces → `#20`,
    /// etc).
    pub ink_name: String,
    /// Default tint when `spot-color(<name>)` has no tint argument.
    /// Clamped to `[0, 1]` at parse time.
    pub tint: f32,
    /// Fallback colour collapsed to RGB — used by the cascade for
    /// preview when no Separation color space is available (e.g.
    /// rasterised page thumbnails).
    pub fallback_rgb: Rgb,
    /// Fallback colour expressed as CMYK — used by the PDF
    /// `/Separation` tint transform `[0 0 0 0] → [c m y k]` linear
    /// interpolation. At tint=1 the spot resolves to this CMYK
    /// quadruple; at tint=0 it resolves to `[0 0 0 0]` (no ink).
    pub fallback_cmyk: [f32; 4],
}

/// Document-wide spot-colour registry. Keyed on the bare CSS name
/// (sans `--`). `BTreeMap` is the deterministic-iteration choice.
#[derive(Clone, Debug, Default)]
pub struct SpotColorRegistry {
    inner: BTreeMap<String, SpotInk>,
}

impl SpotColorRegistry {
    /// Build an empty registry. Used by tests + the fallback path on
    /// documents that declare no spot inks.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Issue 262 (Phase 9) — construct a registry from an existing
    /// `BTreeMap<String, SpotInk>`. Used by
    /// [`crate::pdf::emit::build_spot_registry_from_pages`] to
    /// rebuild the cascade-side registry view from the per-page
    /// fragment carriers (`SpotPaint`) at the engine's PDF emit
    /// boundary, where the cascade-side registry has already gone
    /// out of scope.
    ///
    /// The map is taken as-is; callers are responsible for the
    /// determinism contract (source-order insertion → `BTreeMap`
    /// key-ordered iteration). This helper is a thin convenience
    /// constructor, not a parsing entry point.
    #[must_use]
    pub fn from_btree_inks(inner: BTreeMap<String, SpotInk>) -> Self {
        Self { inner }
    }

    /// Lookup by bare name. Returns `None` when the spot is missing —
    /// the cascade / rasteriser then uses the [`Color::Spot`]'s declared
    /// fallback (which is the placeholder `Color::Rgb(0, 0, 0)` straight
    /// off the parser unless a registry-aware resolution rewrote it).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SpotInk> {
        self.inner.get(name)
    }

    /// Iterate every registered ink in deterministic key order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SpotInk)> {
        self.inner.iter()
    }

    /// Number of registered inks. `0` for the WASM-parity baseline
    /// fixtures (none of which use spot colours).
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// `true` when no spot ink is registered. Drives the fast-path
    /// short-circuit through every downstream consumer (the PDF emit
    /// pass skips its per-page `/Resources /ColorSpace` write
    /// entirely when this is `true`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// Resolve a [`Color::Spot`]'s placeholder fallback against the spot
/// registry. Returns the same [`Color`] with `fallback` patched to
/// the at-rule's declared colour, or — when the spot is unknown —
/// the cascade-visible fallback (sRGB black) unchanged.
///
/// Used by the cascade pass to ensure the rasteriser preview matches
/// what the printer would show in software-proof mode. The PDF emit
/// path consults the registry directly for the Separation tint
/// transform (see `pdf::emit::register_spot_color_spaces`).
#[must_use]
pub fn resolve_spot_fallback(color: &Color, registry: &SpotColorRegistry) -> Color {
    match color {
        Color::Spot {
            name,
            tint,
            fallback,
        } => {
            if let Some(ink) = registry.get(name) {
                Color::Spot {
                    name: name.clone(),
                    tint: *tint,
                    fallback: Box::new(Color::Rgb(ink.fallback_rgb)),
                }
            } else {
                Color::Spot {
                    name: name.clone(),
                    tint: *tint,
                    fallback: fallback.clone(),
                }
            }
        }
        other => other.clone(),
    }
}

/// The effective tint for a spot reference: the at-rule's default
/// when the use site declared none, the use-site value otherwise. The
/// returned `f32` is what the PDF content stream's `sc` / `SC`
/// operator gets, clamped to `[0, 1]`.
#[must_use]
pub fn effective_tint(color: &Color, registry: &SpotColorRegistry) -> Option<f32> {
    match color {
        Color::Spot { name, tint, .. } => {
            let t = tint
                .or_else(|| registry.get(name).map(|ink| ink.tint))
                .unwrap_or(1.0);
            Some(t.clamp(0.0, 1.0))
        }
        _ => None,
    }
}

/// Extract the [`SpotInk`] entry referenced by a [`Color::Spot`]
/// against the registry. Returns `None` when the colour isn't a spot,
/// or when the spot is unknown to the registry. Used by the PDF emit
/// path to thread the `(ink_name, fallback_cmyk)` pair into the
/// `/Separation` array.
#[must_use]
pub fn lookup_ink<'r>(color: &Color, registry: &'r SpotColorRegistry) -> Option<&'r SpotInk> {
    match color {
        Color::Spot { name, .. } => registry.get(name),
        _ => None,
    }
}

/// Issue 452 — which device colour space a `/Separation` array names as
/// its **alternate**, i.e. the space a reader paints the tint-transform
/// output into when it cannot address the named colorant directly.
///
/// The choice is *not* a property of the ink: it is a property of the
/// **document's `OutputIntent`**. A `/Separation` whose alternate is
/// `/DeviceCMYK` is a DeviceCMYK *usage* as far as ISO 15930-7 §6.2.4 /
/// ISO 19005-2 §6.2.4.3 testNumber 3 are concerned (veraPDF reports it
/// at `…/colorSpace[0]/alternate[0]`), so under an sRGB intent it names
/// four ink plates the file's own DestOutputProfile cannot back.
///
/// Issue 451 gated the HTML-side arrays on exactly this axis; Issue 452
/// brings the SVG-side arrays (solid `spot-color()` fills inside an SVG
/// payload, and single-spot gradient shadings) onto the same rule via
/// [`separation_colorspace_array`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeparationAlternate {
    /// A CMYK OutputIntent backs four process plates: the alternate is
    /// `/DeviceCMYK`, `C0` is `[0 0 0 0]` (no ink) and `C1` is the ink's
    /// [`SpotInk::fallback_cmyk`] verbatim. Pre-Issue-452 behaviour, and
    /// still the only shape the CMYK lane ever emits.
    #[default]
    DeviceCmyk,
    /// A non-CMYK OutputIntent (the sRGB default): the alternate is
    /// `/DeviceRGB`, `C0` is `[1 1 1]` (tint 0 = no ink = paper white,
    /// the RGB spelling of the CMYK arm's `[0 0 0 0]`) and `C1` is
    /// `fallback_cmyk` through [`crate::naive_cmyk_to_rgb_pdf`] — the
    /// one shared inversion the whole emit tier uses, so a spot ink's
    /// alternate lands on the same colour a `device-cmyk(…)` fill of the
    /// same quadruple would.
    DeviceRgb,
}

/// Issue 432 — format the full PDF `/Separation` colour-space array for
/// one ink, for use as a gradient shading's `/ColorSpace` value or as a
/// Form XObject `/Resources /ColorSpace /CS_<name>` entry.
///
/// The array carries the inline Type-2 tint transfer function that
/// linearly interpolates "no ink" at tint 0 → the ink's full coverage at
/// tint 1 — the same transform every other spot surface inlines, so a
/// spot gradient and a spot solid fill resolve to identical ink on press
/// (Issue 262's spot-preservation guarantee).
///
/// `alternate` (Issue 452) picks the device space that ramp is expressed
/// in; see [`SeparationAlternate`]. Under
/// [`SeparationAlternate::DeviceCmyk`] the bytes are **exactly** the
/// pre-Issue-452 ones, which is what keeps the CMYK lane byte-identical.
///
/// `escaped_ink_name` is supplied by the caller (`otisk-pdf`'s
/// `escape_pdf_name`) so the `/Separation /<ink>` colorant name uses
/// the same PDF 1.7 §7.3.5 `#xx` escaping as the rest of the document;
/// `otisk-color` does not own that helper.
///
/// Returns the bytes of `[/Separation /<ink> /Device{CMYK,RGB} <<…>>]`.
#[must_use]
pub fn separation_colorspace_array(
    ink: &SpotInk,
    escaped_ink_name: &[u8],
    alternate: SeparationAlternate,
) -> Vec<u8> {
    let [c, m, y, k] = ink.fallback_cmyk;
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(b"[/Separation /");
    out.extend_from_slice(escaped_ink_name);
    match alternate {
        SeparationAlternate::DeviceCmyk => {
            out.extend_from_slice(b" /DeviceCMYK <<\n");
            out.extend_from_slice(b"/FunctionType 2 /Domain [0 1] /Range [0 1 0 1 0 1 0 1] ");
            out.extend_from_slice(b"/C0 [0 0 0 0] /C1 [");
            out.extend_from_slice(format!("{c} {m} {y} {k}").as_bytes());
            out.extend_from_slice(b"] /N 1\n>>]");
        }
        SeparationAlternate::DeviceRgb => {
            let (r, g, b) = crate::naive_cmyk_to_rgb_pdf(c, m, y, k);
            out.extend_from_slice(b" /DeviceRGB <<\n");
            out.extend_from_slice(b"/FunctionType 2 /Domain [0 1] /Range [0 1 0 1 0 1] ");
            out.extend_from_slice(b"/C0 [1 1 1] /C1 [");
            out.extend_from_slice(format!("{r} {g} {b}").as_bytes());
            out.extend_from_slice(b"] /N 1\n>>]");
        }
    }
    out
}

/// Build the cascade-side [`SpotPaint`] for a [`Color::Spot`] against
/// the registry. Returns `None` when the colour isn't a spot or the
/// spot is unknown — the caller (`compute.rs`) falls back to the
/// regular RGB-only path in that case.
#[must_use]
pub fn build_spot_paint(color: &Color, registry: &SpotColorRegistry) -> Option<SpotPaint> {
    let Color::Spot { name, tint, .. } = color else {
        return None;
    };
    let ink = registry.get(name)?;
    let effective = tint
        .or_else(|| Some(ink.tint))
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    Some(SpotPaint {
        name: ink.name.clone(),
        ink_name: ink.ink_name.clone(),
        tint: effective,
        fallback_cmyk: ink.fallback_cmyk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgb;

    fn ink() -> SpotInk {
        SpotInk {
            name: "pantone-185-c".to_owned(),
            ink_name: "PANTONE 185 C".to_owned(),
            tint: 1.0,
            fallback_rgb: Rgb::new(228, 0, 43),
            fallback_cmyk: [0.0, 1.0, 0.81, 0.11],
        }
    }

    /// Issue 452 — the CMYK arm must be byte-for-byte the pre-452 array.
    /// This literal IS the pre-452 `separation_colorspace_array` output;
    /// keeping it inline (rather than deriving it) is what makes the
    /// "the CMYK lane's bytes do not move" claim checkable by reading.
    #[test]
    fn issue452_device_cmyk_alternate_is_byte_identical_to_the_pre_452_array() {
        let bytes = separation_colorspace_array(
            &ink(),
            b"PANTONE#20185#20C",
            SeparationAlternate::DeviceCmyk,
        );
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "[/Separation /PANTONE#20185#20C /DeviceCMYK <<\n\
             /FunctionType 2 /Domain [0 1] /Range [0 1 0 1 0 1 0 1] \
             /C0 [0 0 0 0] /C1 [0 1 0.81 0.11] /N 1\n\
             >>]",
        );
    }

    /// Issue 452 — the `/DeviceRGB` arm: 3-component `/Range`, `C0` at
    /// paper white, `C1` the ink's quadruple through the shared
    /// [`crate::naive_cmyk_to_rgb_pdf`].
    ///
    /// `fallback_cmyk = [0, 1, 0.81, 0.11]` → `inv_k = 0.89` →
    /// `(0.89, 0, 0.169…)`, all on the 0.001 grid.
    #[test]
    fn issue452_device_rgb_alternate_uses_the_shared_inversion() {
        let bytes = separation_colorspace_array(
            &ink(),
            b"PANTONE#20185#20C",
            SeparationAlternate::DeviceRgb,
        );
        let s = String::from_utf8(bytes).unwrap();
        let (r, g, b) = crate::naive_cmyk_to_rgb_pdf(0.0, 1.0, 0.81, 0.11);
        assert_eq!(
            s,
            format!(
                "[/Separation /PANTONE#20185#20C /DeviceRGB <<\n\
                 /FunctionType 2 /Domain [0 1] /Range [0 1 0 1 0 1] \
                 /C0 [1 1 1] /C1 [{r} {g} {b}] /N 1\n\
                 >>]",
            ),
        );
        assert!(
            !s.contains("DeviceCMYK"),
            "the RGB arm must name no CMYK space"
        );
    }

    /// The alternate is the ONLY difference between the two arms: same
    /// colorant name, same function type, same `/N`, same `/Domain`.
    #[test]
    fn issue452_only_the_alternate_and_its_end_points_differ() {
        let cmyk = separation_colorspace_array(&ink(), b"Ink", SeparationAlternate::DeviceCmyk);
        let rgb = separation_colorspace_array(&ink(), b"Ink", SeparationAlternate::DeviceRgb);
        for needle in [
            "[/Separation /Ink ",
            "/FunctionType 2",
            "/Domain [0 1]",
            "/N 1",
        ] {
            let c = String::from_utf8(cmyk.clone()).unwrap();
            let r = String::from_utf8(rgb.clone()).unwrap();
            assert!(
                c.contains(needle) && r.contains(needle),
                "both arms carry {needle}"
            );
        }
    }

    /// `SeparationAlternate::default()` is the CMYK arm, so any future
    /// caller that forgets to pass the intent keeps today's bytes rather
    /// than silently re-colouring the print lane.
    #[test]
    fn issue452_default_alternate_is_device_cmyk() {
        assert_eq!(
            SeparationAlternate::default(),
            SeparationAlternate::DeviceCmyk
        );
    }
}
