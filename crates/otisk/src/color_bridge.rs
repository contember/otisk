//! Glue between the parsed stylesheet (`style`) and the colour engine
//! (`otisk-color`).
//!
//! `otisk-color` deliberately does not depend on `style`. But building the
//! per-document ICC profile and spot-colour registries requires walking the parsed `@color-profile` /
//! `@spot-color` at-rules off the [`Stylesheet`], plus (for ICC) fetching
//! profile bytes through an [`AssetResolver`]. Those two builders therefore
//! live here in the engine crate, which depends on both `style` and
//! `otisk-color`, rather than inside `otisk-color` itself. They were extracted
//! from `otisk_color::{lib, spot}` verbatim during the crate split.

use std::collections::BTreeMap;

use otisk_color::{Color, Rgb};

use crate::asset::AssetResolver;
use crate::color::{
    convert_color, ColorSpaceKind, IccProfile, IccProfileRegistry, SpotColorRegistry, SpotInk,
};
use crate::style::css::{ParsedSpotColor, Stylesheet};

/// Which half of the `@color-profile` load pipeline failed — Issue 414.
///
/// Carried on [`ColorProfileLoadFailure`] so tests / embedders can tell
/// the two failure classes apart without string-matching the reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorProfileFailureKind {
    /// The [`AssetResolver`] could not produce bytes for the rule's `src`.
    Fetch,
    /// The fetched bytes failed [`IccProfile::load`] validation.
    IccParse,
}

/// One failed `@color-profile` rule, reported by
/// [`build_color_profile_registry`] — Issue 414.
///
/// The render pipeline converts each failure into a structured
/// `W0030 ColorProfileLoadFailed` diagnostic on
/// `RenderResult::diagnostics` (see `pipeline.rs`); callers outside the
/// pipeline (raster preview, test harnesses) may discard the vector.
#[derive(Clone, Debug)]
pub struct ColorProfileLoadFailure {
    /// Bare profile name (sans the CSS custom-ident `--` prefix).
    pub name: String,
    /// The rule's declared `src` URL, verbatim (NOT truncated — the
    /// diagnostic emit site truncates `data:` payloads per Issue 372).
    pub src: String,
    /// Human-readable reason, prefixed `"fetch failed: …"` or
    /// `"ICC parse failed: …"` so the formatted diagnostic message
    /// distinguishes the two variants.
    pub reason: String,
    /// Typed fetch-vs-parse discriminant.
    pub kind: ColorProfileFailureKind,
}

/// Issue 72 — build the per-document ICC profile registry from a parsed
/// stylesheet's `@color-profile` rules.
///
/// Walks `Stylesheet::color_profile_rules` in source order; for each rule
/// the [`AssetResolver`] fetches the declared URL and the bytes are
/// validated via [`IccProfile::load`]. Successful loads register into a
/// [`BTreeMap`] keyed on the bare profile name (sans the CSS custom-ident
/// `--` prefix). Duplicate names follow "last wins" cascade order.
///
/// Per-rule failures (resolver `Err`, ICC parse fails) skip the rule and
/// land one [`ColorProfileLoadFailure`] in the returned vector — Issue
/// 414 replaced the pre-414 `eprintln!` (invisible in WASM and any
/// embedding that doesn't capture stderr) with this structured carrier;
/// a failing rule never aborts the render. The WASM-parity baseline
/// carries no `@color-profile` rules, so the registry is empty for those
/// fixtures and emitted bytes are unchanged.
#[must_use]
pub fn build_color_profile_registry(
    stylesheet: &Stylesheet,
    resolver: &dyn AssetResolver,
) -> (BTreeMap<String, IccProfile>, Vec<ColorProfileLoadFailure>) {
    let mut registry = BTreeMap::new();
    let mut failures = Vec::new();
    for rule in &stylesheet.color_profile_rules {
        // Issue 372 — `resolve` intercepts inline `data:` ICC profiles
        // (`@color-profile --x { src: url(data:application/vnd.iccprofile;
        // base64,…) }`) before resolver dispatch.
        //
        // Issue 384 — a filesystem-backed ICC `src` (`url(profil%20A.icc)`
        // → `profil A.icc`) is percent-decoded INSIDE the resolver's
        // `fetch`, so the raw `rule.src` is passed verbatim here and the
        // decode is shared with images and fonts (one decoder, three
        // consumers). The `src` is also preserved un-decoded on any
        // `ColorProfileLoadFailure` below, so a failure diagnostic echoes
        // exactly what the author wrote.
        match resolver.resolve(&rule.src) {
            Ok(bytes) => match IccProfile::load(&bytes) {
                Ok(profile) => {
                    registry.insert(rule.name.clone(), profile);
                }
                Err(err) => {
                    failures.push(ColorProfileLoadFailure {
                        name: rule.name.clone(),
                        src: rule.src.clone(),
                        reason: format!("ICC parse failed: {err}"),
                        kind: ColorProfileFailureKind::IccParse,
                    });
                }
            },
            Err(err) => {
                failures.push(ColorProfileLoadFailure {
                    name: rule.name.clone(),
                    src: rule.src.clone(),
                    reason: format!("fetch failed: {err}"),
                    kind: ColorProfileFailureKind::Fetch,
                });
            }
        }
    }
    (registry, failures)
}

