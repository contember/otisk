//! Unit tests for the diagnostic surface (Issue 26).
//!
//! Covers:
//!
//! * The Fluent bundles parse and resolve their canonical entries
//!   (`bundle_en_resolves_font_not_found`, `bundle_cs_resolves_font_not_found`).
//! * Unknown locales fall back to English (`unknown_locale_falls_back_to_en`).
//! * Every `DiagCode` variant formats in every bundled locale
//!   (`every_code_formats_in_every_locale`).
//! * `Diagnostic` `Display` produces the canonical `[Wxxxx Sev] msg`
//!   form (`diagnostic_display_format`).
//! * `SourceSpan::from_offsets` reports line/column correctly
//!   (`source_span_line_column`).
//!
//! Pipeline-level diagnostic emission is covered in `pipeline_tests`.

use std::collections::BTreeMap;

use super::bundle::{LocaleBundle, BUILTIN_LOCALES};
use super::code::{DiagCode, DiagSeverity, Severity, Surface};
use super::i18n::Locale;
use super::{Diagnostic, SourceSpan};

fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn bundle_en_resolves_font_not_found() {
    let bundle = LocaleBundle::new("en");
    let msg = bundle.format(
        DiagCode::FontNotFound,
        &args(&[("family", "Acme Sans"), ("fallback", "GsEngine Default")]),
    );
    // The exact wording is fixed by `locales/en.ftl`; assert on the
    // load-bearing substrings (family + fallback + the English verb
    // "not found") so a copy-edit of the FTL doesn't break this test.
    assert!(
        msg.contains("Acme Sans"),
        "EN font-not-found must echo the family back; got {msg:?}"
    );
    assert!(
        msg.contains("GsEngine Default"),
        "EN font-not-found must echo the fallback; got {msg:?}"
    );
    assert!(
        msg.to_ascii_lowercase().contains("not found"),
        "EN font-not-found must read in English; got {msg:?}"
    );
}

#[test]
fn bundle_cs_resolves_font_not_found() {
    let bundle = LocaleBundle::new("cs");
    let msg = bundle.format(
        DiagCode::FontNotFound,
        &args(&[("family", "Acme Sans"), ("fallback", "GsEngine Default")]),
    );
    assert!(
        msg.contains("Acme Sans"),
        "CS font-not-found must echo the family back; got {msg:?}"
    );
    // Distinctively Czech word that the EN bundle would not contain.
    assert!(
        msg.contains("nebylo nalezeno"),
        "CS font-not-found must read in Czech; got {msg:?}"
    );
    assert_eq!(bundle.resolved_locale(), "cs");
}

#[test]
fn unknown_locale_falls_back_to_en() {
    let bundle = LocaleBundle::new("zz-ZZ");
    assert_eq!(
        bundle.resolved_locale(),
        "en",
        "unknown locale must resolve to en"
    );
    let msg = bundle.format(
        DiagCode::FontNotFound,
        &args(&[("family", "X"), ("fallback", "Y")]),
    );
    assert!(
        msg.to_ascii_lowercase().contains("not found"),
        "fallback must produce English wording; got {msg:?}"
    );
}

#[test]
fn locale_tag_with_region_resolves() {
    // `cs-CZ` → cs; `EN-US` (mixed case) → en.
    assert_eq!(LocaleBundle::new("cs-CZ").resolved_locale(), "cs");
    assert_eq!(LocaleBundle::new("EN-US").resolved_locale(), "en");
}

#[test]
fn every_code_formats_in_every_locale() {
    // The build already proves each bundle defines every id (the const
    // check in `bundle.rs`); this proves each one also formats, so a
    // message with an id but no value would fail here.
    for &locale in Locale::ALL {
        let bundle = LocaleBundle::for_locale(locale);
        assert_eq!(
            bundle.resolved_locale(),
            locale.as_bcp47(),
            "{locale:?} has no bundled .ftl; add it to BUILTIN_LOCALES"
        );
        for code in DiagCode::ALL {
            let msg = bundle.format(*code, &BTreeMap::new());
            assert!(
                !msg.is_empty()
                    && !msg.starts_with("<missing fluent id")
                    && !msg.starts_with("<fluent id"),
                "{locale:?} bundle has no message for {code}: got {msg:?}"
            );
        }
    }
}