/// Walk `Stylesheet::spot_color_rules` in source order, resolve each rule's
/// `fallback` to both RGB + CMYK via the ICC registry, and register the
/// result under the bare CSS name. **Last wins** for duplicate names.
///
/// Issue 414 audit note: unlike [`build_color_profile_registry`] this
/// builder has no silent-failure path — it performs no fetches and
/// [`compile_spot`] is a pure function of `(rule, icc_registry)` with
/// total fallback arms; malformed `@spot-color` bodies never reach it
/// (they are dropped during stylesheet parsing), and a `fallback` that
/// references a failed named profile is already covered by the
/// `W0030 ColorProfileLoadFailed` diagnostic for that profile.
#[must_use]
pub fn build_spot_color_registry(
    stylesheet: &Stylesheet,
    icc_registry: &IccProfileRegistry,
) -> SpotColorRegistry {
    let mut inner = BTreeMap::new();
    for rule in &stylesheet.spot_color_rules {
        let ink = compile_spot(rule, icc_registry);
        inner.insert(rule.name.clone(), ink);
    }
    SpotColorRegistry::from_btree_inks(inner)
}

/// Compile one parsed `@spot-color` rule into a runtime [`SpotInk`].
/// Pure function of `(rule, icc_registry)` — no fetches.
fn compile_spot(rule: &ParsedSpotColor, icc_registry: &IccProfileRegistry) -> SpotInk {
    // RGB preview via the standard cascade collapse.
    let fallback_rgb = match convert_color(&rule.fallback, ColorSpaceKind::Rgb, icc_registry) {
        Color::Rgb(rgb) => rgb,
        _ => Rgb::new(0, 0, 0),
    };
    // CMYK form drives the tint transform.
    let fallback_cmyk = match convert_color(&rule.fallback, ColorSpaceKind::Cmyk, icc_registry) {
        Color::Cmyk { c, m, y, k, .. } => [c, m, y, k],
        Color::Rgb(rgb) => {
            // Defensive — convert_color always returns CMYK for the
            // CMYK target. Naïve GCR keeps us total, via the canonical
            // EMIT-tier policy `otisk_color::naive_rgb_to_cmyk_pdf`:
            // exact `k >= 1.0` pure-black guard + 0.001 rounding (which
            // also clamps) on all four channels. This fallback previously
            // passed the quad **fully raw** (no clamp, no round); adopting
            // the shared emit policy now clamps+rounds the spot tint-
            // transform values onto the 0.001 grid — an intentional change.
            let r = f32::from(rgb.r) / 255.0;
            let g = f32::from(rgb.g) / 255.0;
            let b = f32::from(rgb.b) / 255.0;
            let (c, m, y, k) = crate::color::naive_rgb_to_cmyk_pdf(r, g, b);
            [c, m, y, k]
        }
        _ => [0.0, 0.0, 0.0, 1.0],
    };
    SpotInk {
        name: rule.name.clone(),
        ink_name: rule.ink_name.clone(),
        tint: rule.tint,
        fallback_rgb,
        fallback_cmyk,
    }
}

#[cfg(test)]
mod tests {
    use super::{build_spot_color_registry, BTreeMap};
    use crate::color::spot::{effective_tint, lookup_ink, resolve_spot_fallback};
    use crate::color::IccProfileRegistry;
    use crate::style::css::parse::parse_stylesheet;
    use otisk_color::{Color, Rgb};

    fn icc() -> IccProfileRegistry {
        IccProfileRegistry::new(BTreeMap::new())
    }