#[test]
fn diagnostic_display_format() {
    let bundle = LocaleBundle::new("en");
    let diag = Diagnostic::from_code(
        DiagCode::FontNotFound,
        Severity::Warning,
        None,
        args(&[("family", "Acme"), ("fallback", "Fallback")]),
        &bundle,
    );
    let rendered = diag.to_string();
    assert!(
        rendered.starts_with("[W0004 Warning] "),
        "Display must emit the canonical prefix; got {rendered:?}"
    );
    assert!(
        rendered.contains("Acme"),
        "Display must include the localized message body; got {rendered:?}"
    );
}

#[test]
fn diagnostic_code_numeric_form() {
    assert_eq!(DiagCode::ParseHtml.code(), 1);
    assert_eq!(DiagCode::FontNotFound.code(), 4);
    assert_eq!(DiagCode::EmptyDocument.code(), 10);
    // The `Display` for `DiagCode` itself zero-pads and prefixes from
    // the code's default severity (Issue 422: `W` for Warning/Info).
    assert_eq!(format!("{}", DiagCode::FontNotFound), "W0004");
}

#[test]
fn source_span_line_column() {
    let source = "p { color: red }\nq { color: green }\n";
    // Offset of `q` in the second line. `q` is at byte 17 (after the
    // 16-byte first line + newline).
    let span = SourceSpan::from_offsets(source, 17, 18);
    assert_eq!(span.line, 2, "second line");
    assert_eq!(span.column, 1, "first column of line 2");

    // Offset at the start of the first line is (1, 1).
    let span0 = SourceSpan::from_offsets(source, 0, 1);
    assert_eq!(span0.line, 1);
    assert_eq!(span0.column, 1);

    // Out-of-range offsets clamp to the end of the source without panic.
    let huge = SourceSpan::from_offsets(source, u32::MAX, u32::MAX);
    assert!(huge.line >= 1, "must not panic; got {huge:?}");
}

// --- Issue 140: stable serialisation tests ----------------------------
//
// The public diagnostic vector ships on `RenderResult::diagnostics` and
// is part of the v1.0 surface. The tests below pin three load-bearing
// properties:
//
// 1. Every shipped code resolves consistently through `DiagCode::ALL`
//    (numeric ids strictly ascending, Fluent ids unique).
// 2. `Diagnostic`'s `Display` form is stable: `[Wxxxx Sev] message`
//    on line 1, optional `  help: …` on line 2. The exact byte form
//    is what CLI snapshot tests / IDE plugins parse — pinning it here
//    prevents accidental drift.
// 3. The `help` field is populated for every `DiagCode` that ships a
//    pointer, and the `DiagSeverity` alias is interchangeable with
//    `Severity`.

#[test]
fn diag_code_all_table_is_consistent() {
    // Every shipped variant appears exactly once in `DiagCode::ALL`,
    // numeric ids are strictly ascending starting at 1 (the spec
    // promises append-only numbering), and no two codes share a Fluent
    // id (they would share a message).
    let mut last_code = 0u32;
    let mut seen = std::collections::BTreeSet::new();
    let mut ids = std::collections::BTreeSet::new();
    for code in DiagCode::ALL {
        let n = code.code();
        assert!(
            n > last_code,
            "DiagCode::ALL must be strictly numerically ascending; \
             {code:?} (slot {n}) violates last={last_code}"
        );
        assert!(
            seen.insert(n),
            "DiagCode::ALL must list each variant exactly once; slot {n} duplicated"
        );
        assert!(
            ids.insert(code.fluent_id()),
            "DiagCode::{code:?} reuses Fluent id {:?}",
            code.fluent_id()
        );
        last_code = n;
    }
    // Sanity: at least the Phase-1 set must be present. Issue 252 adds
    // 3 SVG-specific codes (W0020, W0021, W0022 — see DEVIATIONS 42.7
    // closure) but the floor stays at 11 so a future code retirement
    // doesn't break the invariant.
    assert!(
        DiagCode::ALL.len() >= 11,
        "DiagCode::ALL must include every Phase-1 code; got {}",
        DiagCode::ALL.len()
    );
}