    /// `build_color_profile_registry` loads every `@color-profile` rule
    /// through the asset resolver and keys the result on the bare name.
    /// Issue 414 — a successful load reports zero failures (regression
    /// pin: no spurious diagnostics for valid profiles).
    #[test]
    fn issue_72_build_registry_loads_profiles_via_resolver() {
        use crate::asset::InMemoryResolver;
        use crate::color::{IccProfile, ProfileSpace};
        let sheet = parse_stylesheet(r#"@color-profile --press { src: url("press.icc"); }"#);
        let mut resolver = InMemoryResolver::new();
        resolver.add("press.icc", IccProfile::fogra39().bytes().to_vec());
        let (registry, failures) = super::build_color_profile_registry(&sheet, &resolver);
        assert_eq!(registry.len(), 1);
        assert_eq!(
            registry.get("press").map(IccProfile::profile_space),
            Some(ProfileSpace::Cmyk)
        );
        assert!(
            failures.is_empty(),
            "valid profile must report no failures; got {failures:?}"
        );
    }

    /// A failed asset fetch skips the rule and reports one structured
    /// [`super::ColorProfileLoadFailure`] with the `Fetch` kind —
    /// Issue 414 replaced the pre-414 `eprintln!`.
    #[test]
    fn issue_72_build_registry_skips_missing_assets() {
        use crate::asset::InMemoryResolver;
        let sheet =
            parse_stylesheet(r#"@color-profile --press { src: url("does-not-exist.icc"); }"#);
        let resolver = InMemoryResolver::new();
        let (registry, failures) = super::build_color_profile_registry(&sheet, &resolver);
        assert!(registry.is_empty());
        assert_eq!(failures.len(), 1, "one failure per failed rule");
        let f = &failures[0];
        assert_eq!(f.name, "press");
        assert_eq!(f.src, "does-not-exist.icc");
        assert_eq!(f.kind, super::ColorProfileFailureKind::Fetch);
        assert!(
            f.reason.starts_with("fetch failed: "),
            "fetch variant must be distinguishable in the reason; got {:?}",
            f.reason
        );
    }

    /// Issue 384 — an ICC `@color-profile` `src` carrying a percent-
    /// escaped space (`url(profil%20A.icc)`) must resolve the space-named
    /// profile file through the filesystem resolver. The decode lives in
    /// the resolver, shared with image and font loading.
    #[test]
    fn issue_384_icc_src_percent_decodes_via_filesystem() {
        use crate::asset::FilesystemResolver;
        use crate::color::IccProfile;
        let root = {
            let mut p = std::env::temp_dir();
            p.push(format!("otisk-icc-384-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        std::fs::write(root.join("profil A.icc"), IccProfile::fogra39().bytes()).unwrap();
        let resolver = FilesystemResolver::new(&root);
        let sheet = parse_stylesheet(r#"@color-profile --press { src: url("profil%20A.icc"); }"#);
        let (registry, failures) = super::build_color_profile_registry(&sheet, &resolver);
        assert_eq!(
            registry.len(),
            1,
            "space-named ICC must load; failures={failures:?}"
        );
        assert!(registry.contains_key("press"));
        assert!(failures.is_empty());
    }

    /// Issue 414 — bytes that fetch fine but fail ICC validation report
    /// the `IccParse` kind, distinguishable from the fetch variant.
    #[test]
    fn issue_414_build_registry_reports_icc_parse_failure() {
        use crate::asset::InMemoryResolver;
        let sheet = parse_stylesheet(r#"@color-profile --bad { src: url("bad.icc"); }"#);
        let mut resolver = InMemoryResolver::new();
        resolver.add("bad.icc", b"definitely not an ICC profile".to_vec());
        let (registry, failures) = super::build_color_profile_registry(&sheet, &resolver);
        assert!(registry.is_empty());
        assert_eq!(failures.len(), 1);
        let f = &failures[0];
        assert_eq!(f.name, "bad");
        assert_eq!(f.src, "bad.icc");
        assert_eq!(f.kind, super::ColorProfileFailureKind::IccParse);
        assert!(
            f.reason.starts_with("ICC parse failed: "),
            "parse variant must be distinguishable in the reason; got {:?}",
            f.reason
        );
    }

    #[test]
    fn registers_basic_pantone_spot() {
        let css = r#"
            @spot-color --pantone-185 {
                ink-name: "PANTONE 185 C";
                tint: 1;
                fallback: rgb(228, 0, 43);
            }
        "#;
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.spot_color_rules.len(), 1);
        let reg = build_spot_color_registry(&sheet, &icc());
        let ink = reg.get("pantone-185").expect("registered");
        assert_eq!(ink.name, "pantone-185");
        assert_eq!(ink.ink_name, "PANTONE 185 C");
        assert!((ink.tint - 1.0).abs() < 1e-6);
        assert_eq!(ink.fallback_rgb, Rgb::new(228, 0, 43));
        let [_c, m, y, _k] = ink.fallback_cmyk;
        assert!(m > 0.5, "magenta should be high for red, got {m}");
        assert!(y > 0.5, "yellow should be high for red, got {y}");
    }

    #[test]
    fn missing_spot_registers_nothing() {
        let css = "body { color: spot-color(--unknown); }";
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        assert!(reg.is_empty());
        assert!(reg.get("unknown").is_none());
    }

    #[test]
    fn duplicate_spot_last_wins() {
        let css = r#"
            @spot-color --silver {
                ink-name: "Silver";
                tint: 0.5;
                fallback: rgb(192, 192, 192);
            }
            @spot-color --silver {
                ink-name: "Silver 2";
                tint: 0.8;
                fallback: rgb(160, 160, 160);
            }
        "#;
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        let ink = reg.get("silver").unwrap();
        assert_eq!(ink.ink_name, "Silver 2");
        assert!((ink.tint - 0.8).abs() < 1e-6);
    }

    #[test]
    fn effective_tint_uses_default_when_omitted() {
        let css = r#"
            @spot-color --pantone-185 {
                ink-name: "PANTONE 185 C";
                tint: 0.7;
                fallback: rgb(228, 0, 43);
            }
        "#;
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        let no_override = Color::Spot {
            name: "pantone-185".to_owned(),
            tint: None,
            fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
        };
        assert_eq!(effective_tint(&no_override, &reg), Some(0.7));
        let with_override = Color::Spot {
            name: "pantone-185".to_owned(),
            tint: Some(0.25),
            fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
        };
        assert_eq!(effective_tint(&with_override, &reg), Some(0.25));
    }

    #[test]
    fn lookup_ink_resolves() {
        let css = r#"
            @spot-color --varnish {
                ink-name: "Varnish";
                tint: 0.4;
                fallback: rgb(220, 220, 220);
            }
        "#;
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        let color = Color::Spot {
            name: "varnish".to_owned(),
            tint: None,
            fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
        };
        let ink = lookup_ink(&color, &reg).expect("ink registered");
        assert_eq!(ink.ink_name, "Varnish");
    }

    #[test]
    fn resolve_spot_fallback_patches_unknown_keeps_declared() {
        let css = r#"
            @spot-color --silver {
                ink-name: "Silver";
                tint: 1;
                fallback: rgb(192, 192, 192);
            }
        "#;
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        let known = Color::Spot {
            name: "silver".to_owned(),
            tint: None,
            fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
        };
        let resolved = resolve_spot_fallback(&known, &reg);
        let Color::Spot { fallback, .. } = resolved else {
            panic!("expected Color::Spot");
        };
        assert_eq!(*fallback, Color::Rgb(Rgb::new(192, 192, 192)));

        let unknown = Color::Spot {
            name: "missing".to_owned(),
            tint: None,
            fallback: Box::new(Color::Rgb(Rgb::new(10, 20, 30))),
        };
        let resolved = resolve_spot_fallback(&unknown, &reg);
        let Color::Spot { fallback, .. } = resolved else {
            panic!("expected Color::Spot");
        };
        assert_eq!(*fallback, Color::Rgb(Rgb::new(10, 20, 30)));
    }

    #[test]
    fn cmyk_fallback_descriptor_round_trips() {
        let css = r#"
            @spot-color --warm-grey {
                ink-name: "Warm Grey";
                tint: 1;
                fallback: cmyk(0.0, 0.05, 0.10, 0.40);
            }
        "#;
        let sheet = parse_stylesheet(css);
        let reg = build_spot_color_registry(&sheet, &icc());
        let ink = reg.get("warm-grey").unwrap();
        let [c, m, y, k] = ink.fallback_cmyk;
        assert!((c - 0.0).abs() < 1e-3, "c got {c}");
        assert!((m - 0.05).abs() < 1e-3, "m got {m}");
        assert!((y - 0.10).abs() < 1e-3, "y got {y}");
        assert!((k - 0.40).abs() < 1e-3, "k got {k}");
    }
}