#[test]
fn diagnostic_display_serialises_stably_with_help() {
    // Pin the exact byte form of `Diagnostic`'s `Display`:
    //   [Wxxxx Sev] message
    //     help: <spec pointer>
    // — including the indent and the `help:` keyword. CLI consumers
    // and snapshot tests rely on this layout.
    let bundle = LocaleBundle::new("en");
    let diag = Diagnostic::from_code(
        DiagCode::InvalidColor,
        DiagCode::InvalidColor.default_severity(),
        None,
        args(&[("value", "rebecca"), ("property", "color")]),
        &bundle,
    );
    let rendered = diag.to_string();
    let lines: Vec<&str> = rendered.split('\n').collect();
    assert_eq!(
        lines.len(),
        2,
        "Display must emit exactly two lines when help is present; got {rendered:?}"
    );
    assert!(
        lines[0].starts_with("[W0007 Warning] "),
        "line 1 must carry the canonical prefix; got {:?}",
        lines[0]
    );
    assert!(
        lines[1].starts_with("  help: "),
        "line 2 must be the indented help line; got {:?}",
        lines[1]
    );
    assert!(
        lines[1].contains("CSS Color 4"),
        "help must point at the relevant spec; got {:?}",
        lines[1]
    );

    // Diagnostics without a help pointer must omit line 2.
    let empty = Diagnostic::from_code(
        DiagCode::EmptyDocument,
        DiagCode::EmptyDocument.default_severity(),
        None,
        std::collections::BTreeMap::new(),
        &bundle,
    );
    let rendered_empty = empty.to_string();
    assert!(
        !rendered_empty.contains("\n"),
        "Diagnostics whose code has no help() pointer must serialise as a single line; got {rendered_empty:?}"
    );
}

#[test]
fn diagnostic_vector_orders_by_code_when_sorted() {
    // Callers that want a deterministic display order can sort by
    // `code.code()` — the test pins that the numeric order matches the
    // declared `DiagCode::ALL` order so a stable-sort is enough.
    let bundle = LocaleBundle::new("en");
    let mut diags: Vec<Diagnostic> = DiagCode::ALL
        .iter()
        .rev() // emit in reverse, then sort
        .map(|code| {
            Diagnostic::from_code(
                *code,
                code.default_severity(),
                None,
                std::collections::BTreeMap::new(),
                &bundle,
            )
        })
        .collect();
    diags.sort_by_key(|d| d.code.code());

    let numeric: Vec<u32> = diags.iter().map(|d| d.code.code()).collect();
    let expected: Vec<u32> = DiagCode::ALL.iter().map(|c| c.code()).collect();
    assert_eq!(
        numeric, expected,
        "sorted by code.code(), the diagnostic vec must match DiagCode::ALL exactly — \
         this is the contract docs/diagnostic-codes.md generators rely on"
    );

    // The severity discriminant must serialise lower-case via `as_str`
    // (machine-readable form) and capitalised via `Display` (human
    // form). Pin both — JSON consumers parse the former, CLI users see
    // the latter.
    assert_eq!(Severity::Error.as_str(), "error");
    assert_eq!(Severity::Warning.as_str(), "warning");
    assert_eq!(Severity::Info.as_str(), "info");
    assert_eq!(format!("{}", Severity::Error), "Error");
    assert_eq!(format!("{}", Severity::Warning), "Warning");
    assert_eq!(format!("{}", Severity::Info), "Info");
}

#[test]
fn diag_severity_alias_round_trips() {
    // `DiagSeverity` is the long-form alias for `Severity`. Issue 140
    // adds it without removing the short name — they must be type-equal
    // so a call site can pick either.
    let s: Severity = Severity::Warning;
    let d: DiagSeverity = s;
    assert_eq!(
        s, d,
        "DiagSeverity must be a transparent alias for Severity"
    );
}

#[test]
fn every_code_has_help_or_explicit_none() {
    // Every `DiagCode` calls `help()` cleanly and the answer is either
    // a non-empty static string or an explicit `None`. The test fails
    // if a future maintainer adds a variant without an arm.
    for code in DiagCode::ALL {
        match code.help() {
            Some(s) => assert!(
                !s.is_empty(),
                "DiagCode::{code:?} must return a non-empty help string or None"
            ),
            None => { /* explicit opt-out is fine */ }
        }
    }
}

#[test]
fn surface_groups_match_documented_partitioning() {
    // Per `docs/diagnostic-codes.md` and the `DiagCode` rustdoc, codes
    // are partitioned by surface. Pin the partitioning so a code can't
    // silently switch group between releases.
    assert_eq!(DiagCode::ParseHtml.surface_group(), Surface::Parse);
    assert_eq!(DiagCode::ParseCss.surface_group(), Surface::Parse);
    assert_eq!(DiagCode::UnknownProperty.surface_group(), Surface::Cascade);
    assert_eq!(DiagCode::InvalidColor.surface_group(), Surface::Cascade);
    assert_eq!(
        DiagCode::PercentAgainstIndefinite.surface_group(),
        Surface::Cascade
    );
    assert_eq!(
        DiagCode::ResourceLimitExceeded.surface_group(),
        Surface::Layout
    );
    assert_eq!(DiagCode::OverflowTruncated.surface_group(), Surface::Layout);
    assert_eq!(DiagCode::EmptyDocument.surface_group(), Surface::Layout);
    assert_eq!(DiagCode::ImageLoadFailed.surface_group(), Surface::Layout);
    assert_eq!(DiagCode::FontNotFound.surface_group(), Surface::Emit);
    assert_eq!(
        DiagCode::FontFsTypeRestricted.surface_group(),
        Surface::Emit
    );
    // Issue 252 — SVG codes.
    assert_eq!(DiagCode::SvgParseError.surface_group(), Surface::Parse);
    assert_eq!(DiagCode::SvgFontLoadError.surface_group(), Surface::Emit);
    assert_eq!(
        DiagCode::SvgCmykColorDropped.surface_group(),
        Surface::Layout
    );
    // Issue 344 — dangling target-counter reference.
    assert_eq!(
        DiagCode::TargetCounterTargetNotFound.surface_group(),
        Surface::Layout
    );
    // Issue 414 — failed @color-profile load degrades cascade colour
    // resolution (color(--name …) → fallback).
    assert_eq!(
        DiagCode::ColorProfileLoadFailed.surface_group(),
        Surface::Cascade
    );
}

/// Issue 414 — registry pin for the new `W0030 ColorProfileLoadFailed`
/// code: numeric slot, fluent id, default severity, and both locale
/// bundles resolve a real (non-placeholder) message that interpolates
/// the profile name + reason. The `DiagCode::ALL`-driven tests above
/// already prove locale completeness generically; this pins the
/// specifics so the slot cannot silently shift.
#[test]
fn issue_414_color_profile_load_failed_registry_entry() {
    let code = DiagCode::ColorProfileLoadFailed;
    assert_eq!(code.code(), 30);
    // Issue 422: Display renders the severity-derived prefix — W0030
    // matches the canonical docs/diagnostic-codes.md row.
    assert_eq!(format!("{code}"), "W0030");
    assert_eq!(code.fluent_id(), "color-profile-load-failed");
    assert_eq!(code.default_severity(), Severity::Warning);
    assert!(code.help().is_some(), "W0030 must ship a help pointer");

    let want_args = args(&[
        ("name", "press"),
        ("src", "press.icc"),
        ("reason", "fetch failed: asset not found"),
    ]);
    for tag in ["en", "cs"] {
        let bundle = LocaleBundle::new(tag);
        let msg = bundle.format(code, &want_args);
        assert!(
            !msg.starts_with("<missing fluent id"),
            "{tag} bundle missing color-profile-load-failed; got {msg:?}"
        );
        assert!(
            msg.contains("press") && msg.contains("fetch failed: asset not found"),
            "{tag} message must interpolate name + reason; got {msg:?}"
        );
        assert!(
            msg.contains("color(--press"),
            "{tag} message must keep the color(--name …) fallback detail; got {msg:?}"
        );
    }
}

/// Issue 424 — registry pin for the new `W0031
/// ShadowRasterLimitExceeded` code: numeric slot, fluent id, default
/// severity, Emit surface, and both locale bundles resolve a real
/// (non-placeholder) message that interpolates the bitmap dims + cap.
/// The `DiagCode::ALL`-driven tests above already prove locale
/// completeness generically; this pins the specifics so the slot
/// cannot silently shift.
#[test]
fn issue_424_shadow_raster_limit_exceeded_registry_entry() {
    let code = DiagCode::ShadowRasterLimitExceeded;
    assert_eq!(code.code(), 31);
    assert_eq!(format!("{code}"), "W0031");
    assert_eq!(code.fluent_id(), "shadow-raster-limit-exceeded");
    assert_eq!(code.default_severity(), Severity::Warning);
    assert_eq!(code.surface_group(), Surface::Emit);
    assert!(code.help().is_some(), "W0031 must ship a help pointer");

    let want_args = args(&[("width", "6100"), ("height", "6040"), ("max", "4096")]);
    for tag in ["en", "cs"] {
        let bundle = LocaleBundle::new(tag);
        let msg = bundle.format(code, &want_args);
        assert!(
            !msg.starts_with("<missing fluent id"),
            "{tag} bundle missing shadow-raster-limit-exceeded; got {msg:?}"
        );
        assert!(
            msg.contains("6100") && msg.contains("6040") && msg.contains("4096"),
            "{tag} message must interpolate width + height + max; got {msg:?}"
        );
    }
}

#[test]
fn bundles_define_no_message_without_a_code() {
    // The build checks every code has a message; this checks the other
    // direction, so a retired or misspelt id cannot linger in a bundle.
    let ids: std::collections::BTreeSet<&str> =
        DiagCode::ALL.iter().map(DiagCode::fluent_id).collect();
    for (tag, ftl) in BUILTIN_LOCALES {
        for line in ftl.lines() {
            let Some((key, _)) = line.split_once(" = ") else {
                continue;
            };
            assert!(
                ids.contains(key),
                "{tag}.ftl defines {key:?}, which no DiagCode uses"
            );
        }
    }
}

// --- Issue 141: typed locale ----------------------------------------
//
// The tests below pin three load-bearing properties:
//
// 1. Every shipped `DiagCode` has a Czech message that is not the
//    English one, which catches the "forgot to translate; left the
//    English string" footgun the compile-time coverage check cannot.
// 2. A render driven by `Locale::Cs` produces Czech-language messages:
//    end-to-end smoke test that the typed enum threads through the
//    `RenderOptions::locale` → `LocaleBundle::for_locale` → pipeline
//    chain without dropping the locale on the floor.
// 3. `Locale` round-trips through its BCP-47 tag.

#[test]
fn issue_141_every_diag_code_has_czech_message() {
    let en = LocaleBundle::for_locale(Locale::En);
    let cs = LocaleBundle::for_locale(Locale::Cs);
    for code in DiagCode::ALL {
        let en = en.format(*code, &BTreeMap::new());
        let cs = cs.format(*code, &BTreeMap::new());
        assert_ne!(
            en, cs,
            "CS message for {code:?} must differ from EN; got identical {en:?}"
        );
    }
}

#[test]
fn issue_141_locale_cs_renders_czech_text() {
    // End-to-end: build a CS bundle through the typed entry point and
    // format a known-Czech diagnostic. The substring `"nebylo nalezeno"`
    // is the Czech for "was not found" — distinctively Czech (the EN
    // bundle would not contain it), so its presence proves the typed
    // locale routed through to the CS bundle.
    let bundle = LocaleBundle::for_locale(Locale::Cs);
    assert_eq!(
        bundle.resolved_locale(),
        "cs",
        "Locale::Cs must resolve to the cs FTL bundle"
    );
    let diag = Diagnostic::from_code(
        DiagCode::FontNotFound,
        Severity::Warning,
        None,
        args(&[("family", "Acme Sans"), ("fallback", "GsEngine Default")]),
        &bundle,
    );
    assert!(
        diag.message.contains("nebylo nalezeno"),
        "Locale::Cs render must produce Czech-language text; got {:?}",
        diag.message
    );
    assert!(
        diag.message.contains("Acme Sans"),
        "Czech message must still interpolate the family argument; got {:?}",
        diag.message
    );
}

#[test]
fn issue_141_locale_round_trips_through_bcp47() {
    // Round-trip: parse a BCP-47 string and convert back. Stable across
    // releases — `EngineBuilder::with_locale` and the otisk CLI rely on
    // this mapping.
    assert_eq!(Locale::from_bcp47("en"), Locale::En);
    assert_eq!(Locale::from_bcp47("cs"), Locale::Cs);
    assert_eq!(Locale::from_bcp47("CS"), Locale::Cs);
    assert_eq!(Locale::from_bcp47("cs-CZ"), Locale::Cs);
    assert_eq!(Locale::from_bcp47("en-US"), Locale::En);
    // Unknown tags fall back to English per `SPECIFICATION.md` §4.6.
    assert_eq!(Locale::from_bcp47("de"), Locale::En);
    assert_eq!(Locale::from_bcp47(""), Locale::En);
    // BCP-47 tag form of each locale is stable.
    assert_eq!(Locale::En.as_bcp47(), "en");
    assert_eq!(Locale::Cs.as_bcp47(), "cs");
}

/// `W0037`'s message names what still raises it (an `<image>`
/// production with no model, or a layer with no source) in every
/// locale, not the single-layer raster limit the engine has outgrown.
#[test]
fn w0037_message_names_the_shapes_that_still_raise_it() {
    for &locale in Locale::ALL {
        let msg = LocaleBundle::for_locale(locale)
            .format(DiagCode::MaskDeclarationIgnored, &BTreeMap::new());
        assert!(
            msg.contains("image-set(), cross-fade(), element()"),
            "{locale:?} W0037 must name the unmodelled <image> productions; got {msg:?}"
        );
        assert!(
            !msg.contains("single-layer") && !msg.contains("jednovrstv"),
            "{locale:?} W0037 must not claim only single-layer masks paint; got {msg:?}"
        );
    }
}

// --- Issue 422: capped-summary dedup, severity-prefixed Display, Czech
// closing quotes ---------------------------------------------------------
//
// Three diagnostics-quality fixes pinned below:
//
// 1. `emit_capped` dedups its truncation summary per *capped class*
//    (via the `CAPPED_CODE_ARG` marker), not per summary code — two
//    classes sharing `ResourceLimitExceeded` each get their own
//    summary.
// 2. `DiagCode`'s `Display` prefixes from the default severity (`E`
//    for Error-default, `W` otherwise) so rendered codes match the
//    canonical `docs/diagnostic-codes.md` table byte-for-byte.
// 3. Czech templates close `„…“` with U+201C, never ASCII `"`.

use super::{emit_capped, CAPPED_CODE_ARG};

/// Two diagnostic classes share the same summary code; when both
/// exceed their caps, each must surface its own truncation summary —
/// the second class's truncation must not be silenced by the first
/// class's summary (Issue 422 item 45).
#[test]
fn issue_422_emit_capped_summarizes_each_capped_class() {
    let cap = 3;
    let mut out = Vec::new();
    // Class A: UnknownProperty floods past the cap.
    for i in 0..cap + 5 {
        emit_capped(
            &mut out,
            Diagnostic::new(
                DiagCode::UnknownProperty,
                Severity::Warning,
                format!("unknown prop #{i}"),
            ),
            cap,
            DiagCode::ResourceLimitExceeded,
            || {
                Diagnostic::new(
                    DiagCode::ResourceLimitExceeded,
                    Severity::Warning,
                    "unknown-property flood truncated",
                )
            },
        );
    }
    // Class B: CalcUnsupportedProperty floods past the cap too — its
    // summary shares the ResourceLimitExceeded code with class A's.
    for i in 0..cap + 5 {
        emit_capped(
            &mut out,
            Diagnostic::new(
                DiagCode::CalcUnsupportedProperty,
                Severity::Warning,
                format!("calc drop #{i}"),
            ),
            cap,
            DiagCode::ResourceLimitExceeded,
            || {
                Diagnostic::new(
                    DiagCode::ResourceLimitExceeded,
                    Severity::Warning,
                    "calc-unsupported flood truncated",
                )
            },
        );
    }

    let summaries: Vec<&Diagnostic> = out
        .iter()
        .filter(|d| d.code == DiagCode::ResourceLimitExceeded)
        .collect();
    assert_eq!(
        summaries.len(),
        2,
        "each capped class must produce its own truncation summary; got {summaries:?}"
    );
    let marked: Vec<&str> = summaries
        .iter()
        .filter_map(|d| d.args.get(CAPPED_CODE_ARG).map(String::as_str))
        .collect();
    assert_eq!(
        marked,
        vec!["unknown-property", "calc-unsupported-property"],
        "summaries must carry the capped class's fluent id under CAPPED_CODE_ARG"
    );
    // The capped streams themselves stay at the cap.
    for class in [DiagCode::UnknownProperty, DiagCode::CalcUnsupportedProperty] {
        let n = out.iter().filter(|d| d.code == class).count();
        assert_eq!(n, cap, "{class:?} must be capped at {cap}; got {n}");
    }
}

/// Repeated overflow of a single class keeps emitting exactly one
/// summary — the per-class dedup must not regress the original
/// "one summary, not one per overflowing diagnostic" contract.
#[test]
fn issue_422_emit_capped_one_summary_per_class_on_repeated_overflow() {
    let cap = 2;
    let mut out = Vec::new();
    let mut factory_calls = 0usize;
    for i in 0..cap + 50 {
        emit_capped(
            &mut out,
            Diagnostic::new(
                DiagCode::ParseCss,
                Severity::Warning,
                format!("parse error #{i}"),
            ),
            cap,
            DiagCode::ResourceLimitExceeded,
            || {
                factory_calls += 1;
                Diagnostic::new(
                    DiagCode::ResourceLimitExceeded,
                    Severity::Warning,
                    "parse-css flood truncated",
                )
            },
        );
    }
    assert_eq!(
        factory_calls, 1,
        "summary_factory must run exactly once per capped class"
    );
    let summary_count = out
        .iter()
        .filter(|d| d.code == DiagCode::ResourceLimitExceeded)
        .count();
    assert_eq!(
        summary_count, 1,
        "repeated overflow of one class must yield exactly one summary"
    );
    assert_eq!(
        out.len(),
        cap + 1,
        "out must hold the capped diagnostics plus the single summary"
    );
}

/// `DiagCode`'s `Display` renders the severity-derived prefix: `E` for
/// the Error-default code, `W` for Warning- and Info-default codes —
/// matching the canonical `docs/diagnostic-codes.md` naming
/// (`W0022` is Info-default and the docs use `W`).
#[test]
fn issue_422_display_prefix_follows_default_severity() {
    // Error-default → E.
    assert_eq!(format!("{}", DiagCode::FontFsTypeRestricted), "E0005");
    // Warning-default → W.
    assert_eq!(format!("{}", DiagCode::ParseHtml), "W0001");
    assert_eq!(format!("{}", DiagCode::UnknownProperty), "W0003");
    assert_eq!(format!("{}", DiagCode::CalcUnsupportedProperty), "W0027");
    assert_eq!(format!("{}", DiagCode::ColorProfileLoadFailed), "W0030");
    // Info-default → W too (matching the docs' W0009 / W0010 / W0022 rows).
    assert_eq!(format!("{}", DiagCode::OverflowTruncated), "W0009");
    assert_eq!(format!("{}", DiagCode::EmptyDocument), "W0010");
    assert_eq!(format!("{}", DiagCode::SvgCmykColorDropped), "W0022");
}

/// Doc-sync: every code slug named in `docs/diagnostic-codes.md`
/// (backtick-wrapped `E####` / `W####`) is the `Display` form of a
/// shipped `DiagCode`, and every shipped code appears in the docs —
/// the docs table and the rendered form can't drift apart again.
#[test]
fn issue_422_display_matches_docs_table() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/diagnostic-codes.md"
    );
    let docs = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read docs/diagnostic-codes.md: {e}"));

    // Collect every backtick-wrapped `E####` / `W####` slug.
    let mut documented = std::collections::BTreeSet::new();
    for chunk in docs.split('`').skip(1).step_by(2) {
        let bytes = chunk.as_bytes();
        if bytes.len() == 5
            && (bytes[0] == b'E' || bytes[0] == b'W')
            && bytes[1..].iter().all(u8::is_ascii_digit)
        {
            documented.insert(chunk.to_owned());
        }
    }

    let rendered: std::collections::BTreeSet<String> =
        DiagCode::ALL.iter().map(|c| c.to_string()).collect();
    assert_eq!(
        documented, rendered,
        "docs/diagnostic-codes.md code slugs must match DiagCode Display byte-for-byte"
    );
}

/// Czech messages must close `„…“` spans with U+201C (ČSN 01 6910);
/// no ASCII `"` may appear anywhere in a CS message, and the
/// open/close counts must balance.
#[test]
fn issue_422_czech_templates_close_quotes_with_u201c() {
    let cs_ftl = include_str!("../locales/cs.ftl");
    for line in cs_ftl.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        assert!(
            !value.contains('"'),
            "cs.ftl entry {key} must not contain ASCII '\"'; got {value:?}"
        );
        assert_eq!(
            value.matches('„').count(),
            value.matches('“').count(),
            "cs.ftl entry {key} must balance „/“; got {value:?}"
        );
    }
}
