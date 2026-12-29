//! Issue 13 acceptance tests for CSS parsing + cascade.
//!
//! Covers the parser surface (typed `Property` variants, `!important`,
//! whitelist policy), the cascade rules (specificity, source order,
//! `!important` precedence), and determinism (`format_matched`
//! snapshot equality on two independent runs).
//!
//! The DOM under test comes from [`otisk_dom::parse_html`] so any
//! cascade-relevant regression in HTML parsing surfaces here too.

use crate::css::cascade::{cascade, format_matched, MatchedRules};
use crate::css::parse::{fold_bare_page_geometry, parse_stylesheet};
use crate::css::property::{DisplayValue, Property};
use crate::css::value::{CmykMode, Color, CssValue, KeywordValue, LengthUnit, LengthValue, Rgb};
use otisk_dom::{parse_html, Document, NodeId, NodeKind};

/// `name: inherit | initial | unset` parses to [`Property::CssWide`] under
/// the property's own name, so the keyword reaches the compute pass.
fn assert_css_wide_keywords(name: &str) {
    use crate::css::value::CssWideKeyword;
    for (src, keyword) in [
        ("inherit", CssWideKeyword::Inherit),
        ("initial", CssWideKeyword::Initial),
        ("unset", CssWideKeyword::Unset),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ {name}: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::CssWide {
                name: n,
                keyword: k,
            } if *n == name && *k == keyword => {}
            other => panic!("`{name}: {src}` should parse to CssWide, got {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

/// Find the first element with the given local tag name. Walks the
/// arena in document order; panics if no matching element exists.
fn element_by_tag(doc: &Document, tag: &str) -> NodeId {
    for (i, n) in doc.nodes().iter().enumerate() {
        if let NodeKind::Element { local_name, .. } = &n.kind {
            if &**local_name == tag {
                return NodeId(i as u32);
            }
        }
    }
    panic!("no <{tag}> in document");
}

/// Extract every matched property name for a given node, in cascade
/// sort order (lowest precedence first, highest last).
fn names_for(matched: &MatchedRules, id: NodeId) -> Vec<&str> {
    matched
        .get(&id)
        .map(|v| v.iter().map(|m| m.property.name()).collect())
        .unwrap_or_default()
}

// -----------------------------------------------------------------------------
// 1. parse: deliverable's CSS (h1 + p)
// -----------------------------------------------------------------------------

#[test]
fn parse_deliverable_h1_and_p() {
    let css = "h1 { font-size: 24pt; color: #cc0000; }";
    let sheet = parse_stylesheet(css);
    assert_eq!(sheet.rules.len(), 1, "exactly one rule");
    let rule = &sheet.rules[0];
    assert_eq!(rule.declarations.len(), 2);
    // Source order is deterministic — `font-size` first, `color` second.
    match &rule.declarations[0].property {
        Property::FontSize(CssValue::Length(l)) => {
            assert_eq!(l.value, 24.0);
            assert_eq!(l.unit, LengthUnit::Pt);
        }
        other => panic!("expected FontSize(Length 24pt), got {other:?}"),
    }
    match &rule.declarations[1].property {
        Property::Color(CssValue::Color(Color::Rgb(Rgb { r, g, b, .. }))) => {
            assert_eq!((*r, *g, *b), (0xcc, 0x00, 0x00));
        }
        other => panic!("expected Color #cc0000, got {other:?}"),
    }
    assert!(!rule.declarations[0].important);
    assert!(!rule.declarations[1].important);
}

// -----------------------------------------------------------------------------
// 2. !important
// -----------------------------------------------------------------------------

#[test]
fn parse_important_flag() {
    let sheet = parse_stylesheet("p { color: red !important; }");
    assert_eq!(sheet.rules.len(), 1);
    let decl = &sheet.rules[0].declarations[0];
    assert!(decl.important, "!important must be preserved");
    match &decl.property {
        Property::Color(CssValue::Color(Color::Rgb(Rgb { r, g, b, .. }))) => {
            assert_eq!((*r, *g, *b), (255, 0, 0));
        }
        other => panic!("expected Color red, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 3. Specificity tie-break: .foo beats p
// -----------------------------------------------------------------------------

#[test]
fn specificity_class_beats_tag() {
    let html = r#"<p class="foo">x</p>"#;
    let doc = parse_html(html);
    // Two rules, same property, different specificity.
    let sheet = parse_stylesheet("p { color: red; } .foo { color: blue; }");
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let bucket = matched.get(&p_id).expect("p in matched");
    assert_eq!(bucket.len(), 2, "both rules match the same element");
    // Winner is the *last* entry post-sort.
    let winner = bucket.last().unwrap();
    let Property::Color(CssValue::Color(Color::Rgb(rgb))) = &winner.property else {
        panic!("winner is not a color: {winner:?}")
    };
    assert_eq!(
        *rgb,
        Rgb::new(0, 0, 255),
        "blue (.foo) must win over red (p)"
    );
    // The losing entry is `red`.
    let Property::Color(CssValue::Color(Color::Rgb(loser_rgb))) = &bucket[0].property else {
        panic!("loser is not a color")
    };
    assert_eq!(*loser_rgb, Rgb::new(255, 0, 0));
}

// -----------------------------------------------------------------------------
// 4. Same-specificity source order: later wins
// -----------------------------------------------------------------------------

#[test]
fn source_order_later_wins() {
    let html = "<p>x</p>";
    let doc = parse_html(html);
    let sheet = parse_stylesheet("p { color: red; } p { color: blue; }");
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let bucket = matched.get(&p_id).expect("p in matched");
    let winner = bucket.last().unwrap();
    let Property::Color(CssValue::Color(Color::Rgb(rgb))) = &winner.property else {
        panic!("winner not a color")
    };
    assert_eq!(*rgb, Rgb::new(0, 0, 255), "later p color:blue must win");
    // Source order on the winner must be 1 (second rule).
    assert_eq!(winner.key.source_order, 1);
}

// -----------------------------------------------------------------------------
// 5. !important beats higher non-important specificity
// -----------------------------------------------------------------------------

#[test]
fn important_beats_higher_specificity() {
    let html = r#"<p class="foo">x</p>"#;
    let doc = parse_html(html);
    // .foo has higher specificity (class beats type) but `p` carries
    // `!important`. CSS Cascade §6.4 puts important above non-important
    // within the same origin.
    let sheet = parse_stylesheet("p { color: red !important; } .foo { color: blue; }");
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let bucket = matched.get(&p_id).expect("p in matched");
    let winner = bucket.last().unwrap();
    assert!(winner.key.important, "winner must be the !important decl");
    let Property::Color(CssValue::Color(Color::Rgb(rgb))) = &winner.property else {
        panic!("winner not a color")
    };
    assert_eq!(*rgb, Rgb::new(255, 0, 0), "!important red must win");
}

// -----------------------------------------------------------------------------
// 6. Unknown property still records, others still work
// -----------------------------------------------------------------------------

#[test]
fn unknown_property_records_and_does_not_break() {
    let html = "<p>x</p>";
    let doc = parse_html(html);
    let sheet = parse_stylesheet("p { wibble: 12px; color: green; }");
    assert_eq!(sheet.rules.len(), 1);
    assert_eq!(sheet.rules[0].declarations.len(), 2);
    // First declaration parses as Unknown.
    match &sheet.rules[0].declarations[0].property {
        Property::Unknown { name, raw } => {
            assert_eq!(name.as_str(), "wibble");
            assert!(raw.contains("12px"), "raw must echo the source: {raw:?}");
        }
        other => panic!("expected Unknown(wibble), got {other:?}"),
    }
    // Second is the recognised color declaration.
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let names = names_for(&matched, p_id);
    assert!(names.contains(&"wibble"), "unknown still in cascade output");
    assert!(names.contains(&"color"), "known still in cascade output");
}

// -----------------------------------------------------------------------------
// 7. Determinism: two cascades over byte-equal input snapshot-equal
// -----------------------------------------------------------------------------

#[test]
fn cascade_is_deterministic() {
    let html = r#"<div><h1 id="t">A</h1><p class="lead">B</p><p>C</p></div>"#;
    let css = r#"
        h1 { font-size: 24pt; color: #cc0000; }
        p { color: red; margin: 0; }
        .lead { font-weight: 700; }
        #t { color: black !important; }
    "#;
    let doc1 = parse_html(html);
    let sheet1 = parse_stylesheet(css);
    let matched1 = cascade(&doc1, &sheet1);

    let doc2 = parse_html(html);
    let sheet2 = parse_stylesheet(css);
    let matched2 = cascade(&doc2, &sheet2);

    let snap1 = format_matched(&doc1, &matched1);
    let snap2 = format_matched(&doc2, &matched2);
    assert_eq!(
        snap1, snap2,
        "byte-equal input must yield byte-equal cascade"
    );
    assert!(
        !snap1.is_empty(),
        "snapshot must contain at least one matched declaration"
    );
}

// -----------------------------------------------------------------------------
// 8. Multi-rule cascade walks every element
// -----------------------------------------------------------------------------

#[test]
fn cascade_visits_each_element_independently() {
    let html = "<h1>A</h1><p>B</p>";
    let doc = parse_html(html);
    let sheet = parse_stylesheet("h1 { font-size: 24pt; } p { color: red; }");
    let matched = cascade(&doc, &sheet);
    let h1_id = element_by_tag(&doc, "h1");
    let p_id = element_by_tag(&doc, "p");
    // <h1> sees only the font-size declaration.
    let h1_names = names_for(&matched, h1_id);
    assert_eq!(h1_names, vec!["font-size"]);
    // <p> sees only the color declaration.
    let p_names = names_for(&matched, p_id);
    assert_eq!(p_names, vec!["color"]);
}

// -----------------------------------------------------------------------------
// 9. CSS-wide keywords keep parsing (regression coverage)
// -----------------------------------------------------------------------------

/// A CSS-wide keyword as the whole value of a modelled property parses to
/// [`Property::CssWide`] under the property's canonical name, before the
/// property's own grammar sees it. Anything else keeps its old path.
#[test]
fn css_wide_keyword_parses_to_css_wide() {
    use crate::css::value::CssWideKeyword;
    let sheet = parse_stylesheet(
        "p {
            color: inherit;
            block-size: UNSET;
            orphans: initial !important;
            no-such-property: inherit;
            --brand: inherit;
            margin: inherit 2pt;
        }",
    );
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls[0].property,
        Property::CssWide {
            name: "color",
            keyword: CssWideKeyword::Inherit
        }
    );
    // An alias records the name its typed declaration reports.
    assert_eq!(
        decls[1].property,
        Property::CssWide {
            name: "height",
            keyword: CssWideKeyword::Unset
        }
    );
    assert_eq!(
        decls[2].property,
        Property::CssWide {
            name: "orphans",
            keyword: CssWideKeyword::Initial
        }
    );
    assert!(decls[2].important);
    assert_eq!(decls[3].property.name(), "no-such-property");
    assert!(matches!(&decls[3].property, Property::Unknown { .. }));
    assert_eq!(decls[4].property.name(), "--brand");
    assert!(matches!(
        &decls[4].property,
        Property::CustomProperty { .. }
    ));
    // A CSS-wide keyword is only valid on its own (CSS Cascade 4 §7.3).
    assert_eq!(decls.len(), 5, "`margin: inherit 2pt` must be dropped");
}

// -----------------------------------------------------------------------------
// 10. Specificity numeric ordering matches the selectors crate (id > class > tag)
// -----------------------------------------------------------------------------

#[test]
fn specificity_id_beats_class_beats_tag() {
    let html = r#"<p id="x" class="foo">y</p>"#;
    let doc = parse_html(html);
    let sheet = parse_stylesheet("p { color: red; } .foo { color: blue; } #x { color: green; }");
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let bucket = matched.get(&p_id).expect("p in matched");
    assert_eq!(bucket.len(), 3, "all three rules match");
    // Winner is the #x rule → green.
    let winner = bucket.last().unwrap();
    let Property::Color(CssValue::Color(Color::Rgb(rgb))) = &winner.property else {
        panic!()
    };
    assert_eq!(*rgb, Rgb::new(0, 128, 0));
    // Confirm specificities sort the way we claim: tag < class < id.
    let mut specs: Vec<u32> = bucket.iter().map(|m| m.key.specificity.0).collect();
    let original = specs.clone();
    specs.sort_unstable();
    assert_eq!(
        original, specs,
        "bucket must already be in ascending specificity"
    );
    assert!(
        specs[0] < specs[1] && specs[1] < specs[2],
        "tag < class < id"
    );
}

// -----------------------------------------------------------------------------
// 11. `display` parses as the typed `Property::Display(DisplayValue::*)`
//     variant (Issue 15 cleanup — was `Property::Unknown` before).
// -----------------------------------------------------------------------------

#[test]
fn display_parses_as_typed_property() {
    // Issue 36 promoted `flex` (and `inline-flex`) from
    // `DisplayValue::Other` to first-class variants; Issue 438 did the
    // same for `grid` / `inline-grid`. The unknown-keyword fallback is
    // exercised below with `ruby`, which is still out of scope.
    let sheet = parse_stylesheet(
        "a {display:block} b{display:inline} c{display:inline-block} d{display:none} \
         e{display:flex} f{display:inline-flex} g{display:grid} h{display:inline-grid} \
         i{display:ruby}",
    );
    let kinds: Vec<DisplayValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::Display(v) => v.clone(),
            other => panic!("expected Display, got {other:?}"),
        })
        .collect();
    assert!(matches!(kinds[0], DisplayValue::Block));
    assert!(matches!(kinds[1], DisplayValue::Inline));
    assert!(matches!(kinds[2], DisplayValue::InlineBlock));
    assert!(matches!(kinds[3], DisplayValue::None_));
    assert!(matches!(kinds[4], DisplayValue::Flex));
    assert!(matches!(kinds[5], DisplayValue::InlineFlex));
    assert!(matches!(kinds[6], DisplayValue::Grid));
    assert!(matches!(kinds[7], DisplayValue::InlineGrid));
    // Unknown idents survive verbatim in `Other` so Issue 26 can diagnose.
    match &kinds[8] {
        DisplayValue::Other(s) => assert_eq!(s.as_str(), "ruby"),
        other => panic!("expected Other(ruby), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 11b. Issue 35: `break-before` / `break-after` parse into the typed
//     `BreakValue` enum (`Auto` / `Page`). Drives the multi-page
//     page-break loop.
// -----------------------------------------------------------------------------

use crate::css::property::BreakValue;

#[test]
fn break_before_and_break_after_parse_as_typed_property() {
    // Five rules: auto (initial), page (the force-break path), every
    // other CSS Fragmentation 3 keyword that forces a break (`always`,
    // `left`, `right`, `recto`, `verso`), and `avoid` — which Issue
    // 37 lifted from "collapses to Auto" to its own
    // [`BreakValue::Avoid`] variant (recorded but currently not
    // honoured by the flow loop; see the type's docstring).
    let sheet = parse_stylesheet(
        "a { break-before: auto; } \
         b { break-before: page; } \
         c { break-after: always; } \
         d { break-after: avoid; } \
         e { break-before: left; }",
    );
    let mut values: Vec<(&str, BreakValue)> = Vec::new();
    for r in &sheet.rules {
        for d in &r.declarations {
            match &d.property {
                Property::BreakBefore(v) => values.push(("break-before", *v)),
                Property::BreakAfter(v) => values.push(("break-after", *v)),
                other => panic!("expected BreakBefore/BreakAfter, got {other:?}"),
            }
        }
    }
    assert_eq!(values.len(), 5);
    assert!(matches!(values[0], ("break-before", BreakValue::Auto)));
    assert!(matches!(values[1], ("break-before", BreakValue::Page)));
    // `always` is a synonym for `page` in the basic flow (Phase 2 has
    // no column / region context).
    assert!(matches!(values[2], ("break-after", BreakValue::Page)));
    // `avoid` parses to the typed [`BreakValue::Avoid`] post Issue 37.
    assert!(matches!(values[3], ("break-after", BreakValue::Avoid)));
    // `left` (CSS Fragmentation 3 §3) is a forced break.
    assert!(matches!(values[4], ("break-before", BreakValue::Page)));
}

// -----------------------------------------------------------------------------
// 12. Issue 33: absolute print length units (`mm`, `cm`, `in`, `pc`)
// -----------------------------------------------------------------------------
//
// The parser must accept these four absolute units in addition to the
// Phase 1 set (`px`, `pt`, `em`, `rem`). Their resolution to points
// lives in `style::computed::compute::resolve_length_pt`, exercised
// indirectly by every Issue 33 integration test in `pipeline_tests.rs`.

#[test]
fn absolute_print_units_parse_into_typed_length() {
    // One declaration per unit; the parser must surface the matching
    // `LengthUnit::*` variant without falling through to `Property::Unknown`.
    let sheet = parse_stylesheet("a{padding:10mm} b{padding:2cm} c{padding:1in} d{padding:6pc}");
    let units: Vec<LengthUnit> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::Padding(CssValue::Length(l)) => l.unit,
            other => panic!("expected Padding(Length), got {other:?}"),
        })
        .collect();
    assert_eq!(
        units,
        [
            LengthUnit::Mm,
            LengthUnit::Cm,
            LengthUnit::In,
            LengthUnit::Pc
        ]
    );
}

// -----------------------------------------------------------------------------
// 13. Issue 34: `@page { ... }` rule support (size + margins)
// -----------------------------------------------------------------------------
//
// The parser must recognise `@page` at the rule-list level, parse the
// `size` and `margin` (+ longhand) descriptors, ignore any selector
// after `@page`, and recover gracefully from malformed input. All point
// values below are derived from CSS Values 3 §6.1 ratios — `mm × 72/25.4`,
// `in × 72`, `pc × 12`, `px × 0.75`.

use otisk_geom::{Margins, Orientation, PageSize};

#[test]
fn page_rule_named_size_keyword_lands() {
    let sheet = parse_stylesheet("@page { size: A3; }");
    assert_eq!(sheet.page_rules.len(), 1, "exactly one @page rule");
    let p = &sheet.page_rules[0];
    assert_eq!(p.size, Some(PageSize::A3));
    assert_eq!(p.orientation, None);
    assert!(!p.declares_any_margin(), "no margin side declared");
}

#[test]
fn page_rule_size_named_plus_orientation_either_order() {
    // CSS-Paged-Media-3 §4 allows the orientation keyword to precede
    // OR follow the size keyword. Both spellings must produce the same
    // parsed pair.
    let a = parse_stylesheet("@page { size: A4 landscape; }");
    let b = parse_stylesheet("@page { size: landscape A4; }");
    assert_eq!(a.page_rules[0].size, Some(PageSize::A4));
    assert_eq!(a.page_rules[0].orientation, Some(Orientation::Landscape));
    assert_eq!(b.page_rules[0].size, a.page_rules[0].size);
    assert_eq!(b.page_rules[0].orientation, a.page_rules[0].orientation);
}

#[test]
fn page_rule_size_lone_orientation_is_accepted() {
    // `size: landscape;` alone (no named size) parses as orientation-
    // only — the pipeline's precedence stack still produces an A4
    // default for the size half.
    let sheet = parse_stylesheet("@page { size: landscape; }");
    assert_eq!(sheet.page_rules[0].size, None);
    assert_eq!(
        sheet.page_rules[0].orientation,
        Some(Orientation::Landscape)
    );
}

#[test]
fn page_rule_size_custom_two_lengths() {
    let sheet = parse_stylesheet("@page { size: 210mm 297mm; }");
    // 210 mm × 72 / 25.4 = 595.275… ; 297 mm × 72 / 25.4 = 841.889…
    match sheet.page_rules[0].size {
        Some(PageSize::Custom {
            width_pt,
            height_pt,
        }) => {
            assert!((width_pt - 595.2756).abs() < 1e-3);
            assert!((height_pt - 841.8898).abs() < 1e-3);
        }
        other => panic!("expected Custom from two lengths; got {other:?}"),
    }
    assert_eq!(sheet.page_rules[0].orientation, None);
}

#[test]
fn page_rule_margin_one_value_fills_all_four_sides() {
    let sheet = parse_stylesheet("@page { margin: 20mm; }");
    let p = &sheet.page_rules[0];
    // 20 mm × 72 / 25.4 ≈ 56.6929 pt.
    let expected = 20.0_f32 * 72.0 / 25.4;
    for side in [p.margin_top, p.margin_right, p.margin_bottom, p.margin_left] {
        let v = side.expect("shorthand sets all four sides");
        assert!((v - expected).abs() < 1e-3);
    }
}

#[test]
fn page_rule_margin_two_values_axis_split() {
    let sheet = parse_stylesheet("@page { margin: 15mm 20mm; }");
    let p = &sheet.page_rules[0];
    let top_bottom = 15.0_f32 * 72.0 / 25.4;
    let right_left = 20.0_f32 * 72.0 / 25.4;
    assert!((p.margin_top.unwrap() - top_bottom).abs() < 1e-3);
    assert!((p.margin_bottom.unwrap() - top_bottom).abs() < 1e-3);
    assert!((p.margin_right.unwrap() - right_left).abs() < 1e-3);
    assert!((p.margin_left.unwrap() - right_left).abs() < 1e-3);
}

#[test]
fn page_rule_margin_three_and_four_value_forms() {
    // Three values → top, right/left, bottom.
    let s3 = parse_stylesheet("@page { margin: 10mm 20mm 30mm; }");
    let p3 = &s3.page_rules[0];
    let t = 10.0_f32 * 72.0 / 25.4;
    let rl = 20.0_f32 * 72.0 / 25.4;
    let b = 30.0_f32 * 72.0 / 25.4;
    assert!((p3.margin_top.unwrap() - t).abs() < 1e-3);
    assert!((p3.margin_right.unwrap() - rl).abs() < 1e-3);
    assert!((p3.margin_bottom.unwrap() - b).abs() < 1e-3);
    assert!((p3.margin_left.unwrap() - rl).abs() < 1e-3);
    // Four values → top, right, bottom, left.
    let s4 = parse_stylesheet("@page { margin: 1in 2in 3in 4in; }");
    let p4 = &s4.page_rules[0];
    assert!((p4.margin_top.unwrap() - 72.0).abs() < 1e-3);
    assert!((p4.margin_right.unwrap() - 144.0).abs() < 1e-3);
    assert!((p4.margin_bottom.unwrap() - 216.0).abs() < 1e-3);
    assert!((p4.margin_left.unwrap() - 288.0).abs() < 1e-3);
}

#[test]
fn page_rule_margin_longhands_patch_individual_sides() {
    // Issue 415 — the longhands write only their own side; the
    // undeclared sides stay `None` so they cascade from a
    // lower-specificity rule at resolve time (UA default only as the
    // final base — the parser no longer fills them from
    // `Margins::DEFAULT`).
    let sheet = parse_stylesheet("@page { margin-top: 10mm; margin-bottom: 5mm; }");
    let p = &sheet.page_rules[0];
    assert!((p.margin_top.unwrap() - (10.0 * 72.0 / 25.4)).abs() < 1e-3);
    assert!((p.margin_bottom.unwrap() - (5.0 * 72.0 / 25.4)).abs() < 1e-3);
    // Right + left were never declared → `None` (the resolver
    // inherits them; the parser must not pre-fill the UA default).
    assert_eq!(p.margin_right, None);
    assert_eq!(p.margin_left, None);
}

#[test]
fn issue_415_fold_bare_page_geometry_unions_default_rules() {
    // (a) `@page { size: A5 } @page { margin: 10mm }` — the two
    // Default-bucket rules union per declaration: the folded base
    // geometry carries A5 AND the 10 mm margins.
    let sheet = parse_stylesheet("@page { size: A5; } @page { margin: 10mm; }");
    let (size, orientation, margins) = fold_bare_page_geometry(&sheet.page_rules);
    assert_eq!(size, Some(PageSize::A5), "size: A5 must survive");
    assert_eq!(orientation, None);
    let m = margins.expect("margins declared");
    let expected = 10.0_f32 * 72.0 / 25.4;
    for v in [m.top, m.right, m.bottom, m.left] {
        assert!((v - expected).abs() < 1e-3, "margin must fold to 10 mm");
    }
}

#[test]
fn issue_415_fold_bare_page_geometry_fills_unset_sides_from_ua_default() {
    // A longhand-only bare rule: the declared side folds in, the
    // other three take the UA default as the final base (there is no
    // lower-specificity rule below the bare bucket).
    let sheet = parse_stylesheet("@page { margin-left: 20mm; }");
    let (_, _, margins) = fold_bare_page_geometry(&sheet.page_rules);
    let m = margins.expect("one side declared");
    assert!((m.left - (20.0 * 72.0 / 25.4)).abs() < 1e-3);
    assert_eq!(m.top.to_bits(), Margins::DEFAULT.top.to_bits());
    assert_eq!(m.right.to_bits(), Margins::DEFAULT.right.to_bits());
    assert_eq!(m.bottom.to_bits(), Margins::DEFAULT.bottom.to_bits());
}

#[test]
fn issue_415_fold_bare_page_geometry_ignores_pseudo_class_rules() {
    // `:first` belongs to a higher-specificity bucket — it must not
    // leak into the bare-bucket base fold (it's applied per page by
    // the at-page resolver instead).
    let sheet = parse_stylesheet("@page { margin: 10mm; } @page :first { margin-top: 50mm; }");
    let (_, _, margins) = fold_bare_page_geometry(&sheet.page_rules);
    let m = margins.expect("bare rule declared margins");
    let expected = 10.0_f32 * 72.0 / 25.4;
    assert!(
        (m.top - expected).abs() < 1e-3,
        ":first margin-top must not fold into the base"
    );
}

#[test]
fn page_rule_size_and_margin_combined() {
    // The deliverable example from the issue spec.
    let sheet = parse_stylesheet("@page { size: A3 landscape; margin: 15mm 20mm; }");
    let p = &sheet.page_rules[0];
    assert_eq!(p.size, Some(PageSize::A3));
    assert_eq!(p.orientation, Some(Orientation::Landscape));
    assert!((p.margin_top.unwrap() - (15.0 * 72.0 / 25.4)).abs() < 1e-3);
    assert!((p.margin_right.unwrap() - (20.0 * 72.0 / 25.4)).abs() < 1e-3);
}

#[test]
fn page_rule_pseudo_class_selectors_parse() {
    // Issue 50 — the three pseudo-class selectors land as typed
    // `PageSelector` variants. Named pages (`@page named { … }`, CSS
    // Paged Media 3 §3.3) carry their name next to the selector.
    use crate::css::PageSelector;
    let first = parse_stylesheet("@page :first { size: letter; }");
    let left = parse_stylesheet("@page :left { size: letter; }");
    let right = parse_stylesheet("@page :right { size: letter; }");
    let bare = parse_stylesheet("@page { size: letter; }");
    let named = parse_stylesheet("@page named { size: letter; }");
    assert_eq!(first.page_rules.len(), 1);
    assert_eq!(first.page_rules[0].selector, PageSelector::First);
    assert_eq!(first.page_rules[0].size, Some(PageSize::Letter));
    assert_eq!(left.page_rules.len(), 1);
    assert_eq!(left.page_rules[0].selector, PageSelector::Left);
    assert_eq!(right.page_rules.len(), 1);
    assert_eq!(right.page_rules[0].selector, PageSelector::Right);
    assert_eq!(bare.page_rules.len(), 1);
    assert_eq!(bare.page_rules[0].selector, PageSelector::Default);
    assert_eq!(bare.page_rules[0].name, None);
    assert_eq!(named.page_rules.len(), 1);
    assert_eq!(named.page_rules[0].selector, PageSelector::Default);
    assert_eq!(named.page_rules[0].name.as_deref(), Some("named"));
    assert_eq!(named.page_rules[0].size, Some(PageSize::Letter));
    assert_eq!(named.invalid_page_preludes, 0);
}

#[test]
fn page_rule_named_page_with_pseudo_class_parses() {
    // CSS Paged Media 3 §3.3 — a page name combines with a pseudo-class
    // (`@page cover:first`); the name is case-sensitive.
    use crate::css::PageSelector;
    let sheet = parse_stylesheet("@page Cover:first { size: A5; } @page back:left { size: A6; }");
    assert_eq!(sheet.page_rules.len(), 2);
    assert_eq!(sheet.page_rules[0].name.as_deref(), Some("Cover"));
    assert_eq!(sheet.page_rules[0].selector, PageSelector::First);
    assert_eq!(sheet.page_rules[1].name.as_deref(), Some("back"));
    assert_eq!(sheet.page_rules[1].selector, PageSelector::Left);
    assert_eq!(sheet.invalid_page_preludes, 0);
}

#[test]
fn page_rule_reserved_or_malformed_names_drop_the_rule() {
    // `auto` and the CSS-wide keywords cannot name a page; a name
    // followed by anything but one pseudo-class is out of scope.
    for css in [
        "@page auto { size: A5; }",
        "@page inherit { size: A5; }",
        "@page cover back { size: A5; }",
        "@page cover:blank { size: A5; }",
        "@page cover, back { size: A5; }",
    ] {
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.page_rules.len(), 0, "{css} must be dropped");
        assert_eq!(sheet.invalid_page_preludes, 1, "{css} must warn");
    }
}

#[test]
fn bare_page_geometry_ignores_named_rules() {
    // A named rule applies only to pages of its name, so it never
    // feeds the bare base geometry.
    let sheet = parse_stylesheet("@page { size: A4; } @page cover { size: A5; margin: 5mm; }");
    let (size, _, margins) = crate::css::fold_bare_page_geometry(&sheet.page_rules);
    assert_eq!(size, Some(PageSize::A4));
    assert_eq!(margins, None);
}

#[test]
fn page_rule_unsupported_selector_drops_rule_with_warning() {
    // Issue 50 acceptance — `@page :nth-child(2)` and other
    // unsupported preludes drop the rule and pump one
    // `invalid_page_preludes` count. The parser keeps going (the
    // next rule still applies).
    let sheet = parse_stylesheet("@page :nth-child(2) { size: A3; } @page { size: A4; }");
    assert_eq!(sheet.page_rules.len(), 1, "the bad rule was dropped");
    assert_eq!(sheet.page_rules[0].size, Some(PageSize::A4));
    assert_eq!(sheet.invalid_page_preludes, 1);
}

#[test]
fn page_rule_blank_pseudo_class_is_unsupported() {
    // Issue 50 — `:blank` is Phase 4; Phase 3 drops the rule with a
    // parse warning.
    let sheet = parse_stylesheet("@page :blank { size: letter; }");
    assert_eq!(sheet.page_rules.len(), 0);
    assert_eq!(sheet.invalid_page_preludes, 1);
}

#[test]
fn page_rule_selector_list_is_unsupported() {
    // Issue 50 — comma-separated selector lists (`@page :left,
    // :right { … }`) are not supported in Phase 3; the rule drops.
    let sheet = parse_stylesheet("@page :left, :right { size: legal; }");
    assert_eq!(sheet.page_rules.len(), 0);
    assert_eq!(sheet.invalid_page_preludes, 1);
}

#[test]
fn page_rule_named_size_is_case_insensitive() {
    let sheet = parse_stylesheet("@page { size: a4 LANDSCAPE; }");
    assert_eq!(sheet.page_rules[0].size, Some(PageSize::A4));
    assert_eq!(
        sheet.page_rules[0].orientation,
        Some(Orientation::Landscape)
    );
}

#[test]
fn page_rule_bad_size_value_does_not_break_other_declarations() {
    // The bad `size: foobar` declaration is dropped per CSS error
    // recovery, but the `margin:` declaration that follows still
    // applies. Bumping the test of Issue 26's diagnostic surface lives
    // in `pipeline_tests.rs`; here we just verify recovery.
    let sheet = parse_stylesheet("@page { size: foobar; margin: 10mm; }");
    assert_eq!(sheet.page_rules.len(), 1);
    let p = &sheet.page_rules[0];
    assert_eq!(p.size, None, "bad size value must drop");
    let top = p.margin_top.expect("margin survives the bad neighbour");
    let expected = 10.0_f32 * 72.0 / 25.4;
    assert!((top - expected).abs() < 1e-3);
}

#[test]
fn other_rules_around_page_still_parse() {
    let sheet = parse_stylesheet(
        "body { font-size: 12pt; } @page { size: A4; margin: 25mm; } p { color: red; }",
    );
    assert_eq!(sheet.rules.len(), 2, "qualified rules survive @page");
    assert_eq!(sheet.page_rules.len(), 1);
    assert_eq!(sheet.page_rules[0].size, Some(PageSize::A4));
}

#[test]
fn page_rule_parsing_is_deterministic() {
    let css = "@page { size: A3 landscape; margin: 15mm 20mm 25mm 30mm; }";
    let a = parse_stylesheet(css);
    let b = parse_stylesheet(css);
    assert_eq!(a.page_rules, b.page_rules);
}

// -----------------------------------------------------------------------------
// 14. Issue 36: Flexbox surface (`display: flex`, container + item props)
// -----------------------------------------------------------------------------

use crate::css::property::{
    AlignItemsValue, FlexDirectionValue, FlexWrapValue, JustifyContentValue,
};

#[test]
fn display_flex_parses_as_typed_property() {
    let sheet = parse_stylesheet("a { display: flex; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Display(DisplayValue::Flex) => {}
        other => panic!("expected Display(Flex), got {other:?}"),
    }
}

#[test]
fn flex_direction_keywords_parse() {
    let sheet = parse_stylesheet(
        "a { flex-direction: row; } \
         b { flex-direction: row-reverse; } \
         c { flex-direction: column; } \
         d { flex-direction: column-reverse; }",
    );
    let kinds: Vec<FlexDirectionValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::FlexDirection(v) => *v,
            other => panic!("expected FlexDirection, got {other:?}"),
        })
        .collect();
    assert_eq!(kinds[0], FlexDirectionValue::Row);
    assert_eq!(kinds[1], FlexDirectionValue::RowReverse);
    assert_eq!(kinds[2], FlexDirectionValue::Column);
    assert_eq!(kinds[3], FlexDirectionValue::ColumnReverse);
}

#[test]
fn justify_content_and_align_items_keywords_parse() {
    let sheet = parse_stylesheet(
        "a { justify-content: space-between; align-items: center; } \
         b { justify-content: flex-end; align-items: baseline; }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::JustifyContent(JustifyContentValue::SpaceBetween) => {}
        other => panic!("expected JustifyContent(SpaceBetween), got {other:?}"),
    }
    match &sheet.rules[0].declarations[1].property {
        Property::AlignItems(AlignItemsValue::Center) => {}
        other => panic!("expected AlignItems(Center), got {other:?}"),
    }
    match &sheet.rules[1].declarations[0].property {
        Property::JustifyContent(JustifyContentValue::FlexEnd) => {}
        other => panic!("expected JustifyContent(FlexEnd), got {other:?}"),
    }
    match &sheet.rules[1].declarations[1].property {
        Property::AlignItems(AlignItemsValue::Baseline) => {}
        other => panic!("expected AlignItems(Baseline), got {other:?}"),
    }
}

#[test]
fn flex_wrap_keywords_parse() {
    let sheet = parse_stylesheet(
        "a { flex-wrap: nowrap; } b { flex-wrap: wrap; } c { flex-wrap: wrap-reverse; }",
    );
    let kinds: Vec<FlexWrapValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::FlexWrap(v) => *v,
            other => panic!("expected FlexWrap, got {other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            FlexWrapValue::Nowrap,
            FlexWrapValue::Wrap,
            FlexWrapValue::WrapReverse
        ]
    );
}

#[test]
fn gap_longhands_parse_as_length() {
    let sheet = parse_stylesheet("a { gap: 16pt; row-gap: 4pt; column-gap: 8pt; }");
    let decls = &sheet.rules[0].declarations;
    match &decls[0].property {
        Property::Gap(CssValue::Length(l)) => {
            assert_eq!(l.value, 16.0);
            assert_eq!(l.unit, LengthUnit::Pt);
        }
        other => panic!("expected Gap(Length 16pt), got {other:?}"),
    }
    match &decls[1].property {
        Property::RowGap(CssValue::Length(l)) => assert_eq!(l.value, 4.0),
        other => panic!("expected RowGap, got {other:?}"),
    }
    match &decls[2].property {
        Property::ColumnGap(CssValue::Length(l)) => assert_eq!(l.value, 8.0),
        other => panic!("expected ColumnGap, got {other:?}"),
    }
}

/// GH #100: `gap: <row-gap> <column-gap>` (CSS Box Alignment 3 §8.3).
/// The two-value form was rejected by the one-value length parser, so
/// the whole declaration dropped. It must carry both values, row first.
#[test]
fn gap_two_value_shorthand_carries_row_then_column() {
    let sheet = parse_stylesheet(
        "a { gap: 10px 6px; } b { gap: 5% calc(1em + 2pt); } c { gap: 1px 2px 3px; } \
         d { gap: inherit 2px; } e { gap: 4px inherit; }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::GapShorthand(pair) => {
            let [row, column] = &**pair;
            assert_eq!(
                row,
                &CssValue::Length(LengthValue::new(10.0, LengthUnit::Px))
            );
            assert_eq!(
                column,
                &CssValue::Length(LengthValue::new(6.0, LengthUnit::Px))
            );
        }
        other => panic!("expected GapShorthand(10px 6px), got {other:?}"),
    }
    match &sheet.rules[1].declarations[0].property {
        Property::GapShorthand(pair) => {
            assert_eq!(
                pair[0],
                CssValue::Length(LengthValue::new(5.0, LengthUnit::Percent))
            );
            assert!(
                matches!(pair[1], CssValue::Calc(_)),
                "calc() column gap must survive, got {:?}",
                pair[1]
            );
        }
        other => panic!("expected GapShorthand(5% calc(..)), got {other:?}"),
    }
    // Three values, and a CSS-wide keyword mixed with a length, are
    // invalid: the declaration drops.
    for (idx, rule) in sheet.rules.iter().enumerate().skip(2) {
        assert!(
            rule.declarations.is_empty(),
            "rule {idx} must drop its invalid gap, got {:?}",
            rule.declarations
        );
    }
}

#[test]
fn flex_shorthand_single_number_expands_to_grow_shrink_basis_zero() {
    // CSS Flexbox 1 §7.2: `flex: 1` → `1 1 0` (every UA implementation;
    // §7.2 note "When omitted from the flex shorthand, [basis] is 0").
    let sheet = parse_stylesheet("a { flex: 1; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Flex {
            grow,
            shrink,
            basis,
        } => {
            assert!((*grow - 1.0).abs() < 1e-6);
            assert!((*shrink - 1.0).abs() < 1e-6);
            match basis {
                CssValue::Length(l) => {
                    assert_eq!(l.value, 0.0);
                    assert_eq!(l.unit, LengthUnit::Px);
                }
                other => panic!("expected basis=Length(0px), got {other:?}"),
            }
        }
        other => panic!("expected Flex, got {other:?}"),
    }
}

#[test]
fn flex_shorthand_grow_shrink_basis_three_value_form() {
    let sheet = parse_stylesheet("a { flex: 2 3 30pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Flex {
            grow,
            shrink,
            basis,
        } => {
            assert!((*grow - 2.0).abs() < 1e-6);
            assert!((*shrink - 3.0).abs() < 1e-6);
            match basis {
                CssValue::Length(l) => {
                    assert_eq!(l.value, 30.0);
                    assert_eq!(l.unit, LengthUnit::Pt);
                }
                other => panic!("expected basis=Length(30pt), got {other:?}"),
            }
        }
        other => panic!("expected Flex, got {other:?}"),
    }
}

#[test]
fn align_self_accepts_auto_align_items_does_not() {
    // `align-self: auto` is valid (defers to container's `align-items`).
    let sheet = parse_stylesheet("a { align-self: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::AlignSelf(AlignItemsValue::Auto) => {}
        other => panic!("expected AlignSelf(Auto), got {other:?}"),
    }
    // `align-items: auto` is rejected by the parser → declaration
    // dropped by CSS error recovery, the rule body is empty.
    let sheet_bad = parse_stylesheet("a { align-items: auto; }");
    assert!(
        sheet_bad.rules[0].declarations.is_empty(),
        "align-items: auto must NOT parse as a declaration"
    );
}

#[test]
fn order_parses_signed_integer() {
    let sheet = parse_stylesheet("a { order: -2; } b { order: 0; } c { order: 5; }");
    let kinds: Vec<i32> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::Order(n) => *n,
            other => panic!("expected Order, got {other:?}"),
        })
        .collect();
    assert_eq!(kinds, vec![-2, 0, 5]);
}

// -----------------------------------------------------------------------------
// Issue 37 — multi-column parsing
// -----------------------------------------------------------------------------

#[test]
fn column_count_integer_parses_to_count_variant() {
    use crate::css::property::ColumnCountValue;
    let sheet = parse_stylesheet(
        "a { column-count: 2; } b { column-count: auto; } c { column-count: 32; }",
    );
    let values: Vec<ColumnCountValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::ColumnCount(v) => *v,
            other => panic!("expected ColumnCount, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![
            ColumnCountValue::Count(2),
            ColumnCountValue::Auto,
            ColumnCountValue::Count(32),
        ]
    );
}

#[test]
fn column_count_clamps_invalid_to_auto() {
    use crate::css::property::ColumnCountValue;
    // 0 and negative integers are invalid; >32 is the defensive cap.
    let sheet =
        parse_stylesheet("a { column-count: 0; } b { column-count: -1; } c { column-count: 200; }");
    let values: Vec<ColumnCountValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::ColumnCount(v) => *v,
            other => panic!("expected ColumnCount, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![
            ColumnCountValue::Auto,
            ColumnCountValue::Auto,
            ColumnCountValue::Count(32),
        ]
    );
}

#[test]
fn column_gap_length_parses_into_typed_property() {
    let sheet = parse_stylesheet("a { column-gap: 24px; } b { column-gap: 1em; }");
    let first = &sheet.rules[0].declarations[0].property;
    let second = &sheet.rules[1].declarations[0].property;
    match first {
        Property::ColumnGap(CssValue::Length(l)) => {
            assert!((l.value - 24.0).abs() < 1e-3);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("expected ColumnGap length 24px, got {other:?}"),
    }
    match second {
        Property::ColumnGap(CssValue::Length(l)) => {
            assert!((l.value - 1.0).abs() < 1e-3);
            assert_eq!(l.unit, LengthUnit::Em);
        }
        other => panic!("expected ColumnGap length 1em, got {other:?}"),
    }
}

#[test]
fn break_before_column_parses_into_typed_property() {
    let sheet = parse_stylesheet(
        "a { break-before: column; } b { break-after: column; } c { break-inside: avoid; }",
    );
    let kinds: Vec<(&str, BreakValue)> = sheet
        .rules
        .iter()
        .flat_map(|r| {
            r.declarations.iter().map(|d| match &d.property {
                Property::BreakBefore(v) => ("break-before", *v),
                Property::BreakAfter(v) => ("break-after", *v),
                Property::BreakInside(v) => ("break-inside", *v),
                other => panic!("unexpected property {other:?}"),
            })
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("break-before", BreakValue::Column),
            ("break-after", BreakValue::Column),
            ("break-inside", BreakValue::Avoid),
        ]
    );
}

// -----------------------------------------------------------------------------
// Issue 38 — table cascade (display + properties)
// -----------------------------------------------------------------------------

#[test]
fn display_table_values_parse_as_typed_properties() {
    let sheet = parse_stylesheet(
        "a { display: table; } \
         b { display: inline-table; } \
         c { display: table-row-group; } \
         d { display: table-header-group; } \
         e { display: table-footer-group; } \
         f { display: table-row; } \
         g { display: table-cell; } \
         h { display: table-column-group; } \
         i { display: table-column; } \
         j { display: table-caption; }",
    );
    let displays: Vec<DisplayValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::Display(v) => v.clone(),
            other => panic!("expected Display, got {other:?}"),
        })
        .collect();
    assert_eq!(
        displays,
        vec![
            DisplayValue::Table,
            DisplayValue::InlineTable,
            DisplayValue::TableRowGroup,
            DisplayValue::TableHeaderGroup,
            DisplayValue::TableFooterGroup,
            DisplayValue::TableRow,
            DisplayValue::TableCell,
            DisplayValue::TableColumnGroup,
            DisplayValue::TableColumn,
            DisplayValue::TableCaption,
        ]
    );
}

#[test]
fn border_collapse_parses_to_typed_property() {
    use crate::css::property::BorderCollapseValue;
    let sheet =
        parse_stylesheet("a { border-collapse: separate; } b { border-collapse: collapse; }");
    let values: Vec<BorderCollapseValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::BorderCollapse(v) => *v,
            other => panic!("expected BorderCollapse, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![BorderCollapseValue::Separate, BorderCollapseValue::Collapse]
    );
}

#[test]
fn border_spacing_parses_single_and_two_lengths() {
    use crate::css::property::BorderSpacingValue;
    let sheet = parse_stylesheet("a { border-spacing: 4pt; } b { border-spacing: 2pt 6pt; }");
    let values: Vec<BorderSpacingValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::BorderSpacing(v) => *v,
            other => panic!("expected BorderSpacing, got {other:?}"),
        })
        .collect();
    // Single-length form: both axes equal.
    assert_eq!(values[0].horizontal.value, 4.0);
    assert_eq!(values[0].horizontal.unit, LengthUnit::Pt);
    assert_eq!(values[0].vertical.value, 4.0);
    assert_eq!(values[0].vertical.unit, LengthUnit::Pt);
    // Two-length form: horizontal then vertical.
    assert_eq!(values[1].horizontal.value, 2.0);
    assert_eq!(values[1].vertical.value, 6.0);
}

#[test]
fn caption_side_parses_top_and_bottom() {
    use crate::css::property::CaptionSideValue;
    let sheet = parse_stylesheet("a { caption-side: top; } b { caption-side: bottom; }");
    let values: Vec<CaptionSideValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::CaptionSide(v) => *v,
            other => panic!("expected CaptionSide, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![CaptionSideValue::Top, CaptionSideValue::Bottom]
    );
}

#[test]
fn empty_cells_parses_show_and_hide() {
    use crate::css::property::EmptyCellsValue;
    let sheet = parse_stylesheet("a { empty-cells: show; } b { empty-cells: hide; }");
    let values: Vec<EmptyCellsValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::EmptyCells(v) => *v,
            other => panic!("expected EmptyCells, got {other:?}"),
        })
        .collect();
    assert_eq!(values, vec![EmptyCellsValue::Show, EmptyCellsValue::Hide]);
}

#[test]
fn table_layout_parses_auto_and_fixed() {
    use crate::css::property::TableLayoutValue;
    let sheet = parse_stylesheet("a { table-layout: auto; } b { table-layout: fixed; }");
    let values: Vec<TableLayoutValue> = sheet
        .rules
        .iter()
        .map(|r| match &r.declarations[0].property {
            Property::TableLayout(v) => *v,
            other => panic!("expected TableLayout, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![TableLayoutValue::Auto, TableLayoutValue::Fixed]
    );
}

// -----------------------------------------------------------------------------
// Issue 40 — border-radius + extended border-style parsing
// -----------------------------------------------------------------------------

/// Single-value `border-radius` expands to all four corners equal. The
/// 8pt value resolves into the typed `BorderRadiusValue` carried by the
/// declaration.
#[test]
fn border_radius_single_value_applies_to_all_four_corners() {
    let sheet = parse_stylesheet("a { border-radius: 8pt; }");
    assert_eq!(sheet.rules.len(), 1);
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderRadius(v) => {
            for corner in [v.top_left, v.top_right, v.bottom_right, v.bottom_left] {
                assert_eq!(corner.horizontal.value, 8.0);
                assert_eq!(corner.horizontal.unit, LengthUnit::Pt);
                assert_eq!(corner.vertical.value, 8.0);
                assert_eq!(corner.vertical.unit, LengthUnit::Pt);
            }
        }
        other => panic!("expected BorderRadius, got {other:?}"),
    }
}

/// Four-value `border-radius` assigns one length per corner clockwise
/// from the top-left, per CSS Backgrounds 3 §5.5.
#[test]
fn border_radius_four_values_set_per_corner_radii() {
    let sheet = parse_stylesheet("a { border-radius: 4pt 8pt 16pt 24pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderRadius(v) => {
            assert_eq!(v.top_left.horizontal.value, 4.0);
            assert_eq!(v.top_right.horizontal.value, 8.0);
            assert_eq!(v.bottom_right.horizontal.value, 16.0);
            assert_eq!(v.bottom_left.horizontal.value, 24.0);
        }
        other => panic!("expected BorderRadius, got {other:?}"),
    }
}

/// Issue 398 — the elliptical `<rx> / <ry>` shorthand stores the two
/// value-lists on independent axes: the pre-`/` list fills `horizontal`,
/// the post-`/` list fills `vertical` (CSS Backgrounds 3 §5.5). A
/// `40pt / 20pt` corner must NOT collapse to circular — `horizontal` is
/// 40 and `vertical` is 20 on every corner.
#[test]
fn border_radius_elliptical_slash_form_keeps_axes_independent() {
    let sheet = parse_stylesheet("a { border-radius: 40pt / 20pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderRadius(v) => {
            for corner in [v.top_left, v.top_right, v.bottom_right, v.bottom_left] {
                assert_eq!(corner.horizontal.value, 40.0, "x-axis radius");
                assert_eq!(corner.horizontal.unit, LengthUnit::Pt);
                assert_eq!(corner.vertical.value, 20.0, "y-axis radius (post-/)");
                assert_eq!(corner.vertical.unit, LengthUnit::Pt);
            }
        }
        other => panic!("expected BorderRadius, got {other:?}"),
    }
}

/// Issue 398 — without a `/` the two axes stay equal (circular), so the
/// elliptical change does not perturb the byte-identical circular path.
#[test]
fn border_radius_no_slash_stays_circular() {
    let sheet = parse_stylesheet("a { border-radius: 8pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderRadius(v) => {
            for corner in [v.top_left, v.top_right, v.bottom_right, v.bottom_left] {
                assert_eq!(corner.horizontal, corner.vertical, "circular: rx == ry");
                assert_eq!(corner.horizontal.value, 8.0);
            }
        }
        other => panic!("expected BorderRadius, got {other:?}"),
    }
}

/// Issue 398 — the two value-lists expand independently through the
/// standard corner shorthand rules. `40pt 20pt / 10pt 30pt`:
/// horizontal `(tl,tr,br,bl) = (40,20,40,20)` and vertical
/// `= (10,30,10,30)` per the two-value expansion on each side of `/`.
#[test]
fn border_radius_elliptical_two_value_lists_expand_per_axis() {
    let sheet = parse_stylesheet("a { border-radius: 40pt 20pt / 10pt 30pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderRadius(v) => {
            assert_eq!(v.top_left.horizontal.value, 40.0);
            assert_eq!(v.top_left.vertical.value, 10.0);
            assert_eq!(v.top_right.horizontal.value, 20.0);
            assert_eq!(v.top_right.vertical.value, 30.0);
            assert_eq!(v.bottom_right.horizontal.value, 40.0);
            assert_eq!(v.bottom_right.vertical.value, 10.0);
            assert_eq!(v.bottom_left.horizontal.value, 20.0);
            assert_eq!(v.bottom_left.vertical.value, 30.0);
        }
        other => panic!("expected BorderRadius, got {other:?}"),
    }
}

/// `border-style: dashed` parses to the `Dashed` variant (Phase 2 wiring
/// of the previously-reserved variant). Issue 407 — the single-value
/// form expands to all four edges at parse time.
#[test]
fn border_style_dashed_parses_to_dashed_ident() {
    use crate::css::property::BorderStyleValue;
    let sheet = parse_stylesheet("a { border-style: dashed; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderStyleShorthand(edges) => {
            assert_eq!(**edges, [BorderStyleValue::Dashed; 4]);
        }
        other => panic!("expected BorderStyleShorthand(dashed x4), got {other:?}"),
    }
}

/// Every CSS Backgrounds 3 §3.5 keyword parses; the compute pass maps
/// each to its `BorderStyle` enum variant. Pins the full keyword set so
/// a future enum addition has a failing test to update.
#[test]
fn border_style_keywords_all_parse() {
    use crate::computed::compute::compute;
    use crate::computed::style::BorderStyle;
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};

    let cases = [
        ("none", BorderStyle::None),
        ("solid", BorderStyle::Solid),
        ("dashed", BorderStyle::Dashed),
        ("dotted", BorderStyle::Dotted),
        ("hidden", BorderStyle::Hidden),
        ("double", BorderStyle::Double),
        ("groove", BorderStyle::Groove),
        ("ridge", BorderStyle::Ridge),
        ("inset", BorderStyle::Inset),
        ("outset", BorderStyle::Outset),
    ];
    for (kw, expected) in cases {
        let css = format!("a {{ border-style: {kw}; border-width: 2pt; }}");
        let sheet = parse_stylesheet(&css);
        let decls: Vec<MatchedDeclaration> = sheet.rules[0]
            .declarations
            .iter()
            .enumerate()
            .map(|(i, d)| MatchedDeclaration {
                key: MatchKey {
                    origin: Origin::Author,
                    important: d.important,
                    specificity: Specificity(0),
                    source_order: 0,
                    decl_index: i as u32,
                },
                property: d.property.clone(),
                source_offset: d.source_offset,
            })
            .collect();
        let computed = compute(&decls, &Default::default(), 12.0, None, None);
        assert_eq!(
            computed.border.top.style, expected,
            "border-style: {kw} → expected {expected:?}, got {:?}",
            computed.border.top.style
        );
    }
}

/// Per-corner longhand `border-top-left-radius` writes only the top-left
/// corner.
#[test]
fn border_top_left_radius_longhand_targets_only_that_corner() {
    let sheet = parse_stylesheet("a { border-top-left-radius: 12pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderTopLeftRadius(c) => {
            assert_eq!(c.horizontal.value, 12.0);
            assert_eq!(c.vertical.value, 12.0);
        }
        other => panic!("expected BorderTopLeftRadius, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 41 — box-shadow parsing
// -----------------------------------------------------------------------------

/// `box-shadow: 0 4px 12px rgba(0,0,0,0.1)` — the canonical Material/Tailwind
/// drop-shadow declaration. Parses to a typed `BoxShadowValue` with two
/// length offsets, a blur radius, and a colour.
#[test]
fn box_shadow_canonical_drop_shadow_parses() {
    let sheet = parse_stylesheet("a { box-shadow: 0 4px 12px rgba(0, 0, 0, 0.1); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BoxShadow(Some(v)) => {
            assert_eq!(v.offset_x.value, 0.0);
            assert_eq!(v.offset_y.value, 4.0);
            assert_eq!(v.offset_y.unit, LengthUnit::Px);
            let blur = v.blur_radius.expect("blur should parse");
            assert_eq!(blur.value, 12.0);
            assert_eq!(blur.unit, LengthUnit::Px);
            // `spread_radius` not supplied → `None`.
            assert!(v.spread_radius.is_none());
            // Issue 275 — `rgba(0, 0, 0, 0.1)` now captures the alpha
            // channel end-to-end. 0.1 quantises to `(0.1 * 255).round() =
            // 26`. The typed `Color` carrier (Issue 98) survives.
            assert_eq!(
                v.color,
                Some(crate::css::value::Color::Rgb(Rgb::new_rgba(0, 0, 0, 26)))
            );
        }
        other => panic!("expected BoxShadow(Some(_)), got {other:?}"),
    }
}

/// `box-shadow: 0 0 0 2px red` — zero blur with a 2px spread radius.
/// Pins the four-length form and the explicit colour token.
#[test]
fn box_shadow_zero_blur_with_spread_parses() {
    let sheet = parse_stylesheet("a { box-shadow: 0 0 0 2px red; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BoxShadow(Some(v)) => {
            assert_eq!(v.offset_x.value, 0.0);
            assert_eq!(v.offset_y.value, 0.0);
            assert_eq!(v.blur_radius.expect("blur").value, 0.0);
            assert_eq!(v.spread_radius.expect("spread").value, 2.0);
            assert_eq!(
                v.color,
                Some(crate::css::value::Color::Rgb(Rgb::new(255, 0, 0)))
            );
        }
        other => panic!("expected BoxShadow(Some(_)), got {other:?}"),
    }
}

/// `box-shadow: #cc0000 2pt 4pt 6pt` — colour appears **before** the
/// length sequence (the CSS grammar permits either order).
#[test]
fn box_shadow_colour_before_lengths_parses() {
    let sheet = parse_stylesheet("a { box-shadow: #cc0000 2pt 4pt 6pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BoxShadow(Some(v)) => {
            assert_eq!(
                v.color,
                Some(crate::css::value::Color::Rgb(Rgb::new(0xcc, 0x00, 0x00)))
            );
            assert_eq!(v.offset_x.value, 2.0);
            assert_eq!(v.offset_y.value, 4.0);
            assert_eq!(v.blur_radius.expect("blur").value, 6.0);
            assert!(v.spread_radius.is_none());
        }
        other => panic!("expected BoxShadow(Some(_)), got {other:?}"),
    }
}

/// `box-shadow: none` parses to the `None` sentinel, which the
/// compute pass treats as "reset to initial value".
#[test]
fn box_shadow_none_keyword_clears_shadow() {
    let sheet = parse_stylesheet("a { box-shadow: none; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BoxShadow(None) => {}
        other => panic!("expected BoxShadow(None), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 43 — background-image bundle parsing
// -----------------------------------------------------------------------------

/// `background-image: url("logo.png")` parses to the URL payload.
#[test]
fn background_image_url_function_parses() {
    let sheet = parse_stylesheet(r#"a { background-image: url("logo.png"); }"#);
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [crate::css::property::BackgroundImageValue::Url(url)] => {
                assert_eq!(url, "logo.png");
            }
            other => panic!("expected single Url layer, got {other:?}"),
        },
        other => panic!("expected BackgroundImage(Url), got {other:?}"),
    }
}

/// `background-image: none` parses to `None` so the cascade resets.
#[test]
fn background_image_none_parses_to_none() {
    let sheet = parse_stylesheet("a { background-image: none; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [crate::css::property::BackgroundImageValue::None] => {}
            other => panic!("expected single None layer, got {other:?}"),
        },
        other => panic!("expected BackgroundImage(None), got {other:?}"),
    }
}

/// Issue 441 — `background-image` is a top-level comma list. The split
/// must respect the commas *inside* a `linear-gradient(...)` (a nested
/// block), so `url(a), linear-gradient(red, blue), url(c)` parses to
/// exactly three layers — not five.
#[test]
fn issue441_background_image_top_level_comma_split() {
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet(
        r#"a { background-image: url("a.png"), linear-gradient(red, blue), url("c.png"); }"#,
    );
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => {
            assert_eq!(list.len(), 3, "three top-level layers");
            assert!(matches!(&list[0], BackgroundImageValue::Url(u) if u == "a.png"));
            assert!(matches!(&list[1], BackgroundImageValue::Gradient(_)));
            assert!(matches!(&list[2], BackgroundImageValue::Url(u) if u == "c.png"));
        }
        other => panic!("expected BackgroundImage list, got {other:?}"),
    }
}

/// Issue 441 — the `background` shorthand parses a comma-separated layer
/// list. The top (first-listed) layer rides the scalar fields; lower
/// layers ride `layers`; the final-layer `background-color` rides
/// `color`. Gradient commas stay inside their nested block.
#[test]
fn issue441_background_shorthand_multi_layer_parses() {
    let sheet =
        parse_stylesheet("a { background: linear-gradient(red, blue), url(\"u.png\"), #0a0; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Background(short) => {
            // Top layer = first-listed gradient.
            assert!(short.gradient.is_some());
            assert!(short.image.is_none());
            // One lower layer = the url image.
            assert_eq!(short.layers.len(), 1);
            assert_eq!(short.layers[0].image.as_deref(), Some("u.png"));
            // Final-layer colour.
            assert!(short.color.is_some());
        }
        other => panic!("expected Background shorthand, got {other:?}"),
    }
}

/// Issue 441 — a `background-color` on a non-final shorthand layer is a
/// parse error (CSS Backgrounds 3 §3.10); the declaration is dropped.
#[test]
fn issue441_background_shorthand_color_non_final_drops() {
    let sheet = parse_stylesheet("a { background: #0a0, url(\"u.png\"); }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "colour on a non-final layer must drop the declaration",
    );
}

// -----------------------------------------------------------------------------
// Issue 439 — linear-gradient background parsing.
// -----------------------------------------------------------------------------

/// A `linear-gradient()` with an explicit angle and two stops parses to
/// a `Gradient::Linear` with the angle in radians and resolved stop
/// fractions.
#[test]
fn background_image_linear_gradient_angle_parses() {
    use crate::computed::style::Gradient;
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet("a { background-image: linear-gradient(45deg, red, blue); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Linear {
                angle,
                stops,
                repeating,
            })] => {
                assert!((angle - std::f32::consts::FRAC_PI_4).abs() < 1e-4, "45deg");
                assert!(!repeating);
                assert_eq!(stops.len(), 2);
            }
            other => panic!("expected single gradient layer, got {other:?}"),
        },
        other => panic!("expected gradient, got {other:?}"),
    }
}

/// `to bottom right` resolves to the nominal 135° corner angle.
#[test]
fn background_image_linear_gradient_to_corner_parses() {
    use crate::computed::style::Gradient;
    use crate::css::property::BackgroundImageValue;
    let sheet =
        parse_stylesheet("a { background-image: linear-gradient(to bottom right, #000, #fff); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Linear { angle, .. })] => {
                let want = std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_4;
                assert!((angle - want).abs() < 1e-4, "to bottom right = 135deg");
            }
            other => panic!("expected single gradient layer, got {other:?}"),
        },
        other => panic!("expected gradient, got {other:?}"),
    }
}

/// `repeating-linear-gradient()` sets the `repeating` flag and defaults
/// the direction to `to bottom` (π rad) when omitted.
#[test]
fn background_image_repeating_linear_gradient_parses() {
    use crate::computed::style::Gradient;
    use crate::css::property::BackgroundImageValue;
    let sheet =
        parse_stylesheet("a { background-image: repeating-linear-gradient(red 0%, blue 20%); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Linear {
                angle, repeating, ..
            })] => {
                assert!(repeating);
                assert!(
                    (angle - std::f32::consts::PI).abs() < 1e-4,
                    "default to bottom"
                );
            }
            other => panic!("expected single repeating gradient layer, got {other:?}"),
        },
        other => panic!("expected repeating gradient, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 440 — radial-gradient background parsing.
// -----------------------------------------------------------------------------

/// A bare `radial-gradient()` (no leading config) defaults to
/// `ellipse farthest-corner at center` with the parsed stops.
#[test]
fn background_image_radial_gradient_defaults() {
    use crate::computed::style::{Gradient, RadialExtent, RadialShape};
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet("a { background-image: radial-gradient(red, blue); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Radial {
                shape,
                center,
                stops,
                repeating,
            })] => {
                assert!(!repeating);
                assert_eq!(stops.len(), 2);
                assert_eq!(
                    *shape,
                    RadialShape::Extent {
                        circular: false,
                        keyword: RadialExtent::FarthestCorner
                    }
                );
                assert_eq!(center.x, LengthValue::new(50.0, LengthUnit::Percent));
                assert_eq!(center.y, LengthValue::new(50.0, LengthUnit::Percent));
            }
            other => panic!("expected single radial gradient layer, got {other:?}"),
        },
        other => panic!("expected radial gradient, got {other:?}"),
    }
}

/// `circle closest-side` parses to a circular closest-side extent.
#[test]
fn background_image_radial_circle_closest_side_parses() {
    use crate::computed::style::{Gradient, RadialExtent, RadialShape};
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet(
        "a { background-image: radial-gradient(circle closest-side, red, blue); }",
    );
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Radial { shape, .. })] => {
                assert_eq!(
                    *shape,
                    RadialShape::Extent {
                        circular: true,
                        keyword: RadialExtent::ClosestSide
                    }
                );
            }
            other => panic!("expected single radial gradient layer, got {other:?}"),
        },
        other => panic!("expected radial gradient, got {other:?}"),
    }
}

/// `at top left` resolves the centre to the `(0%, 0%)` corner.
#[test]
fn background_image_radial_at_position_parses() {
    use crate::computed::style::Gradient;
    use crate::css::property::BackgroundImageValue;
    let sheet =
        parse_stylesheet("a { background-image: radial-gradient(circle at top left, red, blue); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Radial { center, .. })] => {
                assert_eq!(center.x, LengthValue::new(0.0, LengthUnit::Percent));
                assert_eq!(center.y, LengthValue::new(0.0, LengthUnit::Percent));
            }
            other => panic!("expected single radial gradient layer, got {other:?}"),
        },
        other => panic!("expected radial gradient, got {other:?}"),
    }
}

/// An explicit ellipse size `60pt 40pt` forces an `EllipseLengths`
/// shape with the two radii.
#[test]
fn background_image_radial_explicit_ellipse_size_parses() {
    use crate::computed::style::{Gradient, RadialShape};
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet(
        "a { background-image: radial-gradient(60pt 40pt at center, red, blue); }",
    );
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Radial { shape, .. })] => {
                assert_eq!(
                    *shape,
                    RadialShape::EllipseLengths {
                        x: LengthValue::new(60.0, LengthUnit::Pt),
                        y: LengthValue::new(40.0, LengthUnit::Pt),
                    }
                );
            }
            other => panic!("expected single radial gradient layer, got {other:?}"),
        },
        other => panic!("expected radial gradient, got {other:?}"),
    }
}

/// `repeating-radial-gradient` sets the repeating flag.
#[test]
fn background_image_repeating_radial_gradient_parses() {
    use crate::computed::style::Gradient;
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet(
        "a { background-image: repeating-radial-gradient(circle, red 0%, blue 20%); }",
    );
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundImage(list) => match &list[..] {
            [BackgroundImageValue::Gradient(Gradient::Radial { repeating, .. })] => {
                assert!(repeating)
            }
            other => panic!("expected single repeating radial gradient layer, got {other:?}"),
        },
        other => panic!("expected repeating radial gradient, got {other:?}"),
    }
}

/// `background-repeat: no-repeat` parses to the typed enum.
#[test]
fn background_repeat_no_repeat_parses() {
    use crate::css::property::BackgroundRepeatValue;
    let sheet = parse_stylesheet("a { background-repeat: no-repeat; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundRepeat(list) => match &list[..] {
            [BackgroundRepeatValue::NoRepeat] => {}
            other => panic!("expected single NoRepeat layer, got {other:?}"),
        },
        other => panic!("expected BackgroundRepeat(NoRepeat), got {other:?}"),
    }
}

/// Issue 387 — the `background-repeat` parse matrix. Every 2-value form
/// equivalent to a legacy single-keyword variant must collapse back onto
/// it (so the unchanged paint path stays byte-identical); `round` /
/// `space` and genuinely-mixed pairs surface through the new variants.
#[test]
fn background_repeat_two_value_and_round_space_matrix() {
    use crate::css::property::{BackgroundRepeatKeyword as K, BackgroundRepeatValue as V};
    let cases = [
        // 1-value legacy forms unchanged.
        ("repeat", V::Repeat),
        ("no-repeat", V::NoRepeat),
        ("repeat-x", V::RepeatX),
        ("repeat-y", V::RepeatY),
        // 2-value forms that collapse to a legacy variant.
        ("repeat repeat", V::Repeat),
        ("no-repeat no-repeat", V::NoRepeat),
        ("repeat no-repeat", V::RepeatX),
        ("no-repeat repeat", V::RepeatY),
        // `round` / `space` 1-value forms.
        ("round", V::Round),
        ("space", V::Space),
        ("round round", V::Round),
        ("space space", V::Space),
        // Mixed pairs with no legacy name.
        (
            "round no-repeat",
            V::Axes {
                x: K::Round,
                y: K::NoRepeat,
            },
        ),
        (
            "space repeat",
            V::Axes {
                x: K::Space,
                y: K::Repeat,
            },
        ),
        (
            "repeat round",
            V::Axes {
                x: K::Repeat,
                y: K::Round,
            },
        ),
        (
            "no-repeat space",
            V::Axes {
                x: K::NoRepeat,
                y: K::Space,
            },
        ),
        (
            "round space",
            V::Axes {
                x: K::Round,
                y: K::Space,
            },
        ),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("a {{ background-repeat: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::BackgroundRepeat(list) => {
                assert_eq!(list.as_slice(), &[expected], "background-repeat: {src}");
            }
            other => panic!("expected BackgroundRepeat for `{src}`, got {other:?}"),
        }
    }
}

/// Issue 387 — `background-repeat: repeat foo` (a stray non-`<repetition>`
/// second token) is invalid; the declaration is dropped.
#[test]
fn background_repeat_rejects_trailing_garbage() {
    let sheet = parse_stylesheet("a { background-repeat: repeat wobble; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "an invalid second repeat token must drop the declaration",
    );
}

/// Issue 387 — `repeat-x` / `repeat-y` are 1-value-only shorthands; a
/// second token after them is invalid and drops the declaration.
#[test]
fn background_repeat_x_rejects_second_value() {
    let sheet = parse_stylesheet("a { background-repeat: repeat-x repeat; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "`repeat-x` does not take a second value",
    );
}

/// Issue 387 — the 3/4-value `background-position` form
/// (`right 10pt bottom 5pt`) surfaces as edge-relative axes.
#[test]
fn background_position_edge_offset_four_value_parses() {
    use crate::css::property::BackgroundPositionAxis;
    let sheet = parse_stylesheet("a { background-position: right 10pt bottom 5pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            match pos.horizontal {
                BackgroundPositionAxis::Edge {
                    from_far_edge,
                    offset,
                } => {
                    assert!(from_far_edge, "right → far edge");
                    assert_eq!(offset.value, 10.0);
                    assert_eq!(offset.unit, LengthUnit::Pt);
                }
                other => panic!("expected Edge on X, got {other:?}"),
            }
            match pos.vertical {
                BackgroundPositionAxis::Edge {
                    from_far_edge,
                    offset,
                } => {
                    assert!(from_far_edge, "bottom → far edge");
                    assert_eq!(offset.value, 5.0);
                    assert_eq!(offset.unit, LengthUnit::Pt);
                }
                other => panic!("expected Edge on Y, got {other:?}"),
            }
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }
}

/// Issue 387 — a 3-value `background-position` (`bottom 5pt right`):
/// the edge keyword without an offset folds to its plain percentage,
/// the edge-with-offset surfaces as `Edge`, and both land on the
/// correct axis regardless of source order.
#[test]
fn background_position_three_value_axis_assignment() {
    use crate::css::property::BackgroundPositionAxis;
    let sheet = parse_stylesheet("a { background-position: bottom 5pt right; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            // `right` (no offset) → X = 100%.
            match pos.horizontal {
                BackgroundPositionAxis::Length(l) => {
                    assert_eq!(l.value, 100.0);
                    assert_eq!(l.unit, LengthUnit::Percent);
                }
                other => panic!("expected Length(100%) on X, got {other:?}"),
            }
            // `bottom 5pt` → Y = far-edge 5pt.
            match pos.vertical {
                BackgroundPositionAxis::Edge {
                    from_far_edge,
                    offset,
                } => {
                    assert!(from_far_edge);
                    assert_eq!(offset.value, 5.0);
                }
                other => panic!("expected Edge on Y, got {other:?}"),
            }
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }
}

/// Issue 387 — `object-position` shares the `<position>` grammar, so the
/// 3/4-value edge-offset form is parsed there too.
#[test]
fn object_position_edge_offset_parses() {
    use crate::css::property::BackgroundPositionAxis;
    let sheet = parse_stylesheet("a { object-position: right 10pt bottom 5pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::ObjectPosition(pos) => {
            assert!(matches!(
                pos.horizontal,
                BackgroundPositionAxis::Edge {
                    from_far_edge: true,
                    ..
                }
            ));
            assert!(matches!(
                pos.vertical,
                BackgroundPositionAxis::Edge {
                    from_far_edge: true,
                    ..
                }
            ));
        }
        other => panic!("expected ObjectPosition, got {other:?}"),
    }
}

/// `background-size: cover` parses to the `Cover` keyword.
#[test]
fn background_size_cover_parses() {
    use crate::css::property::BackgroundSizeValue;
    let sheet = parse_stylesheet("a { background-size: cover; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundSize(list) => match &list[..] {
            [BackgroundSizeValue::Cover] => {}
            other => panic!("expected single Cover layer, got {other:?}"),
        },
        other => panic!("expected BackgroundSize(Cover), got {other:?}"),
    }
}

/// Issue 219 — `background-clip: padding-box` parses to a single-entry
/// list with the `PaddingBox` variant.
#[test]
fn background_clip_single_keyword_parses() {
    use crate::css::property::BackgroundClipValue;
    let sheet = parse_stylesheet("a { background-clip: padding-box; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundClip(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], BackgroundClipValue::PaddingBox);
        }
        other => panic!("expected BackgroundClip(...), got {other:?}"),
    }
}

/// Issue 219 — `background-clip` supports a comma-separated layer list
/// per CSS Backgrounds 4 §3.4.
#[test]
fn background_clip_multi_layer_parses() {
    use crate::css::property::BackgroundClipValue;
    let sheet = parse_stylesheet("a { background-clip: border-box, padding-box; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundClip(list) => {
            assert_eq!(list.len(), 2);
            assert_eq!(list[0], BackgroundClipValue::BorderBox);
            assert_eq!(list[1], BackgroundClipValue::PaddingBox);
        }
        other => panic!("expected BackgroundClip(border-box, padding-box), got {other:?}"),
    }
}

/// Issue 219 — `background-clip: text` parses (CSS Backgrounds 4 §3.4).
/// Emit treats this as `border-box` (deferred); the parser records it
/// verbatim so authors writing gradient-text effects round-trip the
/// declared value.
#[test]
fn background_clip_text_parses() {
    use crate::css::property::BackgroundClipValue;
    let sheet = parse_stylesheet("a { background-clip: text; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundClip(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], BackgroundClipValue::Text);
        }
        other => panic!("expected BackgroundClip(Text), got {other:?}"),
    }
}

/// Issue 219 — `background-origin: content-box` parses to a single-entry
/// list with the `ContentBox` variant.
#[test]
fn background_origin_single_keyword_parses() {
    use crate::css::property::BackgroundBoxValue;
    let sheet = parse_stylesheet("a { background-origin: content-box; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundOrigin(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], BackgroundBoxValue::ContentBox);
        }
        other => panic!("expected BackgroundOrigin(ContentBox), got {other:?}"),
    }
}

/// Issue 219 — `background-origin: text` is a parse error (CSS
/// Backgrounds 4 §3.3 restricts `text` to `background-clip` only).
/// Per CSS Syntax §3 the unparseable declaration is dropped.
#[test]
fn background_origin_rejects_text_keyword() {
    let sheet = parse_stylesheet("a { background-origin: text; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "background-origin: text must be a parse error and the declaration dropped",
    );
}

/// `background-size: 100pt 50pt` parses to a length / length pair.
#[test]
fn background_size_two_lengths_parses() {
    use crate::css::property::BackgroundSizeValue;
    let sheet = parse_stylesheet("a { background-size: 100pt 50pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundSize(list) => match &list[..] {
            [BackgroundSizeValue::Lengths { width, height }] => {
                let w = width.expect("width length");
                let h = height.expect("height length");
                assert_eq!(w.value, 100.0);
                assert_eq!(h.value, 50.0);
            }
            other => panic!("expected single Lengths layer, got {other:?}"),
        },
        other => panic!("expected BackgroundSize(Lengths), got {other:?}"),
    }
}

/// `background-position: center` resolves to (50%, 50%).
#[test]
fn background_position_center_parses_to_50_50() {
    let sheet = parse_stylesheet("a { background-position: center; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            // Both axes should resolve to a 50% length.
            use crate::css::property::BackgroundPositionAxis;
            let BackgroundPositionAxis::Length(h) = pos.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = pos.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 50.0);
            assert_eq!(h.unit, LengthUnit::Percent);
            assert_eq!(v.value, 50.0);
            assert_eq!(v.unit, LengthUnit::Percent);
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }
}

/// `background-position: top right` — keyword pair, the parser sorts
/// per-axis so `right → 100%` on X and `top → 0%` on Y regardless of
/// source order.
#[test]
fn background_position_top_right_resolves_per_axis() {
    let sheet = parse_stylesheet("a { background-position: top right; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            use crate::css::property::BackgroundPositionAxis;
            let BackgroundPositionAxis::Length(h) = pos.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = pos.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 100.0); // right
            assert_eq!(v.value, 0.0); // top
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }
}

/// Issue 274 — `background-position` accepts absolute `<length>` tokens
/// on either axis. Covers four shapes:
///
/// * Longhand X-length / Y-zero (`6in 0`) — the Prince paged-media idiom.
/// * Longhand X-zero / Y-length (`0 6in`) — the symmetric mirror axis.
/// * Shorthand `background: url() repeat-y 6in 0` — the
///   `.mine/prince-compare/catalogue` page-2 surface.
/// * Shorthand mirror `background: url() repeat-x 0 6in` — pins the
///   shorthand parser on the vertical axis too.
///
/// The `<length>` form survives the parser as a [`BackgroundPositionAxis::
/// Length`] with the unit preserved (Issue 43 / CSS Backgrounds 3 §3.7).
#[test]
fn parses_background_position_length() {
    use crate::css::property::{BackgroundPositionAxis, BackgroundRepeatValue};

    // Longhand X-length / Y-zero.
    let sheet = parse_stylesheet("a { background-position: 6in 0; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            let BackgroundPositionAxis::Length(h) = pos.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = pos.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 6.0);
            assert_eq!(h.unit, LengthUnit::In);
            assert_eq!(v.value, 0.0);
            assert_eq!(v.unit, LengthUnit::Px);
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }

    // Longhand X-zero / Y-length — symmetric mirror.
    let sheet = parse_stylesheet("a { background-position: 0 6in; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundPosition(list) => {
            let pos = &list[0];
            let BackgroundPositionAxis::Length(h) = pos.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = pos.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 0.0);
            assert_eq!(h.unit, LengthUnit::Px);
            assert_eq!(v.value, 6.0);
            assert_eq!(v.unit, LengthUnit::In);
        }
        other => panic!("expected BackgroundPosition, got {other:?}"),
    }

    // Shorthand `background: url() repeat-y 6in 0`.
    let sheet = parse_stylesheet("a { background: url(\"bg.png\") repeat-y 6in 0; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Background(short) => {
            assert_eq!(short.image.as_deref(), Some("bg.png"));
            assert!(matches!(short.repeat, BackgroundRepeatValue::RepeatY));
            let BackgroundPositionAxis::Length(h) = short.position.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = short.position.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 6.0);
            assert_eq!(h.unit, LengthUnit::In);
            assert_eq!(v.value, 0.0);
            assert_eq!(v.unit, LengthUnit::Px);
        }
        other => panic!("expected Background(short), got {other:?}"),
    }

    // Shorthand mirror `background: url() repeat-x 0 6in`.
    let sheet = parse_stylesheet("a { background: url(\"bg.png\") repeat-x 0 6in; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Background(short) => {
            assert_eq!(short.image.as_deref(), Some("bg.png"));
            assert!(matches!(short.repeat, BackgroundRepeatValue::RepeatX));
            let BackgroundPositionAxis::Length(h) = short.position.horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = short.position.vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 0.0);
            assert_eq!(h.unit, LengthUnit::Px);
            assert_eq!(v.value, 6.0);
            assert_eq!(v.unit, LengthUnit::In);
        }
        other => panic!("expected Background(short), got {other:?}"),
    }
}

/// `background: url(logo.png) no-repeat center / cover #fff` —
/// the shorthand expansion that the spec calls out as the
/// "designer-friendly" surface.
#[test]
fn background_shorthand_parses_full_form() {
    use crate::css::property::{BackgroundRepeatValue, BackgroundSizeValue};
    let sheet =
        parse_stylesheet("a { background: url(\"logo.png\") no-repeat center / cover #ffffff; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Background(short) => {
            assert_eq!(short.image.as_deref(), Some("logo.png"));
            assert!(matches!(short.repeat, BackgroundRepeatValue::NoRepeat));
            assert!(matches!(short.size, BackgroundSizeValue::Cover));
            // Issue 125 — `BackgroundShorthand.color` widened to typed
            // `Option<Color>`; `#ffffff` still lands as `Color::Rgb`
            // byte-for-byte.
            assert_eq!(short.color, Some(Color::Rgb(Rgb::new(255, 255, 255))));
        }
        other => panic!("expected Background(short), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 44 — `hyphens` parsing
// -----------------------------------------------------------------------------

/// All three CSS Text 3 §6.4 keywords (`none`, `manual`, `auto`) parse
/// onto the matching [`HyphensValue`] variant.
#[test]
fn hyphens_keyword_parses() {
    use crate::css::property::HyphensValue;

    for (src, expected) in [
        ("none", HyphensValue::None),
        ("manual", HyphensValue::Manual),
        ("auto", HyphensValue::Auto),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ hyphens: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::Hyphens(got) => assert_eq!(
                *got, expected,
                "hyphens: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Hyphens({expected:?}), got {other:?}"),
        }
    }
}

/// Unsupported keyword (`hyphens: always` is not in CSS Text 3) drops
/// the declaration via the standard parse-error path. The cascade
/// records no entry for it.
#[test]
fn hyphens_unknown_keyword_is_dropped() {
    let sheet = parse_stylesheet("a { hyphens: always; }");
    // `cssparser` skips invalid declarations but keeps the surrounding
    // rule; the declaration list is empty.
    assert!(sheet.rules[0].declarations.is_empty());
}

// -----------------------------------------------------------------------------
// Issue 47 — generated content parser
// -----------------------------------------------------------------------------

/// `content: "Chapter "` parses into a single string item, preserving
/// the literal as-written (whitespace and all). The synthetic box-tree
/// builder consumes this verbatim.
#[test]
fn content_parses_single_string_literal() {
    use crate::css::property::{ContentItem, ContentValue};

    let sheet = parse_stylesheet(r#"p::before { content: "Chapter "; }"#);
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Content(ContentValue::Items(items)) => {
            assert_eq!(items.len(), 1);
            match &items[0] {
                ContentItem::String(s) => assert_eq!(s, "Chapter "),
                other => panic!("expected ContentItem::String, got {other:?}"),
            }
        }
        other => panic!("expected Property::Content(Items), got {other:?}"),
    }
}

/// `content: none` and `content: normal` collapse to dedicated enum
/// variants (the box-tree builder treats both as "no synthetic box").
#[test]
fn content_parses_none_and_normal_keywords() {
    use crate::css::property::ContentValue;

    let sheet = parse_stylesheet("p::before { content: none; } h1::after { content: normal; }");
    assert_eq!(sheet.rules.len(), 2);
    match &sheet.rules[0].declarations[0].property {
        Property::Content(ContentValue::None_) => {}
        other => panic!("expected Content(None_), got {other:?}"),
    }
    match &sheet.rules[1].declarations[0].property {
        Property::Content(ContentValue::Normal) => {}
        other => panic!("expected Content(Normal), got {other:?}"),
    }
}

/// Multi-value lists parse: every string item is preserved, the
/// `counter()` functional token routes into the typed
/// [`ContentItem::Counter`] variant (Issue 48), and other functional
/// tokens (`attr()`, `url()`, `counters()`) become
/// [`ContentItem::Other`] entries with the raw function call recorded
/// for Phase 4.
#[test]
fn content_parses_multi_value_list_with_functional_tokens() {
    use crate::css::property::{ContentItem, ContentValue, CounterStyle};

    let sheet = parse_stylesheet(r#"h2::before { content: "Section " counter(section) ": "; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::Content(ContentValue::Items(items)) => {
            assert_eq!(items.len(), 3, "three items in source order");
            match &items[0] {
                ContentItem::String(s) => assert_eq!(s, "Section "),
                other => panic!("first item should be String, got {other:?}"),
            }
            match &items[1] {
                ContentItem::Counter { name, style } => {
                    assert_eq!(name, "section");
                    assert_eq!(*style, CounterStyle::Decimal);
                }
                other => panic!("second item should be Counter(section), got {other:?}"),
            }
            match &items[2] {
                ContentItem::String(s) => assert_eq!(s, ": "),
                other => panic!("third item should be String, got {other:?}"),
            }
        }
        other => panic!("expected Content(Items), got {other:?}"),
    }
}

/// Issue 377 — `leader(<string>)` / `leader(<keyword>)` parse into the
/// typed [`ContentItem::Leader`] variant: quoted strings verbatim, the
/// three keywords mapped to their fixed patterns, and an optional
/// min-width second argument in the author's unit.
#[test]
fn content_parses_leader_strings_keywords_and_min_width() {
    use crate::css::property::{ContentItem, ContentValue};

    let sheet = parse_stylesheet(
        "a::after { content: leader('.'); }\n\
         b::after { content: leader(dotted); }\n\
         c::after { content: leader(solid); }\n\
         d::after { content: leader(space); }\n\
         e::after { content: leader('. ', 24pt); }\n",
    );
    let pat = |rule: usize| -> (String, Option<LengthValue>) {
        match &sheet.rules[rule].declarations[0].property {
            Property::Content(ContentValue::Items(items)) => match &items[0] {
                ContentItem::Leader { pattern, min_width } => (pattern.clone(), *min_width),
                other => panic!("expected ContentItem::Leader, got {other:?}"),
            },
            other => panic!("expected Content(Items), got {other:?}"),
        }
    };
    assert_eq!(pat(0), (".".to_owned(), None));
    assert_eq!(pat(1), (". ".to_owned(), None));
    assert_eq!(pat(2), ("_".to_owned(), None));
    assert_eq!(pat(3), (" ".to_owned(), None));
    let (p, w) = pat(4);
    assert_eq!(p, ". ");
    assert_eq!(w, Some(LengthValue::new(24.0, LengthUnit::Pt)));
}

/// `::before` / `::after` selectors route their declarations into the
/// per-pseudo cascade bucket; the regular per-element bucket stays
/// empty for the same element. This is the load-bearing invariant for
/// Issue 47: a `p::before { content: ... }` rule does NOT mutate the
/// `<p>` element's own computed style.
#[test]
fn pseudo_selectors_route_to_pseudo_bucket_not_element() {
    use crate::css::cascade::{cascade_with_pseudos, PseudoKind};

    let html = r#"<p>x</p>"#;
    let doc = parse_html(html);
    let sheet = parse_stylesheet(r#"p::before { content: "> "; color: red; } p { color: black; }"#);
    let (matched, pseudos) = cascade_with_pseudos(&doc, &sheet);
    let p = element_by_tag(&doc, "p");

    // Regular bucket: only the `p { color: black }` rule contributes.
    let elem_names = names_for(&matched, p);
    assert_eq!(
        elem_names,
        vec!["color"],
        "p element gets only the non-pseudo rule"
    );

    // Pseudo bucket: `p::before` contributes content + color.
    let before_decls = pseudos
        .get(&(p, PseudoKind::Before))
        .unwrap_or_else(|| panic!("expected ::before bucket for <p>"));
    let names: Vec<&str> = before_decls.iter().map(|m| m.property.name()).collect();
    assert!(
        names.contains(&"content"),
        "::before should match `content`"
    );
    assert!(names.contains(&"color"), "::before should match `color`");

    // `p::after` was never declared — no bucket entry.
    assert!(
        !pseudos.contains_key(&(p, PseudoKind::After)),
        "::after bucket should be absent when no rule matched",
    );
}

// -----------------------------------------------------------------------------
// Issue 48 — counter parsers
// -----------------------------------------------------------------------------

/// `counter-reset: chapter` (no integer) parses with the per-property
/// default value (`0`).
#[test]
fn counter_reset_parses_with_default_zero() {
    let sheet = parse_stylesheet("body { counter-reset: chapter; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterReset(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "chapter");
            assert_eq!(entries[0].value, 0);
        }
        other => panic!("expected CounterReset, got {other:?}"),
    }
}

/// `counter-increment: section 2` parses with the explicit integer.
#[test]
fn counter_increment_parses_with_explicit_integer() {
    let sheet = parse_stylesheet("h1 { counter-increment: section 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterIncrement(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "section");
            assert_eq!(entries[0].value, 2);
        }
        other => panic!("expected CounterIncrement, got {other:?}"),
    }
}

/// Multi-pair grammar: `counter-reset: a 0 b 1 c` produces three
/// entries with the per-property default filling the missing integer.
#[test]
fn counter_reset_parses_multi_pair_grammar() {
    let sheet = parse_stylesheet("body { counter-reset: a 0 b 1 c; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterReset(entries) => {
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[0].name, "a");
            assert_eq!(entries[0].value, 0);
            assert_eq!(entries[1].name, "b");
            assert_eq!(entries[1].value, 1);
            assert_eq!(entries[2].name, "c");
            // Missing trailing integer → per-property default (0).
            assert_eq!(entries[2].value, 0);
        }
        other => panic!("expected CounterReset, got {other:?}"),
    }
}

/// `counter-increment: foo` with no integer defaults to `1` (the
/// per-property default).
#[test]
fn counter_increment_default_is_one() {
    let sheet = parse_stylesheet("h1 { counter-increment: foo; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterIncrement(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].value, 1);
        }
        other => panic!("expected CounterIncrement, got {other:?}"),
    }
}

/// `counter-reset: none` and `counter-increment: none` give the initial
/// value (empty list).
#[test]
fn counter_reset_none_yields_empty() {
    let sheet = parse_stylesheet(
        "
        a { counter-reset: none; }
        b { counter-increment: none; }
        ",
    );
    for (i, rule) in sheet.rules.iter().enumerate() {
        match &rule.declarations[0].property {
            Property::CounterReset(entries) | Property::CounterIncrement(entries) => {
                assert!(
                    entries.is_empty(),
                    "rule {i}: expected empty list, got {entries:?}",
                );
            }
            other => panic!("rule {i}: unexpected property: {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 232 — counter-set parser (CSS Counters 3 §3)
// -----------------------------------------------------------------------------

/// `counter-set: my-counter` parses with the per-property default (`0`).
#[test]
fn counter_set_parses_with_default_zero() {
    let sheet = parse_stylesheet("body { counter-set: my-counter; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterSet(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "my-counter");
            assert_eq!(entries[0].value, 0);
        }
        other => panic!("expected CounterSet, got {other:?}"),
    }
}

/// `counter-set: my-counter 5` parses the explicit integer.
#[test]
fn counter_set_parses_with_explicit_integer() {
    let sheet = parse_stylesheet("h1 { counter-set: my-counter 5; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterSet(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "my-counter");
            assert_eq!(entries[0].value, 5);
        }
        other => panic!("expected CounterSet, got {other:?}"),
    }
}

/// Multi-pair grammar `counter-set: a 1 b 2` yields two entries.
#[test]
fn counter_set_parses_multi_pair_grammar() {
    let sheet = parse_stylesheet("body { counter-set: a 1 b 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::CounterSet(entries) => {
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].name, "a");
            assert_eq!(entries[0].value, 1);
            assert_eq!(entries[1].name, "b");
            assert_eq!(entries[1].value, 2);
        }
        other => panic!("expected CounterSet, got {other:?}"),
    }
}

/// `counter-set: none` gives the initial value (empty list).
#[test]
fn counter_set_none_yields_empty() {
    let sheet = parse_stylesheet(
        "
        a { counter-set: none; }
        ",
    );
    for (i, rule) in sheet.rules.iter().enumerate() {
        match &rule.declarations[0].property {
            Property::CounterSet(entries) => {
                assert!(
                    entries.is_empty(),
                    "rule {i}: expected empty list, got {entries:?}",
                );
            }
            other => panic!("rule {i}: unexpected property: {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 51 — margin-box at-rules inside @page
// -----------------------------------------------------------------------------

/// `@page { @top-center { content: "Title" } }` lands on the rule's
/// `margin_boxes` vec with the parsed content.
#[test]
fn margin_box_top_center_with_string_content() {
    use crate::css::property::{ContentItem, ContentValue};
    use crate::css::MarginBoxSlot;

    let sheet = parse_stylesheet(
        r#"
        @page { @top-center { content: "Title"; } }
        "#,
    );
    assert_eq!(sheet.page_rules.len(), 1);
    let rule = &sheet.page_rules[0];
    assert_eq!(rule.margin_boxes.len(), 1);
    let mb = &rule.margin_boxes[0];
    assert_eq!(mb.slot, MarginBoxSlot::TopCenter);
    match &mb.content {
        Some(ContentValue::Items(items)) => match &items[0] {
            ContentItem::String(s) => assert_eq!(s, "Title"),
            other => panic!("expected String, got {other:?}"),
        },
        other => panic!("expected Items, got {other:?}"),
    }
}

/// `@bottom-center { content: counter(page) "/" counter(pages); }` —
/// the canonical page-number footer pattern. The content list parses
/// into three items in source order.
#[test]
fn margin_box_bottom_center_page_counter_pattern() {
    use crate::css::property::{ContentItem, ContentValue};
    use crate::css::MarginBoxSlot;

    let sheet = parse_stylesheet(
        r#"
        @page {
            @bottom-center { content: counter(page) "/" counter(pages); }
        }
        "#,
    );
    let rule = &sheet.page_rules[0];
    assert_eq!(rule.margin_boxes.len(), 1);
    let mb = &rule.margin_boxes[0];
    assert_eq!(mb.slot, MarginBoxSlot::BottomCenter);
    let items = match &mb.content {
        Some(ContentValue::Items(items)) => items,
        other => panic!("expected Items, got {other:?}"),
    };
    assert_eq!(items.len(), 3);
    assert!(
        matches!(&items[0], ContentItem::Counter { name, .. } if name == "page"),
        "first item must be counter(page), got {:?}",
        items[0]
    );
    assert!(
        matches!(&items[1], ContentItem::String(s) if s == "/"),
        "middle item must be the '/' separator, got {:?}",
        items[1]
    );
    assert!(
        matches!(&items[2], ContentItem::Counter { name, .. } if name == "pages"),
        "third item must be counter(pages), got {:?}",
        items[2]
    );
}

/// All six supported slots parse. Order is preserved.
#[test]
fn margin_box_all_six_slots_parse() {
    use crate::css::MarginBoxSlot;

    let sheet = parse_stylesheet(
        r#"
        @page {
            @top-left    { content: "tl"; }
            @top-center  { content: "tc"; }
            @top-right   { content: "tr"; }
            @bottom-left { content: "bl"; }
            @bottom-center { content: "bc"; }
            @bottom-right  { content: "br"; }
        }
        "#,
    );
    let slots: Vec<MarginBoxSlot> = sheet.page_rules[0]
        .margin_boxes
        .iter()
        .map(|mb| mb.slot)
        .collect();
    assert_eq!(
        slots,
        vec![
            MarginBoxSlot::TopLeft,
            MarginBoxSlot::TopCenter,
            MarginBoxSlot::TopRight,
            MarginBoxSlot::BottomLeft,
            MarginBoxSlot::BottomCenter,
            MarginBoxSlot::BottomRight,
        ]
    );
}

/// `@page :first { @top-center { ... } }` — margin boxes inside a
/// pseudo-class `@page` rule attach to that selector's `ParsedPageRule`.
#[test]
fn margin_box_inside_at_page_first() {
    use crate::css::{MarginBoxSlot, PageSelector};

    let sheet = parse_stylesheet(
        r#"
        @page :first { @top-center { content: "Cover"; } }
        @page { @top-center { content: "Body"; } }
        "#,
    );
    assert_eq!(sheet.page_rules.len(), 2);
    // Find each by selector.
    let mut first_rule = None;
    let mut default_rule = None;
    for r in &sheet.page_rules {
        match r.selector {
            PageSelector::First => first_rule = Some(r),
            PageSelector::Default => default_rule = Some(r),
            _ => {}
        }
    }
    let first_rule = first_rule.expect("@page :first must parse");
    let default_rule = default_rule.expect("bare @page must parse");
    assert_eq!(first_rule.margin_boxes.len(), 1);
    assert_eq!(first_rule.margin_boxes[0].slot, MarginBoxSlot::TopCenter);
    assert_eq!(default_rule.margin_boxes.len(), 1);
}

/// An unsupported margin-box slot (Issue 51.1 — corners) parses
/// without crashing; the body is silently consumed.
#[test]
fn unsupported_margin_box_slot_is_silently_dropped() {
    let sheet = parse_stylesheet(
        r#"
        @page {
            @top-left-corner { content: "X"; }
            @top-center { content: "kept"; }
        }
        "#,
    );
    // The supported margin box is kept; the corner is dropped. The
    // dropped rule's body declaration counts as an invalid declaration
    // inside the @page block per the AtRuleParser error contract.
    assert_eq!(sheet.page_rules.len(), 1);
    assert_eq!(sheet.page_rules[0].margin_boxes.len(), 1);
}

/// Margin-box body honours `color`, `font-size`, `font-family`.
#[test]
fn margin_box_body_parses_typography() {
    let sheet = parse_stylesheet(
        r#"
        @page {
            @top-center {
                content: "Hi";
                color: #cc0000;
                font-size: 9pt;
                font-family: Helvetica;
            }
        }
        "#,
    );
    let mb = &sheet.page_rules[0].margin_boxes[0];
    // Issue 98 — `ParsedMarginBox.color` widened to typed `Color`.
    // `#cc0000` is a plain hex, so the cascaded variant is `Color::Rgb`;
    // collapse for the byte-by-byte assertion.
    let color = mb.color.as_ref().expect("color set").to_rgb_fallback();
    assert_eq!(color.r, 0xcc);
    assert_eq!(color.g, 0x00);
    assert_eq!(color.b, 0x00);
    let font_size = mb.font_size.expect("font-size set");
    assert!((font_size - 9.0).abs() < 1e-3);
    let font_family = mb.font_family.as_ref().expect("font-family set");
    assert_eq!(font_family.as_str(), "Helvetica");
}

/// `counter(name, upper-roman)` parses with the typed style argument;
/// `counter(name)` defaults to decimal.
#[test]
fn content_counter_function_parses_with_optional_style() {
    use crate::css::property::{ContentItem, ContentValue, CounterStyle};

    let sheet = parse_stylesheet(
        r#"
        h1::before { content: counter(c); }
        h2::before { content: counter(c, upper-roman); }
        h3::before { content: counter(c, lower-alpha); }
        "#,
    );
    let extract_style = |idx: usize| match &sheet.rules[idx].declarations[0].property {
        Property::Content(ContentValue::Items(items)) => match &items[0] {
            ContentItem::Counter { style, .. } => *style,
            other => panic!("expected Counter, got {other:?}"),
        },
        other => panic!("expected Content(Items), got {other:?}"),
    };
    assert_eq!(extract_style(0), CounterStyle::Decimal);
    assert_eq!(extract_style(1), CounterStyle::UpperRoman);
    assert_eq!(extract_style(2), CounterStyle::LowerAlpha);
}

// -----------------------------------------------------------------------------
// Issue 85 — `counters()` multi-level form (CSS Lists 3 §3.3)
// -----------------------------------------------------------------------------

/// `counters(<name>, <separator>)` parses with the default decimal
/// style; `counters(<name>, <separator>, <style>)` parses with the
/// explicit style. Both route into the typed
/// [`ContentItem::Counters`] variant so the resolver can walk the
/// active stack without re-parsing the raw token at evaluate time.
#[test]
fn content_counters_function_parses_two_and_three_argument_forms() {
    use crate::css::property::{ContentItem, ContentValue, CounterStyle};

    let sheet = parse_stylesheet(
        r#"
        a::before { content: counters(list-item, "."); }
        b::before { content: counters(list-item, " / ", upper-roman); }
        "#,
    );
    // Two-arg form: default decimal style + the verbatim "." separator.
    match &sheet.rules[0].declarations[0].property {
        Property::Content(ContentValue::Items(items)) => {
            assert_eq!(items.len(), 1, "exactly one item in the content list");
            match &items[0] {
                ContentItem::Counters {
                    name,
                    separator,
                    style,
                } => {
                    assert_eq!(name, "list-item");
                    assert_eq!(separator, ".");
                    assert_eq!(*style, CounterStyle::Decimal);
                }
                other => panic!("expected Counters, got {other:?}"),
            }
        }
        other => panic!("expected Content(Items), got {other:?}"),
    }
    // Three-arg form: explicit upper-roman style + the multi-character
    // " / " separator (whitespace and slash preserved verbatim).
    match &sheet.rules[1].declarations[0].property {
        Property::Content(ContentValue::Items(items)) => match &items[0] {
            ContentItem::Counters {
                name,
                separator,
                style,
            } => {
                assert_eq!(name, "list-item");
                assert_eq!(separator, " / ");
                assert_eq!(*style, CounterStyle::UpperRoman);
            }
            other => panic!("expected Counters, got {other:?}"),
        },
        other => panic!("expected Content(Items), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 52 — `string-set` + `position: running()` + `string()` / `element()`
// -----------------------------------------------------------------------------

/// `string-set: chapter content()` parses into a single
/// [`Property::StringSet`] entry. The full GCPM 3 grammar admits a
/// comma-separated list of `<name> <content-list>` pairs; Phase 3
/// ships the bare `content()` source only.
#[test]
fn string_set_parses_single_name_content() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet("h1 { string-set: chapter content(); }");
    match &sheet.rules[0].declarations[0].property {
        Property::StringSet(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "chapter");
        }
        other => panic!("expected StringSet, got {other:?}"),
    }
}

/// `string-set: none` gives the initial value (empty list).
#[test]
fn string_set_none_yields_empty() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet(
        "
        a { string-set: none; }
        ",
    );
    for (i, rule) in sheet.rules.iter().enumerate() {
        match &rule.declarations[0].property {
            Property::StringSet(entries) => assert!(
                entries.is_empty(),
                "rule {i}: expected empty list, got {entries:?}"
            ),
            other => panic!("rule {i}: unexpected: {other:?}"),
        }
    }
}

/// `position: running(footer)` parses to [`PositionValue::Running`]
/// with the captured name.
#[test]
fn position_running_parses_with_name() {
    use crate::css::property::{PositionValue, Property};
    let sheet = parse_stylesheet(".footer { position: running(footer); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Position(PositionValue::Running(name)) => {
            assert_eq!(name, "footer");
        }
        other => panic!("expected Position(Running), got {other:?}"),
    }
}

/// Issue 183 — `position: static` parses to `Static`; `absolute` /
/// `relative` / `fixed` now lift to dedicated variants so the layout
/// pass can dispatch on them. `sticky` collapses to `Relative` because
/// the engine has no scrolling viewport.
#[test]
fn position_keywords_parse_to_dedicated_variants() {
    use crate::css::property::{PositionValue, Property};
    let sheet = parse_stylesheet(
        "
        a { position: static; }
        b { position: absolute; }
        c { position: relative; }
        d { position: fixed; }
        e { position: sticky; }
        ",
    );
    let expected = [
        PositionValue::Static,
        PositionValue::Absolute,
        PositionValue::Relative,
        PositionValue::Fixed,
        // `sticky` → `Relative` (no scrolling viewport in a paginated
        // engine).
        PositionValue::Relative,
    ];
    for (i, (rule, want)) in sheet.rules.iter().zip(expected.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Position(got) if got == want => {}
            other => panic!("rule {i}: expected Position({want:?}), got {other:?}"),
        }
    }
}

/// `content: string(chapter)` inside a margin box parses into a
/// [`ContentItem::StringRef`] with the captured name.
#[test]
fn content_string_function_routes_to_string_ref() {
    use crate::css::property::{ContentItem, ContentValue, Property};
    let sheet = parse_stylesheet(
        r#"
        @page { @top-left { content: string(chapter); } }
        "#,
    );
    let mb = &sheet.page_rules[0].margin_boxes[0];
    match &mb.content {
        Some(ContentValue::Items(items)) => {
            assert_eq!(items.len(), 1);
            match &items[0] {
                ContentItem::StringRef { name } => assert_eq!(name, "chapter"),
                other => panic!("expected StringRef, got {other:?}"),
            }
        }
        other => panic!("expected Some(Items), got {other:?}"),
    }
    // The bare `h1 { content: string(chapter) }` route would land in
    // the regular rules list; cover both paths by smuggling the same
    // grammar through a non-margin-box rule.
    let sheet2 = parse_stylesheet("h1 { content: string(chapter); }");
    match &sheet2.rules[0].declarations[0].property {
        Property::Content(ContentValue::Items(items)) => match &items[0] {
            ContentItem::StringRef { name } => assert_eq!(name, "chapter"),
            other => panic!("expected StringRef, got {other:?}"),
        },
        other => panic!("expected Content(Items), got {other:?}"),
    }
}

/// `content: element(footer)` parses into a [`ContentItem::ElementRef`]
/// with the captured name. The grammar is identical to `string()` — a
/// single ident inside parentheses — but the resolver dispatches on
/// the function name.
#[test]
fn content_element_function_routes_to_element_ref() {
    use crate::css::property::{ContentItem, ContentValue};
    let sheet = parse_stylesheet(
        r#"
        @page { @bottom-center { content: element(footer); } }
        "#,
    );
    let mb = &sheet.page_rules[0].margin_boxes[0];
    match &mb.content {
        Some(ContentValue::Items(items)) => {
            assert_eq!(items.len(), 1);
            match &items[0] {
                ContentItem::ElementRef { name } => assert_eq!(name, "footer"),
                other => panic!("expected ElementRef, got {other:?}"),
            }
        }
        other => panic!("expected Some(Items), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 23. Issue 55: `@page { marks; bleed }` parsing (Phase 3).
// ---------------------------------------------------------------------------
//
// The parser must accept the four `marks` forms, the two `bleed` forms,
// and reject malformed input by dropping just the declaration (CSS
// error recovery).

/// `marks: crop cross;` parses both flags on.
#[test]
fn page_rule_marks_crop_cross_both_flags() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: crop cross; }");
    assert_eq!(sheet.page_rules.len(), 1);
    let rule = &sheet.page_rules[0];
    assert_eq!(
        rule.marks,
        Some(MarksSpec {
            crop: true,
            cross: true,
            registration: false,
        })
    );
    assert_eq!(rule.invalid_declarations, 0);
}

/// `marks: crop;` parses crop on, cross off.
#[test]
fn page_rule_marks_crop_only() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: crop; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: true,
            cross: false,
            registration: false,
        })
    );
}

/// `marks: cross;` (alone) parses cross on, crop off.
#[test]
fn page_rule_marks_cross_only() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: cross; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: false,
            cross: true,
            registration: false,
        })
    );
}

/// `marks: cross crop;` (reversed keyword order) is still accepted per
/// the `[ crop || cross || registration ]` grammar.
#[test]
fn page_rule_marks_keyword_order_independent() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: cross crop; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: true,
            cross: true,
            registration: false,
        })
    );
}

/// Issue 81 — `marks: crop cross registration` parses all three flags.
#[test]
fn page_rule_marks_crop_cross_registration_all_three() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: crop cross registration; }");
    assert_eq!(sheet.page_rules.len(), 1);
    let rule = &sheet.page_rules[0];
    assert_eq!(
        rule.marks,
        Some(MarksSpec {
            crop: true,
            cross: true,
            registration: true,
        })
    );
    assert_eq!(rule.invalid_declarations, 0);
}

/// Issue 81 — `marks: registration` alone parses the spot-cross flag.
/// `cross` defaults off; the emit path treats `registration` as an
/// implied register-cross painted in the All-plates DeviceN space.
#[test]
fn page_rule_marks_registration_only() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: registration; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: false,
            cross: false,
            registration: true,
        })
    );
    assert_eq!(sheet.page_rules[0].invalid_declarations, 0);
}

/// Issue 81 — `marks: crop registration` accepts the two-keyword
/// combination (no `cross`); `registration` keyword order does not
/// matter.
#[test]
fn page_rule_marks_crop_registration_two_keyword() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: crop registration; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: true,
            cross: false,
            registration: true,
        })
    );
    // Reversed order.
    let sheet = parse_stylesheet("@page { marks: registration crop; }");
    assert_eq!(
        sheet.page_rules[0].marks,
        Some(MarksSpec {
            crop: true,
            cross: false,
            registration: true,
        })
    );
}

/// Issue 81 — `marks: registration registration` (duplicate) is invalid.
#[test]
fn page_rule_marks_registration_duplicate_invalid() {
    let sheet = parse_stylesheet("@page { marks: registration registration; }");
    assert_eq!(sheet.page_rules[0].marks, None);
    assert_eq!(sheet.page_rules[0].invalid_declarations, 1);
}

/// `marks: none;` is the explicit "no marks" override — parses to
/// `Some(MarksSpec::NONE)` so a lower-priority bucket's non-`none`
/// declaration can be overridden deliberately.
#[test]
fn page_rule_marks_none_explicit() {
    use otisk_geom::MarksSpec;
    let sheet = parse_stylesheet("@page { marks: none; }");
    assert_eq!(sheet.page_rules[0].marks, Some(MarksSpec::NONE));
}

/// `marks: crop crop;` (duplicate keyword) is invalid — the
/// declaration is dropped and counted into `invalid_declarations`.
#[test]
fn page_rule_marks_duplicate_keyword_invalid() {
    let sheet = parse_stylesheet("@page { marks: crop crop; }");
    assert_eq!(sheet.page_rules[0].marks, None);
    assert_eq!(sheet.page_rules[0].invalid_declarations, 1);
}

/// `bleed: 3mm;` parses to a length value pre-resolved to points and
/// expands to all four sides per CSS Paged Media 3 §3.2.
#[test]
fn page_rule_bleed_length_in_mm() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet("@page { bleed: 3mm; }");
    let expected = 3.0_f32 * 72.0 / 25.4;
    for side in [
        sheet.page_rules[0].bleed_top,
        sheet.page_rules[0].bleed_right,
        sheet.page_rules[0].bleed_bottom,
        sheet.page_rules[0].bleed_left,
    ] {
        match side {
            Some(BleedValue::Length(pt)) => {
                assert!(
                    (pt - expected).abs() < 1e-3,
                    "bleed: 3mm should resolve to ≈ {expected} pt, got {pt}"
                );
            }
            other => panic!("expected Some(BleedValue::Length(...)), got {other:?}"),
        }
    }
}

/// `bleed: auto;` parses to the `Auto` variant; the resolver picks the
/// numeric value at per-page time based on the effective `marks`.
/// Issue 90 — the shorthand expands to all four sides.
#[test]
fn page_rule_bleed_auto_keyword() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet("@page { bleed: auto; }");
    assert_eq!(sheet.page_rules[0].bleed_top, Some(BleedValue::Auto));
    assert_eq!(sheet.page_rules[0].bleed_right, Some(BleedValue::Auto));
    assert_eq!(sheet.page_rules[0].bleed_bottom, Some(BleedValue::Auto));
    assert_eq!(sheet.page_rules[0].bleed_left, Some(BleedValue::Auto));
}

/// Other length units (`pt`, `pc`, `in`, `cm`) also work for `bleed`.
#[test]
fn page_rule_bleed_accepts_absolute_length_units() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet("@page { bleed: 0.25in; }");
    match sheet.page_rules[0].bleed_top {
        Some(BleedValue::Length(pt)) => {
            // 0.25 in × 72 = 18 pt.
            assert!((pt - 18.0).abs() < 1e-3, "0.25in should be ≈18pt, got {pt}");
        }
        other => panic!("expected Length, got {other:?}"),
    }
}

/// Bare `@page` with no `marks` / `bleed` declarations leaves every
/// per-side bleed slot `None` — the WASM-parity baseline path. Catches
/// a future `Default` impl drift that would change the inheritance
/// behaviour.
#[test]
fn page_rule_without_marks_or_bleed_keeps_both_none() {
    let sheet = parse_stylesheet("@page { margin: 25mm; }");
    assert_eq!(sheet.page_rules[0].marks, None);
    assert_eq!(sheet.page_rules[0].bleed_top, None);
    assert_eq!(sheet.page_rules[0].bleed_right, None);
    assert_eq!(sheet.page_rules[0].bleed_bottom, None);
    assert_eq!(sheet.page_rules[0].bleed_left, None);
}

// ----------------------------------------------------------------------------
// Issue 90 — per-side `bleed-*` longhands + `@page { background-color }`.
// ----------------------------------------------------------------------------

/// `@page { bleed-top: 3mm; bleed-right: 5mm; bleed-bottom: 3mm;
/// bleed-left: 5mm; }` parses each longhand into the matching per-side
/// slot, leaving the other sides at their previous (or `None`) value.
#[test]
fn page_rule_bleed_per_side_longhands() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet(
        "@page { bleed-top: 3mm; bleed-right: 5mm; bleed-bottom: 3mm; bleed-left: 5mm; }",
    );
    let mm_to_pt = 72.0_f32 / 25.4;
    let assert_side = |side: Option<BleedValue>, mm: f32| match side {
        Some(BleedValue::Length(pt)) => {
            let expected = mm * mm_to_pt;
            assert!(
                (pt - expected).abs() < 1e-3,
                "expected {mm} mm ≈ {expected} pt, got {pt}"
            );
        }
        other => panic!("expected Some(BleedValue::Length(...)), got {other:?}"),
    };
    assert_side(sheet.page_rules[0].bleed_top, 3.0);
    assert_side(sheet.page_rules[0].bleed_right, 5.0);
    assert_side(sheet.page_rules[0].bleed_bottom, 3.0);
    assert_side(sheet.page_rules[0].bleed_left, 5.0);
}

/// A longhand declared after the shorthand overrides only the named
/// side; the other three sides retain the shorthand's value.
#[test]
fn page_rule_bleed_longhand_overrides_shorthand_per_side() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet("@page { bleed: 3mm; bleed-right: 10mm; }");
    let mm_to_pt = 72.0_f32 / 25.4;
    // Right side picks up the longhand.
    match sheet.page_rules[0].bleed_right {
        Some(BleedValue::Length(pt)) => {
            assert!((pt - 10.0 * mm_to_pt).abs() < 1e-3);
        }
        other => panic!("expected Length(10mm), got {other:?}"),
    }
    // The other three sides retain the shorthand's 3 mm.
    for side in [
        sheet.page_rules[0].bleed_top,
        sheet.page_rules[0].bleed_bottom,
        sheet.page_rules[0].bleed_left,
    ] {
        match side {
            Some(BleedValue::Length(pt)) => {
                assert!((pt - 3.0 * mm_to_pt).abs() < 1e-3);
            }
            other => panic!("expected Length(3mm), got {other:?}"),
        }
    }
}

/// `@page { background-color: red; }` captures the resolved sRGB
/// triple on the parsed rule so the per-page cascade can stamp it
/// onto every matching page.
///
/// Issue 124 — `ParsedPageRule.background_color` widened to typed
/// [`Color`]; the named-colour author surface lands as
/// `Color::Rgb(...)` so the legacy emit path is preserved.
#[test]
fn page_rule_background_color_parses_named_colour() {
    use crate::css::value::{Color, Rgb};
    let sheet = parse_stylesheet("@page { background-color: red; }");
    assert_eq!(
        sheet.page_rules[0].background_color,
        Some(Color::Rgb(Rgb::new(255, 0, 0)))
    );
}

// ----------------------------------------------------------------------------
// Issue 56 — `float: footnote` + `::footnote-call` / `::footnote-marker`
// pseudo-element parsing.
// ----------------------------------------------------------------------------

/// `float: footnote` parses to [`FloatValue::Footnote`] — the named-flow
/// keyword the page-flow loop reads to remove an element from inline
/// flow at its source position (Issue 56 — CSS GCPM 3 §3).
#[test]
fn issue_56_float_footnote_parses_to_typed_value() {
    use crate::css::property::{FloatValue, Property};
    let sheet = parse_stylesheet(".fn { float: footnote; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Float(FloatValue::Footnote) => {}
        other => panic!("expected Float(Footnote), got {other:?}"),
    }
}

/// `float: none` (initial value) parses to [`FloatValue::None_`].
/// Issue 57 lights up the figure-float surface: `left` / `right` parse
/// to typed [`FloatValue::Left`] / [`FloatValue::Right`]. Issue 112
/// (closes DEVIATIONS 57.4) lights up the logical-direction surface:
/// `inline-start` / `inline-end` parse to typed
/// [`FloatValue::InlineStart`] / [`FloatValue::InlineEnd`] — the
/// compute pass resolves these to physical `Left` / `Right` based on
/// the element's `writing-mode` + `direction`.
#[test]
fn issue_56_float_none_and_classic_floats_collapse_to_none() {
    use crate::css::property::{FloatValue, Property};
    let sheet = parse_stylesheet(
        "
        a { float: none; }
        b { float: left; }
        c { float: right; }
        d { float: inline-start; }
        e { float: inline-end; }
        ",
    );
    let expected = [
        FloatValue::None_,
        FloatValue::Left,
        FloatValue::Right,
        // Issue 112 — logical-direction floats parse to typed
        // variants; the compute pass resolves them to physical
        // `Left` / `Right` per the writing-mode + direction.
        FloatValue::InlineStart,
        FloatValue::InlineEnd,
    ];
    for (i, (rule, want)) in sheet.rules.iter().zip(expected.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Float(got) if got == want => {}
            other => panic!("rule {i}: expected Float({want:?}), got {other:?}"),
        }
    }
}

/// `::footnote-call` / `::footnote-marker` selectors are accepted by
/// the parser without falling through to a parse error (Issue 56). The
/// cascade routes their declarations into the per-pseudo bucket keyed
/// on the matching [`PseudoKind`] variant.
#[test]
fn issue_56_footnote_pseudo_selectors_parse() {
    let sheet = parse_stylesheet(
        ".fn::footnote-call { content: \"X\"; }\n\
         .fn::footnote-marker { content: \"M.\"; }",
    );
    assert_eq!(
        sheet.rules.len(),
        2,
        "both pseudo-element rules must survive parsing; got {} rules",
        sheet.rules.len(),
    );
    // No declaration should have collapsed to `Property::Unknown` — the
    // `content` arm parses cleanly.
    for rule in &sheet.rules {
        for decl in &rule.declarations {
            assert!(
                decl.property.is_known(),
                "::footnote-* rule yielded unknown property: {:?}",
                decl.property,
            );
        }
    }
}

// ----------------------------------------------------------------------------
// Issue 57 — `float: left | right` + `clear: none | left | right | both`.
// ----------------------------------------------------------------------------

/// `float: left` and `float: right` parse to typed
/// [`FloatValue::Left`] / [`FloatValue::Right`] (Issue 57 — CSS 2.1
/// §9.5 figure-float). `float: footnote` still parses to
/// [`FloatValue::Footnote`] for Issue 56 compatibility.
#[test]
fn issue_57_float_left_right_parse_to_typed_values() {
    use crate::css::property::{FloatValue, Property};
    let sheet = parse_stylesheet(
        ".l { float: left; } .r { float: right; } .n { float: none; }\
         .fn { float: footnote; }",
    );
    let want = [
        FloatValue::Left,
        FloatValue::Right,
        FloatValue::None_,
        FloatValue::Footnote,
    ];
    for (i, (rule, w)) in sheet.rules.iter().zip(want.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Float(got) if got == w => {}
            other => panic!("rule {i}: expected Float({w:?}), got {other:?}"),
        }
    }
}

/// `clear: none | left | right | both` parses to a typed
/// [`ClearValue`] payload via [`Property::Clear`] (Issue 57). Issue 137 widens the surface with
/// the logical-direction variants `clear: inline-start | inline-end`,
/// which produce typed [`ClearValue::InlineStart`] /
/// [`ClearValue::InlineEnd`] at the parser boundary; the compute
/// pass' `fixup_logical_clears` then collapses them to a physical
/// `Left` / `Right` (see `issue_137_*` tests in
/// `crate::computed::tests`).
#[test]
fn issue_57_clear_keyword_parses_to_typed_value() {
    use crate::css::property::{ClearValue, Property};
    let sheet = parse_stylesheet(
        ".n { clear: none; } .l { clear: left; } .r { clear: right; }\
         .b { clear: both; } .is { clear: inline-start; }",
    );
    let want = [
        ClearValue::None_,
        ClearValue::Left,
        ClearValue::Right,
        ClearValue::Both,
        ClearValue::InlineStart,
    ];
    for (i, (rule, w)) in sheet.rules.iter().zip(want.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Clear(got) if got == w => {}
            other => panic!("rule {i}: expected Clear({w:?}), got {other:?}"),
        }
    }
}

/// `clear: garbage` is an invalid keyword and the parser drops the
/// declaration entirely per CSS Syntax §5.4.5. The rule's declaration
/// list ends up empty, but the rule itself is preserved (the selector
/// is well-formed).
#[test]
fn issue_57_clear_invalid_keyword_drops_declaration() {
    let sheet = parse_stylesheet(".x { clear: garbage; }");
    assert_eq!(
        sheet.rules.len(),
        1,
        "rule should survive even when its only declaration is invalid",
    );
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "the invalid `clear: garbage` declaration must be dropped, got {:?}",
        sheet.rules[0].declarations,
    );
}

// ---------------------------------------------------------------------------
// Issue 58 — font-feature-settings (CSS Fonts 4 §6.4).
// ---------------------------------------------------------------------------

/// Parser unit tests for `font-feature-settings`. Each declaration form
/// in the grammar should land as the matching [`FontFeatureSetting`]
/// list:
///
/// * `"liga" 0` → `[("liga", 0)]`
/// * `"smcp" 1` → `[("smcp", 1)]`
/// * `"liga" on, "kern" off` → `[("kern", 0), ("liga", 1)]` (sorted)
/// * Default value (tag without trailing value) defaults to 1.
/// * `normal` keyword collapses to the empty list (initial value).
#[test]
fn issue_58_font_feature_settings_basic_forms() {
    use crate::css::property::{FontFeatureSetting, Property};
    let sheet = parse_stylesheet(
        ".a { font-feature-settings: \"liga\" 0; } \
         .b { font-feature-settings: \"smcp\" 1; } \
         .c { font-feature-settings: \"liga\" on, \"kern\" off; } \
         .d { font-feature-settings: \"dlig\"; } \
         .e { font-feature-settings: normal; }",
    );
    // Tag, value pairs encoded as the same `[u8; 4]` literal the
    // parser keeps internally; `clippy::type_complexity` flags this
    // four-deep ref-of-tuple, but factoring a type alias for one
    // table-driven test would obscure the intent.
    #[allow(clippy::type_complexity)]
    let cases: &[(usize, &[(&[u8; 4], u32)])] = &[
        (0, &[(b"liga", 0)]),
        (1, &[(b"smcp", 1)]),
        // Sorted by tag: kern < liga.
        (2, &[(b"kern", 0), (b"liga", 1)]),
        // Bare tag defaults to value 1.
        (3, &[(b"dlig", 1)]),
        // `normal` → empty list.
        (4, &[]),
    ];
    for (idx, want) in cases {
        let rule = &sheet.rules[*idx];
        assert_eq!(
            rule.declarations.len(),
            1,
            "rule {idx} must keep its single declaration",
        );
        let got = match &rule.declarations[0].property {
            Property::FontFeatureSettings(v) => v,
            other => panic!("rule {idx}: expected FontFeatureSettings, got {other:?}"),
        };
        let want_vec: Vec<FontFeatureSetting> = want
            .iter()
            .map(|(t, v)| FontFeatureSetting {
                tag: **t,
                value: *v,
            })
            .collect();
        assert_eq!(got, &want_vec, "rule {idx}: tag list mismatch");
    }
}

/// Invalid tag lengths (≠ 4 ASCII chars) drop the declaration per CSS
/// Syntax §5.4.5. The rule itself stays parseable.
#[test]
fn issue_58_font_feature_settings_invalid_tag_drops_declaration() {
    let bad_three = parse_stylesheet(".x { font-feature-settings: \"lig\" 1; }");
    assert!(
        bad_three.rules[0].declarations.is_empty(),
        "three-char tag must drop the declaration"
    );
    let bad_five = parse_stylesheet(".x { font-feature-settings: \"ligas\" 1; }");
    assert!(
        bad_five.rules[0].declarations.is_empty(),
        "five-char tag must drop the declaration"
    );
}

// ---------------------------------------------------------------------------
// Issue 83 — font-variant-alternates (CSS Fonts 4 §6.2).
// ---------------------------------------------------------------------------

/// `font-variant-alternates` accepts the numeric `styleset()` /
/// `character-variant()` / `stylistic()` functions and the bare
/// `historical-forms` keyword. Each declared function call unwinds
/// to one or more [`FontFeatureSetting`] entries with the matching
/// OT feature tag (`ssNN` / `cvNN` / `salt` / `hist`); the list is
/// sorted by tag so the cascade key is stable.
#[test]
fn issue_83_font_variant_alternates_function_forms() {
    use crate::css::property::{FontFeatureSetting, Property};
    let sheet = parse_stylesheet(
        ".a { font-variant-alternates: styleset(1); } \
         .b { font-variant-alternates: character-variant(7); } \
         .c { font-variant-alternates: styleset(1, 4); } \
         .d { font-variant-alternates: stylistic(2); } \
         .e { font-variant-alternates: historical-forms; } \
         .f { font-variant-alternates: normal; }",
    );
    #[allow(clippy::type_complexity)]
    let cases: &[(usize, &[(&[u8; 4], u32)])] = &[
        (0, &[(b"ss01", 1)]),
        (1, &[(b"cv07", 1)]),
        // Two stylistic-set integers expand into two `ssNN` tags
        // (sorted by tag: ss01, ss04).
        (2, &[(b"ss01", 1), (b"ss04", 1)]),
        (3, &[(b"salt", 2)]),
        (4, &[(b"hist", 1)]),
        (5, &[]),
    ];
    for (idx, want) in cases {
        let rule = &sheet.rules[*idx];
        if want.is_empty() {
            // `normal` collapses to the empty list and `compute` will
            // overwrite the inherited value with the empty vec; the
            // declaration is still present on the rule.
            let got = match &rule.declarations[0].property {
                Property::FontVariantAlternates(v) => v.clone(),
                other => panic!("rule {idx}: expected FontVariantAlternates, got {other:?}"),
            };
            assert!(
                got.is_empty(),
                "rule {idx}: `normal` must collapse to empty"
            );
            continue;
        }
        let got = match &rule.declarations[0].property {
            Property::FontVariantAlternates(v) => v,
            other => panic!("rule {idx}: expected FontVariantAlternates, got {other:?}"),
        };
        let want_vec: Vec<FontFeatureSetting> = want
            .iter()
            .map(|(t, v)| FontFeatureSetting {
                tag: **t,
                value: *v,
            })
            .collect();
        assert_eq!(got, &want_vec, "rule {idx}: alternate list mismatch");
    }
}

// ---------------------------------------------------------------------------
// Issue 409 — duplicate tags within one declaration keep the LAST
// occurrence (CSS Fonts 4 §6.4).
// ---------------------------------------------------------------------------

/// `font-feature-settings` with a duplicate tag in one declaration must
/// resolve to the LAST declared value (CSS Fonts 4 §6.4: "the value
/// associated with the last appearance supersedes any previous value").
/// The previous stable `sort_by_key` + `dedup_by_key` kept the FIRST.
#[test]
fn issue_409_font_feature_settings_duplicate_tag_last_wins() {
    use crate::css::property::{FontFeatureSetting, Property};
    let sheet = parse_stylesheet(
        ".a { font-feature-settings: \"liga\" 0, \"liga\" 1; } \
         .b { font-feature-settings: \"liga\" 1, \"liga\" 0; } \
         .c { font-feature-settings: \"liga\" 1, \"liga\" 2, \"liga\" 3; }",
    );
    let cases: &[(usize, u32)] = &[
        // `"liga" 0, "liga" 1` → liga 1 (last wins).
        (0, 1),
        // `"liga" 1, "liga" 0` → liga 0 (last wins).
        (1, 0),
        // Triple duplicate keeps the last.
        (2, 3),
    ];
    for (idx, want_value) in cases {
        let got = match &sheet.rules[*idx].declarations[0].property {
            Property::FontFeatureSettings(v) => v,
            other => panic!("rule {idx}: expected FontFeatureSettings, got {other:?}"),
        };
        assert_eq!(
            got,
            &vec![FontFeatureSetting {
                tag: *b"liga",
                value: *want_value,
            }],
            "rule {idx}: duplicate `liga` must collapse to a single \
             entry keeping the last declared value",
        );
    }
}

/// Regression pin: declarations WITHOUT duplicate tags keep the
/// sorted-by-tag output unchanged (cascade-key stability). The dedup
/// rewrite must not perturb the non-duplicate path.
#[test]
fn issue_409_font_feature_settings_no_duplicates_sorted_output_unchanged() {
    use crate::css::property::{FontFeatureSetting, Property};
    let sheet =
        parse_stylesheet(".a { font-feature-settings: \"liga\" 0, \"kern\" 1, \"dlig\" on; }");
    let got = match &sheet.rules[0].declarations[0].property {
        Property::FontFeatureSettings(v) => v,
        other => panic!("expected FontFeatureSettings, got {other:?}"),
    };
    // Sorted by tag: dlig < kern < liga — byte-identical to the
    // pre-Issue-409 output for duplicate-free declarations.
    let want: Vec<FontFeatureSetting> = [(b"dlig", 1u32), (b"kern", 1), (b"liga", 0)]
        .iter()
        .map(|(t, v)| FontFeatureSetting {
            tag: **t,
            value: *v,
        })
        .collect();
    assert_eq!(got, &want, "duplicate-free output must stay sorted by tag");
}

/// `font-variant-alternates` shares the same dedup: a repeated
/// `stylistic()` emits two `salt` entries with different parameters —
/// the LAST one must win. Repeated `styleset()` arguments collapsing
/// to the same `ssNN` tag dedup to a single entry.
#[test]
fn issue_409_font_variant_alternates_duplicate_tag_last_wins() {
    use crate::css::property::{FontFeatureSetting, Property};
    let sheet = parse_stylesheet(
        ".a { font-variant-alternates: stylistic(2) stylistic(5); } \
         .b { font-variant-alternates: styleset(3, 3); }",
    );
    let got_a = match &sheet.rules[0].declarations[0].property {
        Property::FontVariantAlternates(v) => v,
        other => panic!("rule 0: expected FontVariantAlternates, got {other:?}"),
    };
    assert_eq!(
        got_a,
        &vec![FontFeatureSetting {
            tag: *b"salt",
            value: 5,
        }],
        "duplicate `salt` tags must keep the LAST declared parameter",
    );
    let got_b = match &sheet.rules[1].declarations[0].property {
        Property::FontVariantAlternates(v) => v,
        other => panic!("rule 1: expected FontVariantAlternates, got {other:?}"),
    };
    assert_eq!(
        got_b,
        &vec![FontFeatureSetting {
            tag: *b"ss03",
            value: 1,
        }],
        "repeated styleset argument must dedup to one `ss03` entry",
    );
}

/// `font-variant-alternates: styleset(99)` is out of the OT tag space
/// (`ss01..ss20`). The parser must silently drop the out-of-range
/// entry rather than emit an invalid feature tag like `ss99` that
/// would never match a real font lookup.
#[test]
fn issue_83_font_variant_alternates_out_of_range_styleset_drops() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet(".x { font-variant-alternates: styleset(99); }");
    assert_eq!(sheet.rules[0].declarations.len(), 1);
    let got = match &sheet.rules[0].declarations[0].property {
        Property::FontVariantAlternates(v) => v,
        other => panic!("expected FontVariantAlternates, got {other:?}"),
    };
    assert!(
        got.is_empty(),
        "styleset(99) is outside the OT tag space `ss01..ss20`; the entry must drop"
    );
}

/// `font-feature-settings` inherits per CSS Fonts 4 §6.4. A declaration
/// on the root propagates onto descendants via the cascade's
/// auto-inheritance path. We exercise this end-to-end via the compute
/// pass: a parent style with `liga 0` is propagated to a child whose
/// declared style has no `font-feature-settings` rule.
#[test]
fn issue_58_font_feature_settings_inherits() {
    use crate::computed::style::ComputedStyle;
    use crate::css::property::FontFeatureSetting;
    let parent = ComputedStyle {
        font_feature_settings: vec![FontFeatureSetting {
            tag: *b"liga",
            value: 0,
        }],
        ..ComputedStyle::default()
    };
    // No declarations on the child → inherits.
    let child = crate::computed::compute::compute(&[], &parent, 12.0, None, None);
    assert_eq!(
        child.font_feature_settings, parent.font_feature_settings,
        "child without declarations must inherit the feature list",
    );
}

// -----------------------------------------------------------------------------
// Issue 70 — cmyk() / device-cmyk() colour function parser
//
// The parser must accept both CSS Color 5 §6.6 / §6.7 syntaxes
// (comma-separated and space-separated), both number `[0, 1]` and
// percentage `0%..100%` components, and out-of-range clamping. The
// `mode` discriminant must round-trip through the cascade so a later
// `cmyk()` declaration can override an earlier `rgb()` at the same
// specificity (the cascade does *not* convert at compute time — Issue
// 70 keeps that for Issue 73's ICC pass).
// -----------------------------------------------------------------------------

/// Extract the [`Color`] payload of the first declaration on the first
/// rule (assumes a `p { color: ...; }` shape). Panics with a useful
/// message if the rule structure does not match.
fn first_color(sheet_src: &str) -> Color {
    let sheet = parse_stylesheet(sheet_src);
    let decl = sheet
        .rules
        .first()
        .expect("at least one rule")
        .declarations
        .first()
        .expect("at least one declaration");
    match &decl.property {
        Property::Color(CssValue::Color(c)) => c.clone(),
        other => panic!("expected Color(CssValue::Color), got {other:?}"),
    }
}

/// `cmyk(0.2, 0.4, 0.6, 0.8)` parses to a managed-mode quadruple.
#[test]
fn issue_70_cmyk_parses_number_components() {
    let c = first_color("p { color: cmyk(0.2, 0.4, 0.6, 0.8); }");
    assert_eq!(
        c,
        Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.8,
            mode: CmykMode::Managed,
        }
    );
}

/// `device-cmyk(50%, 0%, 0%, 0%)` parses to a Device-mode quadruple
/// with the percentage mapped to its `[0, 1]` equivalent.
#[test]
fn issue_70_device_cmyk_percentages_and_mode() {
    let c = first_color("p { color: device-cmyk(50%, 0%, 0%, 0%); }");
    assert_eq!(
        c,
        Color::Cmyk {
            c: 0.5,
            m: 0.0,
            y: 0.0,
            k: 0.0,
            mode: CmykMode::Device,
        }
    );
}

/// Out-of-range components clamp to `[0, 1]`. We pick values that
/// exercise both ends of the clamp so a regression in either direction
/// trips this test.
#[test]
fn issue_70_cmyk_clamps_out_of_range() {
    let c = first_color("p { color: cmyk(2.0, -1.0, 0.5, 0.5); }");
    assert_eq!(
        c,
        Color::Cmyk {
            c: 1.0,
            m: 0.0,
            y: 0.5,
            k: 0.5,
            mode: CmykMode::Managed,
        }
    );
}

/// CSS Color 5 §6.6 space-separated form (`cmyk(c m y k)`) yields the
/// same value as the comma-separated form. We compare two parses
/// directly so the test catches any divergence between the two
/// branches.
#[test]
fn issue_70_cmyk_space_separated_equivalent_to_comma_form() {
    let space = first_color("p { color: cmyk(0.2 0.4 0.6 0.8); }");
    let comma = first_color("p { color: cmyk(0.2, 0.4, 0.6, 0.8); }");
    assert_eq!(space, comma);
    assert_eq!(
        space,
        Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.8,
            mode: CmykMode::Managed,
        }
    );
}

/// Mixed number / percentage components parse correctly when separated
/// by commas (CSS Color 5 §6.6 allows the two to mix freely in the
/// comma-separated form).
#[test]
fn issue_70_cmyk_mixed_number_and_percentage() {
    let c = first_color("p { color: cmyk(20%, 0.4, 60%, 0.8); }");
    assert_eq!(
        c,
        Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.8,
            mode: CmykMode::Managed,
        }
    );
}

/// `Color::Cmyk` round-trips through the cascade: a later `cmyk()`
/// declaration overrides an earlier `rgb()` at the same specificity by
/// source order, and the winning declaration retains its CMYK
/// representation (no compute-time conversion in Issue 70's surface).
#[test]
fn issue_70_cmyk_overrides_rgb_via_source_order() {
    let html = "<p>x</p>";
    let doc = parse_html(html);
    let sheet = parse_stylesheet(
        "p { color: rgb(255, 0, 0); } \
         p { color: cmyk(0.0, 0.0, 0.0, 1.0); }",
    );
    let matched = cascade(&doc, &sheet);
    let p_id = element_by_tag(&doc, "p");
    let bucket = matched.get(&p_id).expect("p must match both rules");
    let winner = bucket.last().expect("non-empty bucket");
    let Property::Color(CssValue::Color(color)) = &winner.property else {
        panic!("winner is not a color declaration: {winner:?}");
    };
    assert_eq!(
        *color,
        Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 1.0,
            mode: CmykMode::Managed,
        },
        "later cmyk() must win and remain in CMYK form through the cascade",
    );
}

/// The temporary CMYK→sRGB fallback collapses pure-black CMYK
/// (`0, 0, 0, 1.0`) to `Rgb(0, 0, 0)`. Documents the inversion
/// formula for the test reader and pins it until Issue 73 replaces it.
///
///     r = (1 - c) * (1 - k)
///     g = (1 - m) * (1 - k)
///     b = (1 - y) * (1 - k)
#[test]
fn issue_70_cmyk_fallback_inversion_formula() {
    // Pure black ink: c = m = y = 0, k = 1 → (0, 0, 0).
    let black = Color::Cmyk {
        c: 0.0,
        m: 0.0,
        y: 0.0,
        k: 1.0,
        mode: CmykMode::Managed,
    };
    assert_eq!(black.to_rgb_fallback(), Rgb::new(0, 0, 0));

    // Pure cyan ink: c = 1, m = y = k = 0 → (0, 255, 255).
    let cyan = Color::Cmyk {
        c: 1.0,
        m: 0.0,
        y: 0.0,
        k: 0.0,
        mode: CmykMode::Device,
    };
    assert_eq!(cyan.to_rgb_fallback(), Rgb::new(0, 255, 255));

    // Mid-grey via 50% black ink → (128, 128, 128) after rounding.
    let grey = Color::Cmyk {
        c: 0.0,
        m: 0.0,
        y: 0.0,
        k: 0.5,
        mode: CmykMode::Managed,
    };
    let resolved = grey.to_rgb_fallback();
    assert_eq!(resolved, Rgb::new(128, 128, 128));
}

// -----------------------------------------------------------------------------
// Issue 72 — `@color-profile` at-rule + `color()` named-profile function
// -----------------------------------------------------------------------------

/// `@color-profile --press { src: url("foo.icc"); }` parses and lands
/// in `Stylesheet::color_profile_rules` with the bare name (sans `--`),
/// the declared URL, and the spec default rendering intent.
#[test]
fn issue_72_at_color_profile_basic_registers_with_defaults() {
    use otisk_color::icc::RenderingIntent;
    let sheet = parse_stylesheet(r#"@color-profile --press { src: url("foo.icc"); }"#);
    assert_eq!(sheet.color_profile_rules.len(), 1);
    let rule = &sheet.color_profile_rules[0];
    assert_eq!(rule.name, "press");
    assert_eq!(rule.src, "foo.icc");
    // CSS Color 5 §10.1 default — `relative-colorimetric` when the
    // author didn't write the `rendering-intent` descriptor.
    assert_eq!(rule.intent, RenderingIntent::RelativeColorimetric);
}

/// `rendering-intent: perceptual` is captured in the registered profile.
#[test]
fn issue_72_at_color_profile_captures_rendering_intent() {
    use otisk_color::icc::RenderingIntent;
    let sheet = parse_stylesheet(
        r#"@color-profile --press {
            src: url("foo.icc");
            rendering-intent: perceptual;
        }"#,
    );
    assert_eq!(sheet.color_profile_rules.len(), 1);
    assert_eq!(
        sheet.color_profile_rules[0].intent,
        RenderingIntent::Perceptual
    );
    // Round-trip the other three intents through dedicated parses so a
    // single ident-table regression catches every variant.
    let saturation =
        parse_stylesheet(r#"@color-profile --p { src: url("x"); rendering-intent: saturation; }"#);
    assert_eq!(
        saturation.color_profile_rules[0].intent,
        RenderingIntent::Saturation
    );
    let absolute = parse_stylesheet(
        r#"@color-profile --p { src: url("x"); rendering-intent: absolute-colorimetric; }"#,
    );
    assert_eq!(
        absolute.color_profile_rules[0].intent,
        RenderingIntent::AbsoluteColorimetric
    );
}

/// `color(--press 0.5 0.3 0.7 0)` parses into a `Color::Named` carrying
/// the bare profile name, the clamped components, and a sRGB-black
/// fallback (the author omitted the `/ <fallback>` clause).
#[test]
fn issue_72_color_function_parses_to_named_variant() {
    let c = first_color("p { color: color(--press 0.5 0.3 0.7 0); }");
    let Color::Named {
        name,
        components,
        fallback,
    } = c
    else {
        panic!("expected Color::Named, got something else");
    };
    assert_eq!(name, "press");
    assert_eq!(components, vec![0.5, 0.3, 0.7, 0.0]);
    // Default UA fallback per the issue spec — sRGB black.
    assert_eq!(*fallback, Color::Rgb(Rgb::new(0, 0, 0)));
}

/// The optional `/ <fallback>` clause is preserved verbatim.
#[test]
fn issue_72_color_function_parses_fallback_clause() {
    let c = first_color("p { color: color(--press 1 0 0 0 / #336699); }");
    let Color::Named { fallback, .. } = c else {
        panic!("expected Color::Named");
    };
    assert_eq!(*fallback, Color::Rgb(Rgb::new(0x33, 0x66, 0x99)));
}

/// Resolution against a CMYK profile produces `Color::Cmyk { mode:
/// Managed, … }` with the four components zero-padded if the
/// declaration was short and clamped to `[0, 1]` regardless.
#[test]
fn issue_72_resolve_cmyk_profile_produces_managed_cmyk() {
    use otisk_color::IccProfile;
    let mut registry = std::collections::BTreeMap::new();
    registry.insert("press".to_owned(), IccProfile::fogra39());

    let declared = Color::Named {
        name: "press".to_owned(),
        components: vec![0.5, 0.3, 0.7, 0.0],
        fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
    };
    let resolved = declared.resolve_named_against(&registry);
    assert_eq!(
        resolved,
        Color::Cmyk {
            c: 0.5,
            m: 0.3,
            y: 0.7,
            k: 0.0,
            mode: CmykMode::Managed,
        },
    );
}

/// When the named profile is missing from the registry, resolution
/// returns the declared fallback verbatim.
#[test]
fn issue_72_resolve_missing_profile_falls_back_to_declared_color() {
    let registry = std::collections::BTreeMap::new();
    let declared = Color::Named {
        name: "press".to_owned(),
        components: vec![0.5, 0.3, 0.7, 0.0],
        fallback: Box::new(Color::Rgb(Rgb::new(0x33, 0x66, 0x99))),
    };
    let resolved = declared.resolve_named_against(&registry);
    assert_eq!(resolved, Color::Rgb(Rgb::new(0x33, 0x66, 0x99)));
}

/// When the named profile is missing AND the author omitted the
/// fallback clause, resolution defaults to sRGB black per the
/// `parse_named_color_function` initialiser.
#[test]
fn issue_72_resolve_missing_profile_with_no_fallback_is_srgb_black() {
    let registry = std::collections::BTreeMap::new();
    // Mirror what the parser produces for `color(--missing 0.5 0.5 0.5 0)`.
    let declared = Color::Named {
        name: "missing".to_owned(),
        components: vec![0.5, 0.5, 0.5, 0.0],
        fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
    };
    let resolved = declared.resolve_named_against(&registry);
    assert_eq!(resolved, Color::Rgb(Rgb::new(0, 0, 0)));
}

// Issue 72 `build_color_profile_registry` tests moved to
// `crate::color_bridge` (the function relocated there during the crate
// split — otisk-style can't depend on engine's color_bridge).

// -----------------------------------------------------------------------------
// Issue 76 — `@spot-color` rule + `spot-color()` function
// -----------------------------------------------------------------------------

/// `@spot-color --pantone-185 { ink-name: "PANTONE 185 C"; tint: 1;
/// fallback: rgb(228, 0, 43); }` parses and registers.
#[test]
fn issue_76_at_spot_color_basic_registers() {
    let sheet = parse_stylesheet(
        r#"@spot-color --pantone-185 {
            ink-name: "PANTONE 185 C";
            tint: 1;
            fallback: rgb(228, 0, 43);
        }"#,
    );
    assert_eq!(sheet.spot_color_rules.len(), 1);
    let rule = &sheet.spot_color_rules[0];
    assert_eq!(rule.name, "pantone-185");
    assert_eq!(rule.ink_name, "PANTONE 185 C");
    assert!((rule.tint - 1.0).abs() < 1e-6);
    assert_eq!(rule.fallback, Color::Rgb(Rgb::new(228, 0, 43)));
}

/// `tint: 50%` is normalised to `0.5`.
#[test]
fn issue_76_at_spot_color_tint_percentage_normalises() {
    let sheet = parse_stylesheet(
        r#"@spot-color --silver {
            ink-name: "Silver";
            tint: 50%;
            fallback: rgb(192, 192, 192);
        }"#,
    );
    let rule = &sheet.spot_color_rules[0];
    assert!((rule.tint - 0.5).abs() < 1e-6);
}

/// `spot-color(--pantone-185)` parses into `Color::Spot` with no
/// per-use tint override.
#[test]
fn issue_76_spot_color_function_parses_to_spot_variant() {
    let c = first_color("p { color: spot-color(--pantone-185); }");
    let Color::Spot {
        name,
        tint,
        fallback,
    } = c
    else {
        panic!("expected Color::Spot");
    };
    assert_eq!(name, "pantone-185");
    assert!(tint.is_none());
    // Parser emits the placeholder sRGB-black fallback; the pipeline
    // patches it against the registry at compute time.
    assert_eq!(*fallback, Color::Rgb(Rgb::new(0, 0, 0)));
}

/// `spot-color(--pantone-185, 0.5)` overrides the tint at the use
/// site.
#[test]
fn issue_76_spot_color_function_with_tint_override() {
    let c = first_color("p { color: spot-color(--pantone-185, 0.5); }");
    let Color::Spot { name, tint, .. } = c else {
        panic!("expected Color::Spot");
    };
    assert_eq!(name, "pantone-185");
    assert_eq!(tint, Some(0.5));
}

/// Out-of-range tints clamp to `[0, 1]`.
#[test]
fn issue_76_spot_color_function_clamps_tint() {
    let c = first_color("p { color: spot-color(--pantone-185, 1.5); }");
    let Color::Spot { tint, .. } = c else {
        panic!("expected Color::Spot");
    };
    assert_eq!(tint, Some(1.0));
    let c = first_color("p { color: spot-color(--pantone-185, -0.2); }");
    let Color::Spot { tint, .. } = c else {
        panic!("expected Color::Spot");
    };
    assert_eq!(tint, Some(0.0));
}

/// `@spot-color` rules without `ink-name` or without `fallback` are
/// dropped per CSS error-recovery — the descriptor list is required.
#[test]
fn issue_76_at_spot_color_missing_descriptors_drops_rule() {
    let no_ink = parse_stylesheet(
        r#"@spot-color --silver {
            tint: 1;
            fallback: rgb(192, 192, 192);
        }"#,
    );
    assert!(no_ink.spot_color_rules.is_empty());
    let no_fallback = parse_stylesheet(
        r#"@spot-color --silver {
            ink-name: "Silver";
            tint: 1;
        }"#,
    );
    assert!(no_fallback.spot_color_rules.is_empty());
}

// ----------------------------------------------------------------------------
// Issue 91 (56.4) — `@footnote` at-rule nested inside `@page` body.
// ----------------------------------------------------------------------------

/// `@page { @footnote { border-top: 0.5pt solid black } }` parses into
/// a single page-rule whose [`ParsedPageRule::footnote_at_rule`] carries
/// the declared `border-top` shorthand. The five-descriptor surface
/// (border-top, padding-top, font-size, color, background-color) is the
/// Phase 4 footnote-area styling channel — Issue 91 deviation 56.4.
#[test]
fn issue_91_footnote_at_rule_border_top_parses() {
    let sheet = parse_stylesheet("@page { @footnote { border-top: 0.5pt solid black; } }");
    assert_eq!(sheet.page_rules.len(), 1);
    let fb = sheet.page_rules[0]
        .footnote_at_rule
        .as_ref()
        .expect("@footnote captured");
    // Issue 98 — `BorderShorthand.color` widened to typed `Color`;
    // `BorderShorthand` itself is no longer `Copy`, so reference-borrow
    // the footnote at-rule's `border_top`.
    let bs = fb.border_top.as_ref().expect("border-top declared");
    let width = bs.width.expect("width declared");
    assert!((width.value - 0.5).abs() < 1e-3);
    assert_eq!(
        bs.style,
        Some(crate::css::property::BorderStyleValue::Solid)
    );
    // Issue 98 — typed `Color`; black declared as a plain ident.
    let color = bs
        .color
        .as_ref()
        .expect("colour declared")
        .to_rgb_fallback();
    assert_eq!(color, crate::css::value::Rgb::new(0, 0, 0));
}

/// `@page { @footnote { padding-top: 4pt; font-size: 9pt } }` resolves
/// both lengths into points and records them on the parsed rule. The
/// page-flow loop reads these to lay out the area's top padding + the
/// continuation-marker line height.
#[test]
fn issue_91_footnote_at_rule_padding_top_and_font_size() {
    let sheet = parse_stylesheet("@page { @footnote { padding-top: 4pt; font-size: 9pt; } }");
    let fb = sheet.page_rules[0]
        .footnote_at_rule
        .as_ref()
        .expect("@footnote captured");
    assert!((fb.padding_top.unwrap() - 4.0).abs() < 1e-3);
    assert!((fb.font_size.unwrap() - 9.0).abs() < 1e-3);
}

/// `@page { @footnote { color: red; background-color: #ffeeaa } }` —
/// both colours collapse to sRGB and land on the parsed rule.
#[test]
fn issue_91_footnote_at_rule_color_and_background() {
    let sheet = parse_stylesheet("@page { @footnote { color: red; background-color: #ffeeaa; } }");
    let fb = sheet.page_rules[0]
        .footnote_at_rule
        .as_ref()
        .expect("@footnote captured");
    assert_eq!(
        fb.color.expect("color declared"),
        crate::css::value::Rgb::new(255, 0, 0)
    );
    assert_eq!(
        fb.background_color.expect("background-color declared"),
        crate::css::value::Rgb::new(0xff, 0xee, 0xaa)
    );
}

/// A page without an `@footnote` block has `footnote_at_rule = None` —
/// the engine's Phase 3 default (0.5pt black rule, no padding) drives
/// the area paint.
#[test]
fn issue_91_footnote_at_rule_absent_yields_none() {
    let sheet = parse_stylesheet("@page { margin: 2cm; }");
    assert_eq!(sheet.page_rules.len(), 1);
    assert!(sheet.page_rules[0].footnote_at_rule.is_none());
}

/// A property outside the Phase 4 surface (e.g. `text-align`) parses
/// inside `@footnote` but counts into `invalid_declarations` so the
/// pipeline can emit a `DiagCode::ParseCss` warning. The legal
/// declaration on the same block still applies.
#[test]
fn issue_91_footnote_at_rule_unknown_property_counts_invalid() {
    let sheet = parse_stylesheet("@page { @footnote { padding-top: 4pt; text-align: center; } }");
    let fb = sheet.page_rules[0]
        .footnote_at_rule
        .as_ref()
        .expect("@footnote captured");
    assert!((fb.padding_top.unwrap() - 4.0).abs() < 1e-3);
    assert!(
        fb.invalid_declarations >= 1,
        "text-align should count as one invalid declaration; got {}",
        fb.invalid_declarations,
    );
}

// -----------------------------------------------------------------------------
// Issue 121 — `@footnote { border-top }` typed `Color` widening (Phase 6
// follow-up to Issue 98).
// -----------------------------------------------------------------------------

/// `@page { @footnote { border-top: 1pt solid cmyk(0, 0, 0, 0.6) } }`
/// parses into a `ParsedPageRule::footnote_at_rule` whose `border_top`
/// shorthand carries the **typed** `Color::Cmyk { mode: Managed }`
/// variant verbatim. The Issue 91 parser surface already accepted
/// `BorderShorthand` whose `color` is typed (Issue 98 widened it from
/// `Rgb` to `Color`); this test pins that the `cmyk(...)` declaration
/// survives the `@footnote`-block boundary without an sRGB collapse,
/// which is the load-bearing invariant Issue 121 widens end-to-end
/// (the resolve-time `.to_rgb_fallback()` seam on
/// `ResolvedFootnoteAreaStyle` is dropped in `page::assemble`).
#[test]
fn issue_121_footnote_border_top_cmyk_parses_to_typed_color() {
    let sheet =
        parse_stylesheet("@page { @footnote { border-top: 1pt solid cmyk(0, 0, 0, 0.6); } }");
    let fb = sheet.page_rules[0]
        .footnote_at_rule
        .as_ref()
        .expect("@footnote captured");
    let bs = fb.border_top.as_ref().expect("border-top declared");
    let color = bs.color.as_ref().expect("colour declared");
    assert_eq!(
        color,
        &Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 0.6,
            // `cmyk(...)` (not `device-cmyk(...)`) is profile-managed
            // per CSS Color 5 §6.6 / Issue 70.
            mode: CmykMode::Managed,
        },
        "Issue 121 — `@footnote {{ border-top: 1pt solid cmyk(0,0,0,0.6) }}` \
         must keep the typed CMYK quadruple on the parsed shorthand (no \
         sRGB collapse at the parser seam)",
    );
}

// -----------------------------------------------------------------------------
// Issue 124 — `@page { background-color }` typed `Color` widening (Phase 6
// follow-up to Issue 97).
// -----------------------------------------------------------------------------

/// `@page { background-color: cmyk(0.1, 0, 0.05, 0) }` parses into a
/// `ParsedPageRule.background_color` that carries the **typed**
/// `Color::Cmyk { mode: Managed }` variant verbatim. Pre-Issue-124 the
/// `@page` parser surface collapsed the four components to sRGB via
/// `.to_rgb_fallback()` at the descriptor-arm seam; Issue 124 drops
/// that collapse so the cmyk quadruple survives the parser → emit
/// pipeline end-to-end. The integration sibling
/// (`crates/otisk/tests/issue_124_page_background_cmyk.rs`) pins
/// the load-bearing emit assertion `0.1 0 0.05 0 k`.
#[test]
fn issue_124_at_page_background_cmyk_parses_to_typed_color() {
    let sheet = parse_stylesheet("@page { background-color: cmyk(0.1, 0, 0.05, 0); }");
    let bg = sheet.page_rules[0]
        .background_color
        .as_ref()
        .expect("@page background-color captured");
    assert_eq!(
        bg,
        &Color::Cmyk {
            c: 0.1,
            m: 0.0,
            y: 0.05,
            k: 0.0,
            // `cmyk(...)` (not `device-cmyk(...)`) is profile-managed
            // per CSS Color 5 §6.6 / Issue 70.
            mode: CmykMode::Managed,
        },
        "Issue 124 — `@page {{ background-color: cmyk(0.1, 0, 0.05, 0) }}` \
         must keep the typed CMYK quadruple on the parsed `@page` rule \
         (no sRGB collapse at the parser seam)",
    );
}

// -----------------------------------------------------------------------------
// Issue 125 — `background` shorthand typed `Color` widening (Phase 6
// follow-up to Issue 97 / Issue 98 — closes the `BackgroundShorthand.color`
// sRGB collapse on the shorthand parser surface).
// -----------------------------------------------------------------------------

/// Parser pin — `background: cmyk(0.2, 0.3, 0, 0)` (shorthand form)
/// parses to a `Property::Background` whose `color` slot carries the
/// **typed** `Color::Cmyk { mode: Managed }` variant verbatim. Pre-
/// Issue-125 the shorthand parser reached for `parse_color_value_optional`,
/// which downcast every typed variant via `.to_rgb_fallback()` and stored
/// an `Option<Rgb>` (so authors writing `background: cmyk(...)` paid a
/// double sRGB conversion at the parse seam). Issue 125 widens
/// `BackgroundShorthand.color` to `Option<Color>` and routes the shorthand
/// parser through `parse_color_value` directly so the four CMYK components
/// survive into the cascade-apply seam in `compute.rs`.
#[test]
fn issue_125_background_shorthand_cmyk_parses_to_typed_color() {
    let sheet = parse_stylesheet("a { background: cmyk(0.2, 0.3, 0, 0); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Background(short) => {
            assert_eq!(
                short.color,
                Some(Color::Cmyk {
                    c: 0.2,
                    m: 0.3,
                    y: 0.0,
                    k: 0.0,
                    // `cmyk(...)` (not `device-cmyk(...)`) — profile-managed
                    // per CSS Color 5 §6.6 / Issue 70.
                    mode: CmykMode::Managed,
                }),
                "Issue 125 — `background: cmyk(0.2, 0.3, 0, 0)` must keep \
                 the typed CMYK quadruple on `BackgroundShorthand.color` \
                 (no sRGB collapse at the shorthand parse seam)",
            );
        }
        other => panic!("expected Property::Background, got {other:?}"),
    }
}

/// Compute-arm pin — the typed `Color::Cmyk` declared on the
/// `background` shorthand survives through the cascade-apply seam onto
/// `ComputedStyle.background_color` verbatim. Pre-Issue-125 the apply
/// arm wrapped `BackgroundShorthand.color: Option<Rgb>` into
/// `Color::Rgb` (so `cmyk(...)` declared through the shorthand lost
/// fidelity at compute time even though the longhand path preserved
/// it). Issue 125 drops the wrap and forwards the typed variant
/// through `resolve_color_sentinels` + the `@color-profile` registry
/// pass exactly like the longhand `Property::BackgroundColor` arm.
#[test]
fn issue_125_background_shorthand_cmyk_cascades_to_computed_color() {
    use crate::computed::compute::compute;
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};

    let sheet = parse_stylesheet("a { background: cmyk(0.2, 0.3, 0, 0); }");
    let decls: Vec<MatchedDeclaration> = sheet.rules[0]
        .declarations
        .iter()
        .enumerate()
        .map(|(i, d)| MatchedDeclaration {
            key: MatchKey {
                origin: Origin::Author,
                important: d.important,
                specificity: Specificity(0),
                source_order: 0,
                decl_index: i as u32,
            },
            property: d.property.clone(),
            source_offset: d.source_offset,
        })
        .collect();
    let computed = compute(&decls, &Default::default(), 12.0, None, None);
    assert_eq!(
        computed.background_color,
        Some(Color::Cmyk {
            c: 0.2,
            m: 0.3,
            y: 0.0,
            k: 0.0,
            mode: CmykMode::Managed,
        }),
        "Issue 125 — `background: cmyk(...)` must land on \
         `ComputedStyle.background_color` as `Color::Cmyk` verbatim \
         (no sRGB wrap at the cascade-apply seam)",
    );
}

// -----------------------------------------------------------------------------
// Issue 92 — `vertical-align` parser surface (CSS 2.1 §10.8.1).
// -----------------------------------------------------------------------------

/// `vertical-align: sub | super | baseline` parses to the matching
/// [`VerticalAlignValue`] keyword variant.
#[test]
fn issue_92_vertical_align_keywords_parse() {
    use crate::css::property::VerticalAlignValue;
    for (src, expected) in &[
        (
            "p { vertical-align: baseline; }",
            VerticalAlignValue::Baseline,
        ),
        ("p { vertical-align: sub; }", VerticalAlignValue::Sub),
        ("p { vertical-align: super; }", VerticalAlignValue::Super),
    ] {
        let sheet = parse_stylesheet(src);
        let decl = &sheet.rules[0].declarations[0].property;
        match decl {
            Property::VerticalAlign(v) => assert_eq!(v, expected, "source: {src}"),
            other => panic!("expected VerticalAlign, got {other:?} for source: {src}"),
        }
    }
}

/// `vertical-align: <length>` parses to [`VerticalAlignValue::Length`].
#[test]
fn issue_92_vertical_align_length_parses() {
    use crate::css::property::VerticalAlignValue;
    let sheet = parse_stylesheet("p { vertical-align: 4pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::VerticalAlign(VerticalAlignValue::Length(l)) => {
            assert!((l.value - 4.0).abs() < 1e-3);
            assert_eq!(l.unit, LengthUnit::Pt);
        }
        other => panic!("expected VerticalAlign(Length 4pt), got {other:?}"),
    }
}

/// `vertical-align: <percentage>` parses to [`VerticalAlignValue::Percent`].
#[test]
fn issue_92_vertical_align_percentage_parses() {
    use crate::css::property::VerticalAlignValue;
    let sheet = parse_stylesheet("p { vertical-align: 50%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::VerticalAlign(VerticalAlignValue::Percent(p)) => {
            assert!((p - 50.0).abs() < 1e-3, "expected 50, got {p}");
        }
        other => panic!("expected VerticalAlign(Percent 50), got {other:?}"),
    }
}

/// Issue 338 (replaces the Issue 92 collapse pin) — `middle` /
/// `text-top` / `text-bottom` parse to their own typed variants so the
/// inline layout pass (and the Issue 370 table-cell consumer) can read
/// them. Pre-Issue-338 these collapsed to `Baseline` at parse time.
#[test]
fn issue_338_vertical_align_middle_text_top_bottom_parse_to_typed_variants() {
    use crate::css::property::VerticalAlignValue;
    for (kw, expected) in [
        ("middle", VerticalAlignValue::Middle),
        ("text-top", VerticalAlignValue::TextTop),
        ("text-bottom", VerticalAlignValue::TextBottom),
    ] {
        let src = format!("p {{ vertical-align: {kw}; }}");
        let sheet = parse_stylesheet(&src);
        match &sheet.rules[0].declarations[0].property {
            Property::VerticalAlign(v) => assert_eq!(
                *v, expected,
                "keyword `{kw}` must parse to its typed variant (Issue 338)"
            ),
            other => panic!("expected VerticalAlign for `{kw}`, got {other:?}"),
        }
    }
}

/// Issue 370 (supersedes the Issue 338 collapse pin) — `top` / `bottom`
/// now parse to their own typed [`VerticalAlignValue::Top`] /
/// [`VerticalAlignValue::Bottom`] variants so the CSS 2.1 §17.5.3
/// table-cell consumer can read them. The inline layout pass treats them
/// as `baseline` (no shift) — that line-box-relative inline path is still
/// deferred (Issue 338 DEVIATIONS) — but the keyword is preserved at
/// parse time rather than destroyed.
#[test]
fn issue_370_vertical_align_top_bottom_parse_to_typed_variants() {
    use crate::css::property::VerticalAlignValue;
    for (kw, expected) in [
        ("top", VerticalAlignValue::Top),
        ("bottom", VerticalAlignValue::Bottom),
    ] {
        let src = format!("td {{ vertical-align: {kw}; }}");
        let sheet = parse_stylesheet(&src);
        match &sheet.rules[0].declarations[0].property {
            Property::VerticalAlign(v) => assert_eq!(
                *v, expected,
                "keyword `{kw}` must parse to its typed variant (Issue 370)"
            ),
            other => panic!("expected VerticalAlign for `{kw}`, got {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 99 — `color-mix()` + `currentColor` parser surface
// -----------------------------------------------------------------------------

/// Issue 99 — `color: currentColor` parses to typed
/// [`Color::CurrentColor`]. Pre-Issue-99 the `currentcolor` ident
/// failed `parse_color_value` (cssparser's named-colour table doesn't
/// recognise it), so the declaration silently dropped.
#[test]
fn issue99_parse_current_color_ident_lifts_to_typed_sentinel() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("p { color: currentColor; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::CurrentColor)) => {}
        other => panic!(
            "issue99: `color: currentColor` must parse to Color::CurrentColor, got {other:?}"
        ),
    }
}

/// Issue 99 — `border-color: currentColor` longhand parses too.
/// Issue 407 — the single-value form expands to all four edges at
/// parse time.
#[test]
fn issue99_parse_border_color_current_color_longhand() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("p { border-color: currentColor; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderColorShorthand(edges)
            if edges.iter().all(|c| matches!(c, Color::CurrentColor)) => {}
        other => panic!(
            "issue99: `border-color: currentColor` must parse to four CurrentColor edges, \
             got {other:?}"
        ),
    }
}

/// Issue 99 — `color-mix(in cmyk, cmyk(...) 50%, cmyk(...) 50%)` parses
/// to typed [`Color::Mix`] with the args + ratio resolved. The cascade
/// evaluates the mix at apply time so the typed-Color carrier sees a
/// concrete `Cmyk` variant on the computed style.
#[test]
fn issue99_parse_color_mix_in_cmyk() {
    use crate::css::value::Color;
    let sheet =
        parse_stylesheet("p { color: color-mix(in cmyk, cmyk(0,1,0,0) 50%, cmyk(1,0,0,0) 50%); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix {
            space,
            a,
            b,
            ratio_a,
            alpha_scale,
        })) => {
            assert_eq!(space, "cmyk");
            assert!((ratio_a - 0.5).abs() < 1e-3);
            // 50% + 50% sums to 100% — no §17 alpha-multiplication.
            assert!((alpha_scale - 1.0).abs() < 1e-6);
            match a.as_ref() {
                Color::Cmyk { c, m, .. } => {
                    assert!(c.abs() < 1e-3 && (*m - 1.0).abs() < 1e-3);
                }
                other => panic!("first arg should be Cmyk, got {other:?}"),
            }
            match b.as_ref() {
                Color::Cmyk { c, m, .. } => {
                    assert!((*c - 1.0).abs() < 1e-3 && m.abs() < 1e-3);
                }
                other => panic!("second arg should be Cmyk, got {other:?}"),
            }
        }
        other => panic!("issue99: color-mix must parse to Color::Mix, got {other:?}"),
    }
}

/// Issue 99 — `color-mix(in <space>, <color>, <color>)` with no
/// percentages defaults to 50/50 per CSS Color 5 §17.
#[test]
fn issue99_parse_color_mix_default_percentages_are_fifty_fifty() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("p { color: color-mix(in srgb, rgb(0,0,0), rgb(255,255,255)); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix { ratio_a, .. })) => {
            assert!((ratio_a - 0.5).abs() < 1e-6);
        }
        other => panic!("expected Color::Mix, got {other:?}"),
    }
}

/// Issue 99 — `color-mix(in <space>, <color> 30%, <color>)` — the
/// missing percentage is `100% - 30% = 70%`, so the resolved ratio_a
/// is `0.3`.
#[test]
fn issue99_parse_color_mix_one_percentage_complements_other() {
    use crate::css::value::Color;
    let sheet =
        parse_stylesheet("p { color: color-mix(in srgb, rgb(0,0,0) 30%, rgb(255,255,255)); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix { ratio_a, .. })) => {
            assert!(
                (ratio_a - 0.3).abs() < 1e-3,
                "ratio_a: got {ratio_a}, want 0.3"
            );
        }
        other => panic!("expected Color::Mix, got {other:?}"),
    }
}

/// Issue 427 — percentages summing below 100% store the CSS Color 5
/// §17 alpha-multiplication scale on the `Color::Mix` sentinel instead
/// of discarding it: `color-mix(in srgb, red 30%, blue 30%)` →
/// `ratio_a = 0.5`, `alpha_scale = 0.6`.
#[test]
fn issue_427_parse_color_mix_sub_100_sum_stores_alpha_scale() {
    use crate::css::value::Color;
    let sheet =
        parse_stylesheet("p { color: color-mix(in srgb, rgb(255,0,0) 30%, rgb(0,0,255) 30%); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix {
            ratio_a,
            alpha_scale,
            ..
        })) => {
            assert!(
                (ratio_a - 0.5).abs() < 1e-6,
                "ratio_a: got {ratio_a}, want 0.5"
            );
            assert!(
                (alpha_scale - 0.6).abs() < 1e-6,
                "alpha_scale: got {alpha_scale}, want 0.6 (sum 60% / 100)"
            );
        }
        other => panic!("expected Color::Mix, got {other:?}"),
    }
}

/// Issue 99 — Unknown interpolation space is a parse error so the
/// declaration drops via normal cascade error recovery. Issue 132 has
/// since widened the catalogue with `display-p3` / `oklab` / `oklch` /
/// `xyz` / `xyz-d50` / `xyz-d65`; this test now pins the residual
/// rejection path with a genuinely unknown space (`bogus-space`).
#[test]
fn issue99_parse_color_mix_unknown_space_rejects() {
    let sheet = parse_stylesheet(
        "p { color: color-mix(in bogus-space, rgb(0,0,0) 50%, rgb(255,255,255) 50%); }",
    );
    // Either declarations list is empty (rule retained but bad decl
    // dropped) or the parser preserves an unknown-value form; in
    // either case there should be NO `Property::Color(Color::Mix {})`
    // in the rule.
    for decl in &sheet.rules[0].declarations {
        if let Property::Color(CssValue::Color(crate::css::value::Color::Mix { .. })) =
            &decl.property
        {
            panic!("issue99: unknown interpolation space must NOT yield a Color::Mix");
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 133 — `color-mix()` hue-rotation policies + alpha-multiplication
// -----------------------------------------------------------------------------

/// Issue 133 — `color-mix(in oklch longer hue, ...)` parses with the
/// explicit hue-policy keyword pair after the space token. The canonical
/// space string on `Color::Mix.space` carries the multi-word form so
/// `otisk_color::InterpolationSpace::from_keyword` round-trips.
#[test]
fn issue_133_parse_color_mix_oklch_longer_hue() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet(
        "p { color: color-mix(in oklch longer hue, rgb(255,0,0), rgb(0,0,255)); }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix { space, ratio_a, .. })) => {
            assert_eq!(space, "oklch longer hue");
            assert!((ratio_a - 0.5).abs() < 1e-6);
        }
        other => panic!("expected Color::Mix(oklch longer hue), got {other:?}"),
    }
}

/// Issue 133 — bare `in oklch` continues to parse to the canonical
/// `"oklch"` space string (default `Shorter` policy per CSS Color 4
/// §12.4). Issue 132's existing behaviour must NOT regress.
#[test]
fn issue_133_parse_color_mix_oklch_bare_keeps_default_policy() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("p { color: color-mix(in oklch, rgb(255,0,0), rgb(0,0,255)); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix { space, .. })) => {
            assert_eq!(space, "oklch");
        }
        other => panic!("expected Color::Mix(oklch), got {other:?}"),
    }
}

/// Issue 133 — `<hue-policy>` keywords on a non-polar space are
/// silently accepted and dropped per CSS Color 4 §13. The canonical
/// space string round-trips as bare `"srgb"` (the policy is not
/// surfaced because sRGB has no polar component).
#[test]
fn issue_133_parse_color_mix_hue_policy_on_non_polar_dropped() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet(
        "p { color: color-mix(in srgb increasing hue, rgb(255,0,0), rgb(0,0,255)); }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::Color(CssValue::Color(Color::Mix { space, .. })) => {
            assert_eq!(
                space, "srgb",
                "hue policy on a rectangular space must be silently dropped"
            );
        }
        other => panic!("expected Color::Mix(srgb), got {other:?}"),
    }
}

// ----------------------------------------------------------------------------
// Issue 100 — `@page { art-box: <length> }` parsing.
// ----------------------------------------------------------------------------

/// `@page { art-box: 5mm; }` parses to a length value pre-resolved
/// to points and writes the same value into all four per-side slots
/// at parse time (Issue 126 — the shorthand pre-expands so the
/// merge pass can apply a per-side longhand override on top). The
/// containment chain `TrimBox ⊇ ArtBox` is enforced at PDF emit
/// time by [`pdf::emit::validate_box_invariants`].
#[test]
fn issue100_page_rule_art_box_length_in_mm() {
    let sheet = parse_stylesheet("@page { art-box: 5mm; }");
    let expected = 5.0_f32 * 72.0 / 25.4;
    for side in [
        sheet.page_rules[0].art_inset_top,
        sheet.page_rules[0].art_inset_right,
        sheet.page_rules[0].art_inset_bottom,
        sheet.page_rules[0].art_inset_left,
    ] {
        match side {
            Some(pt) => assert!(
                (pt - expected).abs() < 1e-3,
                "art-box: 5mm should resolve to ≈ {expected} pt, got {pt}"
            ),
            None => panic!("expected Some(art_inset_*), got None"),
        }
    }
}

/// `art-box` accepts the same absolute-length unit set as `bleed`
/// (`px / pt / mm / cm / in / pc`). 0.25 in → 18 pt verbatim.
#[test]
fn issue100_page_rule_art_box_accepts_absolute_length_units() {
    let sheet = parse_stylesheet("@page { art-box: 0.25in; }");
    match sheet.page_rules[0].art_inset_top {
        Some(pt) => assert!(
            (pt - 18.0_f32).abs() < 1e-3,
            "0.25in should resolve to ≈ 18 pt, got {pt}"
        ),
        None => panic!("expected Some(art_inset_top)"),
    }
}

/// A bare `@page` with no `art-box` declaration leaves every
/// per-side `art_inset_*` slot at `None` — the resolver picks
/// [`Insets::ZERO`] and ArtBox coincides with TrimBox (the default
/// behaviour the WASM-parity baseline pins to).
#[test]
fn issue100_page_rule_without_art_box_keeps_art_inset_none() {
    let sheet = parse_stylesheet("@page { margin: 25mm; }");
    assert_eq!(sheet.page_rules[0].art_inset_top, None);
    assert_eq!(sheet.page_rules[0].art_inset_right, None);
    assert_eq!(sheet.page_rules[0].art_inset_bottom, None);
    assert_eq!(sheet.page_rules[0].art_inset_left, None);
}

/// A negative `art-box` value is rejected at parse time — the
/// containment chain `TrimBox ⊇ ArtBox` would be inverted by an
/// inset of negative magnitude (ArtBox would grow past the trim
/// edge), so the parser drops the declaration and counts one
/// invalid-declaration tally. The cascade falls back to the
/// initial value (every `art_inset_*` slot stays `None` ⇒ resolver
/// yields [`Insets::ZERO`]).
#[test]
fn issue100_page_rule_art_box_negative_length_is_rejected() {
    let sheet = parse_stylesheet("@page { art-box: -5mm; }");
    assert_eq!(
        sheet.page_rules[0].art_inset_top, None,
        "negative art-box must be rejected at parse time"
    );
    assert_eq!(
        sheet.page_rules[0].art_inset_right, None,
        "negative art-box must be rejected at parse time"
    );
    assert_eq!(
        sheet.page_rules[0].art_inset_bottom, None,
        "negative art-box must be rejected at parse time"
    );
    assert_eq!(
        sheet.page_rules[0].art_inset_left, None,
        "negative art-box must be rejected at parse time"
    );
    assert_eq!(
        sheet.page_rules[0].invalid_declarations, 1,
        "the rejected declaration must be counted into invalid_declarations"
    );
}

/// `art-box` co-exists with `bleed` on the same `@page` rule. Both
/// slots are independently populated; the Phase 5 acceptance bullet
/// (`@page { bleed: 3mm; art-box: 5mm; }`) is verified end-to-end
/// in the pipeline integration tests (see
/// `pipeline_tests::issue100_*`); this test pins the parser
/// boundary.
#[test]
fn issue100_page_rule_bleed_and_art_box_coexist() {
    use crate::css::property::BleedValue;
    let sheet = parse_stylesheet("@page { bleed: 3mm; art-box: 5mm; }");
    let mm_to_pt = 72.0_f32 / 25.4;
    // Bleed expands to all four sides.
    for side in [
        sheet.page_rules[0].bleed_top,
        sheet.page_rules[0].bleed_right,
        sheet.page_rules[0].bleed_bottom,
        sheet.page_rules[0].bleed_left,
    ] {
        match side {
            Some(BleedValue::Length(pt)) => {
                assert!((pt - 3.0 * mm_to_pt).abs() < 1e-3);
            }
            other => panic!("expected Length(3mm), got {other:?}"),
        }
    }
    // art-box: 5mm shorthand pre-expands to all four sides.
    for side in [
        sheet.page_rules[0].art_inset_top,
        sheet.page_rules[0].art_inset_right,
        sheet.page_rules[0].art_inset_bottom,
        sheet.page_rules[0].art_inset_left,
    ] {
        match side {
            Some(pt) => assert!((pt - 5.0 * mm_to_pt).abs() < 1e-3),
            None => panic!("expected Some(art_inset_*)"),
        }
    }
}

// ----------------------------------------------------------------------------
// Issue 126 — per-side `art-box-*` longhands.
// ----------------------------------------------------------------------------

/// `@page { art-box-top: 5mm; art-box-right: 10mm; art-box-bottom:
/// 5mm; art-box-left: 10mm; }` parses each longhand into the matching
/// per-side slot, leaving the other sides at their previous (or
/// `None`) value. Mirrors the per-side `bleed-*` parser pin from
/// Issue 90.
#[test]
fn issue_126_art_box_per_side_longhands_parse() {
    let sheet = parse_stylesheet(
        "@page { art-box-top: 5mm; art-box-right: 10mm; art-box-bottom: 5mm; art-box-left: 10mm; }",
    );
    let mm_to_pt = 72.0_f32 / 25.4;
    let assert_side = |side: Option<f32>, mm: f32| match side {
        Some(pt) => {
            let expected = mm * mm_to_pt;
            assert!(
                (pt - expected).abs() < 1e-3,
                "expected {mm} mm ≈ {expected} pt, got {pt}"
            );
        }
        None => panic!("expected Some(art_inset_*), got None"),
    };
    assert_side(sheet.page_rules[0].art_inset_top, 5.0);
    assert_side(sheet.page_rules[0].art_inset_right, 10.0);
    assert_side(sheet.page_rules[0].art_inset_bottom, 5.0);
    assert_side(sheet.page_rules[0].art_inset_left, 10.0);
}

/// Issue 126 — the `art-box: <length>` shorthand still writes the
/// same value into all four per-side slots. The WASM-parity baseline
/// fixtures don't declare `art-box` so this path is not exercised
/// against the byte-identity gate directly; the pipeline integration
/// test `issue100_bleed_and_art_box_emit_full_containment_chain`
/// covers the byte stream. This unit test pins the parser surface
/// for the shorthand → all-four-sides expansion.
#[test]
fn issue_126_art_box_shorthand_still_sets_all_four_sides() {
    let sheet = parse_stylesheet("@page { art-box: 7mm; }");
    let expected = 7.0_f32 * 72.0 / 25.4;
    for side in [
        sheet.page_rules[0].art_inset_top,
        sheet.page_rules[0].art_inset_right,
        sheet.page_rules[0].art_inset_bottom,
        sheet.page_rules[0].art_inset_left,
    ] {
        match side {
            Some(pt) => assert!(
                (pt - expected).abs() < 1e-3,
                "art-box: 7mm shorthand must write every side; expected {expected}, got {pt}"
            ),
            None => panic!("shorthand must populate every art_inset_* slot"),
        }
    }
}

/// Issue 126 — a per-side longhand declared after the shorthand
/// overrides only the named side; the other three sides retain the
/// shorthand's value. Mirrors `page_rule_bleed_longhand_overrides_shorthand_per_side`.
#[test]
fn issue_126_art_box_longhand_overrides_shorthand_per_side() {
    let sheet = parse_stylesheet("@page { art-box: 3mm; art-box-right: 10mm; }");
    let mm_to_pt = 72.0_f32 / 25.4;
    // Right side picks up the longhand.
    match sheet.page_rules[0].art_inset_right {
        Some(pt) => assert!((pt - 10.0 * mm_to_pt).abs() < 1e-3),
        None => panic!("expected Some(art_inset_right)"),
    }
    // The other three sides retain the shorthand's 3 mm.
    for side in [
        sheet.page_rules[0].art_inset_top,
        sheet.page_rules[0].art_inset_bottom,
        sheet.page_rules[0].art_inset_left,
    ] {
        match side {
            Some(pt) => assert!((pt - 3.0 * mm_to_pt).abs() < 1e-3),
            None => panic!("expected Some(art_inset_*) at shorthand value"),
        }
    }
}

/// Issue 126 — a negative per-side longhand is rejected at parse
/// time, mirroring the `art-box: <length>` shorthand's
/// negative-length guard. The cascade falls back to the initial
/// value for that side (slot stays `None`).
#[test]
fn issue_126_art_box_per_side_negative_length_is_rejected() {
    let sheet = parse_stylesheet("@page { art-box-right: -5mm; }");
    assert_eq!(
        sheet.page_rules[0].art_inset_right, None,
        "negative art-box-right must be rejected at parse time"
    );
    assert_eq!(
        sheet.page_rules[0].invalid_declarations, 1,
        "the rejected declaration must be counted into invalid_declarations"
    );
}

// ----------------------------------------------------------------------------
// Issue 127 — `@page { crop-box }` parser.
// ----------------------------------------------------------------------------

/// `@page { crop-box: 3mm; }` parses to a length value pre-resolved
/// to points and writes the same value into all four per-side slots
/// at parse time. Mirrors Issue 126's `art-box` shorthand pin —
/// `@page { crop-box }` becomes a sub-region of the MediaBox at PDF
/// emit time.
#[test]
fn issue_127_crop_box_shorthand_parses() {
    let sheet = parse_stylesheet("@page { crop-box: 3mm; }");
    let expected = 3.0_f32 * 72.0 / 25.4;
    for side in [
        sheet.page_rules[0].crop_inset_top,
        sheet.page_rules[0].crop_inset_right,
        sheet.page_rules[0].crop_inset_bottom,
        sheet.page_rules[0].crop_inset_left,
    ] {
        match side {
            Some(pt) => assert!(
                (pt - expected).abs() < 1e-3,
                "crop-box: 3mm should resolve to ≈ {expected} pt, got {pt}"
            ),
            None => panic!("expected Some(crop_inset_*), got None"),
        }
    }
}

/// `@page { crop-box-top: 5mm; crop-box-right: 10mm; crop-box-bottom:
/// 5mm; crop-box-left: 10mm; }` parses each longhand into the matching
/// per-side slot. Mirrors `issue_126_art_box_per_side_longhands_parse`
/// verbatim for the `crop-box-*` surface.
#[test]
fn issue_127_crop_box_per_side_longhands_parse() {
    let sheet = parse_stylesheet(
        "@page { crop-box-top: 5mm; crop-box-right: 10mm; crop-box-bottom: 5mm; crop-box-left: 10mm; }",
    );
    let mm_to_pt = 72.0_f32 / 25.4;
    let assert_side = |side: Option<f32>, mm: f32| match side {
        Some(pt) => {
            let expected = mm * mm_to_pt;
            assert!(
                (pt - expected).abs() < 1e-3,
                "expected {mm} mm ≈ {expected} pt, got {pt}"
            );
        }
        None => panic!("expected Some(crop_inset_*), got None"),
    };
    assert_side(sheet.page_rules[0].crop_inset_top, 5.0);
    assert_side(sheet.page_rules[0].crop_inset_right, 10.0);
    assert_side(sheet.page_rules[0].crop_inset_bottom, 5.0);
    assert_side(sheet.page_rules[0].crop_inset_left, 10.0);
}

/// A bare `@page` with no `crop-box` declaration leaves every
/// per-side `crop_inset_*` slot at `None` — the resolver returns
/// `None` and the PDF emit pass omits the `/CropBox` dict entry
/// entirely (PDF readers default `/CropBox` to MediaBox per PDF 1.7
/// §14.11.2). This is the WASM-parity baseline that the 52 fixtures
/// all hit.
#[test]
fn issue_127_page_rule_without_crop_box_keeps_crop_inset_none() {
    let sheet = parse_stylesheet("@page { margin: 25mm; }");
    assert_eq!(sheet.page_rules[0].crop_inset_top, None);
    assert_eq!(sheet.page_rules[0].crop_inset_right, None);
    assert_eq!(sheet.page_rules[0].crop_inset_bottom, None);
    assert_eq!(sheet.page_rules[0].crop_inset_left, None);
}

// Issue 109 — `@endnotes` at-rule + `flow-into: endnotes`.

/// `@endnotes { border-top: 0.5pt solid black; font-size: 9pt; }`
/// parses into a single top-level at-rule whose
/// [`Stylesheet::endnotes_at_rule`] is `Some` with the descriptors
/// folded onto the dedicated slots. Issue 109 acceptance bullet
/// "@endnotes { font-size: 9pt; border-top: 0.5pt solid black; }
/// styles the section."
#[test]
fn issue_109_endnotes_at_rule_parses() {
    let sheet = parse_stylesheet(
        "@endnotes { border-top: 0.5pt solid black; padding-top: 4pt; font-size: 9pt; }",
    );
    let rule = sheet
        .endnotes_at_rule
        .as_ref()
        .expect("@endnotes block captured into stylesheet");
    assert!(
        rule.border_top.is_some(),
        "border-top descriptor captured into slot",
    );
    assert!(rule.padding_top.is_some(), "padding-top folded onto slot");
    assert!(
        rule.font_size.unwrap() > 0.0,
        "font-size folded as positive length",
    );
}

/// A stylesheet without an `@endnotes` block leaves
/// [`Stylesheet::endnotes_at_rule`] at `None` — preserves the WASM-
/// parity baseline (every baseline fixture hits this branch).
#[test]
fn issue_109_no_endnotes_at_rule_yields_none() {
    let sheet = parse_stylesheet("p { color: red; }");
    assert!(
        sheet.endnotes_at_rule.is_none(),
        "stylesheet without `@endnotes` must leave the slot None",
    );
}

/// `flow-into: endnotes` parses into
/// [`Property::FlowInto(FlowIntoValue::Endnotes)`]. Issue 109's CSS
/// surface — closes DEVIATIONS 91.C.
#[test]
fn issue_109_flow_into_endnotes_parses() {
    use crate::css::property::{FlowIntoValue, Property};
    let sheet = parse_stylesheet(".en { flow-into: endnotes; }");
    let rule = &sheet.rules[0];
    let decl = &rule.declarations[0];
    match &decl.property {
        Property::FlowInto(FlowIntoValue::Endnotes) => {}
        other => panic!("expected FlowInto(Endnotes), got {other:?}"),
    }
}

/// `flow-into: none` (initial value) parses to
/// [`FlowIntoValue::None_`]; an unknown ident (e.g. a future named-flow
/// region) collapses to `None_` for forward compatibility per the
/// parser doc-block.
#[test]
fn issue_109_flow_into_none_and_unknown_collapse_to_initial() {
    use crate::css::property::{FlowIntoValue, Property};
    let sheet = parse_stylesheet(".a { flow-into: none; } .b { flow-into: page-balance; }");
    let mut got: Vec<FlowIntoValue> = Vec::new();
    for rule in &sheet.rules {
        for decl in &rule.declarations {
            if let Property::FlowInto(v) = &decl.property {
                got.push(*v);
            }
        }
    }
    assert_eq!(
        got,
        vec![FlowIntoValue::None_, FlowIntoValue::None_],
        "`flow-into: none` and unknown ident both collapse to None_",
    );
}

/// `@endnotes { color: red; background-color: #ffeeaa; }` folds onto
/// the area's resolved colour slots. Mirrors the matching `@footnote`
/// at-rule test (`issue_91_footnote_at_rule_color_and_background`).
#[test]
fn issue_109_endnotes_at_rule_color_and_background() {
    let sheet = parse_stylesheet("@endnotes { color: red; background-color: #ffeeaa; }");
    let rule = sheet
        .endnotes_at_rule
        .as_ref()
        .expect("@endnotes block captured");
    assert_eq!(rule.color, Some(Rgb::new(255, 0, 0)));
    assert_eq!(rule.background_color, Some(Rgb::new(255, 0xee, 0xaa)));
}

/// Two `@endnotes` blocks in the same stylesheet: the **later** rule
/// wins (CSS cascade tie-break — last-source-order wins). Earlier
/// declarations on the same slot are overridden by later ones.
#[test]
fn issue_109_later_endnotes_at_rule_wins() {
    let sheet = parse_stylesheet(
        "@endnotes { font-size: 8pt; } \
         @endnotes { font-size: 11pt; }",
    );
    let rule = sheet
        .endnotes_at_rule
        .as_ref()
        .expect("@endnotes block captured");
    let pt = rule.font_size.expect("font-size folded");
    assert!(
        (pt - 11.0).abs() < 1e-3,
        "later @endnotes block must win (CSS tie-break); got {pt}",
    );
}

/// Issue 135 (closes 109.D) — `@endnotes { range: section }` parses
/// into `ParsedEndnotesAtRule::range == EndnotesRange::Section`. The
/// default — when `range` is omitted — is
/// `EndnotesRange::Document`, preserving the Issue 109 baseline for
/// existing stylesheets.
#[test]
fn issue_135_endnotes_range_section_parses() {
    use crate::css::parse::EndnotesRange;
    let sheet = parse_stylesheet("@endnotes { range: section; }");
    let rule = sheet
        .endnotes_at_rule
        .as_ref()
        .expect("@endnotes block captured");
    assert_eq!(
        rule.range,
        EndnotesRange::Section,
        "`range: section` must fold to EndnotesRange::Section",
    );
}

/// Issue 135 — `range: document` (explicit) folds to
/// `EndnotesRange::Document`. An omitted `range` descriptor also
/// folds to `Document` via the type's `Default` derive — pinned
/// alongside the explicit-value case so any future cascade change
/// doesn't silently shift the default.
#[test]
fn issue_135_endnotes_range_document_is_default() {
    use crate::css::parse::EndnotesRange;
    let explicit = parse_stylesheet("@endnotes { range: document; }");
    assert_eq!(
        explicit
            .endnotes_at_rule
            .as_ref()
            .expect("rule captured")
            .range,
        EndnotesRange::Document,
    );
    let implicit = parse_stylesheet("@endnotes { font-size: 9pt; }");
    assert_eq!(
        implicit
            .endnotes_at_rule
            .as_ref()
            .expect("rule captured")
            .range,
        EndnotesRange::Document,
        "omitted `range` descriptor must default to Document",
    );
}

// ---------------------------------------------------------------------------
// Issue 110 (closes 93.A) — `shape-outside` parser (CSS Shapes 1 §3).
// ---------------------------------------------------------------------------

/// `shape-outside: none` is the initial value and parses to
/// [`ShapeOutside::None`].
#[test]
fn issue_110_shape_outside_none_parses() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: none; }");
    let rule = &sheet.rules[0];
    let decl = &rule.declarations[0];
    match &decl.property {
        Property::ShapeOutside(ShapeOutside::None) => {}
        other => panic!("expected ShapeOutside::None, got {other:?}"),
    }
}

/// `shape-outside: circle(50pt)` parses with a NaN-sentinel center
/// (the parser doesn't have layout context to resolve the float's
/// geometric center; the page assembler fills in the center post-
/// layout via the `(w/2, h/2)` substitution in
/// `compute_float_placements`). The radius itself folds to a
/// non-negative `f32` in points.
#[test]
fn issue_110_shape_outside_circle_parses_with_implicit_center() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: circle(50pt); }");
    let rule = &sheet.rules[0];
    match &rule.declarations[0].property {
        Property::ShapeOutside(ShapeOutside::Circle { r, cx, cy }) => {
            assert!((r - 50.0).abs() < 1e-3, "circle radius = 50pt, got {r}");
            assert!(cx.is_nan(), "cx sentinel for implicit center, got {cx}");
            assert!(cy.is_nan(), "cy sentinel for implicit center, got {cy}");
        }
        other => panic!("expected ShapeOutside::Circle, got {other:?}"),
    }
}

/// `shape-outside: circle(40pt at 50pt 60pt)` parses with explicit
/// center coordinates.
#[test]
fn issue_110_shape_outside_circle_parses_with_at_clause() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: circle(40pt at 50pt 60pt); }");
    let rule = &sheet.rules[0];
    match &rule.declarations[0].property {
        Property::ShapeOutside(ShapeOutside::Circle { r, cx, cy }) => {
            assert!((r - 40.0).abs() < 1e-3, "radius={r}");
            assert!((cx - 50.0).abs() < 1e-3, "cx={cx}");
            assert!((cy - 60.0).abs() < 1e-3, "cy={cy}");
        }
        other => panic!("expected ShapeOutside::Circle, got {other:?}"),
    }
}

/// `shape-outside: inset(10pt)` parses to a uniform inset value in
/// points. CSS Shapes 1 §3.4.
#[test]
fn issue_110_shape_outside_inset_parses() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: inset(10pt); }");
    let rule = &sheet.rules[0];
    match &rule.declarations[0].property {
        Property::ShapeOutside(ShapeOutside::Inset(i)) => {
            assert!((i - 10.0).abs() < 1e-3, "inset = 10pt, got {i}");
        }
        other => panic!("expected ShapeOutside::Inset, got {other:?}"),
    }
}

/// `shape-outside: polygon(0 0, 100pt 0, 50pt 100pt)` parses to a
/// three-vertex polygon (the Issue 110 acceptance fixture's shape).
/// Bare-number coordinates are accepted as `pt` — a Phase 5
/// ergonomic shortcut documented on `parse_shape_length_pt`.
#[test]
fn issue_110_shape_outside_polygon_parses_three_vertices() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: polygon(0 0, 100pt 0, 50pt 100pt); }");
    let rule = &sheet.rules[0];
    match &rule.declarations[0].property {
        Property::ShapeOutside(ShapeOutside::Polygon(points)) => {
            assert_eq!(points.len(), 3, "expected 3 vertices, got {}", points.len());
            assert!((points[0].0 - 0.0).abs() < 1e-3 && (points[0].1 - 0.0).abs() < 1e-3);
            assert!((points[1].0 - 100.0).abs() < 1e-3 && (points[1].1 - 0.0).abs() < 1e-3);
            assert!((points[2].0 - 50.0).abs() < 1e-3 && (points[2].1 - 100.0).abs() < 1e-3);
        }
        other => panic!("expected ShapeOutside::Polygon, got {other:?}"),
    }
}

/// `shape-outside: url("alpha.png")` parses-and-collapses to
/// [`ShapeOutside::None`] (Phase 6 image silhouette — Issue 110
/// deferral). Keeps existing stylesheets parsing.
#[test]
fn issue_110_shape_outside_image_collapses_to_none() {
    use crate::css::property::{Property, ShapeOutside};
    let sheet = parse_stylesheet(".a { shape-outside: url(\"alpha.png\"); }");
    let rule = &sheet.rules[0];
    match &rule.declarations[0].property {
        Property::ShapeOutside(ShapeOutside::None) => {}
        other => panic!("expected ShapeOutside::None for url() fallback, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 111 — `writing-mode` parser surface (CSS Writing Modes 3 §3.1).
// -----------------------------------------------------------------------------

/// `writing-mode: horizontal-tb | vertical-rl | vertical-lr` parses to
/// the matching [`WritingModeValue`] keyword variant. Phase 5 shipped
/// these three values; the `sideways-*` keywords are widened in
/// Issue 130 (Phase 6) — see the `issue_130_*` tests further down for
/// the parser pin on the new variants.
#[test]
fn issue_111_writing_mode_keywords_parse() {
    use crate::css::property::WritingModeValue;
    for (src, expected) in &[
        (
            "p { writing-mode: horizontal-tb; }",
            WritingModeValue::HorizontalTb,
        ),
        (
            "p { writing-mode: vertical-rl; }",
            WritingModeValue::VerticalRl,
        ),
        (
            "p { writing-mode: vertical-lr; }",
            WritingModeValue::VerticalLr,
        ),
    ] {
        let sheet = parse_stylesheet(src);
        let decl = &sheet.rules[0].declarations[0].property;
        match decl {
            Property::WritingMode(v) => assert_eq!(v, expected, "source: {src}"),
            other => panic!("expected WritingMode, got {other:?} for source: {src}"),
        }
    }
}

/// An unrecognised `writing-mode` value drops the declaration at
/// parse time rather than silently collapsing to `HorizontalTb`. The
/// `Property::Unknown` fallback path is reserved for unrecognised
/// property *names*, so an unrecognised value inside a known
/// property's grammar drops the declaration entirely — the rule
/// ends up with zero declarations from the malformed line, while a
/// well-formed sibling declaration survives.
///
/// Issue 130 widened the parser with `sideways-rl` / `sideways-lr`,
/// so this test pins the contract using a value that is genuinely
/// not in the grammar (`vertical-tb`, a typo of `vertical-rl` /
/// `horizontal-tb`).
#[test]
fn issue_111_writing_mode_unknown_keyword_drops_declaration() {
    use crate::css::property::WritingModeValue;
    // The malformed declaration drops; the well-formed `color: red`
    // sibling survives. This pins the "drop, don't collapse" contract.
    let sheet = parse_stylesheet("p { writing-mode: vertical-tb; color: red; }");
    let decls = &sheet.rules[0].declarations;
    // Whatever survives must NOT be a WritingMode(HorizontalTb) —
    // that would mean the parser silently fell back to the initial
    // value, masking the unrecognised keyword.
    for decl in decls {
        assert!(
            !matches!(
                &decl.property,
                Property::WritingMode(WritingModeValue::HorizontalTb)
            ),
            "writing-mode: vertical-tb must drop, NOT silently collapse to HorizontalTb"
        );
    }
    // The color: red sibling must have survived — confirms the
    // parser dropped just the malformed declaration, not the
    // whole rule.
    let color_present = decls
        .iter()
        .any(|d| matches!(&d.property, Property::Color(_)));
    assert!(
        color_present,
        "the well-formed `color: red` sibling must survive the malformed \
         `writing-mode: vertical-tb`; got decls={decls:?}"
    );
}

/// [`WritingModeValue::is_vertical`] returns `true` for `vertical-rl` /
/// `vertical-lr` and `false` for `horizontal-tb` — the predicate the
/// PDF emit pass uses to decide whether to wrap the page content
/// stream in a 90° rotation transform. Issue 130 widened the
/// predicate with the `sideways-*` variants, which share the
/// vertical block-progression axis with their `vertical-*` cousins.
#[test]
fn issue_111_writing_mode_is_vertical_predicate() {
    use crate::css::property::WritingModeValue;
    assert!(!WritingModeValue::HorizontalTb.is_vertical());
    assert!(WritingModeValue::VerticalRl.is_vertical());
    assert!(WritingModeValue::VerticalLr.is_vertical());
    assert!(WritingModeValue::SidewaysRl.is_vertical());
    assert!(WritingModeValue::SidewaysLr.is_vertical());
}

// -----------------------------------------------------------------------------
// Issue 130 — `sideways-rl` / `sideways-lr` parser widening (closes 111.C).
// -----------------------------------------------------------------------------

/// `writing-mode: sideways-rl` parses to the typed
/// [`WritingModeValue::SidewaysRl`] variant — pins the Issue 130
/// parser widening. Phase 5 Issue 111 explicitly *rejected* this
/// keyword at parse time; Phase 6 Issue 130 accepts it.
#[test]
fn issue_130_sideways_rl_parses_to_typed_variant() {
    use crate::css::property::WritingModeValue;
    let sheet = parse_stylesheet("p { writing-mode: sideways-rl; }");
    let decl = &sheet.rules[0].declarations[0].property;
    match decl {
        Property::WritingMode(WritingModeValue::SidewaysRl) => {}
        other => panic!("expected Property::WritingMode(SidewaysRl), got {other:?}"),
    }
}

/// `writing-mode: sideways-lr` parses to the typed
/// [`WritingModeValue::SidewaysLr`] variant — twin pin for the
/// left-stacking sideways mode.
#[test]
fn issue_130_sideways_lr_parses_to_typed_variant() {
    use crate::css::property::WritingModeValue;
    let sheet = parse_stylesheet("p { writing-mode: sideways-lr; }");
    let decl = &sheet.rules[0].declarations[0].property;
    match decl {
        Property::WritingMode(WritingModeValue::SidewaysLr) => {}
        other => panic!("expected Property::WritingMode(SidewaysLr), got {other:?}"),
    }
}

// ============================================================================
// Issue 112 — `direction` property + `float: inline-start / inline-end`
// parser surface (CSS Writing Modes 3 §2.1 + CSS Logical Properties 1 §3,
// closes DEVIATIONS 57.4).
// ============================================================================

/// `direction: ltr | rtl` parses to a typed [`DirectionValue`] payload
/// via [`Property::Direction`] (Issue 112); unrecognised values fail at
/// parse time and drop the declaration.
#[test]
fn issue_112_direction_keywords_parse() {
    use crate::css::property::{DirectionValue, Property};
    let sheet = parse_stylesheet(
        "
        a { direction: ltr; }
        b { direction: rtl; }
        ",
    );
    let expected = [DirectionValue::Ltr, DirectionValue::Rtl];
    for (i, (rule, want)) in sheet.rules.iter().zip(expected.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Direction(got) if got == want => {}
            other => panic!("rule {i}: expected Direction({want:?}), got {other:?}"),
        }
    }
}

/// `direction: <unknown-keyword>` fails at parse time so the
/// declaration drops to `Property::Unknown` and Issue 26's `E0003`
/// diagnostic surface fires. A well-formed `color: red` sibling in the
/// same rule must survive (per-declaration recovery).
#[test]
fn issue_112_direction_unknown_keyword_drops_declaration() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet("a { direction: oblique; color: red; }");
    let decls = &sheet.rules[0].declarations;
    let direction_present = decls
        .iter()
        .any(|d| matches!(&d.property, Property::Direction(_)));
    assert!(
        !direction_present,
        "malformed `direction: oblique` must drop; got decls={decls:?}"
    );
    let color_present = decls
        .iter()
        .any(|d| matches!(&d.property, Property::Color(_)));
    assert!(
        color_present,
        "well-formed `color: red` sibling must survive; got decls={decls:?}"
    );
}

/// `float: inline-start | inline-end` parses to typed
/// [`FloatValue::InlineStart`] / [`FloatValue::InlineEnd`] (Issue 112,
/// closes DEVIATIONS 57.4). The compute pass resolves these to
/// physical `Left` / `Right` — but the parser must preserve the
/// declared variant so the resolver has something to consume.
#[test]
fn issue_112_float_logical_keywords_parse_to_typed_values() {
    use crate::css::property::{FloatValue, Property};
    let sheet = parse_stylesheet(".s { float: inline-start; } .e { float: inline-end; }");
    let want = [FloatValue::InlineStart, FloatValue::InlineEnd];
    for (i, (rule, w)) in sheet.rules.iter().zip(want.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Float(got) if got == w => {}
            other => panic!("rule {i}: expected Float({w:?}), got {other:?}"),
        }
    }
}

/// Issue 137 — `clear: inline-start | inline-end` parses to typed
/// [`ClearValue::InlineStart`] / [`ClearValue::InlineEnd`] payloads,
/// mirroring the [`FloatValue`] logical-direction arm shipped by
/// Issue 112. The compute pass resolves these to physical
/// `Left` / `Right` via `fixup_logical_clears` — but the parser must
/// preserve the declared variant so the resolver has something to
/// consume (the pre-Issue-137 path collapsed both keywords to
/// `None_`).
#[test]
fn issue_137_clear_logical_keywords_parse_to_typed_values() {
    use crate::css::property::{ClearValue, Property};
    let sheet = parse_stylesheet(".s { clear: inline-start; } .e { clear: inline-end; }");
    let want = [ClearValue::InlineStart, ClearValue::InlineEnd];
    for (i, (rule, w)) in sheet.rules.iter().zip(want.iter()).enumerate() {
        match &rule.declarations[0].property {
            Property::Clear(got) if got == w => {}
            other => panic!("rule {i}: expected Clear({w:?}), got {other:?}"),
        }
    }
}

/// Issue 165 — `text-align: start` parses to
/// [`TextAlignValue::Start`] (the initial value per CSS Text 3 §7.1).
/// Every other keyword (`end | left | right | center | justify`)
/// rides the same parser arm and lands on its matching variant.
/// CSS-wide keywords reach the compute pass. This pins the parser
/// surface so Issue 165's layout integration has a known-good keyword
/// to consume.
#[test]
fn issue_165_text_align_start_parses_to_typed_value() {
    use crate::css::property::TextAlignValue;
    for (src, expected) in [
        ("start", TextAlignValue::Start),
        ("end", TextAlignValue::End),
        ("left", TextAlignValue::Left),
        ("right", TextAlignValue::Right),
        ("center", TextAlignValue::Center),
        ("justify", TextAlignValue::Justify),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-align: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextAlign(got) => assert_eq!(
                *got, expected,
                "text-align: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected TextAlign({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-align");
}

/// Issue 215 — every `text-align-last` keyword (CSS Text 4 §7.2)
/// parses to its matching [`TextAlignLastValue`] variant; CSS-wide
/// keywords reach the compute pass. Pins the parser
/// surface so the cascade + emit layers have a known-good keyword to
/// consume.
#[test]
fn issue_215_text_align_last_parses_to_typed_value() {
    use crate::css::property::TextAlignLastValue;
    for (src, expected) in [
        ("auto", TextAlignLastValue::Auto),
        ("start", TextAlignLastValue::Start),
        ("end", TextAlignLastValue::End),
        ("left", TextAlignLastValue::Left),
        ("right", TextAlignLastValue::Right),
        ("center", TextAlignLastValue::Center),
        ("justify", TextAlignLastValue::Justify),
        ("match-parent", TextAlignLastValue::MatchParent),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-align-last: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextAlignLast(got) => assert_eq!(
                *got, expected,
                "text-align-last: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected TextAlignLast({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-align-last");
}

/// Issue 215 — an unrecognised keyword on `text-align-last` causes
/// the declaration to be dropped (parse error). The check guards
/// against silently coercing typos (`text-align-last: justified`) to
/// a default value, which would mask author errors.
#[test]
fn issue_215_text_align_last_unknown_keyword_drops_declaration() {
    let sheet = parse_stylesheet("p { text-align-last: justified; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "unknown text-align-last keyword must be dropped, got {:?}",
        sheet.rules[0].declarations
    );
}

/// Issue 308 — `hanging-punctuation` (CSS Text 4 §9.2) parses its
/// flag grammar `none | [ first || [ force-end | allow-end ] || last ]`
/// into the [`HangingPunctuationValue`] struct in any order; `none`
/// is the all-false default; an unknown
/// keyword (or a duplicate / mutually-exclusive pair) drops the
/// declaration.
#[test]
fn issue_308_hanging_punctuation_parses_to_typed_value() {
    use crate::css::property::{HangingPunctuationEnd, HangingPunctuationValue};
    let v = |first, last, end| HangingPunctuationValue { first, last, end };
    for (src, expected) in [
        ("none", HangingPunctuationValue::default()),
        ("first", v(true, false, HangingPunctuationEnd::None)),
        ("last", v(false, true, HangingPunctuationEnd::None)),
        ("force-end", v(false, false, HangingPunctuationEnd::Force)),
        ("allow-end", v(false, false, HangingPunctuationEnd::Allow)),
        ("first last", v(true, true, HangingPunctuationEnd::None)),
        (
            "first last force-end",
            v(true, true, HangingPunctuationEnd::Force),
        ),
        // Order-independent: same as `first last force-end`.
        (
            "force-end last first",
            v(true, true, HangingPunctuationEnd::Force),
        ),
        (
            "allow-end first",
            v(true, false, HangingPunctuationEnd::Allow),
        ),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ hanging-punctuation: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::HangingPunctuation(got) => assert_eq!(
                *got, expected,
                "hanging-punctuation: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected HangingPunctuation({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("hanging-punctuation");
    // Unknown keyword, duplicate flag, and mutually-exclusive pair all
    // drop the declaration.
    for src in ["wibble", "first first", "force-end allow-end"] {
        let sheet = parse_stylesheet(&format!("p {{ hanging-punctuation: {src}; }}"));
        assert!(
            sheet.rules[0].declarations.is_empty(),
            "invalid hanging-punctuation `{src}` must be dropped, got {:?}",
            sheet.rules[0].declarations
        );
    }
}

/// Issue 167 — `line-height: normal` parses to
/// [`LineHeightValue::Normal`] (the initial value per CSS 2.1 §10.8).
/// This pins the parser's keyword arm so
/// the layout integration has a known-good default to consume.
#[test]
fn issue_167_line_height_normal_parses_to_typed_value() {
    use crate::css::property::LineHeightValue;
    let sheet = parse_stylesheet("p { line-height: normal; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Normal) => {}
        other => panic!("line-height: normal should parse to Normal, got {other:?}"),
    }
    assert_css_wide_keywords("line-height");
}

/// Issue 167 — `line-height: <number>` parses to
/// [`LineHeightValue::Number`] (a bare unitless multiplier per CSS
/// 2.1 §10.8). The number is preserved verbatim and resolved against
/// the run's own `font-size` at layout time.
#[test]
fn issue_167_line_height_number_parses_to_typed_value() {
    use crate::css::property::LineHeightValue;
    for (src, expected) in [("1.4", 1.4_f32), ("2", 2.0), ("1.5", 1.5)] {
        let sheet = parse_stylesheet(&format!("p {{ line-height: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::LineHeight(LineHeightValue::Number(n)) => assert!(
                (*n - expected).abs() < 1e-6,
                "line-height: {src} parsed as Number({n}), expected Number({expected})",
            ),
            other => panic!("line-height: {src} should parse to Number, got {other:?}"),
        }
    }
}

/// Issue 167 — `line-height: <length>` and `line-height: <percentage>`
/// parse to [`LineHeightValue::Length`] / [`LineHeightValue::Percent`]
/// respectively. The unit is preserved (`pt`, `em`, `px`) so the
/// inline-layout pipeline can resolve against the run's own
/// `font-size` at line-emit time.
#[test]
fn issue_167_line_height_length_parses_to_typed_value() {
    use crate::css::property::LineHeightValue;
    use crate::css::value::LengthUnit;
    // Absolute length.
    let sheet = parse_stylesheet("p { line-height: 24pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Length(l)) => {
            assert!((l.value - 24.0).abs() < 1e-6);
            assert_eq!(l.unit, LengthUnit::Pt);
        }
        other => panic!("line-height: 24pt should parse to Length(24pt), got {other:?}"),
    }
    // Em length.
    let sheet = parse_stylesheet("p { line-height: 1.5em; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Length(l)) => {
            assert!((l.value - 1.5).abs() < 1e-6);
            assert_eq!(l.unit, LengthUnit::Em);
        }
        other => panic!("line-height: 1.5em should parse to Length(1.5em), got {other:?}"),
    }
    // Px length.
    let sheet = parse_stylesheet("p { line-height: 12px; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Length(l)) => {
            assert!((l.value - 12.0).abs() < 1e-6);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("line-height: 12px should parse to Length(12px), got {other:?}"),
    }
    // Percentage.
    let sheet = parse_stylesheet("p { line-height: 150%; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Percent(p)) => {
            assert!((*p - 150.0).abs() < 1e-6);
        }
        other => panic!("line-height: 150% should parse to Percent(150), got {other:?}"),
    }
}

/// Issue 403 — `line-height: calc(...)`. An absolute expression folds
/// at parse time to a plain `pt` [`LineHeightValue::Length`]; a
/// relative one (`em`/`rem`/`%` term) is carried as
/// [`LineHeightValue::Calc`] so the compute pass can fold it against
/// the element's own font-size. Pre-403 the relative form fell into
/// the parser's defensive arm and silently became `normal`.
#[test]
fn issue_403_line_height_calc_parses_without_silent_normal() {
    use crate::css::property::LineHeightValue;
    use crate::css::value::LengthUnit;
    // Absolute calc → folded Length at parse time.
    let sheet = parse_stylesheet("p { line-height: calc(12pt + 3pt); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Length(l)) => {
            assert!((l.value - 15.0).abs() < 1e-6);
            assert_eq!(l.unit, LengthUnit::Pt);
        }
        other => {
            panic!("line-height: calc(12pt + 3pt) should fold to Length(15pt), got {other:?}")
        }
    }
    // Relative calc → symbolic Calc carrier (NOT Normal).
    let sheet = parse_stylesheet("p { line-height: calc(1em + 2pt); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Calc(c)) => {
            assert!((c.em - 1.0).abs() < 1e-6, "em coefficient; got {:?}", c);
            assert!((c.pt - 2.0).abs() < 1e-6, "pt coefficient; got {:?}", c);
            assert!(c.percent.abs() < 1e-6 && c.rem.abs() < 1e-6, "got {:?}", c);
        }
        other => panic!(
            "line-height: calc(1em + 2pt) must carry a Calc (never silent normal), got {other:?}"
        ),
    }
    // Percent-bearing calc — also a symbolic carrier (line-height
    // percent keys off font-size, resolvable at compute time).
    let sheet = parse_stylesheet("p { line-height: calc(150% + 2pt); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::LineHeight(LineHeightValue::Calc(c)) => {
            assert!((c.percent - 150.0).abs() < 1e-6, "got {:?}", c);
            assert!((c.pt - 2.0).abs() < 1e-6, "got {:?}", c);
        }
        other => panic!(
            "line-height: calc(150% + 2pt) must carry a Calc (never silent normal), got {other:?}"
        ),
    }
}

/// Issue 192 — `transform: rotate(45deg)` parses to a Property::Transform
/// with a Rotate function in radians.
#[test]
fn issue_192_transform_rotate_parses() {
    use crate::css::property::{Property, TransformFunction};
    let sheet = parse_stylesheet(".r { transform: rotate(45deg); }");
    assert!(!sheet.rules.is_empty(), "rule must parse");
    let decls = &sheet.rules[0].declarations;
    assert!(!decls.is_empty(), "declaration must parse");
    let p = &decls[0].property;
    match p {
        Property::Transform(list) => {
            assert_eq!(list.0.len(), 1, "single rotate function");
            match list.0[0] {
                TransformFunction::Rotate(rad) => {
                    let expected = 45.0_f32.to_radians();
                    assert!(
                        (rad - expected).abs() < 1e-5,
                        "expected {expected} rad, got {rad}"
                    );
                }
                ref f => panic!("expected Rotate, got {f:?}"),
            }
        }
        other => panic!("expected Property::Transform, got {other:?}"),
    }
}

/// Issue 431 — `transform: translateX(-50%)` must carry the percentage
/// symbolically, not collapse to 0. Resolution against the border box
/// happens in the page assembler.
#[test]
fn issue431_translatex_percentage_carries_symbolically() {
    use crate::css::property::{Property, TransformFunction};
    let sheet = parse_stylesheet(".r { transform: translateX(-50%); }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Transform(list) => match list.0[0] {
            TransformFunction::Translate(tx, ty) => {
                assert_eq!(tx, LengthValue::new(-50.0, LengthUnit::Percent));
                assert_eq!(ty, LengthValue::new(0.0, LengthUnit::Pt));
            }
            ref f => panic!("expected Translate, got {f:?}"),
        },
        other => panic!("expected Property::Transform, got {other:?}"),
    }
}

/// Issue 431 — `translate(50%, 25%)` two-arg form carries both
/// percentages; `translateY(30%)` lands on the Y component.
#[test]
fn issue431_translate_two_arg_and_translatey_percentages() {
    use crate::css::property::{Property, TransformFunction};
    let sheet = parse_stylesheet(
        ".a { transform: translate(50%, 25%); } .b { transform: translateY(30%); }",
    );
    let a = &sheet.rules[0].declarations[0].property;
    match a {
        Property::Transform(list) => match list.0[0] {
            TransformFunction::Translate(tx, ty) => {
                assert_eq!(tx, LengthValue::new(50.0, LengthUnit::Percent));
                assert_eq!(ty, LengthValue::new(25.0, LengthUnit::Percent));
            }
            ref f => panic!("expected Translate, got {f:?}"),
        },
        other => panic!("expected Property::Transform, got {other:?}"),
    }
    let b = &sheet.rules[1].declarations[0].property;
    match b {
        Property::Transform(list) => match list.0[0] {
            TransformFunction::Translate(tx, ty) => {
                assert_eq!(tx, LengthValue::new(0.0, LengthUnit::Pt));
                assert_eq!(ty.unit, LengthUnit::Percent);
                assert!((ty.value - 30.0).abs() < 1e-4, "ty = 30%, got {ty:?}");
            }
            ref f => panic!("expected Translate, got {f:?}"),
        },
        other => panic!("expected Property::Transform, got {other:?}"),
    }
}

/// `translateX(-12mm)` keeps the author's unit through the parser; the
/// compute pass resolves it to points.
#[test]
fn issue431_translatex_absolute_length_keeps_unit() {
    use crate::css::property::{Property, TransformFunction};
    let sheet = parse_stylesheet(".r { transform: translateX(-12mm); }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Transform(list) => match list.0[0] {
            TransformFunction::Translate(tx, ty) => {
                assert_eq!(tx, LengthValue::new(-12.0, LengthUnit::Mm));
                assert_eq!(ty, LengthValue::new(0.0, LengthUnit::Pt));
            }
            ref f => panic!("expected Translate, got {f:?}"),
        },
        other => panic!("expected Property::Transform, got {other:?}"),
    }
}

/// Issue 431 — the individual `translate` property (Issue 220) shares
/// the component parser: `translate: -50% 10pt` carries the X
/// percentage symbolically and the Y length as declared.
#[test]
fn issue431_individual_translate_property_percentage() {
    use crate::css::property::{Property, TranslateValue};
    let sheet = parse_stylesheet(".r { translate: -50% 10pt; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Translate(TranslateValue::Values { x, y }) => {
            assert_eq!(*x, LengthValue::new(-50.0, LengthUnit::Percent));
            assert_eq!(*y, LengthValue::new(10.0, LengthUnit::Pt));
        }
        other => panic!("expected Property::Translate(Values), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 220 — `transform-origin`, individual `translate`/`rotate`/`scale`
// -----------------------------------------------------------------------------

/// `transform-origin: 0 0` parses both axes to 0 (top-left corner).
#[test]
fn issue220_transform_origin_two_zero_lengths_parses() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet(".r { transform-origin: 0 0; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::TransformOrigin(o) => {
            assert_eq!(o.x.value, 0.0);
            assert_eq!(o.y.value, 0.0);
        }
        other => panic!("expected Property::TransformOrigin, got {other:?}"),
    }
}

/// Keywords lower to percentages: `left top` → (0%, 0%).
#[test]
fn issue220_transform_origin_left_top_lowers_to_zero_percent() {
    use crate::css::property::Property;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet(".r { transform-origin: left top; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::TransformOrigin(o) => {
            assert_eq!(o.x.unit, LengthUnit::Percent);
            assert_eq!(o.x.value, 0.0);
            assert_eq!(o.y.unit, LengthUnit::Percent);
            assert_eq!(o.y.value, 0.0);
        }
        other => panic!("expected Property::TransformOrigin, got {other:?}"),
    }
}

/// Single value defaults the missing axis to `center` (50%) per
/// CSS Transforms 1 §3.
#[test]
fn issue220_transform_origin_single_value_defaults_y_to_center() {
    use crate::css::property::Property;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet(".r { transform-origin: 25%; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::TransformOrigin(o) => {
            assert_eq!(o.x.unit, LengthUnit::Percent);
            assert_eq!(o.x.value, 25.0);
            assert_eq!(o.y.unit, LengthUnit::Percent);
            assert_eq!(o.y.value, 50.0);
        }
        other => panic!("expected Property::TransformOrigin, got {other:?}"),
    }
}

/// `right bottom` — both keywords lower to 100%.
#[test]
fn issue220_transform_origin_right_bottom_lowers_to_hundred_percent() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet(".r { transform-origin: right bottom; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::TransformOrigin(o) => {
            assert_eq!(o.x.value, 100.0);
            assert_eq!(o.y.value, 100.0);
        }
        other => panic!("expected Property::TransformOrigin, got {other:?}"),
    }
}

/// Third (z) value is consumed and discarded — 2D engine ignores it.
#[test]
fn issue220_transform_origin_three_value_z_is_discarded() {
    use crate::css::property::Property;
    let sheet = parse_stylesheet(".r { transform-origin: 50% 50% 12pt; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::TransformOrigin(o) => {
            assert_eq!(o.x.value, 50.0);
            assert_eq!(o.y.value, 50.0);
        }
        other => panic!("expected Property::TransformOrigin, got {other:?}"),
    }
}

/// A translate length in a unit the engine does not support, or a bare
/// non-zero number, makes the declaration invalid instead of being read
/// as points.
#[test]
fn translate_unknown_unit_drops_declaration() {
    for css in [
        ".r { transform: translate(1vw, 0); }",
        ".r { transform: translateX(2ex); }",
        ".r { transform: translateY(3foo); }",
        ".r { transform: translate(10); }",
        ".r { translate: 1ch 0; }",
        ".r { translate: 1pt 2pt 3vw; }",
    ] {
        let sheet = parse_stylesheet(css);
        assert!(
            sheet.rules.iter().all(|r| r.declarations.is_empty()),
            "{css} should be dropped, got {:?}",
            sheet.rules
        );
    }
}

/// The radial-gradient size and centre keep the author's unit while
/// parsing, for the compute pass to resolve, a `calc()` of absolute
/// lengths folds to points, and an unknown unit invalidates the
/// gradient.
#[test]
fn radial_gradient_lengths_keep_their_unit() {
    use crate::computed::style::{Gradient, RadialShape};
    use crate::css::property::BackgroundImageValue;
    let sheet = parse_stylesheet(
        ".r { background-image: radial-gradient(circle 1cm at 2em 0, red, blue); }",
    );
    let Property::BackgroundImage(layers) = &sheet.rules[0].declarations[0].property else {
        panic!("{:?}", sheet.rules[0].declarations);
    };
    let [BackgroundImageValue::Gradient(Gradient::Radial {
        shape: RadialShape::CircleLength(r),
        center,
        ..
    })] = &layers[..]
    else {
        panic!("{layers:?}");
    };
    assert_eq!(*r, LengthValue::new(1.0, LengthUnit::Cm));
    assert_eq!(center.x, LengthValue::new(2.0, LengthUnit::Em));
    let sheet = parse_stylesheet(
        ".r { background-image: radial-gradient(circle calc(10pt + 2pt), red, blue); }",
    );
    let Property::BackgroundImage(layers) = &sheet.rules[0].declarations[0].property else {
        panic!("{:?}", sheet.rules[0].declarations);
    };
    assert!(
        matches!(
            &layers[..],
            [BackgroundImageValue::Gradient(Gradient::Radial {
                shape: RadialShape::CircleLength(r),
                ..
            })] if *r == LengthValue::new(12.0, LengthUnit::Pt)
        ),
        "{layers:?}"
    );
    let sheet =
        parse_stylesheet(".r { background-image: radial-gradient(circle 1vw, red, blue); }");
    assert!(
        sheet.rules.iter().all(|r| r.declarations.is_empty()),
        "{:?}",
        sheet.rules
    );
}

/// `translate: none` parses to the `None_` variant.
#[test]
fn issue220_translate_none_parses() {
    use crate::css::property::{Property, TranslateValue};
    let sheet = parse_stylesheet(".r { translate: none; }");
    let p = &sheet.rules[0].declarations[0].property;
    assert!(matches!(p, Property::Translate(TranslateValue::None_)));
}

/// `translate: 10pt 20pt` parses to (10, 20) in pt.
#[test]
fn issue220_translate_two_lengths_parses() {
    use crate::css::property::{Property, TranslateValue};
    let sheet = parse_stylesheet(".r { translate: 10pt 20pt; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Translate(TranslateValue::Values { x, y }) => {
            assert_eq!(*x, LengthValue::new(10.0, LengthUnit::Pt));
            assert_eq!(*y, LengthValue::new(20.0, LengthUnit::Pt));
        }
        other => panic!("expected Property::Translate(Values), got {other:?}"),
    }
}

/// `rotate: 45deg` parses to π/4 radians (CSS Values 4 §6.1).
#[test]
fn issue220_rotate_angle_parses_to_radians() {
    use crate::css::property::{Property, RotateValue};
    let sheet = parse_stylesheet(".r { rotate: 45deg; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Rotate(RotateValue::Angle(rad)) => {
            let expected = 45.0_f32.to_radians();
            assert!((rad - expected).abs() < 1e-5);
        }
        other => panic!("expected Property::Rotate(Angle), got {other:?}"),
    }
}

/// `rotate: z 90deg` — the `z` axis ident is consumed; the angle parses
/// per spec (CSS Transforms 2 §3.2).
#[test]
fn issue220_rotate_axis_ident_then_angle_parses() {
    use crate::css::property::{Property, RotateValue};
    let sheet = parse_stylesheet(".r { rotate: z 90deg; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Rotate(RotateValue::Angle(rad)) => {
            let expected = 90.0_f32.to_radians();
            assert!((rad - expected).abs() < 1e-5);
        }
        other => panic!("expected Property::Rotate(Angle), got {other:?}"),
    }
}

/// `scale: 2` is a uniform scale → (2, 2) per CSS Transforms 2 §3.3.
#[test]
fn issue220_scale_uniform_one_value() {
    use crate::css::property::{Property, ScaleValue};
    let sheet = parse_stylesheet(".r { scale: 2; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Scale(ScaleValue::Values { x, y }) => {
            assert!((x - 2.0).abs() < 1e-5);
            assert!((y - 2.0).abs() < 1e-5);
        }
        other => panic!("expected Property::Scale(Values), got {other:?}"),
    }
}

/// `scale: 2 0.5` — two-value form sets (sx, sy) independently.
#[test]
fn issue220_scale_two_values_parses() {
    use crate::css::property::{Property, ScaleValue};
    let sheet = parse_stylesheet(".r { scale: 2 0.5; }");
    let p = &sheet.rules[0].declarations[0].property;
    match p {
        Property::Scale(ScaleValue::Values { x, y }) => {
            assert!((x - 2.0).abs() < 1e-5);
            assert!((y - 0.5).abs() < 1e-5);
        }
        other => panic!("expected Property::Scale(Values), got {other:?}"),
    }
}

/// Cascade test — `rotate: 45deg` folds into `style.transform` as a
/// single Rotate function (the v1 collapse strategy at the tail of
/// `compute`).
#[test]
fn issue220_individual_rotate_folds_into_style_transform() {
    use crate::computed::style::ComputedStyle;
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};
    use crate::css::property::{Property, RotateValue, TransformFunction};
    let parent = ComputedStyle::default();
    let declared = vec![MatchedDeclaration {
        key: MatchKey {
            origin: Origin::Author,
            important: false,
            specificity: Specificity(0),
            source_order: 0,
            decl_index: 0,
        },
        property: Property::Rotate(RotateValue::Angle(0.5)),
        source_offset: 0,
    }];
    let resolved = crate::computed::compute::compute(&declared, &parent, 12.0, None, None);
    assert!(!resolved.transform.is_identity());
    assert_eq!(resolved.transform.0.len(), 1);
    assert!(matches!(
        resolved.transform.0[0],
        TransformFunction::Rotate(r) if (r - 0.5).abs() < 1e-5
    ));
}

/// When `transform` is explicitly declared the individuals are
/// ignored — `transform` wins (v1 simplification documented in
/// `fold_individual_transforms`).
#[test]
fn issue220_explicit_transform_wins_over_individuals() {
    use crate::computed::style::ComputedStyle;
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};
    use crate::css::property::{Property, RotateValue, TransformFunction, TransformList};
    let parent = ComputedStyle::default();
    // `transform: translate(10pt, 20pt)` + `rotate: 45deg` — the
    // shorthand is non-identity, so the individual `rotate` must be
    // dropped from the effective list.
    let key = |idx: u32| MatchKey {
        origin: Origin::Author,
        important: false,
        specificity: Specificity(0),
        source_order: idx,
        decl_index: idx,
    };
    let declared = vec![
        MatchedDeclaration {
            key: key(0),
            property: Property::Transform(TransformList(vec![TransformFunction::Translate(
                LengthValue::new(10.0, LengthUnit::Pt),
                LengthValue::new(20.0, LengthUnit::Pt),
            )])),
            source_offset: 0,
        },
        MatchedDeclaration {
            key: key(1),
            property: Property::Rotate(RotateValue::Angle(0.5)),
            source_offset: 0,
        },
    ];
    let resolved = crate::computed::compute::compute(&declared, &parent, 12.0, None, None);
    assert_eq!(resolved.transform.0.len(), 1);
    assert!(matches!(
        resolved.transform.0[0],
        TransformFunction::Translate(tx, ty)
            if tx == LengthValue::new(10.0, LengthUnit::Pt)
                && ty == LengthValue::new(20.0, LengthUnit::Pt)
    ));
}

// -----------------------------------------------------------------------------
// Issue 202 — `border-{top,right,bottom,left}-color` longhand parsing
// -----------------------------------------------------------------------------

/// `border-top-color: red` must parse to [`Property::BorderTopColor`]
/// carrying the typed [`Color::Rgb`] value — distinct from the
/// `border-color` four-sided longhand and the `border-top` shorthand.
#[test]
fn issue202_parse_border_top_color_longhand() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("a { border-top-color: red; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderTopColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!(rgb.r, 255);
            assert_eq!(rgb.g, 0);
            assert_eq!(rgb.b, 0);
        }
        other => panic!("expected Property::BorderTopColor(Color::Rgb(red)), got {other:?}"),
    }
}

/// The remaining three edge longhands dispatch through the same
/// `parse_color_value` helper. Pin the variant per edge.
#[test]
fn issue202_parse_border_per_edge_color_longhands() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet(
        "a { \
             border-right-color: blue; \
             border-bottom-color: green; \
             border-left-color: yellow; \
         }",
    );
    let decls = &sheet.rules[0].declarations;
    match &decls[0].property {
        Property::BorderRightColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (0, 0, 255));
        }
        other => panic!("expected Property::BorderRightColor, got {other:?}"),
    }
    match &decls[1].property {
        Property::BorderBottomColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (0, 128, 0));
        }
        other => panic!("expected Property::BorderBottomColor, got {other:?}"),
    }
    match &decls[2].property {
        Property::BorderLeftColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (255, 255, 0));
        }
        other => panic!("expected Property::BorderLeftColor, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 203 — `border-{top,right,bottom,left}-style` longhand parsing
// -----------------------------------------------------------------------------

/// `border-top-style: dashed` must parse to [`Property::BorderTopStyle`]
/// carrying the ident — distinct from the four-sided `border-style`
/// longhand and the per-side `border-top` shorthand.
#[test]
fn issue203_parse_border_top_style_longhand() {
    let sheet = parse_stylesheet("a { border-top-style: dashed; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderTopStyle(CssValue::Ident(name)) => {
            assert_eq!(name.as_str(), "dashed");
        }
        other => panic!("expected Property::BorderTopStyle(Ident(\"dashed\")), got {other:?}"),
    }
}

/// The remaining three edge longhands dispatch through the same
/// `parse_ident_or_keyword` helper. Pin the variant per edge and cover
/// representative keywords from CSS Borders 4 §3.1.
#[test]
fn issue203_parse_border_per_edge_style_longhands() {
    let sheet = parse_stylesheet(
        "a { \
             border-right-style: dotted; \
             border-bottom-style: double; \
             border-left-style: solid; \
         }",
    );
    let decls = &sheet.rules[0].declarations;
    match &decls[0].property {
        Property::BorderRightStyle(CssValue::Ident(name)) => {
            assert_eq!(name.as_str(), "dotted");
        }
        other => panic!("expected Property::BorderRightStyle, got {other:?}"),
    }
    match &decls[1].property {
        Property::BorderBottomStyle(CssValue::Ident(name)) => {
            assert_eq!(name.as_str(), "double");
        }
        other => panic!("expected Property::BorderBottomStyle, got {other:?}"),
    }
    match &decls[2].property {
        Property::BorderLeftStyle(CssValue::Ident(name)) => {
            assert_eq!(name.as_str(), "solid");
        }
        other => panic!("expected Property::BorderLeftStyle, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 204 — `border-{top,right,bottom,left}-width` longhand parsing
// -----------------------------------------------------------------------------

/// `border-top-width: 5pt` must parse to [`Property::BorderTopWidth`]
/// carrying the resolved length — distinct from the four-sided
/// `border-width` longhand and the per-side `border-top` shorthand.
#[test]
fn issue204_parse_border_top_width_longhand() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { border-top-width: 5pt; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BorderTopWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 5.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::BorderTopWidth(Length(5pt)), got {other:?}"),
    }
}

/// The remaining three edge longhands dispatch through the shared
/// `parse_border_width_value` helper. Cover both a `<length>` and the
/// named widths `thin` (1pt) / `thick` (5pt) per CSS 2.1 §8.5.1.
#[test]
fn issue204_parse_border_per_edge_width_longhands() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet(
        "a { \
             border-right-width: thin; \
             border-bottom-width: 4px; \
             border-left-width: thick; \
         }",
    );
    let decls = &sheet.rules[0].declarations;
    match &decls[0].property {
        Property::BorderRightWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 1.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::BorderRightWidth(Length(1pt)), got {other:?}"),
    }
    match &decls[1].property {
        Property::BorderBottomWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 4.0);
            assert_eq!(*unit, LengthUnit::Px);
        }
        other => panic!("expected Property::BorderBottomWidth(Length(4px)), got {other:?}"),
    }
    match &decls[2].property {
        Property::BorderLeftWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 5.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::BorderLeftWidth(Length(5pt)), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 205 — `visibility` (CSS Box 3 / CSS Display 3 §11)
// -----------------------------------------------------------------------------

/// `visibility: <keyword>` lowers to a typed `VisibilityValue` carried
/// by `Property::Visibility`. The three spec keywords (`visible`,
/// `hidden`, `collapse`) each round-trip; unknown idents collapse
/// to the initial value `Visible` (CSS Box 3 §11
/// initial value).
#[test]
fn issue205_parse_visibility_keywords() {
    use crate::css::property::VisibilityValue;
    for (src, expected) in [
        ("visible", VisibilityValue::Visible),
        ("hidden", VisibilityValue::Hidden),
        ("collapse", VisibilityValue::Collapse),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ visibility: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::Visibility(got) => assert_eq!(
                *got, expected,
                "visibility: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::Visibility({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("visibility");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { visibility: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

// -----------------------------------------------------------------------------
// Issue 209 — `aspect-ratio` (CSS Sizing 4 §5)
// -----------------------------------------------------------------------------

/// Bare `<ratio>` forms — `<number> / <number>` and `<number>` alone —
/// each round-trip to `AspectRatioValue::Ratio(n1/n2)` (the parser
/// pre-divides). Whitespace around the slash is admitted by the
/// cssparser tokenizer.
#[test]
fn issue209_parse_aspect_ratio_bare_ratio() {
    use crate::css::property::AspectRatioValue;
    let cases: &[(&str, f32)] = &[
        ("16 / 9", 16.0 / 9.0),
        ("16/9", 16.0 / 9.0),
        ("1 / 1", 1.0),
        ("2", 2.0),
        ("1.5", 1.5),
        ("4 / 3", 4.0 / 3.0),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("div {{ aspect-ratio: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::AspectRatio(AspectRatioValue::Ratio(got)) => assert!(
                (got - expected).abs() < 1e-6,
                "aspect-ratio: {src} parsed as Ratio({got}); expected ~{expected}",
            ),
            other => panic!("expected Property::AspectRatio(Ratio({expected})), got {other:?}",),
        }
    }
}

/// `aspect-ratio: auto` and parse failures collapse to
/// `AspectRatioValue::Auto` (the spec initial value); CSS-wide keywords
/// reach the compute pass.
#[test]
fn issue209_parse_aspect_ratio_auto_and_wide_keywords() {
    use crate::css::property::AspectRatioValue;
    let sheet = parse_stylesheet("div { aspect-ratio: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::AspectRatio(AspectRatioValue::Auto) => {}
        other => panic!("aspect-ratio: auto should parse to Auto, got {other:?}"),
    }
    assert_css_wide_keywords("aspect-ratio");
}

/// `auto <ratio>` and `<ratio> auto` are the two orderings of the
/// `auto && <ratio>` form (CSS Values 4 §2 — `&&` is order-insensitive).
/// Both lower to `AspectRatioValue::AutoRatio` with the explicit ratio
/// pre-divided.
#[test]
fn issue209_parse_aspect_ratio_auto_ratio_form() {
    use crate::css::property::AspectRatioValue;
    let cases: &[(&str, f32)] = &[
        ("auto 4/3", 4.0 / 3.0),
        ("auto 16 / 9", 16.0 / 9.0),
        ("4/3 auto", 4.0 / 3.0),
        ("16 / 9 auto", 16.0 / 9.0),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("div {{ aspect-ratio: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::AspectRatio(AspectRatioValue::AutoRatio(got)) => assert!(
                (got - expected).abs() < 1e-6,
                "aspect-ratio: {src} parsed as AutoRatio({got}); expected ~{expected}",
            ),
            other => {
                panic!("expected Property::AspectRatio(AutoRatio({expected})), got {other:?}",)
            }
        }
    }
}

/// CSS Values 4 §6.7 requires both ratio components to be strictly
/// positive. A zero or negative numerator/denominator collapses to
/// `Auto` so the cascade never carries a `+Inf` or `NaN` ratio that
/// would poison taffy's layout math.
#[test]
fn issue209_parse_aspect_ratio_non_positive_collapses_to_auto() {
    use crate::css::property::AspectRatioValue;
    for src in ["0 / 1", "1 / 0", "0", "-1 / 2"] {
        let sheet = parse_stylesheet(&format!("div {{ aspect-ratio: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::AspectRatio(AspectRatioValue::Auto) => {}
            other => panic!(
                "aspect-ratio: {src} (non-positive component) should collapse to Auto, got {other:?}",
            ),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 211 — `z-index` (CSS Position 3 §6.4)
// -----------------------------------------------------------------------------

/// Signed `<integer>` values — positive, zero, and negative — each
/// round-trip to [`ZIndexValue::Integer`]. The cssparser tokenizer
/// folds a leading `-` into the integer token, so the parser only
/// needs one `expect_integer` call.
#[test]
fn issue211_parse_z_index_integers() {
    use crate::css::property::ZIndexValue;
    for (src, expected) in [
        ("5", 5_i32),
        ("0", 0),
        ("-1", -1),
        ("9999", 9999),
        ("-9999", -9999),
    ] {
        let sheet = parse_stylesheet(&format!("div {{ z-index: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::ZIndex(ZIndexValue::Integer(got)) => assert_eq!(
                *got, expected,
                "z-index: {src} parsed as Integer({got}); expected {expected}",
            ),
            other => panic!("expected Property::ZIndex(Integer({expected})), got {other:?}"),
        }
    }
}

/// `z-index: auto` lowers to [`ZIndexValue::Auto`] (the spec initial
/// value); CSS-wide keywords reach the compute pass.
#[test]
fn issue211_parse_z_index_auto_and_wide_keywords() {
    use crate::css::property::ZIndexValue;
    let sheet = parse_stylesheet("div { z-index: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ZIndex(ZIndexValue::Auto) => {}
        other => panic!("z-index: auto should parse to Auto, got {other:?}"),
    }
    assert_css_wide_keywords("z-index");
}

/// CSS Position 3 §6.4 grammar admits only `auto | <integer>`. A
/// non-integer numeric token (e.g. `1.5`) or an unknown ident drops
/// the declaration — the rule still parses (the declaration body is
/// recovered) but no [`Property::ZIndex`] is recorded. Confirm the
/// parser does not record a bogus `Integer(_)` for a fractional
/// number.
#[test]
fn issue211_parse_z_index_invalid_drops_declaration() {
    let sheet = parse_stylesheet("div { z-index: 1.5; color: red; }");
    let decls = &sheet.rules[0].declarations;
    for d in decls {
        if let Property::ZIndex(_) = &d.property {
            panic!("z-index: 1.5 should not produce a ZIndex declaration; got {d:?}");
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 213 — `orphans` / `widows` (CSS Fragmentation 3 §6.3-6.4)
// -----------------------------------------------------------------------------

/// Positive integer values round-trip 1:1 into [`Property::Orphans`] /
/// [`Property::Widows`] with the parser's `u8` clamp applied.
#[test]
fn issue213_parse_orphans_widows_integers() {
    let sheet = parse_stylesheet("p { orphans: 3; widows: 4; }");
    let decls = &sheet.rules[0].declarations;
    let mut saw_orphans = false;
    let mut saw_widows = false;
    for d in decls {
        match &d.property {
            Property::Orphans(n) => {
                assert_eq!(*n, 3, "orphans: 3 should round-trip");
                saw_orphans = true;
            }
            Property::Widows(n) => {
                assert_eq!(*n, 4, "widows: 4 should round-trip");
                saw_widows = true;
            }
            _ => {}
        }
    }
    assert!(saw_orphans, "expected Property::Orphans(3)");
    assert!(saw_widows, "expected Property::Widows(4)");
}

/// CSS Fragmentation 3 §6.3: "User agents may choose to use 1 if the
/// value is less than 1." A zero or negative declaration must clamp
/// to `1`, not drop the declaration — authors writing `orphans: 0` on
/// hostile stylesheets still get a valid computed value.
#[test]
fn issue213_parse_orphans_widows_clamp_low() {
    for (src, expected_orphans) in [("0", 1_u8), ("-5", 1)] {
        let sheet = parse_stylesheet(&format!("p {{ orphans: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::Orphans(n) => assert_eq!(
                *n, expected_orphans,
                "orphans: {src} should clamp to {expected_orphans}",
            ),
            other => panic!("expected Property::Orphans({expected_orphans}), got {other:?}"),
        }
    }
}

/// Values above 255 are nonsensical for line counts; the parser clamps
/// to the `u8` ceiling so the cascade slot stays a single byte.
#[test]
fn issue213_parse_orphans_widows_clamp_high() {
    let sheet = parse_stylesheet("p { widows: 9999; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::Widows(n) => assert_eq!(*n, 255, "widows: 9999 should clamp to 255"),
        other => panic!("expected Property::Widows(255), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 206 — `text-decoration-{line,color,style,thickness}` longhand parsing
// -----------------------------------------------------------------------------

/// `text-decoration-line: underline` must parse to
/// [`Property::TextDecorationLine`] — distinct from the
/// [`Property::TextDecoration`] shorthand variant so a per-longhand
/// declaration never resets the shorthand's other sub-fields.
#[test]
fn issue206_parse_text_decoration_line_longhand() {
    use crate::css::property::TextDecorationLineRaw;
    let sheet = parse_stylesheet("a { text-decoration-line: underline; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextDecorationLine(TextDecorationLineRaw::Underline) => {}
        other => panic!("expected Property::TextDecorationLine(Underline), got {other:?}"),
    }
}

/// `text-decoration-color: red` lowers to [`Property::TextDecorationColor`]
/// carrying the typed [`Color::Rgb`] value — pins the colour through the
/// shared `parse_color_value` helper.
#[test]
fn issue206_parse_text_decoration_color_longhand() {
    use crate::css::value::Color;
    let sheet = parse_stylesheet("a { text-decoration-color: red; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextDecorationColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0));
        }
        other => panic!("expected Property::TextDecorationColor(Color::Rgb(red)), got {other:?}"),
    }
}

/// `text-decoration-style: <keyword>` lowers to a typed
/// [`TextDecorationStyleValue`]. All five spec keywords parse; unknown
/// idents collapse to the initial value `Solid`
/// (CSS Text Decoration 4 §2.2 initial value).
#[test]
fn issue206_parse_text_decoration_style_keywords() {
    use crate::css::property::TextDecorationStyleValue;
    for (src, expected) in [
        ("solid", TextDecorationStyleValue::Solid),
        ("double", TextDecorationStyleValue::Double),
        ("dotted", TextDecorationStyleValue::Dotted),
        ("dashed", TextDecorationStyleValue::Dashed),
        ("wavy", TextDecorationStyleValue::Wavy),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-decoration-style: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextDecorationStyle(got) => assert_eq!(
                *got, expected,
                "text-decoration-style: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::TextDecorationStyle({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-decoration-style");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-decoration-style: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

/// `text-decoration-thickness` recognises the two keywords and the
/// `<length>` form. `auto` lowers to [`KeywordValue::Auto`]; `from-font`
/// reuses [`KeywordValue::None`] as the v1 parse-time marker (the
/// compute pass collapses both to the same UA-heuristic fallback).
#[test]
fn issue206_parse_text_decoration_thickness_keywords_and_length() {
    use crate::css::value::{KeywordValue, LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { text-decoration-thickness: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextDecorationThickness(CssValue::Keyword(KeywordValue::Auto)) => {}
        other => panic!("expected Property::TextDecorationThickness(Keyword(Auto)), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { text-decoration-thickness: from-font; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextDecorationThickness(CssValue::Keyword(KeywordValue::None)) => {}
        other => panic!(
            "expected Property::TextDecorationThickness(Keyword(None)) for from-font, got {other:?}"
        ),
    }
    let sheet = parse_stylesheet("a { text-decoration-thickness: 2pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextDecorationThickness(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 2.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::TextDecorationThickness(Length(2pt)), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 227 — text-underline-{offset,position} + text-decoration-skip-ink
// (CSS Text Decoration 4 §5)
// -----------------------------------------------------------------------------

/// `text-underline-offset: auto` lowers to the [`KeywordValue::Auto`]
/// sentinel — the compute pass treats this as "UA picks", which the
/// emit pass paints as `font-size × 0.1` below the baseline (the
/// pre-Issue-227 byte stream).
#[test]
fn issue227_parse_text_underline_offset_auto() {
    use crate::css::value::KeywordValue;
    let sheet = parse_stylesheet("a { text-underline-offset: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextUnderlineOffset(CssValue::Keyword(KeywordValue::Auto)) => {}
        other => panic!("expected Property::TextUnderlineOffset(Keyword(Auto)), got {other:?}"),
    }
}

/// `text-underline-offset: 3pt` carries an explicit length through to
/// the cascade so the emit pass can place the stroke at the declared
/// distance below the baseline.
#[test]
fn issue227_parse_text_underline_offset_length() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { text-underline-offset: 3pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextUnderlineOffset(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 3.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::TextUnderlineOffset(Length(3pt)), got {other:?}"),
    }
}

/// `text-underline-offset: 25%` survives as a percentage; the compute
/// pass resolves the percentage against the cascaded `font-size` per
/// CSS Text Decoration 4 §5.1.
#[test]
fn issue227_parse_text_underline_offset_percentage() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { text-underline-offset: 25%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextUnderlineOffset(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 25.0);
            assert_eq!(*unit, LengthUnit::Percent);
        }
        other => panic!("expected Property::TextUnderlineOffset(Length(25%)), got {other:?}"),
    }
}

/// `text-underline-position` recognises every keyword in the §5.2
/// grammar (`auto | from-font | under | left | right`) and the
/// `under left` combined form. The combined form picks `Under` (v1
/// has no vertical-writing-mode emit path).
#[test]
fn issue227_parse_text_underline_position_keywords() {
    use crate::css::property::TextUnderlinePositionValue;
    for (src, expected) in [
        ("auto", TextUnderlinePositionValue::Auto),
        ("from-font", TextUnderlinePositionValue::FromFont),
        ("under", TextUnderlinePositionValue::Under),
        ("left", TextUnderlinePositionValue::Left),
        ("right", TextUnderlinePositionValue::Right),
        ("under left", TextUnderlinePositionValue::Under),
        ("right under", TextUnderlinePositionValue::Under),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-underline-position: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextUnderlinePosition(got) => assert_eq!(
                *got, expected,
                "text-underline-position: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => {
                panic!("expected Property::TextUnderlinePosition({expected:?}), got {other:?}")
            }
        }
    }
    assert_css_wide_keywords("text-underline-position");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-underline-position: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

/// `text-decoration-skip-ink: <keyword>` lowers to the typed enum;
/// every spec keyword (`auto | all | none`) parses, and unknown
/// keywords collapse to the initial value `Auto`.
#[test]
fn issue227_parse_text_decoration_skip_ink_keywords() {
    use crate::css::property::TextDecorationSkipInkValue;
    for (src, expected) in [
        ("auto", TextDecorationSkipInkValue::Auto),
        ("all", TextDecorationSkipInkValue::All),
        ("none", TextDecorationSkipInkValue::None_),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-decoration-skip-ink: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextDecorationSkipInk(got) => assert_eq!(
                *got, expected,
                "text-decoration-skip-ink: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => {
                panic!("expected Property::TextDecorationSkipInk({expected:?}), got {other:?}")
            }
        }
    }
    assert_css_wide_keywords("text-decoration-skip-ink");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-decoration-skip-ink: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

// -----------------------------------------------------------------------------
// Issue 207 — `text-shadow` (CSS Text Decoration 4 §10)
// -----------------------------------------------------------------------------

/// `text-shadow: 2pt 2pt 4pt red` — single shadow with explicit blur and
/// explicit colour. Pins the three-length form, the trailing colour
/// position, and the typed-`Color` carrier.
#[test]
fn issue207_parse_text_shadow_single_with_blur() {
    let sheet = parse_stylesheet("p { text-shadow: 2pt 2pt 4pt red; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextShadow(list) => {
            assert_eq!(list.len(), 1, "single shadow expected");
            let s = &list[0];
            assert_eq!(s.offset_x.value, 2.0);
            assert_eq!(s.offset_x.unit, LengthUnit::Pt);
            assert_eq!(s.offset_y.value, 2.0);
            let blur = s.blur_radius.expect("blur radius parsed");
            assert_eq!(blur.value, 4.0);
            assert_eq!(blur.unit, LengthUnit::Pt);
            assert_eq!(s.color, Some(Color::Rgb(Rgb::new(255, 0, 0))));
        }
        other => panic!("expected Property::TextShadow with 1 entry, got {other:?}"),
    }
}

/// `text-shadow: 1pt 1pt #f00, -1pt -1pt #00f` — two shadows separated
/// by a comma; first omits the blur radius, second uses negative
/// offsets (CSS Text Decoration 4 §10 allows negative offsets but
/// blur ≥ 0).
#[test]
fn issue207_parse_text_shadow_comma_separated_list() {
    let sheet = parse_stylesheet("p { text-shadow: 1pt 1pt #f00, -1pt -1pt #00f; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextShadow(list) => {
            assert_eq!(list.len(), 2, "two shadows expected");
            assert_eq!(list[0].offset_x.value, 1.0);
            assert_eq!(list[0].offset_y.value, 1.0);
            assert!(list[0].blur_radius.is_none());
            assert_eq!(list[0].color, Some(Color::Rgb(Rgb::new(255, 0, 0))));
            assert_eq!(list[1].offset_x.value, -1.0);
            assert_eq!(list[1].offset_y.value, -1.0);
            assert!(list[1].blur_radius.is_none());
            assert_eq!(list[1].color, Some(Color::Rgb(Rgb::new(0, 0, 255))));
        }
        other => panic!("expected Property::TextShadow with 2 entries, got {other:?}"),
    }
}

/// `text-shadow: none` parses to the empty list — CSS Text Decoration 4
/// §10 initial value.
#[test]
fn issue207_parse_text_shadow_none_keyword_clears_list() {
    let sheet = parse_stylesheet("p { text-shadow: none; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextShadow(list) => assert!(list.is_empty()),
        other => panic!("expected Property::TextShadow([]), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 208 — `outline` + `outline-{color,style,width,offset}` (CSS UI 4 §3)
// -----------------------------------------------------------------------------

/// `outline-color: red` parses to a typed Rgb color (CSS UI 4 §3.1).
#[test]
fn issue208_parse_outline_color_named() {
    let sheet = parse_stylesheet("a { outline-color: red; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0));
        }
        other => panic!("expected Property::OutlineColor(Rgb(red)), got {other:?}"),
    }
}

/// `outline-color: invert` (and `auto`) collapse to a `KeywordValue::None`
/// sentinel that the cascade arm folds into the cascaded `color`. CSS UI 4
/// §3.1 — v1 doesn't paint an XOR-with-backdrop stroke.
#[test]
fn issue208_parse_outline_color_invert_collapses_to_currentcolor_sentinel() {
    for src in ["invert", "auto"] {
        let sheet = parse_stylesheet(&format!("a {{ outline-color: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::OutlineColor(CssValue::Keyword(KeywordValue::None)) => {}
            other => panic!("outline-color: {src} expected Keyword(None) sentinel, got {other:?}",),
        }
    }
}

/// `outline-style: dashed` parses to a `CssValue::Ident("dashed")`; the
/// cascade arm dispatches through `parse_outline_style(name)` to map it
/// onto the shared `BorderStyle` enum. Tests two keywords (the most
/// commonly-used + the v1 `auto` collapse).
#[test]
fn issue208_parse_outline_style_keywords() {
    use crate::atom::AtomString;
    let sheet = parse_stylesheet("a { outline-style: dashed; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineStyle(CssValue::Ident(name)) => {
            assert_eq!(name, &AtomString::from("dashed"));
        }
        other => panic!("expected Property::OutlineStyle(\"dashed\"), got {other:?}"),
    }
    // `auto` is legal per §3.2; the parser keeps the source keyword so
    // the cascade can route through `parse_outline_style`, which v1
    // collapses to `Solid`.
    let sheet = parse_stylesheet("a { outline-style: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineStyle(CssValue::Ident(name)) => {
            assert_eq!(name, &AtomString::from("auto"));
        }
        other => panic!("expected Property::OutlineStyle(\"auto\"), got {other:?}"),
    }
}

/// `outline-width: 2pt` parses to a [`LengthValue`]; named widths
/// (`thin` / `medium` / `thick`) route through the shared
/// `parse_border_width_value` helper so the keyword table is one source
/// of truth (CSS 2.1 §8.5.1).
#[test]
fn issue208_parse_outline_width_length_and_named() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { outline-width: 2pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 2.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::OutlineWidth(Length(2pt)), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { outline-width: thick; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineWidth(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 5.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::OutlineWidth(Length(5pt)), got {other:?}"),
    }
}

/// `outline-offset: 3pt` parses to a positive [`LengthValue`]; negative
/// values are legal (CSS UI 4 §3.4 — "Negative values are allowed").
#[test]
fn issue208_parse_outline_offset_signed_length() {
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet("a { outline-offset: 3pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineOffset(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, 3.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::OutlineOffset(Length(3pt)), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { outline-offset: -2pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OutlineOffset(CssValue::Length(LengthValue { value, unit })) => {
            assert_eq!(*value, -2.0);
            assert_eq!(*unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::OutlineOffset(Length(-2pt)), got {other:?}"),
    }
}

/// `outline: 2pt solid red` shorthand parses to an
/// [`OutlineShorthand`] carrying all three components. Mirrors the
/// `border` shorthand pattern.
#[test]
fn issue208_parse_outline_shorthand_three_components() {
    use crate::css::property::BorderStyleValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("a { outline: 2pt solid red; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Outline(short) => {
            let w = short.width.expect("width parsed");
            assert_eq!(w.value, 2.0);
            assert_eq!(w.unit, LengthUnit::Pt);
            assert_eq!(short.style, Some(BorderStyleValue::Solid));
            assert_eq!(short.color, Some(Color::Rgb(Rgb::new(255, 0, 0))));
        }
        other => panic!("expected Property::Outline(...) with all 3 sub-fields, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 210 — `word-break` / `overflow-wrap` / `word-wrap` (CSS Text 4 §5)
// -----------------------------------------------------------------------------

/// All four CSS Text 4 §5.1 `word-break` keywords parse onto the
/// matching [`WordBreakValue`] variant.
#[test]
fn issue210_parse_word_break_keywords() {
    use crate::css::property::WordBreakValue;
    for (src, expected) in [
        ("normal", WordBreakValue::Normal),
        ("break-all", WordBreakValue::BreakAll),
        ("keep-all", WordBreakValue::KeepAll),
        ("break-word", WordBreakValue::BreakWord),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ word-break: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::WordBreak(got) => assert_eq!(
                *got, expected,
                "word-break: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected WordBreak({expected:?}), got {other:?}"),
        }
    }
}

/// All three CSS Text 4 §5.2 `overflow-wrap` keywords parse onto the
/// matching [`OverflowWrapValue`] variant.
#[test]
fn issue210_parse_overflow_wrap_keywords() {
    use crate::css::property::OverflowWrapValue;
    for (src, expected) in [
        ("normal", OverflowWrapValue::Normal),
        ("break-word", OverflowWrapValue::BreakWord),
        ("anywhere", OverflowWrapValue::Anywhere),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ overflow-wrap: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::OverflowWrap(got) => assert_eq!(
                *got, expected,
                "overflow-wrap: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected OverflowWrap({expected:?}), got {other:?}"),
        }
    }
}

/// Per CSS Text 4 §5.2 the legacy `word-wrap` property is a literal
/// synonym for `overflow-wrap`: a `word-wrap: break-word` declaration
/// lowers to `Property::OverflowWrap(BreakWord)` at parse time so the
/// cascade carries a single dispatch key.
#[test]
fn issue210_parse_word_wrap_alias_collapses_to_overflow_wrap() {
    use crate::css::property::OverflowWrapValue;
    for (src, expected) in [
        ("normal", OverflowWrapValue::Normal),
        ("break-word", OverflowWrapValue::BreakWord),
        ("anywhere", OverflowWrapValue::Anywhere),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ word-wrap: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::OverflowWrap(got) => assert_eq!(
                *got, expected,
                "word-wrap: {src} should alias to OverflowWrap({expected:?}), got {got:?}",
            ),
            other => {
                panic!("expected word-wrap to lower to Property::OverflowWrap, got {other:?}",)
            }
        }
    }
}

/// Unsupported keywords are dropped at parse time so the declaration
/// list is empty (no silent collapse to the initial value).
#[test]
fn issue210_unknown_keywords_are_dropped() {
    for src in [
        "a { word-break: bogus; }",
        "a { overflow-wrap: bogus; }",
        "a { word-wrap: bogus; }",
    ] {
        let sheet = parse_stylesheet(src);
        assert!(
            sheet.rules[0].declarations.is_empty(),
            "{src} should drop the declaration",
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 212 — CSS 2.1 §13.3.1 legacy `page-break-{before,after,inside}`
// -----------------------------------------------------------------------------
//
// Per CSS Fragmentation 3 Appendix A these properties are aliases for
// the modern `break-{before,after,inside}`; the parser routes them to
// the matching `Property::Break*` variant so the cascade carries a
// single dispatch key.

/// `page-break-before: always` aliases to `break-before: page` per
/// CSS Fragmentation 3 Appendix A. `auto` / `avoid` keep their names;
/// `left` / `right` collapse to `Page` (the engine has no recto/verso-
/// aware variant yet — see `parse_break_value` for the matching
/// treatment of the modern keyword).
#[test]
fn issue212_parse_page_break_before_maps_to_break_before() {
    for (src, expected) in [
        ("auto", BreakValue::Auto),
        ("always", BreakValue::Page),
        ("avoid", BreakValue::Avoid),
        ("left", BreakValue::Page),
        ("right", BreakValue::Page),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ page-break-before: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::BreakBefore(got) => assert_eq!(
                *got, expected,
                "page-break-before: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!(
                "expected page-break-before to alias to Property::BreakBefore, got {other:?}",
            ),
        }
    }
}

/// Same mapping table as `page-break-before`, lowered onto
/// `Property::BreakAfter`.
#[test]
fn issue212_parse_page_break_after_maps_to_break_after() {
    for (src, expected) in [
        ("auto", BreakValue::Auto),
        ("always", BreakValue::Page),
        ("avoid", BreakValue::Avoid),
        ("left", BreakValue::Page),
        ("right", BreakValue::Page),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ page-break-after: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::BreakAfter(got) => assert_eq!(
                *got, expected,
                "page-break-after: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => {
                panic!("expected page-break-after to alias to Property::BreakAfter, got {other:?}",)
            }
        }
    }
}

/// `page-break-inside` has the narrowest grammar (`auto | avoid`) and
/// lowers to `Property::BreakInside`.
#[test]
fn issue212_parse_page_break_inside_maps_to_break_inside() {
    for (src, expected) in [("auto", BreakValue::Auto), ("avoid", BreakValue::Avoid)] {
        let sheet = parse_stylesheet(&format!("a {{ page-break-inside: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::BreakInside(got) => assert_eq!(
                *got, expected,
                "page-break-inside: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!(
                "expected page-break-inside to alias to Property::BreakInside, got {other:?}",
            ),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 214 — `tab-size` (CSS Text 4 §13)
// -----------------------------------------------------------------------------

/// Unit-less numbers parse to [`TabSizeValue::Number`]; the spec
/// requires non-negative values, so a negative input clamps to `0`
/// rather than dropping the declaration.
#[test]
fn issue214_parse_tab_size_number() {
    use crate::css::property::TabSizeValue;
    let sheet = parse_stylesheet("pre { tab-size: 4; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TabSize(TabSizeValue::Number(n)) => {
            assert!(
                (n - 4.0).abs() < 1e-6,
                "expected Number(4.0), got Number({n})"
            );
        }
        other => panic!("expected Property::TabSize(Number(4.0)), got {other:?}"),
    }

    let sheet = parse_stylesheet("pre { tab-size: 0; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TabSize(TabSizeValue::Number(n)) => assert!((*n).abs() < 1e-6),
        other => panic!("expected Property::TabSize(Number(0)), got {other:?}"),
    }

    let sheet = parse_stylesheet("pre { tab-size: -3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TabSize(TabSizeValue::Number(n)) => {
            assert!(
                (*n).abs() < 1e-6,
                "negative tab-size must clamp to 0; got {n}"
            );
        }
        other => panic!("expected Property::TabSize(Number(0)), got {other:?}"),
    }
}

/// `<length>` values (em / pt / px / pc / mm …) round-trip to
/// [`TabSizeValue::Length`] verbatim — the cascade resolves them to
/// pt at shape time against the segment's font-size.
#[test]
fn issue214_parse_tab_size_length() {
    use crate::css::property::TabSizeValue;
    use crate::css::value::LengthUnit;

    let sheet = parse_stylesheet("pre { tab-size: 1em; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TabSize(TabSizeValue::Length(len)) => {
            assert!((len.value - 1.0).abs() < 1e-6);
            assert_eq!(len.unit, LengthUnit::Em);
        }
        other => panic!("expected Property::TabSize(Length(1em)), got {other:?}"),
    }

    let sheet = parse_stylesheet("pre { tab-size: 24pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TabSize(TabSizeValue::Length(len)) => {
            assert!((len.value - 24.0).abs() < 1e-6);
            assert_eq!(len.unit, LengthUnit::Pt);
        }
        other => panic!("expected Property::TabSize(Length(24pt)), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 223 — `text-overflow` (CSS Overflow 3 §3.2)
// -----------------------------------------------------------------------------

/// One-value `text-overflow: ellipsis` binds to the line's END edge.
/// The START edge stays at the initial `clip` so bidirectional content
/// is unaffected on the leading side — the canonical authoring form
/// per §3.2 examples.
#[test]
fn issue223_parse_text_overflow_one_value_ellipsis() {
    use crate::css::property::{TextOverflowSide, TextOverflowValue};
    let sheet = parse_stylesheet(".x { text-overflow: ellipsis; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::Clip, "start defaults to clip");
            assert_eq!(*end, TextOverflowSide::Ellipsis, "end is ellipsis");
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }
}

/// One-value `text-overflow: clip` is an explicit no-op — both sides
/// land on `clip`, byte-equal to the default.
#[test]
fn issue223_parse_text_overflow_one_value_clip_is_initial() {
    use crate::css::property::{TextOverflowSide, TextOverflowValue};
    let sheet = parse_stylesheet(".x { text-overflow: clip; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::Clip);
            assert_eq!(*end, TextOverflowSide::Clip);
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }
}

/// Two-value form `text-overflow: clip ellipsis` maps (start, end).
/// Required for bidirectional content where the line-start edge and
/// line-end edge need different clip treatments (§3.2).
#[test]
fn issue223_parse_text_overflow_two_values_maps_start_end() {
    use crate::css::property::{TextOverflowSide, TextOverflowValue};
    let sheet = parse_stylesheet(".x { text-overflow: clip ellipsis; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::Clip, "first value -> start");
            assert_eq!(*end, TextOverflowSide::Ellipsis, "second value -> end");
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }

    let sheet = parse_stylesheet(".x { text-overflow: ellipsis clip; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::Ellipsis);
            assert_eq!(*end, TextOverflowSide::Clip);
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }
}

/// String form `text-overflow: "..."` substitutes the author-supplied
/// literal at the line's end. Quoting is significant — the grammar
/// alternates a value-type, not a keyword set, so the parser tries
/// `<string>` *before* the ident branch.
#[test]
fn issue223_parse_text_overflow_string() {
    use crate::css::property::{TextOverflowSide, TextOverflowValue};
    let sheet = parse_stylesheet(r#".x { text-overflow: "..."; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::Clip);
            assert_eq!(*end, TextOverflowSide::String("...".into()));
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }

    // Two-value form mixing string + keyword.
    let sheet = parse_stylesheet(r#".x { text-overflow: "<" ">"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::TextOverflow(TextOverflowValue { start, end }) => {
            assert_eq!(*start, TextOverflowSide::String("<".into()));
            assert_eq!(*end, TextOverflowSide::String(">".into()));
        }
        other => panic!("expected Property::TextOverflow, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 216 — CSS Logical Properties 1: margin/padding/inset logical
// longhands and shorthands. v1 hardcodes the `writing-mode:
// horizontal-tb; direction: ltr` mapping (`block-start → top`,
// `block-end → bottom`, `inline-start → left`, `inline-end → right`).
// -----------------------------------------------------------------------------

/// Singular logical longhands route DIRECTLY to their physical
/// equivalents at parse time — no new `Property` variant — so a
/// downstream consumer sees the same dispatch key as if the author had
/// written `margin-top: 5pt`.
#[test]
fn issue216_parse_margin_logical_longhands_route_to_physical() {
    let cases = [
        ("margin-block-start", "margin-top"),
        ("margin-block-end", "margin-bottom"),
        ("margin-inline-start", "margin-left"),
        ("margin-inline-end", "margin-right"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("div {{ {logical}: 5pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(
            prop.name(),
            physical,
            "{logical} should route to {physical}, got {}",
            prop.name(),
        );
        match prop {
            Property::MarginTop(CssValue::Length(l))
            | Property::MarginBottom(CssValue::Length(l))
            | Property::MarginLeft(CssValue::Length(l))
            | Property::MarginRight(CssValue::Length(l)) => {
                assert!((l.value - 5.0).abs() < 1e-6);
                assert_eq!(l.unit, LengthUnit::Pt);
            }
            other => panic!("expected MarginTop/Bottom/Left/Right(Length(5pt)), got {other:?}"),
        }
    }
}

#[test]
fn issue216_parse_padding_logical_longhands_route_to_physical() {
    let cases = [
        ("padding-block-start", "padding-top"),
        ("padding-block-end", "padding-bottom"),
        ("padding-inline-start", "padding-left"),
        ("padding-inline-end", "padding-right"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("div {{ {logical}: 7pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(prop.name(), physical);
        match prop {
            Property::PaddingTop(CssValue::Length(l))
            | Property::PaddingBottom(CssValue::Length(l))
            | Property::PaddingLeft(CssValue::Length(l))
            | Property::PaddingRight(CssValue::Length(l)) => {
                assert!((l.value - 7.0).abs() < 1e-6);
                assert_eq!(l.unit, LengthUnit::Pt);
            }
            other => panic!("expected PaddingTop/Bottom/Left/Right(Length(7pt)), got {other:?}"),
        }
    }
}

#[test]
fn issue216_parse_inset_logical_longhands_route_to_physical() {
    let cases = [
        ("inset-block-start", "top"),
        ("inset-block-end", "bottom"),
        ("inset-inline-start", "left"),
        ("inset-inline-end", "right"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("div {{ {logical}: 3pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(prop.name(), physical);
        match prop {
            Property::Top(CssValue::Length(l))
            | Property::Bottom(CssValue::Length(l))
            | Property::Left(CssValue::Length(l))
            | Property::Right(CssValue::Length(l)) => {
                assert!((l.value - 3.0).abs() < 1e-6);
                assert_eq!(l.unit, LengthUnit::Pt);
            }
            other => panic!("expected Top/Right/Bottom/Left(Length(3pt)), got {other:?}"),
        }
    }
}

/// `margin-block: 1pt 2pt` builds a 2-value shorthand carrying both
/// edges; the 1-value form duplicates into both fields.
#[test]
fn issue216_parse_margin_block_shorthand_two_values() {
    let sheet = parse_stylesheet("div { margin-block: 1pt 2pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MarginBlock(p) => {
            match &p.start {
                CssValue::Length(l) => {
                    assert!((l.value - 1.0).abs() < 1e-6);
                    assert_eq!(l.unit, LengthUnit::Pt);
                }
                other => panic!("expected start=1pt, got {other:?}"),
            }
            match &p.end {
                CssValue::Length(l) => {
                    assert!((l.value - 2.0).abs() < 1e-6);
                    assert_eq!(l.unit, LengthUnit::Pt);
                }
                other => panic!("expected end=2pt, got {other:?}"),
            }
        }
        other => panic!("expected Property::MarginBlock, got {other:?}"),
    }
}

#[test]
fn issue216_parse_margin_block_shorthand_one_value_duplicates() {
    let sheet = parse_stylesheet("div { margin-block: 4pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MarginBlock(p) => {
            assert_eq!(p.start, p.end, "1-value shorthand must duplicate");
        }
        other => panic!("expected Property::MarginBlock, got {other:?}"),
    }
}

/// `inset: 1pt 2pt 3pt 4pt` → top=1, right=2, bottom=3, left=4. Same
/// 1/2/3/4 expansion rule as `margin` / `padding`.
#[test]
fn issue216_parse_inset_shorthand_four_values() {
    let sheet = parse_stylesheet("div { inset: 1pt 2pt 3pt 4pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Inset(s) => {
            for (val, edge, label) in [
                (&s.top, 1.0, "top"),
                (&s.right, 2.0, "right"),
                (&s.bottom, 3.0, "bottom"),
                (&s.left, 4.0, "left"),
            ] {
                match val {
                    CssValue::Length(l) => {
                        assert!((l.value - edge).abs() < 1e-6, "{label} expected {edge}pt");
                        assert_eq!(l.unit, LengthUnit::Pt);
                    }
                    other => panic!("{label}: expected Length, got {other:?}"),
                }
            }
        }
        other => panic!("expected Property::Inset, got {other:?}"),
    }
}

#[test]
fn issue216_parse_inset_shorthand_one_two_three_value_expansions() {
    // 1 value → all four edges identical.
    let sheet = parse_stylesheet("div { inset: 5pt; }");
    if let Property::Inset(s) = &sheet.rules[0].declarations[0].property {
        assert_eq!(s.top, s.right);
        assert_eq!(s.right, s.bottom);
        assert_eq!(s.bottom, s.left);
    } else {
        panic!("expected Property::Inset");
    }

    // 2 values → top=bottom, right=left.
    let sheet = parse_stylesheet("div { inset: 1pt 2pt; }");
    if let Property::Inset(s) = &sheet.rules[0].declarations[0].property {
        assert_eq!(s.top, s.bottom);
        assert_eq!(s.right, s.left);
        assert_ne!(s.top, s.right);
    } else {
        panic!("expected Property::Inset");
    }

    // 3 values → top, right=left, bottom.
    let sheet = parse_stylesheet("div { inset: 1pt 2pt 3pt; }");
    if let Property::Inset(s) = &sheet.rules[0].declarations[0].property {
        assert_eq!(s.right, s.left);
        assert_ne!(s.top, s.bottom);
    } else {
        panic!("expected Property::Inset");
    }
}

/// `auto` is a valid value for `margin-block` / `inset-*` per the
/// underlying physical longhand grammar.
#[test]
fn issue216_parse_margin_block_accepts_auto() {
    let sheet = parse_stylesheet("div { margin-block: auto 5pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MarginBlock(p) => {
            assert!(matches!(p.start, CssValue::Keyword(KeywordValue::Auto)));
            assert!(matches!(p.end, CssValue::Length(_)));
        }
        other => panic!("expected Property::MarginBlock, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 217 — CSS Sizing 4 logical sizing aliases (`block-size`,
// `inline-size`, and their `min-` / `max-` siblings). v1 hardcodes the
// `writing-mode: horizontal-tb; direction: ltr` mapping —
// `block-size → height`, `inline-size → width` — so the alias routes
// DIRECTLY to its physical Property at parse time (no new variant).
// -----------------------------------------------------------------------------

/// All six logical sizing names route to their physical equivalents at
/// parse time. Same alias-at-parse pattern as Issue 216's singular
/// margin/padding/inset logical longhands.
#[test]
fn issue217_parse_logical_sizing_aliases_route_to_physical() {
    let cases = [
        ("block-size", "height"),
        ("inline-size", "width"),
        ("min-block-size", "min-height"),
        ("min-inline-size", "min-width"),
        ("max-block-size", "max-height"),
        ("max-inline-size", "max-width"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("div {{ {logical}: 100pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(
            prop.name(),
            physical,
            "{logical} should route to {physical}, got {}",
            prop.name(),
        );
        match prop {
            Property::Width(CssValue::Length(l))
            | Property::Height(CssValue::Length(l))
            | Property::MinWidth(CssValue::Length(l))
            | Property::MinHeight(CssValue::Length(l))
            | Property::MaxWidth(CssValue::Length(l))
            | Property::MaxHeight(CssValue::Length(l)) => {
                assert!((l.value - 100.0).abs() < 1e-6);
                assert_eq!(l.unit, LengthUnit::Pt);
            }
            other => panic!("expected sizing Property with Length(100pt), got {other:?}"),
        }
    }
}

/// `auto` is a valid value for `block-size` / `inline-size` (per the
/// underlying `width` / `height` grammar). The min/max variants reject
/// `auto` at compute time when paired with sizing constraints, but the
/// parser shares the same `parse_length_or_auto_value` helper.
#[test]
fn issue217_parse_block_size_accepts_auto() {
    let sheet = parse_stylesheet("div { block-size: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Height(CssValue::Keyword(KeywordValue::Auto)) => {}
        other => panic!("expected Property::Height(Auto), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 218 — `list-style` + `list-style-{type,position,image}` (CSS Lists 3 §3)
// -----------------------------------------------------------------------------

/// Every enumerated CSS Lists 3 §3.3 `list-style-type` keyword parses
/// onto the matching [`ListStyleTypeValue`] variant.
#[test]
fn issue218_parse_list_style_type_keywords() {
    use crate::css::property::ListStyleTypeValue;
    for (src, expected) in [
        ("none", ListStyleTypeValue::None_),
        ("disc", ListStyleTypeValue::Disc),
        ("circle", ListStyleTypeValue::Circle),
        ("square", ListStyleTypeValue::Square),
        ("decimal", ListStyleTypeValue::Decimal),
        (
            "decimal-leading-zero",
            ListStyleTypeValue::DecimalLeadingZero,
        ),
        ("lower-roman", ListStyleTypeValue::LowerRoman),
        ("upper-roman", ListStyleTypeValue::UpperRoman),
        ("lower-greek", ListStyleTypeValue::LowerGreek),
        ("lower-alpha", ListStyleTypeValue::LowerAlpha),
        ("upper-alpha", ListStyleTypeValue::UpperAlpha),
    ] {
        let sheet = parse_stylesheet(&format!("li {{ list-style-type: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::ListStyleType(got) => assert_eq!(
                *got, expected,
                "list-style-type: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected ListStyleType({expected:?}), got {other:?}"),
        }
    }
}

/// `list-style-type: "→"` (CSS Lists 3 §3.3 `<string>` form) preserves
/// the literal marker text on the [`ListStyleTypeValue::String`] variant.
#[test]
fn issue218_parse_list_style_type_string() {
    use crate::css::property::ListStyleTypeValue;
    let sheet = parse_stylesheet(r#"li { list-style-type: "→"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyleType(ListStyleTypeValue::String(s)) => {
            assert_eq!(s, "\u{2192}");
        }
        other => panic!("expected ListStyleType(String('→')), got {other:?}"),
    }
}

/// An unrecognised `<custom-ident>` (e.g. an author-named
/// `@counter-style`) is preserved verbatim on the
/// [`ListStyleTypeValue::Custom`] variant so a future `@counter-style`
/// registry can resolve it without a parser change.
#[test]
fn issue218_parse_list_style_type_custom_ident_preserved() {
    use crate::css::property::ListStyleTypeValue;
    let sheet = parse_stylesheet("li { list-style-type: my-counter; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyleType(ListStyleTypeValue::Custom(name)) => {
            assert_eq!(name, "my-counter");
        }
        other => panic!("expected ListStyleType(Custom('my-counter')), got {other:?}"),
    }
}

/// `list-style-position: inside` and `outside` parse onto the matching
/// variant (CSS Lists 3 §3.2).
#[test]
fn issue218_parse_list_style_position_keywords() {
    use crate::css::property::ListStylePositionValue;
    for (src, expected) in [
        ("outside", ListStylePositionValue::Outside),
        ("inside", ListStylePositionValue::Inside),
    ] {
        let sheet = parse_stylesheet(&format!("li {{ list-style-position: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::ListStylePosition(got) => assert_eq!(
                *got, expected,
                "list-style-position: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected ListStylePosition({expected:?}), got {other:?}"),
        }
    }
}

/// `list-style-image: url(marker.png)` parses to
/// [`ListStyleImageValue::Url`] carrying the URL string; `none` collapses
/// to the initial value.
#[test]
fn issue218_parse_list_style_image_url_and_none() {
    use crate::css::property::ListStyleImageValue;
    let sheet = parse_stylesheet("li { list-style-image: url(marker.png); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyleImage(ListStyleImageValue::Url(u)) => {
            assert_eq!(u, "marker.png");
        }
        other => panic!("expected ListStyleImage(Url(marker.png)), got {other:?}"),
    }
    let sheet = parse_stylesheet("li { list-style-image: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyleImage(ListStyleImageValue::None_) => {}
        other => panic!("expected ListStyleImage(None_), got {other:?}"),
    }
}

/// `list-style: square inside` shorthand parses to a
/// [`ListStyleShorthand`] carrying both sub-fields and the third
/// (`image`) as `None` so the apply pass resets it to the initial
/// value. Mirrors the `outline` shorthand test pattern.
#[test]
fn issue218_parse_list_style_shorthand_two_components_any_order() {
    use crate::css::property::{ListStylePositionValue, ListStyleTypeValue};
    // Type then position.
    let sheet = parse_stylesheet("ul { list-style: square inside; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyle(short) => {
            assert_eq!(short.list_type, Some(ListStyleTypeValue::Square));
            assert_eq!(short.position, Some(ListStylePositionValue::Inside));
            assert!(
                short.image.is_none(),
                "image must be omitted (resets at apply)"
            );
        }
        other => panic!("expected Property::ListStyle(...), got {other:?}"),
    }
    // Position then type — any-order parser must accept either.
    let sheet = parse_stylesheet("ul { list-style: inside square; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyle(short) => {
            assert_eq!(short.list_type, Some(ListStyleTypeValue::Square));
            assert_eq!(short.position, Some(ListStylePositionValue::Inside));
        }
        other => panic!("expected Property::ListStyle(...), got {other:?}"),
    }
}

/// `list-style: none` (the bare keyword) sets BOTH `list-style-type`
/// and `list-style-image` to the `none` value per CSS Lists 3 §3.4
/// (the keyword applies to both sub-fields). The position component
/// is left unset and resets to the initial value (`Outside`) at apply.
#[test]
fn issue218_parse_list_style_shorthand_bare_none_clears_type_and_image() {
    use crate::css::property::{ListStyleImageValue, ListStyleTypeValue};
    let sheet = parse_stylesheet("ul { list-style: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyle(short) => {
            assert_eq!(short.list_type, Some(ListStyleTypeValue::None_));
            assert_eq!(short.image, Some(ListStyleImageValue::None_));
            assert!(short.position.is_none(), "position omitted");
        }
        other => panic!("expected Property::ListStyle(none-collapse), got {other:?}"),
    }
}

/// `list-style: square inside url(marker.png)` parses all three
/// components in one shorthand declaration.
#[test]
fn issue218_parse_list_style_shorthand_three_components() {
    use crate::css::property::{ListStyleImageValue, ListStylePositionValue, ListStyleTypeValue};
    let sheet = parse_stylesheet("ul { list-style: square inside url(marker.png); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ListStyle(short) => {
            assert_eq!(short.list_type, Some(ListStyleTypeValue::Square));
            assert_eq!(short.position, Some(ListStylePositionValue::Inside));
            match &short.image {
                Some(ListStyleImageValue::Url(u)) => assert_eq!(u, "marker.png"),
                other => panic!("expected image Url(marker.png), got {other:?}"),
            }
        }
        other => panic!("expected Property::ListStyle(...) with all 3 sub-fields, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Issue 221 — font-variant family (CSS Fonts 4 §4).
// ---------------------------------------------------------------------------

/// Every `font-variant-caps` keyword parses into the matching enum
/// variant (CSS Fonts 4 §4.4 — the seven-keyword grammar).
#[test]
fn issue_221_font_variant_caps_parses_every_keyword() {
    use crate::css::property::FontVariantCapsValue;
    let cases = [
        ("normal", FontVariantCapsValue::Normal),
        ("small-caps", FontVariantCapsValue::SmallCaps),
        ("all-small-caps", FontVariantCapsValue::AllSmallCaps),
        ("petite-caps", FontVariantCapsValue::PetiteCaps),
        ("all-petite-caps", FontVariantCapsValue::AllPetiteCaps),
        ("unicase", FontVariantCapsValue::Unicase),
        ("titling-caps", FontVariantCapsValue::TitlingCaps),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("p {{ font-variant-caps: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontVariantCaps(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("`font-variant-caps: {src}` parsed to {other:?}"),
        }
    }
}

/// The `font-variant-caps` keyword `all-small-caps` activates BOTH the
/// `c2sc` and `smcp` OpenType feature tags (CSS Fonts 4 §4.4). The
/// table is captured on the typed `FontVariantCapsValue::feature_tags()`
/// helper; pin it here so a refactor that drops one of the tags is
/// caught by the regression suite.
#[test]
fn issue_221_font_variant_caps_feature_tag_mapping() {
    use crate::css::property::FontVariantCapsValue;
    let cases: &[(FontVariantCapsValue, &[[u8; 4]])] = &[
        (FontVariantCapsValue::Normal, &[]),
        (FontVariantCapsValue::SmallCaps, &[*b"smcp"]),
        (FontVariantCapsValue::AllSmallCaps, &[*b"c2sc", *b"smcp"]),
        (FontVariantCapsValue::PetiteCaps, &[*b"pcap"]),
        (FontVariantCapsValue::AllPetiteCaps, &[*b"c2pc", *b"pcap"]),
        (FontVariantCapsValue::Unicase, &[*b"unic"]),
        (FontVariantCapsValue::TitlingCaps, &[*b"titl"]),
    ];
    for (v, want) in cases {
        assert_eq!(v.feature_tags(), *want, "{v:?}");
    }
}

/// `font-variant-ligatures: normal` is the initial value and produces
/// the default `FontVariantLigatures` (every flag `Unspecified`,
/// `none = false`); `font-variant-ligatures: none` sets the `none`
/// flag (forcing every ligature feature off at shape time per CSS
/// Fonts 4 §4.5).
#[test]
fn issue_221_font_variant_ligatures_normal_and_none() {
    use crate::css::property::{FontVariantLigatures, LigatureFlag};
    let sheet = parse_stylesheet("p { font-variant-ligatures: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantLigatures(v) => assert!(v.is_normal(), "got {v:?}"),
        other => panic!("expected FontVariantLigatures, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-variant-ligatures: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantLigatures(v) => {
            assert!(v.none, "`none` flag must be set");
            // The per-axis flags stay `Unspecified` even under `none`;
            // the shaper treats `none = true` as overriding.
            assert!(matches!(v.common, LigatureFlag::Unspecified));
            assert!(matches!(v.discretionary, LigatureFlag::Unspecified));
            assert!(matches!(v.historical, LigatureFlag::Unspecified));
            assert!(matches!(v.contextual, LigatureFlag::Unspecified));
            // Sanity: `none` must NOT be confused with `is_normal`.
            let _: FontVariantLigatures = *v;
            assert!(!v.is_normal(), "`none` is not the initial value");
        }
        other => panic!("expected FontVariantLigatures, got {other:?}"),
    }
}

/// Each per-axis sub-value of `font-variant-ligatures` parses into the
/// matching `LigatureFlag` slot. CSS Fonts 4 §4.5 allows ANY
/// combination of the four sub-axes in a single declaration.
#[test]
fn issue_221_font_variant_ligatures_per_axis() {
    use crate::css::property::LigatureFlag;
    let sheet = parse_stylesheet(
        "p { font-variant-ligatures: common-ligatures no-discretionary-ligatures \
             historical-ligatures no-contextual; }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantLigatures(v) => {
            assert!(matches!(v.common, LigatureFlag::Enable));
            assert!(matches!(v.discretionary, LigatureFlag::Disable));
            assert!(matches!(v.historical, LigatureFlag::Enable));
            assert!(matches!(v.contextual, LigatureFlag::Disable));
            assert!(!v.none);
        }
        other => panic!("expected FontVariantLigatures, got {other:?}"),
    }
}

/// Every `font-variant-numeric` sub-value parses into the matching
/// field. The grammar's `||` operator allows tokens in any order.
#[test]
fn issue_221_font_variant_numeric_combination() {
    use crate::css::property::{NumericFigure, NumericFraction, NumericSpacing};
    let sheet = parse_stylesheet(
        "p { font-variant-numeric: oldstyle-nums tabular-nums diagonal-fractions \
             ordinal slashed-zero; }",
    );
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantNumeric(v) => {
            assert_eq!(v.figure, Some(NumericFigure::Oldstyle));
            assert_eq!(v.spacing, Some(NumericSpacing::Tabular));
            assert_eq!(v.fraction, Some(NumericFraction::Diagonal));
            assert!(v.ordinal);
            assert!(v.slashed_zero);
        }
        other => panic!("expected FontVariantNumeric, got {other:?}"),
    }
}

/// `font-variant-numeric: normal` resolves to the default value (every
/// sub-axis at its initial value, no feature toggle at shape time).
#[test]
fn issue_221_font_variant_numeric_normal_is_initial() {
    let sheet = parse_stylesheet("p { font-variant-numeric: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantNumeric(v) => assert!(v.is_normal(), "got {v:?}"),
        other => panic!("expected FontVariantNumeric, got {other:?}"),
    }
}

/// `font-variant-numeric: lining-nums oldstyle-nums` (two tokens from
/// the SAME figure sub-axis) is a parse error per CSS Fonts 4 §4.7.
/// The declaration drops; the rule remains but carries no declaration.
#[test]
fn issue_221_font_variant_numeric_duplicate_axis_errors() {
    let sheet = parse_stylesheet("p { font-variant-numeric: lining-nums oldstyle-nums; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "duplicate figure sub-axis must drop the declaration"
    );
}

/// Every `font-variant-position` keyword parses into the matching enum
/// variant (CSS Fonts 4 §4.3).
#[test]
fn issue_221_font_variant_position_parses_every_keyword() {
    use crate::css::property::FontVariantPositionValue;
    let cases = [
        ("normal", FontVariantPositionValue::Normal),
        ("sub", FontVariantPositionValue::Sub),
        ("super", FontVariantPositionValue::Super),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("p {{ font-variant-position: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontVariantPosition(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("`font-variant-position: {src}` parsed to {other:?}"),
        }
    }
}

/// The `font-variant` shorthand combines tokens from multiple
/// longhands in any order. `font-variant: small-caps tabular-nums`
/// must set `caps = SmallCaps` AND `numeric.spacing = Tabular`.
#[test]
fn issue_221_font_variant_shorthand_combines_caps_and_numeric() {
    use crate::css::property::{FontVariantCapsValue, NumericSpacing};
    let sheet = parse_stylesheet("p { font-variant: small-caps tabular-nums; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariant(short) => {
            assert_eq!(short.caps, FontVariantCapsValue::SmallCaps);
            assert_eq!(short.numeric.spacing, Some(NumericSpacing::Tabular));
            // Untouched axes stay at their default.
            assert!(short.numeric.figure.is_none());
            assert!(short.ligatures.is_normal());
        }
        other => panic!("expected FontVariant shorthand, got {other:?}"),
    }
}

/// `font-variant: normal` resets every longhand to its initial value;
/// `font-variant: none` forces `font-variant-ligatures: none` and
/// leaves the rest at `Normal` (CSS Fonts 4 §4.1).
#[test]
fn issue_221_font_variant_shorthand_keywords() {
    use crate::css::property::FontVariantCapsValue;
    let sheet = parse_stylesheet("p { font-variant: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariant(short) => {
            assert_eq!(short.caps, FontVariantCapsValue::Normal);
            assert!(short.numeric.is_normal());
            assert!(short.ligatures.is_normal());
            assert!(!short.ligatures.none);
        }
        other => panic!("expected FontVariant shorthand, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-variant: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariant(short) => {
            assert_eq!(short.caps, FontVariantCapsValue::Normal);
            assert!(
                short.ligatures.none,
                "`none` keyword must set the ligature `none` flag"
            );
        }
        other => panic!("expected FontVariant shorthand, got {other:?}"),
    }
}

/// The cascade pass copies `font-variant-caps` from the parent when
/// the child declares nothing (CSS Fonts 4 §4.4 — inherited).
#[test]
fn issue_221_font_variant_caps_inherits() {
    use crate::computed::style::ComputedStyle;
    use crate::css::property::FontVariantCapsValue;
    let parent = ComputedStyle {
        font_variant_caps: FontVariantCapsValue::SmallCaps,
        ..ComputedStyle::default()
    };
    let child = crate::computed::compute::compute(&[], &parent, 12.0, None, None);
    assert_eq!(
        child.font_variant_caps,
        FontVariantCapsValue::SmallCaps,
        "child without declarations must inherit the parent's font-variant-caps"
    );
}

/// `font-variant: small-caps tabular-nums` flowing through the cascade
/// must set BOTH `font_variant_caps` and `font_variant_numeric.spacing`
/// on the computed style. This pins the shorthand→longhand fan-out.
#[test]
fn issue_221_font_variant_shorthand_cascade_sets_both_longhands() {
    use crate::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use crate::css::property::{FontVariantCapsValue, NumericSpacing};
    let doc = parse_html("<p>hello</p>");
    let sheet = parse_stylesheet("p { font-variant: small-caps tabular-nums; }");
    let matched = cascade_with_ua(&doc, &sheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let p_node = element_by_tag(&doc, "p");
    let style = styles.get(&p_node).expect("computed style for <p>");
    assert_eq!(style.font_variant_caps, FontVariantCapsValue::SmallCaps);
    assert_eq!(
        style.font_variant_numeric.spacing,
        Some(NumericSpacing::Tabular)
    );
}

// -----------------------------------------------------------------------------
// Issue 224 — `object-position` + `image-rendering` + `image-orientation`
// (CSS Images 3 §5/§6)
// -----------------------------------------------------------------------------

/// `object-position` reuses the `<position>` grammar of
/// `background-position`. A single keyword pair (`right top`) lowers
/// to `(100%, 0%)` via the keyword-to-percent table in the shared
/// parser, so the cascade can drop the value straight into the
/// `BackgroundPosition` shape the page assembler already consumes.
#[test]
fn issue224_parse_object_position_keyword_pair() {
    use crate::css::property::{BackgroundPositionAxis, BackgroundPositionValue};
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet(".x { object-position: right top; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ObjectPosition(BackgroundPositionValue {
            horizontal,
            vertical,
        }) => {
            assert_eq!(
                *horizontal,
                BackgroundPositionAxis::Length(LengthValue::new(100.0, LengthUnit::Percent)),
                "right -> 100%",
            );
            assert_eq!(
                *vertical,
                BackgroundPositionAxis::Length(LengthValue::new(0.0, LengthUnit::Percent)),
                "top -> 0%",
            );
        }
        other => panic!("expected Property::ObjectPosition, got {other:?}"),
    }
}

/// Length-percent pair `object-position: 25% 10px` survives parsing as
/// the literal author-declared values — no centring or keyword
/// substitution happens at parse time for the typed forms.
#[test]
fn issue224_parse_object_position_length_pair() {
    use crate::css::property::{BackgroundPositionAxis, BackgroundPositionValue};
    use crate::css::value::{LengthUnit, LengthValue};
    let sheet = parse_stylesheet(".x { object-position: 25% 10px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ObjectPosition(BackgroundPositionValue {
            horizontal,
            vertical,
        }) => {
            assert_eq!(
                *horizontal,
                BackgroundPositionAxis::Length(LengthValue::new(25.0, LengthUnit::Percent)),
            );
            assert_eq!(
                *vertical,
                BackgroundPositionAxis::Length(LengthValue::new(10.0, LengthUnit::Px)),
            );
        }
        other => panic!("expected Property::ObjectPosition, got {other:?}"),
    }
}

/// Five `image-rendering` keywords parse onto the corresponding
/// [`ImageRenderingValue`] variant. Unrecognised idents reach the
/// catch-all error arm so the declaration is dropped.
#[test]
fn issue224_parse_image_rendering_all_keywords() {
    use crate::css::property::ImageRenderingValue;
    let cases = [
        ("auto", ImageRenderingValue::Auto),
        ("smooth", ImageRenderingValue::Smooth),
        ("high-quality", ImageRenderingValue::HighQuality),
        ("crisp-edges", ImageRenderingValue::CrispEdges),
        ("pixelated", ImageRenderingValue::Pixelated),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!(".x {{ image-rendering: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::ImageRendering(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("expected Property::ImageRendering, got {other:?}"),
        }
    }
}

/// `image-orientation` keyword arms — `from-image` (initial) and
/// `none`. The latter is the EXIF-ignoring opt-out; the engine has no
/// EXIF decoder yet so both arms are identity at emit time, but the
/// computed-style roundtrip is observable today.
#[test]
fn issue224_parse_image_orientation_keywords() {
    use crate::css::property::ImageOrientationValue;
    let sheet = parse_stylesheet(".x { image-orientation: from-image; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ImageOrientation(v) => {
            assert_eq!(*v, ImageOrientationValue::FromImage);
        }
        other => panic!("expected Property::ImageOrientation, got {other:?}"),
    }
    let sheet = parse_stylesheet(".x { image-orientation: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ImageOrientation(v) => {
            assert_eq!(*v, ImageOrientationValue::None_);
        }
        other => panic!("expected Property::ImageOrientation, got {other:?}"),
    }
}

/// `image-orientation: <angle> [flip]?` snaps to the nearest quarter
/// turn per CSS Images 3 §6 ("rounded to the nearest multiple of
/// 90deg"). Negative + over-360 angles wrap via `rem_euclid` so the
/// recorded value is always `0..=3` quarter-turns clockwise.
#[test]
fn issue224_parse_image_orientation_angle_snaps_to_quarter_turn() {
    use crate::css::property::{ImageOrientationRotation, ImageOrientationValue};
    let cases = [
        ("0deg", 0u8, false),
        ("90deg", 1, false),
        ("180deg", 2, false),
        ("270deg", 3, false),
        // Round-to-nearest: 89deg lands on 90deg (89/90 = 0.99 → 1).
        ("89deg", 1, false),
        // Negative angle: -90deg → 3 quarter-turns CW.
        ("-90deg", 3, false),
        ("90deg flip", 1, true),
    ];
    for (src, expected_q, expected_flip) in cases {
        let sheet = parse_stylesheet(&format!(".x {{ image-orientation: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::ImageOrientation(ImageOrientationValue::Rotation(
                ImageOrientationRotation {
                    quarter_turns,
                    flip,
                },
            )) => {
                assert_eq!(*quarter_turns, expected_q, "{src}");
                assert_eq!(*flip, expected_flip, "{src}");
            }
            other => panic!("expected Rotation for {src}, got {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 226 — `font-stretch` + `font-kerning` + `font-synthesis`
// (CSS Fonts 4 §1.5 / §6.5 / §6.6).
// -----------------------------------------------------------------------------

/// `font-stretch` accepts each named keyword and lowers it to the
/// percentage table spelled out in CSS Fonts 4 §1.5 (`ultra-condensed` =
/// 50% → `ultra-expanded` = 200%; `normal` = 100%).
#[test]
fn issue226_font_stretch_keywords_map_to_spec_percentages() {
    use crate::css::property::FontStretchValue;
    let cases: &[(&str, f32)] = &[
        ("ultra-condensed", 50.0),
        ("extra-condensed", 62.5),
        ("condensed", 75.0),
        ("semi-condensed", 87.5),
        ("normal", 100.0),
        ("semi-expanded", 112.5),
        ("expanded", 125.0),
        ("extra-expanded", 150.0),
        ("ultra-expanded", 200.0),
    ];
    for (src, want) in cases {
        let sheet = parse_stylesheet(&format!("p {{ font-stretch: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontStretch(FontStretchValue { percentage }) => {
                assert!(
                    (percentage - want).abs() < 0.001,
                    "`font-stretch: {src}` expected {want}%, got {percentage}%"
                );
            }
            other => panic!("`font-stretch: {src}` parsed to {other:?}"),
        }
    }
}

/// `font-stretch: <percentage>` is honoured verbatim. The author form
/// covers richer width axes than the named-keyword table can express
/// (e.g. variable-font fine grain).
#[test]
fn issue226_font_stretch_accepts_percentage() {
    use crate::css::property::FontStretchValue;
    let sheet = parse_stylesheet("p { font-stretch: 85%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStretch(FontStretchValue { percentage }) => {
            assert!((percentage - 85.0).abs() < 0.001, "got {percentage}");
        }
        other => panic!("expected FontStretch, got {other:?}"),
    }
}

/// `font-kerning` accepts each of the three spec keywords (`auto` /
/// `normal` / `none`).
#[test]
fn issue226_font_kerning_parses_every_keyword() {
    use crate::css::property::FontKerningValue;
    let cases = [
        ("auto", FontKerningValue::Auto),
        ("normal", FontKerningValue::Normal),
        ("none", FontKerningValue::None_),
    ];
    for (src, want) in cases {
        let sheet = parse_stylesheet(&format!("p {{ font-kerning: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontKerning(v) => assert_eq!(*v, want, "{src}"),
            other => panic!("`font-kerning: {src}` parsed to {other:?}"),
        }
    }
}

/// `font-synthesis: none` disables every synthesis axis (CSS Fonts 4
/// §6.6 — top-level `none` shorthand for "all three off").
#[test]
fn issue226_font_synthesis_none_disables_every_axis() {
    let sheet = parse_stylesheet("p { font-synthesis: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontSynthesis(v) => {
            assert!(!v.weight, "weight must be off");
            assert!(!v.style, "style must be off");
            assert!(!v.small_caps, "small-caps must be off");
        }
        other => panic!("expected FontSynthesis, got {other:?}"),
    }
}

/// `font-synthesis: weight style` enables exactly the named axes; the
/// undeclared `small-caps` axis is reset to `false` per the
/// shorthand's "reset every longhand it touches" rule (CSS Cascade 4
/// §3.4.3).
#[test]
fn issue226_font_synthesis_keyword_set_resets_undeclared_axes() {
    let sheet = parse_stylesheet("p { font-synthesis: weight style; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontSynthesis(v) => {
            assert!(v.weight, "declared `weight` must be on");
            assert!(v.style, "declared `style` must be on");
            assert!(
                !v.small_caps,
                "undeclared `small-caps` must reset to false (shorthand semantics)"
            );
        }
        other => panic!("expected FontSynthesis, got {other:?}"),
    }
}

/// `font-synthesis` rejects a duplicate axis token in the same
/// declaration (CSS Fonts 4 §6.6 — each axis appears at most once).
#[test]
fn issue226_font_synthesis_rejects_duplicate_axis() {
    let sheet = parse_stylesheet("p { font-synthesis: weight weight; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "duplicate-axis declaration must drop the entire shorthand"
    );
}

/// Each longhand `font-synthesis-*` accepts `auto` (→ enabled) and
/// `none` (→ disabled).
#[test]
fn issue226_font_synthesis_longhand_keywords() {
    let cases: &[(&str, bool)] = &[("auto", true), ("none", false)];
    for (src, want) in cases {
        let sheet = parse_stylesheet(&format!("p {{ font-synthesis-weight: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontSynthesisWeight(v) => assert_eq!(*v, *want, "weight {src}"),
            other => panic!("`font-synthesis-weight: {src}` parsed to {other:?}"),
        }
        let sheet = parse_stylesheet(&format!("p {{ font-synthesis-style: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontSynthesisStyle(v) => assert_eq!(*v, *want, "style {src}"),
            other => panic!("`font-synthesis-style: {src}` parsed to {other:?}"),
        }
        let sheet = parse_stylesheet(&format!("p {{ font-synthesis-small-caps: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontSynthesisSmallCaps(v) => {
                assert_eq!(*v, *want, "small-caps {src}");
            }
            other => panic!("`font-synthesis-small-caps: {src}` parsed to {other:?}"),
        }
    }
}

/// `font-stretch` is inherited per CSS Fonts 4 §1.5 — a parent's
/// resolved percentage cascades into a child that declares nothing.
#[test]
fn issue226_font_stretch_inherits() {
    use crate::computed::style::ComputedStyle;
    use crate::css::property::FontStretchValue;
    let parent = ComputedStyle {
        font_stretch: FontStretchValue { percentage: 75.0 },
        ..ComputedStyle::default()
    };
    let child = crate::computed::compute::compute(&[], &parent, 12.0, None, None);
    assert!(
        (child.font_stretch.percentage - 75.0).abs() < 0.001,
        "child must inherit `font-stretch` (got {})",
        child.font_stretch.percentage
    );
}

/// `font-kerning` is inherited per CSS Fonts 4 §6.5.
#[test]
fn issue226_font_kerning_inherits() {
    use crate::computed::style::ComputedStyle;
    use crate::css::property::FontKerningValue;
    let parent = ComputedStyle {
        font_kerning: FontKerningValue::None_,
        ..ComputedStyle::default()
    };
    let child = crate::computed::compute::compute(&[], &parent, 12.0, None, None);
    assert_eq!(
        child.font_kerning,
        FontKerningValue::None_,
        "child must inherit `font-kerning`"
    );
}

/// `font-synthesis-*` longhands are inherited per CSS Fonts 4 §6.6 —
/// disabling synthesis at the root propagates into every descendant.
#[test]
fn issue226_font_synthesis_axes_inherit() {
    use crate::computed::style::ComputedStyle;
    let parent = ComputedStyle {
        font_synthesis_weight: false,
        font_synthesis_style: false,
        font_synthesis_small_caps: false,
        ..ComputedStyle::default()
    };
    let child = crate::computed::compute::compute(&[], &parent, 12.0, None, None);
    assert!(!child.font_synthesis_weight);
    assert!(!child.font_synthesis_style);
    assert!(!child.font_synthesis_small_caps);
}

/// `font-synthesis: weight` flowing through the cascade lands on the
/// three longhand fields with `weight = true` and the other two
/// reset to `false`. Pins the shorthand→longhand fan-out.
#[test]
fn issue226_font_synthesis_shorthand_cascade_sets_axes() {
    use crate::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    let doc = parse_html("<p>hello</p>");
    let sheet = parse_stylesheet("p { font-synthesis: weight; }");
    let matched = cascade_with_ua(&doc, &sheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let p_node = element_by_tag(&doc, "p");
    let style = styles.get(&p_node).expect("computed style for <p>");
    assert!(style.font_synthesis_weight);
    assert!(!style.font_synthesis_style);
    assert!(!style.font_synthesis_small_caps);
}

// -----------------------------------------------------------------------------
// Issue 228 — `border-image` + five longhands (CSS Backgrounds 4 §6)
// -----------------------------------------------------------------------------

/// `border-image-source` parses the `url(...)` form into the typed
/// `Url` variant; `none` collapses to the initial value.
#[test]
fn issue228_parse_border_image_source_url_and_none() {
    use crate::css::property::BorderImageSourceValue;
    let sheet = parse_stylesheet("a { border-image-source: url(b.png); }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageSource(BorderImageSourceValue::Url(u)) => assert_eq!(u, "b.png"),
        other => panic!("expected BorderImageSource(Url(b.png)), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { border-image-source: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageSource(BorderImageSourceValue::None_) => {}
        other => panic!("expected BorderImageSource(None_), got {other:?}"),
    }
}

/// `border-image-slice` accepts 1-/2-/3-/4-value forms with mixed
/// `<number>` / `<percentage>` per CSS Backgrounds 4 §6.2. The
/// `is_percent` flag tracks the per-side dimension so the (deferred)
/// emit pass can resolve against the source image's intrinsic size.
/// `fill` may appear before or after the offset list.
#[test]
fn issue228_parse_border_image_slice_offsets_and_fill() {
    // 1 value → all four sides, percentage.
    let sheet = parse_stylesheet("a { border-image-slice: 33%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageSlice(s) => {
            assert_eq!((s.top, s.right, s.bottom, s.left), (33.0, 33.0, 33.0, 33.0));
            assert_eq!(s.is_percent, [true; 4]);
            assert!(!s.fill);
        }
        other => panic!("expected BorderImageSlice, got {other:?}"),
    }
    // 4 values + trailing `fill`; mixed % and bare number.
    let sheet = parse_stylesheet("a { border-image-slice: 10 20% 30 40% fill; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageSlice(s) => {
            assert_eq!((s.top, s.right, s.bottom, s.left), (10.0, 20.0, 30.0, 40.0));
            assert_eq!(s.is_percent, [false, true, false, true]);
            assert!(s.fill);
        }
        other => panic!("expected BorderImageSlice with mixed offsets, got {other:?}"),
    }
    // Leading `fill` keyword is honoured.
    let sheet = parse_stylesheet("a { border-image-slice: fill 50%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageSlice(s) => {
            assert_eq!((s.top, s.right, s.bottom, s.left), (50.0, 50.0, 50.0, 50.0));
            assert!(s.fill);
        }
        other => panic!("expected leading-fill BorderImageSlice, got {other:?}"),
    }
}

/// `border-image-width` accepts `auto`, `<length-percentage>`, and
/// bare `<number>` (multiple of border-width) per §6.3. 1-/2-/3-/4-
/// value expansion mirrors `margin`.
#[test]
fn issue228_parse_border_image_width_three_forms() {
    use crate::css::property::BorderImageEdge;
    // Bare number → multiplier.
    let sheet = parse_stylesheet("a { border-image-width: 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageWidth(w) => {
            assert_eq!(w.top, BorderImageEdge::Number(2.0));
            assert_eq!(w.right, BorderImageEdge::Number(2.0));
            assert_eq!(w.bottom, BorderImageEdge::Number(2.0));
            assert_eq!(w.left, BorderImageEdge::Number(2.0));
        }
        other => panic!("expected BorderImageWidth(Number(2)), got {other:?}"),
    }
    // 4 values, mixed forms.
    let sheet = parse_stylesheet("a { border-image-width: 1pt auto 50% 3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageWidth(w) => {
            match w.top {
                BorderImageEdge::Length(l) => {
                    assert_eq!(l.value, 1.0);
                    assert_eq!(l.unit, LengthUnit::Pt);
                }
                other => panic!("expected top=Length(1pt), got {other:?}"),
            }
            assert_eq!(w.right, BorderImageEdge::Auto);
            match w.bottom {
                BorderImageEdge::Length(l) => {
                    assert_eq!(l.value, 50.0);
                    assert_eq!(l.unit, LengthUnit::Percent);
                }
                other => panic!("expected bottom=Length(50%), got {other:?}"),
            }
            assert_eq!(w.left, BorderImageEdge::Number(3.0));
        }
        other => panic!("expected 4-value BorderImageWidth, got {other:?}"),
    }
}

/// `border-image-outset` accepts `<length>` and bare `<number>` per
/// §6.4 — percentages are explicitly disallowed by the spec. The 1-
/// /2-/3-/4-value expansion mirrors `margin`.
#[test]
fn issue228_parse_border_image_outset_lengths_and_numbers() {
    use crate::css::property::BorderImageEdgeOutset;
    let sheet = parse_stylesheet("a { border-image-outset: 0; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageOutset(o) => {
            assert_eq!(o.top, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.right, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.bottom, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.left, BorderImageEdgeOutset::Number(0.0));
        }
        other => panic!("expected BorderImageOutset(0), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { border-image-outset: 1pt 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageOutset(o) => {
            match o.top {
                BorderImageEdgeOutset::Length(l) => assert_eq!(l.value, 1.0),
                other => panic!("expected top=Length, got {other:?}"),
            }
            assert_eq!(o.right, BorderImageEdgeOutset::Number(2.0));
            // 2-value form mirrors top→bottom, right→left.
            match o.bottom {
                BorderImageEdgeOutset::Length(l) => assert_eq!(l.value, 1.0),
                other => panic!("expected bottom=Length, got {other:?}"),
            }
            assert_eq!(o.left, BorderImageEdgeOutset::Number(2.0));
        }
        other => panic!("expected 2-value BorderImageOutset, got {other:?}"),
    }
}

/// `border-image-repeat` accepts `stretch | repeat | round | space`;
/// one value applies to both axes, two values are
/// `<horizontal> <vertical>`.
#[test]
fn issue228_parse_border_image_repeat_one_and_two_keywords() {
    use crate::css::property::BorderImageRepeatMode;
    let sheet = parse_stylesheet("a { border-image-repeat: round; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageRepeat(r) => {
            assert_eq!(r.horizontal, BorderImageRepeatMode::Round);
            assert_eq!(r.vertical, BorderImageRepeatMode::Round);
        }
        other => panic!("expected BorderImageRepeat(round), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { border-image-repeat: repeat space; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImageRepeat(r) => {
            assert_eq!(r.horizontal, BorderImageRepeatMode::Repeat);
            assert_eq!(r.vertical, BorderImageRepeatMode::Space);
        }
        other => panic!("expected BorderImageRepeat(repeat space), got {other:?}"),
    }
}

/// The full `border-image` shorthand parses every sub-field
/// (source, slice, width, outset, repeat) and routes them onto the
/// matching `BorderImageShorthand` slot. Pins the slash-separated
/// grammar from CSS Backgrounds 4 §6.
#[test]
fn issue228_parse_border_image_shorthand_full_grammar() {
    use crate::css::property::{
        BorderImageEdge, BorderImageEdgeOutset, BorderImageRepeatMode, BorderImageSourceValue,
    };
    let sheet = parse_stylesheet("a { border-image: url(b.png) 33% / 1 / 0 round; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderImage(short) => {
            // Source: url("b.png").
            match short.source.as_ref().expect("source declared") {
                BorderImageSourceValue::Url(u) => assert_eq!(u, "b.png"),
                other => panic!("expected source=Url(b.png), got {other:?}"),
            }
            // Slice: 33% on every side, no fill.
            let s = short.slice.as_ref().expect("slice declared");
            assert_eq!((s.top, s.right, s.bottom, s.left), (33.0, 33.0, 33.0, 33.0));
            assert_eq!(s.is_percent, [true; 4]);
            assert!(!s.fill);
            // Width: Number(1) on every side.
            let w = short.width.as_ref().expect("width declared");
            assert_eq!(w.top, BorderImageEdge::Number(1.0));
            assert_eq!(w.right, BorderImageEdge::Number(1.0));
            assert_eq!(w.bottom, BorderImageEdge::Number(1.0));
            assert_eq!(w.left, BorderImageEdge::Number(1.0));
            // Outset: 0 on every side.
            let o = short.outset.as_ref().expect("outset declared");
            assert_eq!(o.top, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.right, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.bottom, BorderImageEdgeOutset::Number(0.0));
            assert_eq!(o.left, BorderImageEdgeOutset::Number(0.0));
            // Repeat: round on both axes.
            let r = short.repeat.as_ref().expect("repeat declared");
            assert_eq!(r.horizontal, BorderImageRepeatMode::Round);
            assert_eq!(r.vertical, BorderImageRepeatMode::Round);
        }
        other => panic!("expected Property::BorderImage(...) full grammar, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 229 — `clip-path` (CSS Masking 1 §3)
// -----------------------------------------------------------------------------

/// `clip-path: none` is the initial value, parsed to `None_`.
#[test]
fn issue229_parse_clip_path_none() {
    use crate::css::property::ClipPathValue;
    let sheet = parse_stylesheet("a { clip-path: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::None_) => {}
        other => panic!("expected ClipPath(None_), got {other:?}"),
    }
    assert_css_wide_keywords("clip-path");
}

/// `clip-path: inset(10pt 20pt 30pt 40pt round 5pt)` — four-side
/// inset plus the optional `round` border-radius suffix. v1 percents
/// pass through unresolved; lengths are converted to points at parse
/// time.
#[test]
fn issue229_parse_clip_path_inset() {
    use crate::css::property::{BasicShape, ClipPathLengthOrPercent, ClipPathValue};
    let sheet = parse_stylesheet("a { clip-path: inset(10pt 20pt 30pt 40pt round 5pt); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Inset {
            top,
            right,
            bottom,
            left,
            radius,
        })) => {
            assert!(matches!(top, ClipPathLengthOrPercent::Length(v) if (*v - 10.0).abs() < 1e-4));
            assert!(
                matches!(right, ClipPathLengthOrPercent::Length(v) if (*v - 20.0).abs() < 1e-4)
            );
            assert!(
                matches!(bottom, ClipPathLengthOrPercent::Length(v) if (*v - 30.0).abs() < 1e-4)
            );
            assert!(matches!(left, ClipPathLengthOrPercent::Length(v) if (*v - 40.0).abs() < 1e-4));
            let r = radius.as_ref().expect("round suffix declared");
            assert!(
                matches!(r.top_left.0, ClipPathLengthOrPercent::Length(v) if (v - 5.0).abs() < 1e-4)
            );
            assert!(
                matches!(r.bottom_right.1, ClipPathLengthOrPercent::Length(v) if (v - 5.0).abs() < 1e-4)
            );
        }
        other => panic!("expected ClipPath(BasicShape::Inset {{ .. }}), got {other:?}"),
    }
}

/// `clip-path: circle(50% at center)` — the default-position form
/// records `(50%, 50%)` for the centre.
#[test]
fn issue229_parse_clip_path_circle() {
    use crate::css::property::{BasicShape, ClipPathLengthOrPercent, ClipPathValue, ShapeRadius};
    let sheet = parse_stylesheet("a { clip-path: circle(50% at center); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Circle { radius, cx, cy })) => {
            assert!(matches!(radius, ShapeRadius::Percent(p) if (*p - 50.0).abs() < 1e-4));
            assert!(matches!(cx, ClipPathLengthOrPercent::Percent(p) if (*p - 50.0).abs() < 1e-4));
            assert!(matches!(cy, ClipPathLengthOrPercent::Percent(p) if (*p - 50.0).abs() < 1e-4));
        }
        other => panic!("expected ClipPath(BasicShape::Circle {{ .. }}), got {other:?}"),
    }
}

/// `clip-path: ellipse(40pt 60pt at 25% 75%)` — explicit `(rx, ry)`
/// and the at-position pair.
#[test]
fn issue229_parse_clip_path_ellipse() {
    use crate::css::property::{BasicShape, ClipPathLengthOrPercent, ClipPathValue, ShapeRadius};
    let sheet = parse_stylesheet("a { clip-path: ellipse(40pt 60pt at 25% 75%); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Ellipse { rx, ry, cx, cy })) => {
            assert!(matches!(rx, ShapeRadius::Length(v) if (*v - 40.0).abs() < 1e-4));
            assert!(matches!(ry, ShapeRadius::Length(v) if (*v - 60.0).abs() < 1e-4));
            assert!(matches!(cx, ClipPathLengthOrPercent::Percent(p) if (*p - 25.0).abs() < 1e-4));
            assert!(matches!(cy, ClipPathLengthOrPercent::Percent(p) if (*p - 75.0).abs() < 1e-4));
        }
        other => panic!("expected ClipPath(BasicShape::Ellipse {{ .. }}), got {other:?}"),
    }
}

/// `clip-path: polygon(0 0, 100% 0, 50% 100%)` — three-vertex triangle
/// with default `nonzero` fill rule.
#[test]
fn issue229_parse_clip_path_polygon() {
    use crate::css::property::{BasicShape, ClipPathLengthOrPercent, ClipPathValue, FillRule};
    let sheet = parse_stylesheet("a { clip-path: polygon(0 0, 100% 0, 50% 100%); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Polygon {
            fill_rule,
            points,
        })) => {
            assert_eq!(*fill_rule, FillRule::Nonzero);
            assert_eq!(points.len(), 3);
            assert!(matches!(points[0].0, ClipPathLengthOrPercent::Length(v) if v.abs() < 1e-4));
            assert!(
                matches!(points[1].0, ClipPathLengthOrPercent::Percent(p) if (p - 100.0).abs() < 1e-4)
            );
            assert!(
                matches!(points[2].1, ClipPathLengthOrPercent::Percent(p) if (p - 100.0).abs() < 1e-4)
            );
        }
        other => panic!("expected ClipPath(BasicShape::Polygon {{ .. }}), got {other:?}"),
    }
}

/// `clip-path: polygon(evenodd, ...)` — explicit `evenodd` prefix is
/// preserved on the typed value so the emit pass can pick `W*`.
#[test]
fn issue229_parse_clip_path_polygon_evenodd() {
    use crate::css::property::{BasicShape, ClipPathValue, FillRule};
    let sheet =
        parse_stylesheet("a { clip-path: polygon(evenodd, 0 0, 10pt 0, 10pt 10pt, 0 10pt); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Polygon {
            fill_rule, ..
        })) => assert_eq!(*fill_rule, FillRule::EvenOdd),
        other => panic!("expected ClipPath(BasicShape::Polygon evenodd), got {other:?}"),
    }
}

/// `clip-path: path("M 0 0 L 10 0 Z")` — v1 stores the SVG path data
/// string verbatim; downstream parsing is deferred.
#[test]
fn issue229_parse_clip_path_path() {
    use crate::css::property::{BasicShape, ClipPathValue, FillRule};
    let sheet = parse_stylesheet(r#"a { clip-path: path("M 0 0 L 10 0 Z"); }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShape(BasicShape::Path {
            fill_rule,
            svg_path,
        })) => {
            assert_eq!(*fill_rule, FillRule::Nonzero);
            assert_eq!(svg_path, "M 0 0 L 10 0 Z");
        }
        other => panic!("expected ClipPath(BasicShape::Path {{ .. }}), got {other:?}"),
    }
}

/// `clip-path: url(#mask)` — bare URL reference. The cascade keeps
/// the string verbatim so a future SVG-clipPath emit pass can resolve
/// the fragment.
#[test]
fn issue229_parse_clip_path_url() {
    use crate::css::property::ClipPathValue;
    let sheet = parse_stylesheet("a { clip-path: url(#mask); }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::Url(u)) => assert_eq!(u, "#mask"),
        other => panic!("expected ClipPath(Url(#mask)), got {other:?}"),
    }
}

/// `clip-path: inset(10pt) padding-box` — basic-shape followed by a
/// `<geometry-box>` keyword; the cascade preserves both.
#[test]
fn issue229_parse_clip_path_shape_with_geometry_box() {
    use crate::css::property::{BasicShape, ClipPathValue, GeometryBox};
    let sheet = parse_stylesheet("a { clip-path: inset(10pt) padding-box; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ClipPath(ClipPathValue::BasicShapeWithBox(
            BasicShape::Inset { .. },
            GeometryBox::PaddingBox,
        )) => {}
        other => panic!("expected ClipPath(BasicShapeWithBox(Inset, PaddingBox)), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 234 — CSS Masking 1 §4 mask family (parser surface)
// -----------------------------------------------------------------------------

#[test]
fn issue234_parse_mask_image_none() {
    use crate::css::property::MaskImageValue;
    let sheet = parse_stylesheet("a { mask-image: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskImage(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], MaskImageValue::None_);
        }
        other => panic!("expected MaskImage([None_]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_image_url_list() {
    use crate::css::property::MaskImageValue;
    let sheet = parse_stylesheet(r#"a { mask-image: url("a.png"), url("b.png"); }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::MaskImage(list) => {
            assert_eq!(list.len(), 2);
            assert_eq!(list[0], MaskImageValue::Url("a.png".into()));
            assert_eq!(list[1], MaskImageValue::Url("b.png".into()));
        }
        other => panic!("expected MaskImage([Url, Url]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_mode_keywords() {
    use crate::css::property::MaskModeValue;
    for (src, expected) in [
        ("alpha", MaskModeValue::Alpha),
        ("luminance", MaskModeValue::Luminance),
        ("match-source", MaskModeValue::MatchSource),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ mask-mode: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::MaskMode(list) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0], expected);
            }
            other => panic!("expected MaskMode([{expected:?}]), got {other:?}"),
        }
    }
}

#[test]
fn issue234_parse_mask_position_center() {
    use crate::css::property::BackgroundPositionAxis;
    let sheet = parse_stylesheet("a { mask-position: center; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskPosition(list) => {
            assert_eq!(list.len(), 1);
            let BackgroundPositionAxis::Length(h) = list[0].horizontal else {
                panic!("expected Length axis");
            };
            let BackgroundPositionAxis::Length(v) = list[0].vertical else {
                panic!("expected Length axis");
            };
            assert_eq!(h.value, 50.0);
            assert_eq!(v.value, 50.0);
        }
        other => panic!("expected MaskPosition([50% 50%]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_repeat_no_repeat() {
    use crate::css::property::BackgroundRepeatValue;
    let sheet = parse_stylesheet("a { mask-repeat: no-repeat; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskRepeat(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], BackgroundRepeatValue::NoRepeat);
        }
        other => panic!("expected MaskRepeat([NoRepeat]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_clip_no_clip() {
    use crate::css::property::MaskClipValue;
    let sheet = parse_stylesheet("a { mask-clip: no-clip; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskClip(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0], MaskClipValue::NoClip);
        }
        other => panic!("expected MaskClip([NoClip]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_clip_multi_layer() {
    use crate::css::property::MaskClipValue;
    let sheet = parse_stylesheet("a { mask-clip: padding-box, content-box, margin-box; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskClip(list) => {
            assert_eq!(
                list,
                &vec![
                    MaskClipValue::PaddingBox,
                    MaskClipValue::ContentBox,
                    MaskClipValue::MarginBox,
                ],
            );
        }
        other => panic!("expected MaskClip(multi-layer), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_origin_rejects_no_clip() {
    // Per CSS Masking 1 §4.6 the spec does NOT define `no-clip` for
    // `mask-origin`; the declaration is dropped per CSS Syntax §3.
    let sheet = parse_stylesheet("a { mask-origin: no-clip; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "mask-origin: no-clip must be a parse error",
    );
}

#[test]
fn issue234_parse_mask_size_cover() {
    use crate::css::property::BackgroundSizeValue;
    let sheet = parse_stylesheet("a { mask-size: cover; }");
    match &sheet.rules[0].declarations[0].property {
        Property::MaskSize(list) => {
            assert_eq!(list.len(), 1);
            assert!(matches!(list[0], BackgroundSizeValue::Cover));
        }
        other => panic!("expected MaskSize([Cover]), got {other:?}"),
    }
}

#[test]
fn issue234_parse_mask_composite_keywords() {
    use crate::css::property::MaskCompositeValue;
    for (src, expected) in [
        ("add", MaskCompositeValue::Add),
        ("subtract", MaskCompositeValue::Subtract),
        ("intersect", MaskCompositeValue::Intersect),
        ("exclude", MaskCompositeValue::Exclude),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ mask-composite: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::MaskComposite(list) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0], expected);
            }
            other => panic!("expected MaskComposite([{expected:?}]), got {other:?}"),
        }
    }
}

#[test]
fn issue234_parse_mask_type_keywords() {
    use crate::css::property::MaskTypeValue;
    for (src, expected) in [
        ("luminance", MaskTypeValue::Luminance),
        ("alpha", MaskTypeValue::Alpha),
    ] {
        let sheet = parse_stylesheet(&format!("a {{ mask-type: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::MaskType(got) => assert_eq!(*got, expected),
            other => panic!("expected MaskType({expected:?}), got {other:?}"),
        }
    }
}

#[test]
fn issue234_parse_mask_shorthand() {
    use crate::css::property::{
        BackgroundRepeatValue, BackgroundSizeValue, MaskClipValue, MaskCompositeValue,
        MaskImageValue, MaskModeValue, MaskOriginValue,
    };
    let sheet = parse_stylesheet(
        r#"a { mask: url("m.png") luminance no-repeat center / cover padding-box content-box subtract; }"#,
    );
    match &sheet.rules[0].declarations[0].property {
        Property::Mask(short) => {
            assert_eq!(short.image, MaskImageValue::Url("m.png".into()));
            assert_eq!(short.mode, MaskModeValue::Luminance);
            assert_eq!(short.repeat, BackgroundRepeatValue::NoRepeat);
            assert!(matches!(short.size, BackgroundSizeValue::Cover));
            assert_eq!(short.origin, MaskOriginValue::PaddingBox);
            assert_eq!(short.clip, MaskClipValue::ContentBox);
            assert_eq!(short.composite, MaskCompositeValue::Subtract);
        }
        other => panic!("expected Mask(short), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 234 (M1) — the `mask` shorthand's five reproduced defects.
//
// Each test below names the defect it pins and asserts the *parsed value*,
// not merely that the declaration survived: four of the five failures were
// "the whole declaration is dropped", and one — the 3-value `<position>` —
// was a silently wrong answer, which is worse.
// -----------------------------------------------------------------------------

/// Helper: the single `Property` a one-declaration stylesheet parses to,
/// or `None` when the declaration was dropped per CSS Syntax §3.
fn sole_property(css: &str) -> Option<Property> {
    let sheet = parse_stylesheet(css);
    sheet
        .rules
        .first()
        .and_then(|r| r.declarations.first())
        .map(|d| d.property.clone())
}

fn mask_shorthand(css: &str) -> crate::css::property::MaskShorthand {
    match sole_property(css) {
        Some(Property::Mask(short)) => short,
        other => panic!("expected Property::Mask for {css:?}, got {other:?}"),
    }
}

/// **Defect 1** — the shorthand was single-layer only: a comma dropped the
/// whole declaration. CSS Masking 1 §4.9 makes `mask` a layer list.
#[test]
fn issue234_m1_mask_shorthand_parses_a_comma_separated_layer_list() {
    use crate::css::property::{
        BackgroundRepeatValue, MaskClipValue, MaskImageValue, MaskModeValue,
    };
    let short = mask_shorthand(
        "a { mask: url(a.png) alpha no-repeat, url(b.png) luminance round, \
         url(c.png) content-box; }",
    );
    assert_eq!(short.layers.len(), 2, "three layers = top + two lower");
    // Top layer.
    assert_eq!(short.image, MaskImageValue::Url("a.png".into()));
    assert_eq!(short.mode, MaskModeValue::Alpha);
    assert_eq!(short.repeat, BackgroundRepeatValue::NoRepeat);
    // Second layer.
    assert_eq!(short.layers[0].image, MaskImageValue::Url("b.png".into()));
    assert_eq!(short.layers[0].mode, MaskModeValue::Luminance);
    assert_eq!(short.layers[0].repeat, BackgroundRepeatValue::Round);
    // Third layer — components it omits reset to their own initials
    // (CSS Cascade 4 §3.4.3), per layer.
    assert_eq!(short.layers[1].image, MaskImageValue::Url("c.png".into()));
    assert_eq!(short.layers[1].mode, MaskModeValue::MatchSource);
    assert_eq!(short.layers[1].repeat, BackgroundRepeatValue::Repeat);
    assert_eq!(short.layers[1].clip, MaskClipValue::ContentBox);
}

/// A single-layer shorthand must leave the layer list **empty** — that is
/// the byte-stable fast path the cascade's length-1 write depends on.
#[test]
fn issue234_m1_single_layer_mask_shorthand_has_no_lower_layers() {
    let short = mask_shorthand("a { mask: url(a.png); }");
    assert!(
        short.layers.is_empty(),
        "one layer rides the scalar fields alone; got {:?}",
        short.layers,
    );
}

/// **Defect 2** — an `<image>` function in the shorthand was rejected, and
/// the rejection dropped the *whole* declaration even though the
/// `mask-image` longhand accepted the very same token. A gradient now
/// lands typed, in the same `Gradient` shape `background-image` carries.
#[test]
fn issue234_m1_mask_shorthand_accepts_a_gradient_reference() {
    use crate::css::property::{BackgroundRepeatValue, MaskImageValue};
    let short = mask_shorthand("a { mask: linear-gradient(black, white) no-repeat; }");
    let MaskImageValue::Gradient(ref g) = short.image else {
        panic!("expected a typed Gradient, got {:?}", short.image);
    };
    assert!(
        matches!(g, crate::computed::style::Gradient::Linear { stops, .. } if stops.len() == 2),
        "the gradient must arrive parsed, not as source text: {g:?}",
    );
    assert_eq!(short.repeat, BackgroundRepeatValue::NoRepeat);
}

/// …and the shorthand and the longhand must agree on that value. The
/// asymmetry (longhand accepts, shorthand drops) was the defect.
#[test]
fn issue234_m1_mask_shorthand_image_agrees_with_the_mask_image_longhand() {
    for source in [
        "linear-gradient(black, white)",
        "radial-gradient(circle, black, white)",
        "url(m.png)",
        "none",
        // An `<image>` this engine has no typed model for still survives
        // as source text rather than dropping the declaration.
        "image-set(\"m.png\" 1x)",
    ] {
        let short = mask_shorthand(&format!("a {{ mask: {source}; }}"));
        let longhand = match sole_property(&format!("a {{ mask-image: {source}; }}")) {
            Some(Property::MaskImage(list)) => list,
            other => panic!("expected MaskImage for {source:?}, got {other:?}"),
        };
        assert_eq!(
            vec![short.image.clone()],
            longhand,
            "`mask: {source}` and `mask-image: {source}` must parse to one value",
        );
    }
}

/// **Defect 3** — `<repeat-style>` was truncated to the four legacy
/// single keywords. `round`, `space` and the two-value forms are in the
/// grammar and the `background` parser already handled them.
#[test]
fn issue234_m1_mask_shorthand_accepts_the_full_repeat_style_grammar() {
    use crate::css::property::{BackgroundRepeatKeyword as K, BackgroundRepeatValue as R};
    for (source, expected) in [
        ("repeat", R::Repeat),
        ("no-repeat", R::NoRepeat),
        ("repeat-x", R::RepeatX),
        ("repeat-y", R::RepeatY),
        ("round", R::Round),
        ("space", R::Space),
        ("repeat no-repeat", R::RepeatX),
        (
            "repeat space",
            R::Axes {
                x: K::Repeat,
                y: K::Space,
            },
        ),
        (
            "round space",
            R::Axes {
                x: K::Round,
                y: K::Space,
            },
        ),
    ] {
        let short = mask_shorthand(&format!("a {{ mask: url(m.png) {source}; }}"));
        assert_eq!(
            short.repeat, expected,
            "`mask: url(m.png) {source}` must parse its <repeat-style>",
        );
    }
}

/// **Defect 4, the silent one** — a 3-value `<position>` used to resolve
/// to `x = 100%, y = 10pt`: it read `right` and `10pt` as two independent
/// axis tokens instead of one edge-plus-inward-offset pair. The spec
/// (CSS Values 4 `<position>`, via CSS Backgrounds 3 §3.5) says `right
/// 10pt` is "10pt in from the **right** edge", with the unnamed axis
/// defaulting to `center`. Wrong answers are worse than no answer, which
/// is why this one gets its own test.
#[test]
fn issue234_m1_mask_shorthand_three_value_position() {
    use crate::css::property::BackgroundPositionAxis as Axis;
    let short = mask_shorthand("a { mask: url(m.png) right 10pt; }");
    assert!(
        matches!(
            short.position.horizontal,
            Axis::Edge { from_far_edge: true, offset } if offset.value == 10.0
        ),
        "`right 10pt` is an inward offset from the far edge, not x = 100%; got {:?}",
        short.position.horizontal,
    );
    assert!(
        matches!(short.position.vertical, Axis::Length(l) if l.value == 50.0),
        "the unnamed axis defaults to `center`; got {:?}",
        short.position.vertical,
    );
    // The near-edge spelling keeps `from_far_edge: false` — the same
    // 10pt, measured from the other side.
    let near = mask_shorthand("a { mask: url(m.png) left 10pt top; }");
    assert!(
        matches!(
            near.position.horizontal,
            Axis::Edge { from_far_edge: false, offset } if offset.value == 10.0
        ),
        "got {:?}",
        near.position.horizontal,
    );
    assert!(
        matches!(near.position.vertical, Axis::Length(l) if l.value == 0.0),
        "got {:?}",
        near.position.vertical,
    );
}

/// **Defect 4, the 4-value form** — `right 10pt bottom 20pt` dropped the
/// whole declaration before M1. Both axes carry an inward offset.
#[test]
fn issue234_m1_mask_shorthand_four_value_position() {
    use crate::css::property::BackgroundPositionAxis as Axis;
    let short = mask_shorthand("a { mask: url(m.png) right 10pt bottom 20pt; }");
    assert!(
        matches!(
            short.position.horizontal,
            Axis::Edge { from_far_edge: true, offset } if offset.value == 10.0
        ),
        "got {:?}",
        short.position.horizontal,
    );
    assert!(
        matches!(
            short.position.vertical,
            Axis::Edge { from_far_edge: true, offset } if offset.value == 20.0
        ),
        "got {:?}",
        short.position.vertical,
    );
}

/// The reuse proof. CSS Masking 1's geometry grammar *is* the background
/// grammar (`mask-position` ≡ `background-position`, `mask-size` ≡
/// `background-size`, `mask-repeat` ≡ `background-repeat`), and M1 routes
/// the `mask` shorthand through the very same component parsers the
/// `background` shorthand calls. This test is what stops the two drifting
/// apart again: for each geometry fragment, the two shorthands must report
/// the identical position / size / repeat.
#[test]
fn issue234_m1_mask_shorthand_geometry_agrees_with_background_shorthand() {
    for geometry in [
        "center",
        "center / contain no-repeat",
        "right 10pt",
        "right 10pt bottom 20pt",
        "left 10pt top",
        "10pt 20pt / 30pt 40pt",
        "right 10pt / cover round",
        "top",
        "50% 25% / auto repeat space",
        "space",
        "round",
        "repeat-x",
        "bottom 5pt right 15pt / contain",
    ] {
        let mask = mask_shorthand(&format!("a {{ mask: url(m.png) {geometry}; }}"));
        let background = match sole_property(&format!("a {{ background: url(m.png) {geometry}; }}"))
        {
            Some(Property::Background(short)) => short,
            other => panic!("expected Background for {geometry:?}, got {other:?}"),
        };
        assert_eq!(
            mask.position, background.position,
            "<position> must agree for {geometry:?}",
        );
        assert_eq!(
            mask.size, background.size,
            "<bg-size> must agree for {geometry:?}",
        );
        assert_eq!(
            mask.repeat, background.repeat,
            "<repeat-style> must agree for {geometry:?}",
        );
    }
}

/// The declaration the client actually writes.
#[test]
fn issue234_m1_mask_shorthand_parses_the_client_banner_declaration() {
    use crate::css::property::{BackgroundRepeatValue, BackgroundSizeValue, MaskImageValue};
    let short = mask_shorthand("a { mask: url(banner-mask.png) center / contain no-repeat; }");
    assert_eq!(short.image, MaskImageValue::Url("banner-mask.png".into()));
    assert_eq!(short.size, BackgroundSizeValue::Contain);
    assert_eq!(short.repeat, BackgroundRepeatValue::NoRepeat);
    assert!(short.layers.is_empty());
}

/// Fixing the shorthand must not make it *lax*. A token outside
/// `<mask-layer>`, or a third `<geometry-box>` where the grammar admits
/// two, still drops the whole declaration per CSS Syntax §3.
#[test]
fn issue234_m1_mask_shorthand_still_drops_an_invalid_layer() {
    for css in [
        "a { mask: url(m.png) bogus; }",
        "a { mask: url(m.png) border-box padding-box content-box; }",
        "a { mask: url(a.png), url(b.png) bogus; }",
        "a { mask: url(m.png) no-repeat repeat-x; }",
    ] {
        assert!(
            sole_property(css).is_none(),
            "{css} is not a valid <mask-layer> list and must be dropped",
        );
    }
}

/// The `mask-image` longhand types its gradient too — the same helper the
/// shorthand reaches for, so `Image(String)` is now reserved for
/// `<image>` productions the engine has no model for.
#[test]
fn issue234_m1_mask_image_longhand_types_a_gradient_per_layer() {
    use crate::css::property::MaskImageValue;
    let list = match sole_property(
        "a { mask-image: linear-gradient(black, white), url(m.png), image-set(\"m.png\" 1x); }",
    ) {
        Some(Property::MaskImage(list)) => list,
        other => panic!("expected MaskImage, got {other:?}"),
    };
    assert_eq!(list.len(), 3);
    assert!(
        matches!(list[0], MaskImageValue::Gradient(_)),
        "{:?}",
        list[0]
    );
    assert_eq!(list[1], MaskImageValue::Url("m.png".into()));
    assert!(matches!(list[2], MaskImageValue::Image(_)), "{:?}", list[2]);
}

// -----------------------------------------------------------------------------
// Issue 241 — CSS Filter Effects 1 §4 `filter` (parser surface)
// -----------------------------------------------------------------------------

#[test]
fn issue241_parse_filter_none_is_empty_list() {
    let sheet = parse_stylesheet("a { filter: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => assert!(v.functions.is_empty()),
        other => panic!("expected Filter(empty), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_blur() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: blur(5pt); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            assert_eq!(v.functions.len(), 1);
            assert!(matches!(v.functions[0], FilterFunction::Blur(p) if (p - 5.0).abs() < 1e-4));
        }
        other => panic!("expected Filter([Blur(5pt)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_brightness_number_and_percent() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: brightness(1.2); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            assert!(
                matches!(v.functions[0], FilterFunction::Brightness(n) if (n - 1.2).abs() < 1e-4)
            );
        }
        other => panic!("expected Filter([Brightness(1.2)]), got {other:?}"),
    }
    let sheet = parse_stylesheet("a { filter: brightness(50%); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            // `50%` lowers to `0.5` on the cascade-side scalar so the
            // consumer doesn't need to re-distinguish the source form.
            assert!(
                matches!(v.functions[0], FilterFunction::Brightness(n) if (n - 0.5).abs() < 1e-4)
            );
        }
        other => panic!("expected Filter([Brightness(0.5)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_contrast() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: contrast(2); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            assert!(
                matches!(v.functions[0], FilterFunction::Contrast(n) if (n - 2.0).abs() < 1e-4)
            );
        }
        other => panic!("expected Filter([Contrast(2.0)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_grayscale_sepia_invert_saturate_opacity() {
    use crate::css::property::FilterFunction;
    #[allow(clippy::type_complexity)]
    let cases: &[(&str, fn(f32) -> FilterFunction)] = &[
        ("grayscale(1)", FilterFunction::Grayscale),
        ("sepia(0.4)", FilterFunction::Sepia),
        ("invert(1)", FilterFunction::Invert),
        ("saturate(2)", FilterFunction::Saturate),
        ("opacity(0.5)", FilterFunction::Opacity),
    ];
    for (src, _ctor) in cases {
        let sheet = parse_stylesheet(&format!("a {{ filter: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::Filter(v) => assert_eq!(v.functions.len(), 1, "for `{src}`"),
            other => panic!("expected Filter for `{src}`, got {other:?}"),
        }
    }
}

#[test]
fn issue241_parse_filter_hue_rotate_radians_normalised() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: hue-rotate(180deg); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            // 180deg ≈ π radians.
            assert!(matches!(
                v.functions[0],
                FilterFunction::HueRotate(r) if (r - std::f32::consts::PI).abs() < 1e-3
            ));
        }
        other => panic!("expected Filter([HueRotate(π)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_drop_shadow_with_color() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: drop-shadow(2pt 3pt 1pt red); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => match &v.functions[0] {
            FilterFunction::DropShadow {
                offset_x,
                offset_y,
                blur,
                color,
            } => {
                assert!((*offset_x - 2.0).abs() < 1e-4);
                assert!((*offset_y - 3.0).abs() < 1e-4);
                assert!((*blur - 1.0).abs() < 1e-4);
                assert_eq!(
                    *color,
                    Color::Rgb(Rgb::new(255, 0, 0)),
                    "named `red` lowers to 24-bit sRGB"
                );
            }
            other => panic!("expected DropShadow, got {other:?}"),
        },
        other => panic!("expected Filter([DropShadow(...)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_drop_shadow_default_color_is_current_color() {
    use crate::css::property::FilterFunction;
    // Omitted colour resolves to `currentColor` (CSS Filter Effects 1
    // §4.1) — the cascade resolves it against the inherited `color` at
    // apply time, mirroring the `box-shadow` / `text-shadow` rules.
    let sheet = parse_stylesheet("a { filter: drop-shadow(2pt 3pt); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => match &v.functions[0] {
            FilterFunction::DropShadow { blur, color, .. } => {
                assert!((*blur - 0.0).abs() < 1e-4, "blur defaults to 0pt");
                assert_eq!(*color, Color::CurrentColor);
            }
            other => panic!("expected DropShadow, got {other:?}"),
        },
        other => panic!("expected Filter([DropShadow(...)]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_filter_url() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet(r##"a { filter: url("#blur"); }"##);
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            assert!(matches!(&v.functions[0], FilterFunction::Url(u) if u == "#blur"));
        }
        other => panic!("expected Filter([Url(#blur)]), got {other:?}"),
    }
}

/// Multiple filter functions in sequence are kept in source order — the
/// cascade carries the full list so a future emit pass can apply them in
/// the spec-mandated source order (CSS Filter Effects 1 §4.1).
#[test]
fn issue241_parse_filter_sequence_kept_in_source_order() {
    use crate::css::property::FilterFunction;
    let sheet = parse_stylesheet("a { filter: blur(5pt) brightness(1.2); }");
    match &sheet.rules[0].declarations[0].property {
        Property::Filter(v) => {
            assert_eq!(v.functions.len(), 2);
            assert!(matches!(v.functions[0], FilterFunction::Blur(p) if (p - 5.0).abs() < 1e-4));
            assert!(
                matches!(v.functions[1], FilterFunction::Brightness(n) if (n - 1.2).abs() < 1e-4)
            );
        }
        other => panic!("expected Filter([Blur, Brightness]), got {other:?}"),
    }
}

#[test]
fn issue241_parse_backdrop_filter_blur() {
    use crate::css::property::FilterFunction;
    // CSS Filter Effects 2 §6 — same grammar, different property name.
    let sheet = parse_stylesheet("a { backdrop-filter: blur(8pt); }");
    match &sheet.rules[0].declarations[0].property {
        Property::BackdropFilter(v) => {
            assert!(matches!(v.functions[0], FilterFunction::Blur(p) if (p - 8.0).abs() < 1e-4));
        }
        other => panic!("expected BackdropFilter([Blur(8pt)]), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 242 — CSS Grid 2 family (parser + cascade only)
// -----------------------------------------------------------------------------

#[test]
fn issue242_parse_grid_template_columns_none() {
    use crate::css::property::GridTemplateValue;
    let sheet = parse_stylesheet("a { grid-template-columns: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplateColumns(v) => assert_eq!(*v, GridTemplateValue::None_),
        other => panic!("expected GridTemplateColumns(None_), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_template_columns_repeat_skips_line_names() {
    use crate::css::property::{
        GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    };
    let sheet = parse_stylesheet("a { grid-template-columns: repeat(3, 1fr) [col-end]; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplateColumns(GridTemplateValue::Tracks(t)) => {
            // Named-line brackets are not carried.
            assert_eq!(
                *t,
                vec![GridTrackListComponent::Repeat {
                    count: 3,
                    tracks: vec![GridTrackSize::Breadth(GridTrackBreadth::Fr(1.0))],
                }]
            );
        }
        other => panic!("expected GridTemplateColumns(Tracks(_)), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_template_rows_tracks() {
    use crate::css::property::{GridTemplateValue, GridTrackBreadth, GridTrackListComponent};
    let sheet = parse_stylesheet("a { grid-template-rows: 100px auto 1fr; }");
    let single =
        |b| GridTrackListComponent::Single(crate::css::property::GridTrackSize::Breadth(b));
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplateRows(GridTemplateValue::Tracks(t)) => assert_eq!(
            *t,
            vec![
                single(GridTrackBreadth::Length(LengthValue::new(
                    100.0,
                    LengthUnit::Px
                ))),
                single(GridTrackBreadth::Auto),
                single(GridTrackBreadth::Fr(1.0)),
            ]
        ),
        other => panic!("expected GridTemplateRows(Tracks(_)), got {other:?}"),
    }
}

/// GH #103: every length unit parses into a track and keeps its unit
/// (compute resolves it), inside `minmax()`, `fit-content()` and
/// `repeat()` too. The bridge's old private parser only knew `pt` / `px`.
#[test]
fn gh103_parse_grid_tracks_keep_every_length_unit() {
    use crate::css::property::{
        GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    };
    let len = |v, u| GridTrackBreadth::Length(LengthValue::new(v, u));
    let sheet = parse_stylesheet(
        "a { grid-template-columns: 1in 2em 3rem 4mm 5cm 6pc minmax(1em, 1fr) \
         fit-content(50%) repeat(2, 7mm); }",
    );
    let Property::GridTemplateColumns(GridTemplateValue::Tracks(t)) =
        &sheet.rules[0].declarations[0].property
    else {
        panic!(
            "expected typed tracks, got {:?}",
            sheet.rules[0].declarations[0].property
        );
    };
    let single = |b| GridTrackListComponent::Single(GridTrackSize::Breadth(b));
    assert_eq!(
        *t,
        vec![
            single(len(1.0, LengthUnit::In)),
            single(len(2.0, LengthUnit::Em)),
            single(len(3.0, LengthUnit::Rem)),
            single(len(4.0, LengthUnit::Mm)),
            single(len(5.0, LengthUnit::Cm)),
            single(len(6.0, LengthUnit::Pc)),
            GridTrackListComponent::Single(GridTrackSize::MinMax(
                len(1.0, LengthUnit::Em),
                GridTrackBreadth::Fr(1.0)
            )),
            GridTrackListComponent::Single(GridTrackSize::FitContent(GridTrackBreadth::Percent(
                50.0
            ))),
            GridTrackListComponent::Repeat {
                count: 2,
                tracks: vec![GridTrackSize::Breadth(len(7.0, LengthUnit::Mm))],
            },
        ]
    );
}

#[test]
fn issue242_parse_grid_template_areas_tokens() {
    use crate::css::property::GridTemplateValue;
    let sheet = parse_stylesheet(r#"a { grid-template-areas: "head head" "main side"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplateAreas(GridTemplateValue::Tokens(s)) => {
            assert!(s.contains("head head"));
            assert!(s.contains("main side"));
        }
        other => panic!("expected GridTemplateAreas(Tokens(_)), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_auto_rows_columns() {
    use crate::css::property::GridTemplateValue;
    let sheet =
        parse_stylesheet("a { grid-auto-rows: minmax(100px, auto); grid-auto-columns: 1fr; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridAutoRows(GridTemplateValue::Tracks(t)) => {
            assert!(matches!(
                t.as_slice(),
                [crate::css::property::GridTrackListComponent::Single(
                    crate::css::property::GridTrackSize::MinMax(..)
                )]
            ));
        }
        other => panic!("expected GridAutoRows(Tracks(_)), got {other:?}"),
    }
    match &sheet.rules[0].declarations[1].property {
        Property::GridAutoColumns(GridTemplateValue::Tracks(t)) => assert_eq!(t.len(), 1),
        other => panic!("expected GridAutoColumns(Tracks(_)), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_auto_flow_keywords() {
    use crate::css::property::GridAutoFlowValue;
    let cases: &[(&str, GridAutoFlowValue)] = &[
        ("row", GridAutoFlowValue::Row),
        ("column", GridAutoFlowValue::Column),
        ("row dense", GridAutoFlowValue::RowDense),
        ("column dense", GridAutoFlowValue::ColumnDense),
        // CSS Grid 2 §7.6 — `[ row | column ] || dense`; order is free.
        ("dense row", GridAutoFlowValue::RowDense),
        ("dense column", GridAutoFlowValue::ColumnDense),
        // `dense` alone defaults the axis to `row`.
        ("dense", GridAutoFlowValue::RowDense),
    ];
    for (src, want) in cases {
        let sheet = parse_stylesheet(&format!("a {{ grid-auto-flow: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::GridAutoFlow(v) => assert_eq!(v, want, "for `{src}`"),
            other => panic!("expected GridAutoFlow for `{src}`, got {other:?}"),
        }
    }
}

#[test]
fn issue242_parse_grid_line_value_shapes() {
    use crate::css::property::GridLineValue;
    // `auto`.
    let sheet = parse_stylesheet("a { grid-row-start: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRowStart(GridLineValue::Auto) => {}
        other => panic!("expected GridRowStart(Auto), got {other:?}"),
    }
    // `<integer>`.
    let sheet = parse_stylesheet("a { grid-row-start: 3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRowStart(GridLineValue::Line(3)) => {}
        other => panic!("expected GridRowStart(Line(3)), got {other:?}"),
    }
    // Negative integer counts from the end of the explicit grid.
    let sheet = parse_stylesheet("a { grid-column-end: -1; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridColumnEnd(GridLineValue::Line(-1)) => {}
        other => panic!("expected GridColumnEnd(Line(-1)), got {other:?}"),
    }
    // `<custom-ident>` named line.
    let sheet = parse_stylesheet("a { grid-row-start: header; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRowStart(GridLineValue::Name(n)) if n == "header" => {}
        other => panic!("expected GridRowStart(Name(\"header\")), got {other:?}"),
    }
    // `span <integer>`.
    let sheet = parse_stylesheet("a { grid-column-end: span 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridColumnEnd(GridLineValue::Span(2)) => {}
        other => panic!("expected GridColumnEnd(Span(2)), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_row_shorthand_with_slash() {
    use crate::css::property::GridLineValue;
    let sheet = parse_stylesheet("a { grid-row: 2 / span 3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRow { start, end } => {
            assert_eq!(*start, GridLineValue::Line(2));
            assert_eq!(*end, GridLineValue::Span(3));
        }
        other => panic!("expected GridRow {{ start, end }}, got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_row_shorthand_single_value_mirrors_ident() {
    use crate::css::property::GridLineValue;
    // Per CSS Grid 2 §8.3 — a single `<custom-ident>` mirrors onto the
    // end longhand; a non-ident single value puts `auto` on the end.
    let sheet = parse_stylesheet("a { grid-row: header; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRow { start, end } => {
            assert_eq!(*start, GridLineValue::Name("header".to_string()));
            assert_eq!(*end, GridLineValue::Name("header".to_string()));
        }
        other => panic!("expected GridRow with mirrored ident, got {other:?}"),
    }
    let sheet = parse_stylesheet("a { grid-row: 5; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridRow { start, end } => {
            assert_eq!(*start, GridLineValue::Line(5));
            assert_eq!(*end, GridLineValue::Auto);
        }
        other => panic!("expected GridRow with auto end, got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_column_shorthand() {
    use crate::css::property::GridLineValue;
    let sheet = parse_stylesheet("a { grid-column: 1 / 4; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridColumn { start, end } => {
            assert_eq!(*start, GridLineValue::Line(1));
            assert_eq!(*end, GridLineValue::Line(4));
        }
        other => panic!("expected GridColumn, got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_area_one_value() {
    use crate::css::property::GridLineValue;
    // Single `<custom-ident>` propagates to every longhand.
    let sheet = parse_stylesheet("a { grid-area: header; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridArea {
            row_start,
            column_start,
            row_end,
            column_end,
        } => {
            assert_eq!(*row_start, GridLineValue::Name("header".to_string()));
            assert_eq!(*column_start, GridLineValue::Name("header".to_string()));
            assert_eq!(*row_end, GridLineValue::Name("header".to_string()));
            assert_eq!(*column_end, GridLineValue::Name("header".to_string()));
        }
        other => panic!("expected GridArea, got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_area_four_values() {
    use crate::css::property::GridLineValue;
    let sheet = parse_stylesheet("a { grid-area: 1 / 2 / 3 / 4; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridArea {
            row_start,
            column_start,
            row_end,
            column_end,
        } => {
            assert_eq!(*row_start, GridLineValue::Line(1));
            assert_eq!(*column_start, GridLineValue::Line(2));
            assert_eq!(*row_end, GridLineValue::Line(3));
            assert_eq!(*column_end, GridLineValue::Line(4));
        }
        other => panic!("expected GridArea, got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_area_two_and_three_value_mirroring() {
    use crate::css::property::GridLineValue;
    // Two-value form: the omitted end-lines mirror the start-lines
    // when the start is a name, otherwise default to `auto`.
    let sheet = parse_stylesheet("a { grid-area: 1 / 2; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridArea {
            row_start,
            column_start,
            row_end,
            column_end,
        } => {
            assert_eq!(*row_start, GridLineValue::Line(1));
            assert_eq!(*column_start, GridLineValue::Line(2));
            assert_eq!(*row_end, GridLineValue::Auto);
            assert_eq!(*column_end, GridLineValue::Auto);
        }
        other => panic!("expected GridArea two-value form, got {other:?}"),
    }
}

#[test]
fn issue242_parse_justify_items_and_justify_self() {
    use crate::css::property::JustifyItemsValue;
    let sheet = parse_stylesheet("a { justify-items: center; justify-self: end; }");
    match &sheet.rules[0].declarations[0].property {
        Property::JustifyItems(JustifyItemsValue::Center) => {}
        other => panic!("expected JustifyItems(Center), got {other:?}"),
    }
    match &sheet.rules[0].declarations[1].property {
        Property::JustifySelf(JustifyItemsValue::End) => {}
        other => panic!("expected JustifySelf(End), got {other:?}"),
    }
    // `auto` is legal on `justify-self`; on `justify-items` the parser
    // collapses it to the initial value `Start`.
    let sheet = parse_stylesheet("a { justify-items: auto; justify-self: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::JustifyItems(JustifyItemsValue::Start) => {}
        other => panic!("expected JustifyItems(Start) from `auto`, got {other:?}"),
    }
    match &sheet.rules[0].declarations[1].property {
        Property::JustifySelf(JustifyItemsValue::Auto) => {}
        other => panic!("expected JustifySelf(Auto), got {other:?}"),
    }
}

#[test]
fn issue242_parse_place_items_shorthand() {
    use crate::css::property::{AlignItemsValue, JustifyItemsValue};
    // Single value: applies to both halves.
    let sheet = parse_stylesheet("a { place-items: center; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PlaceItems { align, justify } => {
            assert_eq!(*align, AlignItemsValue::Center);
            assert_eq!(*justify, JustifyItemsValue::Center);
        }
        other => panic!("expected PlaceItems(center, center), got {other:?}"),
    }
    // Two values: align-items then justify-items.
    let sheet = parse_stylesheet("a { place-items: start end; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PlaceItems { align, justify } => {
            assert_eq!(*align, AlignItemsValue::FlexStart);
            assert_eq!(*justify, JustifyItemsValue::End);
        }
        other => panic!("expected PlaceItems(start, end), got {other:?}"),
    }
}

#[test]
fn issue242_parse_place_content_shorthand() {
    use crate::css::property::JustifyContentValue;
    let sheet = parse_stylesheet("a { place-content: space-between center; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PlaceContent { align, justify } => {
            assert_eq!(*align, JustifyContentValue::SpaceBetween);
            assert_eq!(*justify, JustifyContentValue::Center);
        }
        other => panic!("expected PlaceContent, got {other:?}"),
    }
}

#[test]
fn issue242_parse_place_self_shorthand() {
    use crate::css::property::{AlignItemsValue, JustifyItemsValue};
    let sheet = parse_stylesheet("a { place-self: stretch center; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PlaceSelf { align, justify } => {
            assert_eq!(*align, AlignItemsValue::Stretch);
            assert_eq!(*justify, JustifyItemsValue::Center);
        }
        other => panic!("expected PlaceSelf, got {other:?}"),
    }
    // Single value applies to both halves.
    let sheet = parse_stylesheet("a { place-self: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PlaceSelf { align, justify } => {
            assert_eq!(*align, AlignItemsValue::Auto);
            assert_eq!(*justify, JustifyItemsValue::Auto);
        }
        other => panic!("expected PlaceSelf(auto, auto), got {other:?}"),
    }
}

#[test]
fn issue242_parse_grid_shorthand_none() {
    use crate::css::property::{GridAutoFlowValue, GridTemplateValue};
    let sheet = parse_stylesheet("a { grid: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Grid {
            rows: GridTemplateValue::None_,
            columns: GridTemplateValue::None_,
            areas: GridTemplateValue::None_,
            auto_rows: GridTemplateValue::None_,
            auto_columns: GridTemplateValue::None_,
            auto_flow: GridAutoFlowValue::Row,
        } => {}
        other => panic!("grid: none: expected an all-initial Grid, got {other:?}"),
    }
    let sheet = parse_stylesheet("a { grid-template: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplate {
            rows: GridTemplateValue::None_,
            columns: GridTemplateValue::None_,
            areas: GridTemplateValue::None_,
        } => {}
        other => panic!("expected an all-none GridTemplate, got {other:?}"),
    }
}

/// `grid-template: <rows> / <columns>` expands into the typed track
/// lists the longhands parse to, one per axis.
#[test]
fn parse_grid_template_shorthand_splits_rows_and_columns() {
    use crate::css::property::{
        GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    };
    let single = |b| GridTrackListComponent::Single(GridTrackSize::Breadth(b));
    let sheet = parse_stylesheet("a { grid-template: 40pt / repeat(2, 1fr) 2em; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplate {
            rows,
            columns,
            areas,
        } => {
            assert_eq!(
                *rows,
                GridTemplateValue::Tracks(vec![single(GridTrackBreadth::Length(
                    LengthValue::new(40.0, LengthUnit::Pt)
                ))])
            );
            assert_eq!(
                *columns,
                GridTemplateValue::Tracks(vec![
                    GridTrackListComponent::Repeat {
                        count: 2,
                        tracks: vec![GridTrackSize::Breadth(GridTrackBreadth::Fr(1.0))],
                    },
                    single(GridTrackBreadth::Length(LengthValue::new(
                        2.0,
                        LengthUnit::Em
                    ))),
                ])
            );
            assert_eq!(*areas, GridTemplateValue::None_);
        }
        other => panic!("expected GridTemplate, got {other:?}"),
    }

    // `none` is a valid half.
    let sheet = parse_stylesheet("a { grid-template: none / 1fr; }");
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplate { rows, columns, .. } => {
            assert_eq!(*rows, GridTemplateValue::None_);
            assert_eq!(
                *columns,
                GridTemplateValue::Tracks(vec![single(GridTrackBreadth::Fr(1.0))])
            );
        }
        other => panic!("expected GridTemplate, got {other:?}"),
    }

    // Without exactly one `/` between two track lists the declaration
    // is invalid and dropped.
    for css in [
        "a { grid-template: 1fr 1fr; }",
        "a { grid-template: / 1fr; }",
        "a { grid-template: 1fr /; }",
        "a { grid-template: 1fr / 1fr / 1fr; }",
    ] {
        let sheet = parse_stylesheet(css);
        assert!(
            sheet.rules.is_empty() || sheet.rules[0].declarations.is_empty(),
            "{css}: must be dropped, got {:?}",
            sheet.rules.first().map(|r| &r.declarations)
        );
    }
}

/// The area-string form: each string is a row of
/// `grid-template-areas`, sized by the track after it (`auto` when
/// omitted); columns follow the `/`. Line names are skipped.
#[test]
fn parse_grid_template_shorthand_area_strings() {
    use crate::css::property::{
        GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    };
    let single = |b| GridTrackListComponent::Single(GridTrackSize::Breadth(b));
    let sheet =
        parse_stylesheet(r#"a { grid-template: [top] "h h" 30pt [mid] "m s" / [l] 1fr 2fr; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::GridTemplate {
            rows,
            columns,
            areas,
        } => {
            assert_eq!(
                *rows,
                GridTemplateValue::Tracks(vec![
                    single(GridTrackBreadth::Length(LengthValue::new(
                        30.0,
                        LengthUnit::Pt
                    ))),
                    single(GridTrackBreadth::Auto),
                ])
            );
            assert_eq!(
                *columns,
                GridTemplateValue::Tracks(vec![
                    single(GridTrackBreadth::Fr(1.0)),
                    single(GridTrackBreadth::Fr(2.0)),
                ])
            );
            assert_eq!(
                *areas,
                GridTemplateValue::Tokens(r#""h h" "m s""#.to_string())
            );
        }
        other => panic!("expected GridTemplate, got {other:?}"),
    }
}

/// The `grid` shorthand: the `grid-template` forms reset the implicit
/// grid, and the `auto-flow` forms set the flow axis and its implicit
/// track size while resetting the other template axis.
#[test]
fn parse_grid_shorthand_forms() {
    use crate::css::property::{
        GridAutoFlowValue, GridTemplateValue, GridTrackBreadth, GridTrackListComponent,
        GridTrackSize,
    };
    let tracks = |bs: &[GridTrackBreadth]| {
        GridTemplateValue::Tracks(
            bs.iter()
                .map(|b| GridTrackListComponent::Single(GridTrackSize::Breadth(b.clone())))
                .collect(),
        )
    };
    let pt = |v| GridTrackBreadth::Length(LengthValue::new(v, LengthUnit::Pt));
    let fr = GridTrackBreadth::Fr;
    let none = GridTemplateValue::None_;
    type Want = (
        GridTemplateValue,
        GridTemplateValue,
        GridTemplateValue,
        GridTemplateValue,
        GridAutoFlowValue,
    );
    // (value, rows, columns, auto_rows, auto_columns, auto_flow)
    let cases: Vec<(&str, Want)> = vec![
        (
            "40pt / 1fr 1fr",
            (
                tracks(&[pt(40.0)]),
                tracks(&[fr(1.0), fr(1.0)]),
                none.clone(),
                none.clone(),
                GridAutoFlowValue::Row,
            ),
        ),
        (
            "auto-flow 20pt / 1fr 2fr",
            (
                none.clone(),
                tracks(&[fr(1.0), fr(2.0)]),
                tracks(&[pt(20.0)]),
                none.clone(),
                GridAutoFlowValue::Row,
            ),
        ),
        (
            "dense auto-flow / 1fr",
            (
                none.clone(),
                tracks(&[fr(1.0)]),
                none.clone(),
                none.clone(),
                GridAutoFlowValue::RowDense,
            ),
        ),
        (
            "30pt 40pt / auto-flow dense 50pt",
            (
                tracks(&[pt(30.0), pt(40.0)]),
                none.clone(),
                none.clone(),
                tracks(&[pt(50.0)]),
                GridAutoFlowValue::ColumnDense,
            ),
        ),
        (
            "none / auto-flow",
            (
                none.clone(),
                none.clone(),
                none.clone(),
                none.clone(),
                GridAutoFlowValue::Column,
            ),
        ),
    ];
    for (value, (want_rows, want_columns, want_auto_rows, want_auto_columns, want_flow)) in cases {
        let css = format!("a {{ grid: {value}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::Grid {
                rows,
                columns,
                areas,
                auto_rows,
                auto_columns,
                auto_flow,
            } => {
                assert_eq!(*rows, want_rows, "grid: {value}: rows");
                assert_eq!(*columns, want_columns, "grid: {value}: columns");
                assert_eq!(*areas, GridTemplateValue::None_, "grid: {value}: areas");
                assert_eq!(*auto_rows, want_auto_rows, "grid: {value}: auto rows");
                assert_eq!(
                    *auto_columns, want_auto_columns,
                    "grid: {value}: auto columns"
                );
                assert_eq!(*auto_flow, want_flow, "grid: {value}: auto flow");
            }
            other => panic!("grid: {value}: expected Grid, got {other:?}"),
        }
    }

    // An `auto-flow` form needs its `/`, and takes only one.
    for value in [
        "auto-flow 1fr",
        "1fr / auto-flow / 1fr",
        "auto-flow / 1fr / 1fr",
    ] {
        let css = format!("a {{ grid: {value}; }}");
        let sheet = parse_stylesheet(&css);
        assert!(
            sheet.rules.is_empty() || sheet.rules[0].declarations.is_empty(),
            "grid: {value}: must be dropped, got {:?}",
            sheet.rules.first().map(|r| &r.declarations)
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 237: `contain-intrinsic-*` (parser + cascade only)
// -----------------------------------------------------------------------------

/// `contain-intrinsic-size` accepts `none`, `<length>` (single-value
/// shorthand applied to both axes), `auto <length>`, and the two-value
/// form that splits across width / height. Absolute-print units
/// (`px/pt/mm/cm/in/pc`) resolve to points at parse time.
#[test]
fn issue237_parse_contain_intrinsic_size_shorthand() {
    use crate::css::property::ContainIntrinsicAxis;
    let sheet = parse_stylesheet("div { contain-intrinsic-size: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicSize(s) => {
            assert_eq!(s.width, ContainIntrinsicAxis::None_);
            assert_eq!(s.height, ContainIntrinsicAxis::None_);
        }
        other => panic!("expected ContainIntrinsicSize, got {other:?}"),
    }
    // Single-value lengths apply to both axes.
    let sheet = parse_stylesheet("div { contain-intrinsic-size: 100pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicSize(s) => {
            assert_eq!(s.width, ContainIntrinsicAxis::Length(100.0));
            assert_eq!(s.height, ContainIntrinsicAxis::Length(100.0));
        }
        other => panic!("expected single-value shorthand, got {other:?}"),
    }
    // Two-value form splits into width then height.
    let sheet = parse_stylesheet("div { contain-intrinsic-size: 100pt 200pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicSize(s) => {
            assert_eq!(s.width, ContainIntrinsicAxis::Length(100.0));
            assert_eq!(s.height, ContainIntrinsicAxis::Length(200.0));
        }
        other => panic!("expected two-value shorthand, got {other:?}"),
    }
    // `auto <length>` form.
    let sheet = parse_stylesheet("div { contain-intrinsic-size: auto 50pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicSize(s) => {
            assert_eq!(s.width, ContainIntrinsicAxis::AutoLength(50.0));
            assert_eq!(s.height, ContainIntrinsicAxis::AutoLength(50.0));
        }
        other => panic!("expected AutoLength shorthand, got {other:?}"),
    }
}

/// The single-axis `contain-intrinsic-{width,height,inline-size,
/// block-size}` longhands all carry a [`ContainIntrinsicAxis`]
/// payload; the inline / block aliases route through the same
/// horizontal-tb LTR mapping the Issue 217 sizing aliases use (cascade
/// side splits below).
#[test]
fn issue237_parse_contain_intrinsic_axis_longhands() {
    use crate::css::property::ContainIntrinsicAxis;
    let sheet = parse_stylesheet("div { contain-intrinsic-width: 80pt; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicWidth(ContainIntrinsicAxis::Length(v)) => {
            assert!((*v - 80.0).abs() < 0.001);
        }
        other => panic!("expected Length(80), got {other:?}"),
    }
    let sheet = parse_stylesheet("div { contain-intrinsic-height: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicHeight(ContainIntrinsicAxis::None_) => {}
        other => panic!("expected None_, got {other:?}"),
    }
    let sheet = parse_stylesheet("div { contain-intrinsic-inline-size: 1in; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicInlineSize(ContainIntrinsicAxis::Length(v)) => {
            // 1in = 72pt.
            assert!((*v - 72.0).abs() < 0.001);
        }
        other => panic!("expected Length(72), got {other:?}"),
    }
    let sheet = parse_stylesheet("div { contain-intrinsic-block-size: auto 25.4mm; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ContainIntrinsicBlockSize(ContainIntrinsicAxis::AutoLength(v)) => {
            // 25.4mm = 72pt.
            assert!((*v - 72.0).abs() < 0.001);
        }
        other => panic!("expected AutoLength(72), got {other:?}"),
    }
}

/// `Property::name()` lowers every new variant to its canonical CSS
/// property name. Pins the public-facing identifier the cascade +
/// DOM-inspection paths read.
#[test]
fn issue237_property_names() {
    use crate::css::property::{ContainIntrinsicAxis, ContainIntrinsicSizeValue};
    assert_eq!(
        Property::ContainIntrinsicSize(ContainIntrinsicSizeValue::default()).name(),
        "contain-intrinsic-size",
    );
    assert_eq!(
        Property::ContainIntrinsicWidth(ContainIntrinsicAxis::None_).name(),
        "contain-intrinsic-width",
    );
    assert_eq!(
        Property::ContainIntrinsicHeight(ContainIntrinsicAxis::None_).name(),
        "contain-intrinsic-height",
    );
    assert_eq!(
        Property::ContainIntrinsicInlineSize(ContainIntrinsicAxis::None_).name(),
        "contain-intrinsic-inline-size",
    );
    assert_eq!(
        Property::ContainIntrinsicBlockSize(ContainIntrinsicAxis::None_).name(),
        "contain-intrinsic-block-size",
    );
}

// -----------------------------------------------------------------------------
// Screen-only properties: recognised, drained, ignored
// -----------------------------------------------------------------------------

/// Every name listed in [`is_print_ignored_property`] must parse: the
/// declaration lands as [`Property::Unknown`] (no typed variant, no
/// emit) but the parser drains every token so the next `;` cleanly
/// closes the declaration. Crucially this is the same `Unknown`
/// variant the diagnostic skip list keys off of, so a screen+print
/// stylesheet doesn't trigger `E0003`.
#[test]
fn issue238_p4_animation_transition_scroll_properties_recognised() {
    // (property, value) covering the full P4 surface — animations,
    // transitions, view transitions, scroll snap, scroll margin /
    // padding (incl. logical aliases), overscroll-behavior.
    let cases: &[(&str, &str)] = &[
        // CSS Animations 1 + 2 longhands + shorthand.
        ("animation", "spin 1s linear infinite"),
        ("animation-name", "spin"),
        ("animation-duration", "1s"),
        (
            "animation-timing-function",
            "cubic-bezier(0.1, 0.7, 1, 0.1)",
        ),
        ("animation-delay", "200ms"),
        ("animation-iteration-count", "infinite"),
        ("animation-direction", "alternate-reverse"),
        ("animation-fill-mode", "forwards"),
        ("animation-play-state", "paused"),
        ("animation-composition", "replace"),
        ("animation-timeline", "auto"),
        ("animation-range", "entry 0% exit 100%"),
        ("animation-range-start", "cover 25%"),
        ("animation-range-end", "exit 100%"),
        // CSS Transitions 1 + 2.
        ("transition", "all 0.3s ease-in-out"),
        ("transition-property", "opacity, transform"),
        ("transition-duration", "300ms, 150ms"),
        ("transition-timing-function", "ease, linear"),
        ("transition-delay", "0s, 50ms"),
        ("transition-behavior", "allow-discrete"),
        // CSS View Transitions 1 + 2.
        ("view-transition-name", "hero"),
        ("view-transition-class", "fade slide"),
        ("view-transition-group", "match-element"),
        // CSS Scroll Snap 1.
        ("scroll-snap-type", "x mandatory"),
        ("scroll-snap-align", "center"),
        ("scroll-snap-stop", "always"),
        ("scroll-snap-coordinate", "50% 50%"),
        // CSS Scroll Snap 1 — `scroll-margin` family.
        ("scroll-margin", "1em 2em"),
        ("scroll-margin-block", "1em"),
        ("scroll-margin-block-start", "1em"),
        ("scroll-margin-block-end", "1em"),
        ("scroll-margin-inline", "1em"),
        ("scroll-margin-inline-start", "1em"),
        ("scroll-margin-inline-end", "1em"),
        ("scroll-margin-top", "1em"),
        ("scroll-margin-right", "1em"),
        ("scroll-margin-bottom", "1em"),
        ("scroll-margin-left", "1em"),
        // CSS Scroll Snap 1 — `scroll-padding` family.
        ("scroll-padding", "1em 2em"),
        ("scroll-padding-block", "1em"),
        ("scroll-padding-block-start", "1em"),
        ("scroll-padding-block-end", "1em"),
        ("scroll-padding-inline", "1em"),
        ("scroll-padding-inline-start", "1em"),
        ("scroll-padding-inline-end", "1em"),
        ("scroll-padding-top", "1em"),
        ("scroll-padding-right", "1em"),
        ("scroll-padding-bottom", "1em"),
        ("scroll-padding-left", "1em"),
        // CSS Overscroll Behavior 1.
        ("overscroll-behavior", "contain"),
        ("overscroll-behavior-x", "none"),
        ("overscroll-behavior-y", "auto"),
        ("overscroll-behavior-block", "contain"),
        ("overscroll-behavior-inline", "auto"),
        // CSS UI 4, CSS Pointer Events 2, CSS Color 5, CSSOM View 1.
        ("cursor", r#"url("c.cur"), pointer"#),
        ("pointer-events", "none"),
        ("user-select", "none"),
        ("touch-action", "pan-x pinch-zoom"),
        ("caret-color", "rgb(255 0 0)"),
        ("accent-color", "#663399"),
        ("appearance", "none"),
        ("resize", "vertical"),
        ("scroll-behavior", "smooth"),
        // CSS Color Adjustment 1, CSS Scroll Anchoring 1.
        ("color-scheme", "light dark"),
        ("forced-color-adjust", "none"),
        ("overflow-anchor", "none"),
        // CSS Containment 2 + 3, CSS Will-Change 1.
        ("contain", "layout paint"),
        ("content-visibility", "auto"),
        ("container", "card / inline-size"),
        ("container-type", "inline-size"),
        ("container-name", "card sidebar"),
        ("will-change", "transform, opacity"),
    ];

    for (prop, val) in cases {
        let css = format!("div {{ {prop}: {val}; color: red; }}");
        let sheet = parse_stylesheet(&css);
        assert_eq!(sheet.rules.len(), 1, "rule dropped for {prop}: {val}");
        let decls = &sheet.rules[0].declarations;
        // Two declarations: the P4 stub, then `color: red`. The second
        // one must survive — otherwise the parser ate too many tokens.
        assert_eq!(decls.len(), 2, "decl count for {prop}: {val} — {decls:?}");
        match &decls[0].property {
            Property::Unknown { name, raw } => {
                assert_eq!(name.as_str(), *prop, "name mismatch for {prop}");
                assert!(
                    raw.is_empty(),
                    "raw value must be dropped for P4 stub {prop} (got {raw:?})",
                );
            }
            other => panic!("expected Property::Unknown for {prop}: {val}, got {other:?}"),
        }
        // The trailing `color: red` parses normally — confirms the
        // drain loop didn't overshoot the declaration boundary.
        match &decls[1].property {
            Property::Color(_) => {}
            other => panic!("trailing color decl was eaten for {prop}: got {other:?}"),
        }
    }
}

/// The `is_print_ignored_property` helper is the single source of truth
/// the parser arm + diagnostic skip share. Pin its acceptance set so a
/// future edit can't silently drop a name from either consumer.
#[test]
fn print_ignored_property_helper_acceptance() {
    use crate::css::parse::is_print_ignored_property;
    // A representative slice — the full surface is exercised by
    // `issue238_p4_animation_transition_scroll_properties_recognised`.
    for name in [
        "animation",
        "transition",
        "view-transition-name",
        "scroll-snap-type",
        "scroll-margin-inline-start",
        "scroll-padding-bottom",
        "overscroll-behavior-y",
        "cursor",
        "scroll-behavior",
        "will-change",
        "contain",
    ] {
        assert!(is_print_ignored_property(name), "{name} should be ignored");
    }
    // Non-matches: real recognised properties (including the
    // `contain-intrinsic-*` family, which keeps a typed value) and an
    // arbitrary unknown.
    for name in [
        "color",
        "margin",
        "contain-intrinsic-size",
        "visibility",
        "nonsense",
    ] {
        assert!(
            !is_print_ignored_property(name),
            "{name} must not be ignored"
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 230 — `box-decoration-break` (CSS Fragmentation 3 §6.2)
// -----------------------------------------------------------------------------

/// `box-decoration-break: slice` lowers to the typed initial value;
/// `clone` lowers to `Clone_`. Unknown idents collapse to the spec
/// initial value `Slice`.
#[test]
fn issue230_parse_box_decoration_break_keywords() {
    use crate::css::property::BoxDecorationBreakValue;
    for (src, expected) in [
        ("slice", BoxDecorationBreakValue::Slice),
        ("clone", BoxDecorationBreakValue::Clone_),
    ] {
        let sheet = parse_stylesheet(&format!("div {{ box-decoration-break: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::BoxDecorationBreak(got) => assert_eq!(
                *got, expected,
                "box-decoration-break: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::BoxDecorationBreak({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("box-decoration-break");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("div { box-decoration-break: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

/// `Property::name()` lowers `BoxDecorationBreak` to the canonical
/// CSS property name. Pins the public-facing identifier the cascade
/// + DOM-inspection paths read.
#[test]
fn issue230_box_decoration_break_property_name() {
    use crate::css::property::BoxDecorationBreakValue;
    let p = Property::BoxDecorationBreak(BoxDecorationBreakValue::Clone_);
    assert_eq!(p.name(), "box-decoration-break");
}

/// `-gs-inline-decoration-layer: line | block` lowers onto the typed
/// enum; an unknown keyword drops the declaration.
#[test]
fn parse_inline_decoration_layer_keywords() {
    use crate::css::property::InlineDecorationLayerValue;
    for (src, expected) in [
        ("line", InlineDecorationLayerValue::Line),
        ("block", InlineDecorationLayerValue::Block),
        ("BLOCK", InlineDecorationLayerValue::Block),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ -gs-inline-decoration-layer: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::InlineDecorationLayer(got) => assert_eq!(*got, expected, "{src}"),
            other => panic!("expected Property::InlineDecorationLayer, got {other:?}"),
        }
    }
    assert_css_wide_keywords("-gs-inline-decoration-layer");
    let sheet = parse_stylesheet("p { -gs-inline-decoration-layer: under; }");
    assert!(sheet.rules[0].declarations.is_empty());
    assert_eq!(
        Property::InlineDecorationLayer(InlineDecorationLayerValue::Block).name(),
        "-gs-inline-decoration-layer"
    );
}

// -----------------------------------------------------------------------------
// Issue 243 — `text-wrap` + `text-orientation` + `quotes`
// -----------------------------------------------------------------------------

/// `text-wrap: <keyword>` lowers each of the five spec keywords onto
/// the typed enum. Unknown idents collapse to the spec initial value
/// `Wrap` so the cascade always carries a
/// canonical value.
#[test]
fn issue243_parse_text_wrap_keywords() {
    use crate::css::property::TextWrapValue;
    for (src, expected) in [
        ("wrap", TextWrapValue::Wrap),
        ("nowrap", TextWrapValue::NoWrap),
        ("balance", TextWrapValue::Balance),
        ("pretty", TextWrapValue::Pretty),
        ("stable", TextWrapValue::Stable),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-wrap: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextWrap(got) => assert_eq!(
                *got, expected,
                "text-wrap: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::TextWrap, got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-wrap");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-wrap: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::TextWrap(TextWrapValue::Balance);
    assert_eq!(p.name(), "text-wrap");
}

/// `text-orientation: <keyword>` lowers each of the four spec
/// keywords onto the typed enum. Unknown idents collapse to the spec
/// initial value `Mixed`.
#[test]
fn issue243_parse_text_orientation_keywords() {
    use crate::css::property::TextOrientationValue;
    for (src, expected) in [
        ("mixed", TextOrientationValue::Mixed),
        ("upright", TextOrientationValue::Upright),
        ("sideways", TextOrientationValue::Sideways),
        ("sideways-right", TextOrientationValue::SidewaysRight),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-orientation: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextOrientation(got) => assert_eq!(
                *got, expected,
                "text-orientation: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::TextOrientation, got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-orientation");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-orientation: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::TextOrientation(TextOrientationValue::Upright);
    assert_eq!(p.name(), "text-orientation");
}

/// `quotes` parser surface — the two singleton keywords (`none`,
/// `auto`), a non-empty `[<string> <string>]+` pair list, and the odd-string-count error
/// path (collapse to `Auto` so the cascade always carries a
/// canonical value).
#[test]
fn issue243_parse_quotes_value() {
    use crate::css::property::QuotesValue;

    let sheet = parse_stylesheet("q { quotes: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Quotes(QuotesValue::None_) => {}
        other => panic!("quotes: none should parse to None_, got {other:?}"),
    }

    let sheet = parse_stylesheet("q { quotes: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Quotes(QuotesValue::Auto) => {}
        other => panic!("quotes: auto should parse to Auto, got {other:?}"),
    }

    let sheet = parse_stylesheet(r#"q { quotes: "\201C" "\201D" "\2018" "\2019"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::Quotes(QuotesValue::Pairs(pairs)) => {
            assert_eq!(pairs.len(), 2, "expected two pairs, got {pairs:?}");
            assert_eq!(pairs[0], ("\u{201C}".to_string(), "\u{201D}".to_string()));
            assert_eq!(pairs[1], ("\u{2018}".to_string(), "\u{2019}".to_string()));
        }
        other => panic!("expected Pairs(2), got {other:?}"),
    }

    assert_css_wide_keywords("quotes");

    let sheet = parse_stylesheet(r#"q { quotes: "<<" ">>" "lone"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::Quotes(QuotesValue::Auto) => {}
        other => panic!("odd-count string list should collapse to Auto, got {other:?}"),
    }

    let p = Property::Quotes(QuotesValue::None_);
    assert_eq!(p.name(), "quotes");
}

/// `QuotesValue::pair_at` saturates at the last declared pair per
/// CSS GC 3 §3 — depths deeper than the list keep reusing the
/// innermost declared pair. `Auto` / `None_` both return `None` so
/// callers fall back to the UA defaults / empty substitution.
#[test]
fn issue243_quotes_pair_at_depth_saturation() {
    use crate::css::property::QuotesValue;
    let pairs = QuotesValue::Pairs(vec![
        ("<<".to_string(), ">>".to_string()),
        ("(".to_string(), ")".to_string()),
    ]);
    assert_eq!(pairs.pair_at(0), Some(("<<", ">>")));
    assert_eq!(pairs.pair_at(1), Some(("(", ")")));
    assert_eq!(
        pairs.pair_at(2),
        Some(("(", ")")),
        "depth beyond list length reuses innermost declared pair",
    );
    assert!(QuotesValue::Auto.pair_at(0).is_none());
    assert!(QuotesValue::None_.pair_at(0).is_none());
}

// -----------------------------------------------------------------------------
// Issue 244 — `print-color-adjust` + `font-variation-settings` + `page`
// -----------------------------------------------------------------------------

/// `print-color-adjust: <keyword>` lowers each of the two spec
/// keywords onto the typed enum. Unknown idents collapse to the spec
/// initial value `Economy`.
#[test]
fn issue244_parse_print_color_adjust_keywords() {
    use crate::css::property::PrintColorAdjustValue;
    for (src, expected) in [
        ("economy", PrintColorAdjustValue::Economy),
        ("exact", PrintColorAdjustValue::Exact),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ print-color-adjust: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::PrintColorAdjust(got) => assert_eq!(
                *got, expected,
                "print-color-adjust: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => {
                panic!("expected Property::PrintColorAdjust, got {other:?}")
            }
        }
    }
    assert_css_wide_keywords("print-color-adjust");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { print-color-adjust: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::PrintColorAdjust(PrintColorAdjustValue::Exact);
    assert_eq!(p.name(), "print-color-adjust");
}

/// `font-variation-settings` parser surface — the `normal` keyword
/// collapses to an empty list (spec initial value); a non-empty `<string> <number>#` list maps each pair onto
/// a `FontVariationAxis`. Duplicate tags within one declaration
/// dedup, keeping the last declared value per CSS Fonts 4 §6.5.
#[test]
fn issue244_parse_font_variation_settings_value() {
    use crate::css::property::FontVariationAxis;

    let sheet = parse_stylesheet("p { font-variation-settings: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariationSettings(list) => assert!(
            list.is_empty(),
            "normal should parse to empty list, got {list:?}"
        ),
        other => panic!("expected FontVariationSettings, got {other:?}"),
    }

    assert_css_wide_keywords("font-variation-settings");

    let sheet = parse_stylesheet(r#"p { font-variation-settings: "wght" 400, "wdth" 75; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariationSettings(list) => {
            assert_eq!(list.len(), 2, "expected two axes, got {list:?}");
            assert_eq!(
                list[0],
                FontVariationAxis {
                    tag: "wght".to_string(),
                    value: 400.0,
                },
            );
            assert_eq!(
                list[1],
                FontVariationAxis {
                    tag: "wdth".to_string(),
                    value: 75.0,
                },
            );
        }
        other => panic!("expected FontVariationSettings, got {other:?}"),
    }

    let sheet = parse_stylesheet(r#"p { font-variation-settings: "wght" 100, "wght" 700; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariationSettings(list) => {
            assert_eq!(list.len(), 1, "duplicate tags should dedup, got {list:?}");
            assert_eq!(
                list[0],
                FontVariationAxis {
                    tag: "wght".to_string(),
                    value: 700.0,
                },
                "last declared value should win",
            );
        }
        other => panic!("expected FontVariationSettings, got {other:?}"),
    }

    let p = Property::FontVariationSettings(Vec::new());
    assert_eq!(p.name(), "font-variation-settings");
}

/// `page: auto | <custom-ident>` parser surface. The literal keyword
/// `auto` collapses to `Auto`; any other
/// ident lowers to `Named(ident)`. Reserved idents (CSS Values 4
/// §3.3) collapse to `Auto`.
#[test]
fn issue244_parse_page_value() {
    use crate::css::property::PageValue;

    let sheet = parse_stylesheet("div { page: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Page(PageValue::Auto) => {}
        other => panic!("page: auto should parse to Auto, got {other:?}"),
    }

    let sheet = parse_stylesheet("div { page: chapter; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Page(PageValue::Named(name)) => {
            assert_eq!(name, "chapter");
        }
        other => panic!("page: chapter should parse to Named, got {other:?}"),
    }

    for src in ["revert", "revert-layer"] {
        let sheet = parse_stylesheet(&format!("div {{ page: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::Page(PageValue::Auto) => {}
            other => panic!("page: {src} should collapse to Auto, got {other:?}"),
        }
    }
    assert_css_wide_keywords("page");

    let p = Property::Page(PageValue::Auto);
    assert_eq!(p.name(), "page");
}

// -----------------------------------------------------------------------------
// Issue 245 — shape-margin + shape-image-threshold + font extras +
//             text-spacing / text-spacing-trim + line-break +
//             text-combine-upright
// -----------------------------------------------------------------------------

/// `shape-margin: <length-percentage>` (CSS Shapes 2 §3.1) lowers the
/// declared length onto the `CssValue::Length` carrier.
#[test]
fn issue245_parse_shape_margin_length_percentage() {
    use crate::css::value::{CssValue, LengthUnit};
    let sheet = parse_stylesheet("p { shape-margin: 12px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ShapeMargin(CssValue::Length(len)) => {
            assert_eq!(len.value, 12.0);
            assert_eq!(len.unit, LengthUnit::Px);
        }
        other => panic!("expected ShapeMargin(Length), got {other:?}"),
    }
    let sheet = parse_stylesheet("p { shape-margin: 25%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ShapeMargin(CssValue::Length(len)) => {
            assert_eq!(len.value, 25.0);
            assert_eq!(len.unit, LengthUnit::Percent);
        }
        other => panic!("expected ShapeMargin(Percent), got {other:?}"),
    }
    assert_css_wide_keywords("shape-margin");
    let p = Property::ShapeMargin(CssValue::Length(crate::css::value::LengthValue::new(
        0.0,
        LengthUnit::Px,
    )));
    assert_eq!(p.name(), "shape-margin");
}

/// `shape-image-threshold: <number>` (CSS Shapes 2 §3.2) clamps
/// out-of-range numbers into `[0.0, 1.0]`.
#[test]
fn issue245_parse_shape_image_threshold() {
    use crate::css::property::ShapeImageThresholdValue;
    let sheet = parse_stylesheet("p { shape-image-threshold: 0.5; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ShapeImageThreshold(ShapeImageThresholdValue(v)) => {
            assert!((v - 0.5).abs() < 1e-6, "expected 0.5, got {v}");
        }
        other => panic!("expected ShapeImageThreshold, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { shape-image-threshold: 1.7; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ShapeImageThreshold(ShapeImageThresholdValue(v)) => {
            assert!((v - 1.0).abs() < 1e-6, "1.7 should clamp to 1.0, got {v}");
        }
        other => panic!("expected ShapeImageThreshold, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { shape-image-threshold: -0.3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::ShapeImageThreshold(ShapeImageThresholdValue(v)) => {
            assert!((v - 0.0).abs() < 1e-6, "-0.3 should clamp to 0.0, got {v}");
        }
        other => panic!("expected ShapeImageThreshold, got {other:?}"),
    }
    assert_css_wide_keywords("shape-image-threshold");
    let p = Property::ShapeImageThreshold(ShapeImageThresholdValue(0.0));
    assert_eq!(p.name(), "shape-image-threshold");
}

/// `font-language-override: normal | <string>` (CSS Fonts 4 §6.6).
/// The literal `normal` lowers to `Normal`;
/// a `<string>` lowers to `Tag(<declared>)`.
#[test]
fn issue245_parse_font_language_override() {
    use crate::css::property::FontLanguageOverrideValue;
    let sheet = parse_stylesheet("p { font-language-override: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontLanguageOverride(FontLanguageOverrideValue::Normal) => {}
        other => panic!("expected Normal, got {other:?}"),
    }
    let sheet = parse_stylesheet(r#"p { font-language-override: "DEU"; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::FontLanguageOverride(FontLanguageOverrideValue::Tag(t)) => {
            assert_eq!(t, "DEU");
        }
        other => panic!("expected Tag, got {other:?}"),
    }
    assert_css_wide_keywords("font-language-override");
    let p = Property::FontLanguageOverride(FontLanguageOverrideValue::Normal);
    assert_eq!(p.name(), "font-language-override");
}

/// `font-optical-sizing: auto | none` (CSS Fonts 4 §6.7). Unknown
/// idents collapse to `Auto`.
#[test]
fn issue245_parse_font_optical_sizing() {
    use crate::css::property::FontOpticalSizingValue;
    for (src, expected) in [
        ("auto", FontOpticalSizingValue::Auto),
        ("none", FontOpticalSizingValue::None_),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ font-optical-sizing: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontOpticalSizing(got) => {
                assert_eq!(*got, expected, "{src} -> {got:?}, expected {expected:?}");
            }
            other => panic!("expected FontOpticalSizing, got {other:?}"),
        }
    }
    assert_css_wide_keywords("font-optical-sizing");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { font-optical-sizing: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::FontOpticalSizing(FontOpticalSizingValue::Auto);
    assert_eq!(p.name(), "font-optical-sizing");
}

/// `font-palette: normal | light | dark | <palette-identifier>` (CSS
/// Fonts 4 §11.4). The palette identifier is a `<dashed-ident>` and
/// lowers to `Named(<declared>)`. Unknown idents collapse to
/// `Normal`.
#[test]
fn issue245_parse_font_palette() {
    use crate::css::property::FontPaletteValue;
    let sheet = parse_stylesheet("p { font-palette: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontPalette(FontPaletteValue::Normal) => {}
        other => panic!("expected Normal, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-palette: light; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontPalette(FontPaletteValue::Light) => {}
        other => panic!("expected Light, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-palette: dark; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontPalette(FontPaletteValue::Dark) => {}
        other => panic!("expected Dark, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-palette: --my-palette; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontPalette(FontPaletteValue::Named(n)) => {
            assert_eq!(n, "--my-palette");
        }
        other => panic!("expected Named, got {other:?}"),
    }
    assert_css_wide_keywords("font-palette");
    // Issue 386 — an unrecognised keyword that is not a `<dashed-ident>`
    // drops the declaration.
    let sheet = parse_stylesheet("p { font-palette: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::FontPalette(FontPaletteValue::Normal);
    assert_eq!(p.name(), "font-palette");
}

/// `font-variant-emoji: auto | text | emoji | unicode` (CSS Fonts 4
/// §6.4). Unknown idents collapse to `Auto`.
#[test]
fn issue245_parse_font_variant_emoji() {
    use crate::css::property::FontVariantEmojiValue;
    for (src, expected) in [
        ("auto", FontVariantEmojiValue::Auto),
        ("text", FontVariantEmojiValue::Text),
        ("emoji", FontVariantEmojiValue::Emoji),
        ("unicode", FontVariantEmojiValue::Unicode),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ font-variant-emoji: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::FontVariantEmoji(got) => {
                assert_eq!(*got, expected, "{src} -> {got:?}");
            }
            other => panic!("expected FontVariantEmoji, got {other:?}"),
        }
    }
    assert_css_wide_keywords("font-variant-emoji");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { font-variant-emoji: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::FontVariantEmoji(FontVariantEmojiValue::Auto);
    assert_eq!(p.name(), "font-variant-emoji");
}

/// `text-spacing-trim: space-all | normal | space-first | trim-start`
/// (CSS Text 4 draft). Unknown idents collapse to `SpaceAll`.
#[test]
fn issue245_parse_text_spacing_trim() {
    use crate::css::property::TextSpacingTrimValue;
    for (src, expected) in [
        ("space-all", TextSpacingTrimValue::SpaceAll),
        ("normal", TextSpacingTrimValue::Normal),
        ("space-first", TextSpacingTrimValue::SpaceFirst),
        ("trim-start", TextSpacingTrimValue::TrimStart),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ text-spacing-trim: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::TextSpacingTrim(got) => {
                assert_eq!(*got, expected, "{src} -> {got:?}");
            }
            other => panic!("expected TextSpacingTrim, got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-spacing-trim");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-spacing-trim: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::TextSpacingTrim(TextSpacingTrimValue::SpaceAll);
    assert_eq!(p.name(), "text-spacing-trim");
}

/// `text-spacing: normal | auto | none | <text-spacing-trim> ||
/// <text-autospace>` (CSS Text 4 draft). Shorthand keywords map 1:1;
/// the component form retains the trim half only.
#[test]
fn issue245_parse_text_spacing() {
    use crate::css::property::{TextSpacingTrimValue, TextSpacingValue};
    let sheet = parse_stylesheet("p { text-spacing: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextSpacing(TextSpacingValue::Normal) => {}
        other => panic!("expected Normal, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-spacing: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextSpacing(TextSpacingValue::Auto) => {}
        other => panic!("expected Auto, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-spacing: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextSpacing(TextSpacingValue::None_) => {}
        other => panic!("expected None_, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-spacing: trim-start ideograph-numeric; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextSpacing(TextSpacingValue::Components(trim)) => {
            assert_eq!(*trim, TextSpacingTrimValue::TrimStart);
        }
        other => panic!("expected Components(TrimStart), got {other:?}"),
    }
    assert_css_wide_keywords("text-spacing");
    let p = Property::TextSpacing(TextSpacingValue::Normal);
    assert_eq!(p.name(), "text-spacing");
}

/// `line-break: auto | loose | normal | strict | anywhere` (CSS Text
/// 4 §6).
#[test]
fn issue245_parse_line_break() {
    use crate::css::property::LineBreakValue;
    for (src, expected) in [
        ("auto", LineBreakValue::Auto),
        ("loose", LineBreakValue::Loose),
        ("normal", LineBreakValue::Normal),
        ("strict", LineBreakValue::Strict),
        ("anywhere", LineBreakValue::Anywhere),
    ] {
        let sheet = parse_stylesheet(&format!("p {{ line-break: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::LineBreak(got) => {
                assert_eq!(*got, expected, "{src} -> {got:?}");
            }
            other => panic!("expected LineBreak, got {other:?}"),
        }
    }
    assert_css_wide_keywords("line-break");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { line-break: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::LineBreak(LineBreakValue::Auto);
    assert_eq!(p.name(), "line-break");
}

/// `text-combine-upright: none | all | digits <integer>?` (CSS
/// Writing Modes 4 §9.1). `digits` without an integer defaults to 2;
/// the integer clamps to `[2, 4]`. Unknown idents collapse to
/// `None_`.
#[test]
fn issue245_parse_text_combine_upright() {
    use crate::css::property::TextCombineUprightValue;
    let sheet = parse_stylesheet("p { text-combine-upright: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextCombineUpright(TextCombineUprightValue::None_) => {}
        other => panic!("expected None_, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-combine-upright: all; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextCombineUpright(TextCombineUprightValue::All) => {}
        other => panic!("expected All, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-combine-upright: digits; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextCombineUpright(TextCombineUprightValue::Digits(2)) => {}
        other => panic!("digits without integer should default to 2, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-combine-upright: digits 3; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextCombineUpright(TextCombineUprightValue::Digits(3)) => {}
        other => panic!("expected Digits(3), got {other:?}"),
    }
    let sheet = parse_stylesheet("p { text-combine-upright: digits 9; }");
    match &sheet.rules[0].declarations[0].property {
        Property::TextCombineUpright(TextCombineUprightValue::Digits(4)) => {}
        other => panic!("9 should clamp to 4, got {other:?}"),
    }
    assert_css_wide_keywords("text-combine-upright");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { text-combine-upright: garbage; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::TextCombineUpright(TextCombineUprightValue::None_);
    assert_eq!(p.name(), "text-combine-upright");
}

// -----------------------------------------------------------------------------
// Issue 246 — final P2/P3 properties sweep (27 properties)
// -----------------------------------------------------------------------------

/// `background-attachment` accepts a comma-separated per-layer list.
#[test]
fn issue246_parse_background_attachment() {
    use crate::css::property::BackgroundAttachmentValue;
    let sheet = parse_stylesheet("p { background-attachment: fixed, local, scroll; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BackgroundAttachment(list) => {
            assert_eq!(
                list,
                &vec![
                    BackgroundAttachmentValue::Fixed,
                    BackgroundAttachmentValue::Local,
                    BackgroundAttachmentValue::Scroll
                ]
            );
        }
        other => panic!("expected BackgroundAttachment, got {other:?}"),
    }
    assert_css_wide_keywords("background-attachment");
    let p = Property::BackgroundAttachment(vec![BackgroundAttachmentValue::Scroll]);
    assert_eq!(p.name(), "background-attachment");
}

/// `text-align-all` shares the `text-align` grammar.
#[test]
fn issue246_parse_text_align_all() {
    use crate::css::property::TextAlignValue;
    for (src, expected) in [
        ("start", TextAlignValue::Start),
        ("center", TextAlignValue::Center),
        ("justify", TextAlignValue::Justify),
    ] {
        let css = format!("p {{ text-align-all: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::TextAlignAll(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::TextAlignAll(TextAlignValue::Start);
    assert_eq!(p.name(), "text-align-all");
    assert_css_wide_keywords("text-align-all");
}

/// `white-space-collapse` keyword surface.
#[test]
fn issue246_parse_white_space_collapse() {
    use crate::css::property::WhiteSpaceCollapseValue;
    for (src, expected) in [
        ("collapse", WhiteSpaceCollapseValue::Collapse),
        ("discard", WhiteSpaceCollapseValue::Discard),
        ("preserve", WhiteSpaceCollapseValue::Preserve),
        ("preserve-breaks", WhiteSpaceCollapseValue::PreserveBreaks),
        ("preserve-spaces", WhiteSpaceCollapseValue::PreserveSpaces),
        ("break-spaces", WhiteSpaceCollapseValue::BreakSpaces),
    ] {
        let css = format!("p {{ white-space-collapse: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::WhiteSpaceCollapse(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("p { white-space-collapse: zzz; }");
    assert!(sheet.rules[0].declarations.is_empty());
    let p = Property::WhiteSpaceCollapse(WhiteSpaceCollapseValue::Collapse);
    assert_eq!(p.name(), "white-space-collapse");
    assert_css_wide_keywords("white-space-collapse");
}

/// `baseline-shift` accepts `sub | super | <length-percentage>`.
#[test]
fn issue246_parse_baseline_shift() {
    use crate::css::property::BaselineShiftValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { baseline-shift: sub; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BaselineShift(BaselineShiftValue::Sub) => {}
        other => panic!("expected Sub, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { baseline-shift: super; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BaselineShift(BaselineShiftValue::Super) => {}
        other => panic!("expected Super, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { baseline-shift: 5px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BaselineShift(BaselineShiftValue::Length(l)) => {
            assert_eq!(l.value, 5.0);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("expected Length, got {other:?}"),
    }
    assert_css_wide_keywords("baseline-shift");
    let p = Property::BaselineShift(BaselineShiftValue::default());
    assert_eq!(p.name(), "baseline-shift");
}

/// `dominant-baseline` keyword surface.
#[test]
fn issue246_parse_dominant_baseline() {
    use crate::css::property::DominantBaselineValue;
    for (src, expected) in [
        ("auto", DominantBaselineValue::Auto),
        ("text-bottom", DominantBaselineValue::TextBottom),
        ("alphabetic", DominantBaselineValue::Alphabetic),
        ("ideographic", DominantBaselineValue::Ideographic),
        ("middle", DominantBaselineValue::Middle),
        ("central", DominantBaselineValue::Central),
        ("mathematical", DominantBaselineValue::Mathematical),
        ("hanging", DominantBaselineValue::Hanging),
        ("text-top", DominantBaselineValue::TextTop),
    ] {
        let css = format!("p {{ dominant-baseline: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::DominantBaseline(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::DominantBaseline(DominantBaselineValue::Auto);
    assert_eq!(p.name(), "dominant-baseline");
    assert_css_wide_keywords("dominant-baseline");
}

/// `initial-letter: normal | <number> <integer>?`. The optional sink
/// integer defaults to the floor of the scale per CSS Inline 3 §5.1.
#[test]
fn issue246_parse_initial_letter() {
    use crate::css::property::InitialLetterValue;
    let sheet = parse_stylesheet("p { initial-letter: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetter(InitialLetterValue::Normal) => {}
        other => panic!("expected Normal, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { initial-letter: 3.0; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetter(InitialLetterValue::Sized { size, sink }) => {
            assert!((size - 3.0).abs() < 1e-6);
            assert_eq!(*sink, 3, "sink should default to floor(scale)");
        }
        other => panic!("expected Sized, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { initial-letter: 2.5 4; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetter(InitialLetterValue::Sized { size, sink }) => {
            assert!((size - 2.5).abs() < 1e-6);
            assert_eq!(*sink, 4);
        }
        other => panic!("expected Sized, got {other:?}"),
    }
    let p = Property::InitialLetter(InitialLetterValue::Normal);
    assert_eq!(p.name(), "initial-letter");
}

/// `initial-letter-align` keyword surface.
#[test]
fn issue246_parse_initial_letter_align() {
    use crate::css::property::InitialLetterAlignValue;
    for (src, expected) in [
        ("border-box", InitialLetterAlignValue::BorderBox),
        ("alphabetic", InitialLetterAlignValue::Alphabetic),
        ("hanging", InitialLetterAlignValue::Hanging),
        ("ideographic", InitialLetterAlignValue::Ideographic),
        ("safe-margin", InitialLetterAlignValue::SafeMargin),
    ] {
        let css = format!("p {{ initial-letter-align: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::InitialLetterAlign(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::InitialLetterAlign(InitialLetterAlignValue::BorderBox);
    assert_eq!(p.name(), "initial-letter-align");
    assert_css_wide_keywords("initial-letter-align");
}

/// `initial-letter-wrap: none | first | all | grid |
/// <length-percentage>`.
#[test]
fn issue246_parse_initial_letter_wrap() {
    use crate::css::property::InitialLetterWrapValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { initial-letter-wrap: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetterWrap(InitialLetterWrapValue::None_) => {}
        other => panic!("expected None_, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { initial-letter-wrap: grid; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetterWrap(InitialLetterWrapValue::Grid) => {}
        other => panic!("expected Grid, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { initial-letter-wrap: 10px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::InitialLetterWrap(InitialLetterWrapValue::Length(l)) => {
            assert_eq!(l.value, 10.0);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("expected Length, got {other:?}"),
    }
    let p = Property::InitialLetterWrap(InitialLetterWrapValue::None_);
    assert_eq!(p.name(), "initial-letter-wrap");
}

/// `line-height-step: <length>`.
#[test]
fn issue246_parse_line_height_step() {
    use crate::css::property::LineHeightStepValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { line-height-step: 16px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::LineHeightStep(LineHeightStepValue(l)) => {
            assert_eq!(l.value, 16.0);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("expected LineHeightStep, got {other:?}"),
    }
    assert_css_wide_keywords("line-height-step");
    let p = Property::LineHeightStep(LineHeightStepValue::default());
    assert_eq!(p.name(), "line-height-step");
}

/// `font-size-adjust: none | <number> | <ident> <number>` (CSS Fonts
/// 4 §3.7).
#[test]
fn issue246_parse_font_size_adjust() {
    use crate::css::property::{FontSizeAdjustMetric, FontSizeAdjustValue};
    let sheet = parse_stylesheet("p { font-size-adjust: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontSizeAdjust(FontSizeAdjustValue::None_) => {}
        other => panic!("expected None_, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-size-adjust: 0.5; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontSizeAdjust(FontSizeAdjustValue::Number(n)) => {
            assert!((n - 0.5).abs() < 1e-6);
        }
        other => panic!("expected Number, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-size-adjust: cap-height 0.8; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontSizeAdjust(FontSizeAdjustValue::Metric { metric, number }) => {
            assert_eq!(*metric, FontSizeAdjustMetric::CapHeight);
            assert!((number - 0.8).abs() < 1e-6);
        }
        other => panic!("expected Metric, got {other:?}"),
    }
    let p = Property::FontSizeAdjust(FontSizeAdjustValue::None_);
    assert_eq!(p.name(), "font-size-adjust");
}

/// `font-variant-east-asian`. `normal` collapses to the spec initial
/// value; the component form preserves the declared identifiers.
#[test]
fn issue246_parse_font_variant_east_asian() {
    use crate::css::property::FontVariantEastAsianValue;
    let sheet = parse_stylesheet("p { font-variant-east-asian: normal; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantEastAsian(FontVariantEastAsianValue::Normal) => {}
        other => panic!("expected Normal, got {other:?}"),
    }
    let sheet = parse_stylesheet("p { font-variant-east-asian: jis78 proportional-width ruby; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariantEastAsian(FontVariantEastAsianValue::Components(components)) => {
            assert_eq!(
                components,
                &vec![
                    "jis78".to_string(),
                    "proportional-width".to_string(),
                    "ruby".to_string(),
                ]
            );
        }
        other => panic!("expected Components, got {other:?}"),
    }
    let p = Property::FontVariantEastAsian(FontVariantEastAsianValue::Normal);
    assert_eq!(p.name(), "font-variant-east-asian");
}

/// `marker-side: match-self | match-parent`.
#[test]
fn issue246_parse_marker_side() {
    use crate::css::property::MarkerSideValue;
    for (src, expected) in [
        ("match-self", MarkerSideValue::MatchSelf),
        ("match-parent", MarkerSideValue::MatchParent),
    ] {
        let css = format!("p {{ marker-side: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::MarkerSide(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::MarkerSide(MarkerSideValue::MatchSelf);
    assert_eq!(p.name(), "marker-side");
    assert_css_wide_keywords("marker-side");
}

/// `footnote-display: block | inline | compact`.
#[test]
fn issue246_parse_footnote_display() {
    use crate::css::property::FootnoteDisplayValue;
    for (src, expected) in [
        ("block", FootnoteDisplayValue::Block),
        ("inline", FootnoteDisplayValue::Inline),
        ("compact", FootnoteDisplayValue::Compact),
    ] {
        let css = format!("p {{ footnote-display: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::FootnoteDisplay(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::FootnoteDisplay(FootnoteDisplayValue::Block);
    assert_eq!(p.name(), "footnote-display");
    assert_css_wide_keywords("footnote-display");
}

/// `footnote-policy: auto | line | block`.
#[test]
fn issue246_parse_footnote_policy() {
    use crate::css::property::FootnotePolicyValue;
    for (src, expected) in [
        ("auto", FootnotePolicyValue::Auto),
        ("line", FootnotePolicyValue::Line),
        ("block", FootnotePolicyValue::Block),
    ] {
        let css = format!("p {{ footnote-policy: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::FootnotePolicy(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::FootnotePolicy(FootnotePolicyValue::Auto);
    assert_eq!(p.name(), "footnote-policy");
    assert_css_wide_keywords("footnote-policy");
}

/// `marks: none | [crop || cross]`.
#[test]
fn issue246_parse_marks_property() {
    use crate::css::property::MarksPropertyValue;
    let sheet = parse_stylesheet("p { marks: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Marks(MarksPropertyValue {
            crop: false,
            cross: false,
        }) => {}
        other => panic!("none -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { marks: crop cross; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Marks(MarksPropertyValue {
            crop: true,
            cross: true,
        }) => {}
        other => panic!("crop cross -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { marks: cross; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Marks(MarksPropertyValue {
            crop: false,
            cross: true,
        }) => {}
        other => panic!("cross -> {other:?}"),
    }
    assert_css_wide_keywords("marks");
    let p = Property::Marks(MarksPropertyValue::default());
    assert_eq!(p.name(), "marks");
}

/// `bleed: auto | <length>` (property surface).
#[test]
fn issue246_parse_bleed_property() {
    use crate::css::property::BleedPropertyValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { bleed: auto; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Bleed(BleedPropertyValue::Auto) => {}
        other => panic!("auto -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { bleed: 6mm; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Bleed(BleedPropertyValue::Length(l)) => {
            assert_eq!(l.value, 6.0);
            assert_eq!(l.unit, LengthUnit::Mm);
        }
        other => panic!("6mm -> {other:?}"),
    }
    assert_css_wide_keywords("bleed");
    let p = Property::Bleed(BleedPropertyValue::Auto);
    assert_eq!(p.name(), "bleed");
}

/// `transform-box` keyword surface.
#[test]
fn issue246_parse_transform_box() {
    use crate::css::property::TransformBoxValue;
    for (src, expected) in [
        ("content-box", TransformBoxValue::ContentBox),
        ("border-box", TransformBoxValue::BorderBox),
        ("fill-box", TransformBoxValue::FillBox),
        ("stroke-box", TransformBoxValue::StrokeBox),
        ("view-box", TransformBoxValue::ViewBox),
    ] {
        let css = format!("p {{ transform-box: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::TransformBox(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::TransformBox(TransformBoxValue::ViewBox);
    assert_eq!(p.name(), "transform-box");
    assert_css_wide_keywords("transform-box");
}

/// `transform-style: flat | preserve-3d`.
#[test]
fn issue246_parse_transform_style() {
    use crate::css::property::TransformStyleValue;
    for (src, expected) in [
        ("flat", TransformStyleValue::Flat),
        ("preserve-3d", TransformStyleValue::Preserve3d),
    ] {
        let css = format!("p {{ transform-style: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::TransformStyle(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::TransformStyle(TransformStyleValue::Flat);
    assert_eq!(p.name(), "transform-style");
    assert_css_wide_keywords("transform-style");
}

/// `perspective: none | <length>`.
#[test]
fn issue246_parse_perspective() {
    use crate::css::property::PerspectiveValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { perspective: none; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Perspective(PerspectiveValue::None_) => {}
        other => panic!("none -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { perspective: 800px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Perspective(PerspectiveValue::Length(l)) => {
            assert_eq!(l.value, 800.0);
            assert_eq!(l.unit, LengthUnit::Px);
        }
        other => panic!("800px -> {other:?}"),
    }
    let p = Property::Perspective(PerspectiveValue::None_);
    assert_eq!(p.name(), "perspective");
}

/// `perspective-origin: <position>` lowers keywords to percent.
#[test]
fn issue246_parse_perspective_origin() {
    use crate::css::property::PerspectiveOriginValue;
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { perspective-origin: left top; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PerspectiveOrigin(PerspectiveOriginValue {
            horizontal,
            vertical,
        }) => {
            assert_eq!(horizontal.value, 0.0);
            assert_eq!(horizontal.unit, LengthUnit::Percent);
            assert_eq!(vertical.value, 0.0);
        }
        other => panic!("left top -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { perspective-origin: 25% 75%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::PerspectiveOrigin(PerspectiveOriginValue {
            horizontal,
            vertical,
        }) => {
            assert_eq!(horizontal.value, 25.0);
            assert_eq!(horizontal.unit, LengthUnit::Percent);
            assert_eq!(vertical.value, 75.0);
        }
        other => panic!("25% 75% -> {other:?}"),
    }
    assert_css_wide_keywords("perspective-origin");
    let p = Property::PerspectiveOrigin(PerspectiveOriginValue::default());
    assert_eq!(p.name(), "perspective-origin");
}

/// `backface-visibility: visible | hidden`.
#[test]
fn issue246_parse_backface_visibility() {
    use crate::css::property::BackfaceVisibilityValue;
    for (src, expected) in [
        ("visible", BackfaceVisibilityValue::Visible),
        ("hidden", BackfaceVisibilityValue::Hidden),
    ] {
        let css = format!("p {{ backface-visibility: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::BackfaceVisibility(v) => {
                assert_eq!(*v, expected, "{src}")
            }
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::BackfaceVisibility(BackfaceVisibilityValue::Visible);
    assert_eq!(p.name(), "backface-visibility");
    assert_css_wide_keywords("backface-visibility");
}

/// `overflow-clip-margin: <visual-box> || <length>`. Either component
/// may be omitted; missing length defaults to `0px`, missing box to
/// `padding-box`.
#[test]
fn issue246_parse_overflow_clip_margin() {
    use crate::css::property::{OverflowClipMarginRef, OverflowClipMarginValue};
    use crate::css::value::LengthUnit;
    let sheet = parse_stylesheet("p { overflow-clip-margin: content-box 8px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OverflowClipMargin(OverflowClipMarginValue {
            reference_box,
            margin,
        }) => {
            assert_eq!(*reference_box, OverflowClipMarginRef::ContentBox);
            assert_eq!(margin.value, 8.0);
            assert_eq!(margin.unit, LengthUnit::Px);
        }
        other => panic!("content-box 8px -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { overflow-clip-margin: 4px; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OverflowClipMargin(OverflowClipMarginValue {
            reference_box,
            margin,
        }) => {
            assert_eq!(*reference_box, OverflowClipMarginRef::PaddingBox);
            assert_eq!(margin.value, 4.0);
        }
        other => panic!("4px -> {other:?}"),
    }
    let sheet = parse_stylesheet("p { overflow-clip-margin: border-box; }");
    match &sheet.rules[0].declarations[0].property {
        Property::OverflowClipMargin(OverflowClipMarginValue {
            reference_box,
            margin,
        }) => {
            assert_eq!(*reference_box, OverflowClipMarginRef::BorderBox);
            assert_eq!(margin.value, 0.0);
        }
        other => panic!("border-box -> {other:?}"),
    }
    let p = Property::OverflowClipMargin(OverflowClipMarginValue::default());
    assert_eq!(p.name(), "overflow-clip-margin");
}

/// `all: revert | revert-layer` per CSS Cascade 5 §3.1 parse to
/// [`Property::All`] and only record the keyword; `inherit` / `initial`
/// / `unset` reach the compute pass as [`Property::CssWide`], which
/// resets every property.
#[test]
fn issue246_parse_all() {
    use crate::css::property::AllValue;
    for (src, expected) in [
        ("revert", AllValue::Revert),
        ("revert-layer", AllValue::RevertLayer),
    ] {
        let css = format!("p {{ all: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::All(v) => assert_eq!(*v, expected, "{src}"),
            other => panic!("{src} -> {other:?}"),
        }
    }
    let p = Property::All(AllValue::Initial);
    assert_eq!(p.name(), "all");
    assert_css_wide_keywords("all");
}

// -----------------------------------------------------------------------------
// Issue 231 — `isolation` + `background-blend-mode` (CSS Compositing 1)
// -----------------------------------------------------------------------------

/// `isolation: auto` lowers to the typed initial value; `isolate`
/// lowers to `Isolate`. Unknown idents collapse to the spec initial
/// value `Auto`.
#[test]
fn issue231_parse_isolation_keywords() {
    use crate::css::property::IsolationValue;
    for (src, expected) in [
        ("auto", IsolationValue::Auto),
        ("isolate", IsolationValue::Isolate),
    ] {
        let sheet = parse_stylesheet(&format!("div {{ isolation: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::Isolation(got) => assert_eq!(
                *got, expected,
                "isolation: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::Isolation({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("isolation");
    // Issue 386 — an unrecognised keyword drops the declaration.
    let sheet = parse_stylesheet("div { isolation: garbage-keyword; }");
    assert!(sheet.rules[0].declarations.is_empty());
}

/// `Property::name()` lowers `Isolation` to the canonical CSS
/// property name.
#[test]
fn issue231_isolation_property_name() {
    use crate::css::property::IsolationValue;
    let p = Property::Isolation(IsolationValue::Isolate);
    assert_eq!(p.name(), "isolation");
}

/// `background-blend-mode: multiply` lowers to a single-entry list;
/// `multiply, screen` lowers to a two-entry list preserving author
/// order; an unknown ident drops the declaration
/// per CSS Syntax §3.
#[test]
fn issue231_parse_background_blend_mode_list() {
    use crate::css::property::BlendMode;
    let sheet = parse_stylesheet("div { background-blend-mode: multiply; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundBlendMode(list) => assert_eq!(
            list.as_slice(),
            &[BlendMode::Multiply],
            "single-keyword list should parse to one entry",
        ),
        other => panic!("expected Property::BackgroundBlendMode, got {other:?}"),
    }
    let sheet = parse_stylesheet("div { background-blend-mode: multiply, screen, luminosity; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::BackgroundBlendMode(list) => assert_eq!(
            list.as_slice(),
            &[
                BlendMode::Multiply,
                BlendMode::Screen,
                BlendMode::Luminosity
            ],
            "comma list must preserve author order",
        ),
        other => panic!("expected Property::BackgroundBlendMode, got {other:?}"),
    }
    assert_css_wide_keywords("background-blend-mode");
    // Unknown ident drops the declaration (CSS Syntax §3 — `garbage`
    // is not a `<blend-mode>` and per Issue 80's strictness the
    // parser errors rather than silently collapsing to `Normal`).
    let sheet = parse_stylesheet("div { background-blend-mode: garbage; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "unknown blend-mode keyword should drop the declaration",
    );
}

/// `Property::name()` lowers `BackgroundBlendMode` to the canonical
/// CSS property name.
#[test]
fn issue231_background_blend_mode_property_name() {
    use crate::css::property::BlendMode;
    let p = Property::BackgroundBlendMode(vec![BlendMode::Normal]);
    assert_eq!(p.name(), "background-blend-mode");
}

// -----------------------------------------------------------------------------
// Issue 233 — `text-emphasis` family (CSS Text Decoration 4 §6)
// -----------------------------------------------------------------------------

/// `text-emphasis-style: none` lowers to `None_`; the keyword pair
/// surface accepts `[filled | open] || [dot | circle | double-circle |
/// triangle | sesame]` in either order; a bare `<string>` lowers to
/// `String(...)`. A bare fill keyword pairs with the default shape
/// `dot` (§6.2: "if only fill is given, the shape keyword computes to
/// dot"); a bare shape keyword pairs with the default fill `filled`.
#[test]
fn issue233_parse_text_emphasis_style_grammar() {
    use crate::atom::AtomString;
    use crate::css::property::{
        TextEmphasisFill as F, TextEmphasisShape as S, TextEmphasisStyleValue as V,
    };
    let cases: &[(&str, V)] = &[
        ("none", V::None_),
        (
            "filled",
            V::Shape {
                fill: F::Filled,
                shape: S::Dot,
            },
        ),
        (
            "open",
            V::Shape {
                fill: F::Open,
                shape: S::Dot,
            },
        ),
        (
            "dot",
            V::Shape {
                fill: F::Filled,
                shape: S::Dot,
            },
        ),
        (
            "circle",
            V::Shape {
                fill: F::Filled,
                shape: S::Circle,
            },
        ),
        (
            "double-circle",
            V::Shape {
                fill: F::Filled,
                shape: S::DoubleCircle,
            },
        ),
        (
            "triangle",
            V::Shape {
                fill: F::Filled,
                shape: S::Triangle,
            },
        ),
        (
            "sesame",
            V::Shape {
                fill: F::Filled,
                shape: S::Sesame,
            },
        ),
        (
            "filled sesame",
            V::Shape {
                fill: F::Filled,
                shape: S::Sesame,
            },
        ),
        // Reverse order — the parser accepts the `||` grammar in either
        // direction.
        (
            "sesame open",
            V::Shape {
                fill: F::Open,
                shape: S::Sesame,
            },
        ),
        (
            "open circle",
            V::Shape {
                fill: F::Open,
                shape: S::Circle,
            },
        ),
        ("\"x\"", V::String(AtomString::from("x"))),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("div {{ text-emphasis-style: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextEmphasisStyle(got) => assert_eq!(
                got, expected,
                "text-emphasis-style: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected Property::TextEmphasisStyle({expected:?}), got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-emphasis-style");
}

/// `text-emphasis-color: <color>` rides the standard `parse_color_value`
/// surface; `currentColor` survives end-to-end as
/// [`Color::CurrentColor`] until the cascade resolves it.
#[test]
fn issue233_parse_text_emphasis_color() {
    use crate::css::value::{Color, CssValue, Rgb};
    let sheet = parse_stylesheet("div { text-emphasis-color: #ff0000; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextEmphasisColor(CssValue::Color(Color::Rgb(rgb))) => {
            assert_eq!(*rgb, Rgb::new(255, 0, 0));
        }
        other => panic!("expected red Rgb, got {other:?}"),
    }
    let sheet = parse_stylesheet("div { text-emphasis-color: currentColor; }");
    let decl = &sheet.rules[0].declarations[0];
    assert!(matches!(
        decl.property,
        Property::TextEmphasisColor(CssValue::Color(Color::CurrentColor))
    ));
}

/// `text-emphasis-position: [over | under] && [right | left]?`. Per
/// §6.3 the vertical-axis keyword is mandatory; the horizontal axis
/// defaults to `right`.
#[test]
fn issue233_parse_text_emphasis_position_grammar() {
    use crate::css::property::TextEmphasisPositionValue as P;
    let cases: &[(&str, P)] = &[
        (
            "over",
            P {
                over: true,
                right: true,
            },
        ),
        (
            "under",
            P {
                over: false,
                right: true,
            },
        ),
        (
            "over right",
            P {
                over: true,
                right: true,
            },
        ),
        (
            "over left",
            P {
                over: true,
                right: false,
            },
        ),
        (
            "under right",
            P {
                over: false,
                right: true,
            },
        ),
        (
            "under left",
            P {
                over: false,
                right: false,
            },
        ),
        // Reverse order — the `&&` grammar is order-independent.
        (
            "right over",
            P {
                over: true,
                right: true,
            },
        ),
        (
            "left under",
            P {
                over: false,
                right: false,
            },
        ),
    ];
    for (src, expected) in cases {
        let sheet = parse_stylesheet(&format!("div {{ text-emphasis-position: {src}; }}"));
        let decl = &sheet.rules[0].declarations[0];
        match &decl.property {
            Property::TextEmphasisPosition(got) => assert_eq!(
                got, expected,
                "text-emphasis-position: {src} parsed as {got:?}, expected {expected:?}",
            ),
            other => panic!("expected TextEmphasisPosition, got {other:?}"),
        }
    }
    assert_css_wide_keywords("text-emphasis-position");
    // Missing vertical-axis keyword is a parse error — the declaration
    // is dropped per CSS Syntax §3.
    let sheet = parse_stylesheet("div { text-emphasis-position: right; }");
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "bare `right` without over/under should drop the declaration",
    );
}

/// `text-emphasis` shorthand sets both longhands; either may be
/// omitted and the cascade resets the missing longhand to its initial
/// value (CSS Cascade 4 §3.4.3). Per §6 the shorthand never touches
/// `text-emphasis-position`.
#[test]
fn issue233_parse_text_emphasis_shorthand_combinations() {
    use crate::css::property::{
        TextEmphasisFill as F, TextEmphasisShape as S, TextEmphasisStyleValue as V,
    };
    use crate::css::value::{Color, CssValue, Rgb};
    // Both longhands declared.
    let sheet = parse_stylesheet("div { text-emphasis: filled circle red; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextEmphasis(s) => {
            assert_eq!(
                s.style,
                Some(V::Shape {
                    fill: F::Filled,
                    shape: S::Circle
                }),
            );
            match &s.color {
                Some(CssValue::Color(Color::Rgb(rgb))) => {
                    assert_eq!(*rgb, Rgb::new(255, 0, 0));
                }
                other => panic!("expected red Rgb, got {other:?}"),
            }
        }
        other => panic!("expected Property::TextEmphasis, got {other:?}"),
    }
    // Reverse order — colour first.
    let sheet = parse_stylesheet("div { text-emphasis: blue open dot; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextEmphasis(s) => {
            assert_eq!(
                s.style,
                Some(V::Shape {
                    fill: F::Open,
                    shape: S::Dot
                }),
            );
            assert!(matches!(s.color, Some(CssValue::Color(Color::Rgb(_)))));
        }
        other => panic!("expected Property::TextEmphasis, got {other:?}"),
    }
    // Style only — colour omitted; cascade resets to currentColor.
    let sheet = parse_stylesheet("div { text-emphasis: sesame; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextEmphasis(s) => {
            assert_eq!(
                s.style,
                Some(V::Shape {
                    fill: F::Filled,
                    shape: S::Sesame
                }),
            );
            assert!(s.color.is_none());
        }
        other => panic!("expected Property::TextEmphasis, got {other:?}"),
    }
    // `none` style only.
    let sheet = parse_stylesheet("div { text-emphasis: none; }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        Property::TextEmphasis(s) => {
            assert_eq!(s.style, Some(V::None_));
            assert!(s.color.is_none());
        }
        other => panic!("expected Property::TextEmphasis, got {other:?}"),
    }
    assert_css_wide_keywords("text-emphasis");
}

/// `Property::name()` lowers each text-emphasis variant to the
/// canonical CSS property name. Pins the public-facing identifier the
/// cascade + DOM-inspection paths read.
#[test]
fn issue233_text_emphasis_property_names() {
    use crate::css::property::{
        TextEmphasisPositionValue, TextEmphasisShorthand, TextEmphasisStyleValue,
    };
    use crate::css::value::{CssValue, KeywordValue};
    assert_eq!(
        Property::TextEmphasis(TextEmphasisShorthand::default()).name(),
        "text-emphasis",
    );
    assert_eq!(
        Property::TextEmphasisStyle(TextEmphasisStyleValue::None_).name(),
        "text-emphasis-style",
    );
    assert_eq!(
        Property::TextEmphasisColor(CssValue::Keyword(KeywordValue::Initial)).name(),
        "text-emphasis-color",
    );
    assert_eq!(
        Property::TextEmphasisPosition(TextEmphasisPositionValue::default()).name(),
        "text-emphasis-position",
    );
}

// -----------------------------------------------------------------------------
// Issue 235 — CSS Logical Properties 1 §4 border longhands. v1 hardcodes
// the `writing-mode: horizontal-tb; direction: ltr` mapping
// (`block-start → top`, `block-end → bottom`, `inline-start → left`,
// `inline-end → right`). Same alias-at-parse pattern as Issue 216:
// per-edge longhands and per-edge shorthands route DIRECTLY to their
// physical Property variant; the 2-edge axis shorthand carries a single
// `BorderShorthand` payload that the cascade applies to both covered
// edges.
// -----------------------------------------------------------------------------

/// Per-edge color / style / width logical longhands route DIRECTLY to
/// their physical Property variant at parse time — no new variant — so a
/// downstream consumer sees the same dispatch key as if the author had
/// written the physical name.
#[test]
fn issue235_parse_per_edge_logical_color_longhands_route_to_physical() {
    use crate::css::value::Color;
    let cases = [
        ("border-block-start-color", "border-top-color"),
        ("border-block-end-color", "border-bottom-color"),
        ("border-inline-start-color", "border-left-color"),
        ("border-inline-end-color", "border-right-color"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("a {{ {logical}: red; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(
            prop.name(),
            physical,
            "{logical} should route to {physical}, got {}",
            prop.name(),
        );
        match prop {
            Property::BorderTopColor(CssValue::Color(Color::Rgb(rgb)))
            | Property::BorderBottomColor(CssValue::Color(Color::Rgb(rgb)))
            | Property::BorderLeftColor(CssValue::Color(Color::Rgb(rgb)))
            | Property::BorderRightColor(CssValue::Color(Color::Rgb(rgb))) => {
                assert_eq!(*rgb, Rgb::new(255, 0, 0));
            }
            other => panic!("expected Border*Color(Color::Rgb(red)), got {other:?}"),
        }
    }
}

#[test]
fn issue235_parse_per_edge_logical_style_longhands_route_to_physical() {
    let cases = [
        ("border-block-start-style", "border-top-style"),
        ("border-block-end-style", "border-bottom-style"),
        ("border-inline-start-style", "border-left-style"),
        ("border-inline-end-style", "border-right-style"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("a {{ {logical}: dashed; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(prop.name(), physical);
        let ident_ok = matches!(
            prop,
            Property::BorderTopStyle(CssValue::Ident(_))
                | Property::BorderBottomStyle(CssValue::Ident(_))
                | Property::BorderLeftStyle(CssValue::Ident(_))
                | Property::BorderRightStyle(CssValue::Ident(_))
        );
        assert!(ident_ok, "expected Border*Style ident, got {prop:?}");
    }
}

#[test]
fn issue235_parse_per_edge_logical_width_longhands_route_to_physical() {
    let cases = [
        ("border-block-start-width", "border-top-width"),
        ("border-block-end-width", "border-bottom-width"),
        ("border-inline-start-width", "border-left-width"),
        ("border-inline-end-width", "border-right-width"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("a {{ {logical}: 5pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(prop.name(), physical);
        match prop {
            Property::BorderTopWidth(CssValue::Length(l))
            | Property::BorderBottomWidth(CssValue::Length(l))
            | Property::BorderLeftWidth(CssValue::Length(l))
            | Property::BorderRightWidth(CssValue::Length(l)) => {
                assert!((l.value - 5.0).abs() < 1e-6);
                assert_eq!(l.unit, LengthUnit::Pt);
            }
            other => panic!("expected Border*Width(Length(5pt)), got {other:?}"),
        }
    }
}

/// Logical border-radius corner aliases route DIRECTLY to their physical
/// Property variant (CSS Logical Properties 1 §4.4).
#[test]
fn issue235_parse_logical_border_radius_corners_route_to_physical() {
    let cases = [
        ("border-start-start-radius", "border-top-left-radius"),
        ("border-start-end-radius", "border-top-right-radius"),
        ("border-end-start-radius", "border-bottom-left-radius"),
        ("border-end-end-radius", "border-bottom-right-radius"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("a {{ {logical}: 4pt; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(
            prop.name(),
            physical,
            "{logical} should route to {physical}",
        );
        let ok = matches!(
            prop,
            Property::BorderTopLeftRadius(_)
                | Property::BorderTopRightRadius(_)
                | Property::BorderBottomLeftRadius(_)
                | Property::BorderBottomRightRadius(_)
        );
        assert!(ok, "expected logical corner alias, got {prop:?}");
    }
}

/// Per-edge `border-{block,inline}-{start,end}` shorthand routes to the
/// matching physical-side [`Property::Border{Top,Bottom,Left,Right}`]
/// shorthand carrying the same `BorderShorthand` payload.
#[test]
fn issue235_parse_per_edge_logical_shorthand_routes_to_physical() {
    use crate::css::property::BorderStyleValue;
    use crate::css::value::Color;
    let cases = [
        ("border-block-start", "border-top"),
        ("border-block-end", "border-bottom"),
        ("border-inline-start", "border-left"),
        ("border-inline-end", "border-right"),
    ];
    for (logical, physical) in cases {
        let sheet = parse_stylesheet(&format!("a {{ {logical}: 2pt solid red; }}"));
        let prop = &sheet.rules[0].declarations[0].property;
        assert_eq!(prop.name(), physical);
        let bs = match prop {
            Property::BorderTop(bs)
            | Property::BorderBottom(bs)
            | Property::BorderLeft(bs)
            | Property::BorderRight(bs) => bs,
            other => panic!("expected per-side border shorthand, got {other:?}"),
        };
        assert_eq!(bs.style, Some(BorderStyleValue::Solid));
        let w = bs.width.expect("width present");
        assert!((w.value - 2.0).abs() < 1e-6);
        assert_eq!(w.unit, LengthUnit::Pt);
        match bs.color.as_ref() {
            Some(Color::Rgb(rgb)) => assert_eq!(*rgb, Rgb::new(255, 0, 0)),
            other => panic!("expected red color, got {other:?}"),
        }
    }
}

/// 2-edge axis shorthand `border-block: 2pt solid red` parses to the new
/// `Property::BorderBlock(BorderShorthand)` variant carrying the
/// declared width / style / colour; the cascade applies the same
/// shorthand to both physical edges (block = top + bottom).
#[test]
fn issue235_parse_border_block_shorthand_single_value() {
    use crate::css::property::BorderStyleValue;
    use crate::css::value::Color;
    let sheet = parse_stylesheet("div { border-block: 2pt solid red; }");
    let prop = &sheet.rules[0].declarations[0].property;
    assert_eq!(prop.name(), "border-block");
    match prop {
        Property::BorderBlock(bs) => {
            assert_eq!(bs.style, Some(BorderStyleValue::Solid));
            let w = bs.width.expect("width present");
            assert!((w.value - 2.0).abs() < 1e-6);
            assert_eq!(w.unit, LengthUnit::Pt);
            match bs.color.as_ref() {
                Some(Color::Rgb(rgb)) => assert_eq!(*rgb, Rgb::new(255, 0, 0)),
                other => panic!("expected red color, got {other:?}"),
            }
        }
        other => panic!("expected Property::BorderBlock, got {other:?}"),
    }
}

/// `border-inline` mirrors `border-block` on the inline axis.
#[test]
fn issue235_parse_border_inline_shorthand_single_value() {
    use crate::css::property::BorderStyleValue;
    let sheet = parse_stylesheet("div { border-inline: 3pt dashed; }");
    let prop = &sheet.rules[0].declarations[0].property;
    assert_eq!(prop.name(), "border-inline");
    match prop {
        Property::BorderInline(bs) => {
            assert_eq!(bs.style, Some(BorderStyleValue::Dashed));
            let w = bs.width.expect("width present");
            assert!((w.value - 3.0).abs() < 1e-6);
            assert_eq!(w.unit, LengthUnit::Pt);
            // No colour declared → falls back to currentColor at compute time.
            assert!(bs.color.is_none(), "no explicit colour was set");
        }
        other => panic!("expected Property::BorderInline, got {other:?}"),
    }
}

/// Cascade-side proof: `border-block: 2pt solid red` writes BOTH
/// `border-top` and `border-bottom` on the computed style, and leaves
/// `border-left` / `border-right` at their initial values.
#[test]
fn issue235_cascade_border_block_writes_both_edges() {
    use crate::computed::style::{BorderStyle, ComputedStyle};
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};
    use crate::css::property::{BorderShorthand, BorderStyleValue};
    use crate::css::value::{Color, Rgb};
    let parent = ComputedStyle::default();
    let declared = vec![MatchedDeclaration {
        key: MatchKey {
            origin: Origin::Author,
            important: false,
            specificity: Specificity(0),
            source_order: 0,
            decl_index: 0,
        },
        property: Property::BorderBlock(BorderShorthand {
            width: Some(LengthValue {
                value: 2.0,
                unit: LengthUnit::Pt,
            }),
            style: Some(BorderStyleValue::Solid),
            color: Some(Color::Rgb(Rgb::new(255, 0, 0))),
        }),
        source_offset: 0,
    }];
    let resolved = crate::computed::compute::compute(&declared, &parent, 12.0, None, None);
    assert_eq!(resolved.border.top.style, BorderStyle::Solid);
    assert_eq!(resolved.border.bottom.style, BorderStyle::Solid);
    assert!((resolved.border.top.width - 2.0).abs() < 1e-6);
    assert!((resolved.border.bottom.width - 2.0).abs() < 1e-6);
    // Left / right untouched — initial style `none` forces width to 0
    // per CSS Backgrounds 3 §3.5.
    assert_eq!(resolved.border.left.style, BorderStyle::None);
    assert_eq!(resolved.border.right.style, BorderStyle::None);
}

#[test]
fn issue235_cascade_border_inline_writes_both_edges() {
    use crate::computed::style::{BorderStyle, ComputedStyle};
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};
    use crate::css::property::{BorderShorthand, BorderStyleValue};
    let parent = ComputedStyle::default();
    let declared = vec![MatchedDeclaration {
        key: MatchKey {
            origin: Origin::Author,
            important: false,
            specificity: Specificity(0),
            source_order: 0,
            decl_index: 0,
        },
        property: Property::BorderInline(BorderShorthand {
            width: Some(LengthValue {
                value: 1.0,
                unit: LengthUnit::Pt,
            }),
            style: Some(BorderStyleValue::Dotted),
            color: None,
        }),
        source_offset: 0,
    }];
    let resolved = crate::computed::compute::compute(&declared, &parent, 12.0, None, None);
    assert_eq!(resolved.border.left.style, BorderStyle::Dotted);
    assert_eq!(resolved.border.right.style, BorderStyle::Dotted);
    assert!((resolved.border.left.width - 1.0).abs() < 1e-6);
    assert!((resolved.border.right.width - 1.0).abs() < 1e-6);
    assert_eq!(resolved.border.top.style, BorderStyle::None);
    assert_eq!(resolved.border.bottom.style, BorderStyle::None);
}

/// `Property::name()` lowers the two new shorthand variants to their
/// canonical CSS property name.
#[test]
fn issue235_property_names() {
    use crate::css::property::BorderShorthand;
    assert_eq!(
        Property::BorderBlock(BorderShorthand::default()).name(),
        "border-block",
    );
    assert_eq!(
        Property::BorderInline(BorderShorthand::default()).name(),
        "border-inline",
    );
}

// -----------------------------------------------------------------------------
// Issue 239 — CSS Custom Properties + var() (CSS Cascade 5 §3.4)
// -----------------------------------------------------------------------------

/// `--<ident>: <value>;` is harvested into the stylesheet-level map and
/// dropped from the rule body (the engine has no per-element resolved
/// custom-property table yet, so the declaration would only surface as
/// `Property::Unknown` noise).
#[test]
fn issue239_custom_property_is_harvested() {
    let sheet = parse_stylesheet(":root { --brand: #cc0000; }");
    assert_eq!(
        sheet.custom_properties.get("--brand").map(String::as_str),
        Some("#cc0000"),
    );
}

/// Issue 463 — compute `<p>`'s style for a stylesheet, so a `var()` in a
/// qualified rule is observed where it now resolves: at computed-value
/// time, per element, against that element's cascaded custom-property
/// map. (Pre-463 these assertions read the parse tree, because the
/// substitution happened textually before cssparser ran.)
fn computed_p_style(css: &str) -> crate::computed::style::ComputedStyle {
    use crate::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    let doc = parse_html("<p>x</p>");
    let sheet = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &sheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let p = element_by_tag(&doc, "p");
    (**styles.get(&p).expect("computed style for <p>")).clone()
}

/// A property using `var(--name)` substitutes the recorded value before
/// cssparser sees the input, so the typed parser lands on the resolved
/// length / colour / etc.
#[test]
fn issue239_var_substitutes_length() {
    let style = computed_p_style(":root { --gap: 5pt; } p { padding: var(--gap); }");
    assert_eq!(style.padding.top, 5.0);
    assert_eq!(style.padding.left, 5.0);
}

/// `var(--undefined, 10pt)` uses the comma-second-arg fallback so the
/// declaration still parses.
#[test]
fn issue239_var_fallback_resolves() {
    let style = computed_p_style("p { padding: var(--undef, 10pt); }");
    assert_eq!(style.padding.top, 10.0);
}

/// `var(--undefined)` with no fallback drops the declaration entirely.
/// The substituted sentinel is rejected by the typed `color` parser, so
/// cssparser's per-declaration error recovery removes it from the rule's
/// declaration list — the cascade never sees it (CSS Cascade 5 §3.4
/// "computed-time invalid → initial value", at parser granularity).
#[test]
fn issue239_var_unresolvable_drops_declaration() {
    use crate::css::value::{Color, Rgb};
    // Issue 463 — the declaration is now invalid at computed-value time
    // (CSS Variables 1 §3.2) rather than dropped at parse time. The
    // observable outcome is the same one this test always meant: `color`
    // does not take the unresolvable value, and the sibling declaration
    // is untouched.
    let style = computed_p_style("p { color: var(--undef); background-color: red; }");
    assert_eq!(
        style.color,
        Color::Rgb(Rgb::new(0, 0, 0)),
        "color falls to initial/inherited"
    );
    assert_eq!(
        style.background_color,
        Some(Color::Rgb(Rgb::new(255, 0, 0)))
    );
}

/// Nested `var()` calls expand recursively against the same map.
#[test]
fn issue239_var_nested_resolves() {
    let style = computed_p_style(":root { --a: var(--b); --b: 7pt; } p { padding: var(--a); }");
    assert_eq!(style.padding.top, 7.0);
}

/// Cycle detection — `--a: var(--b); --b: var(--a)` resolves to the
/// invalid sentinel without infinite recursion, and the using property
/// drops at parse time.
#[test]
fn issue239_var_cycle_breaks_without_recursion_overflow() {
    use crate::css::value::{Color, Rgb};
    // The point of the test is termination: a `--a: var(--b); --b: var(--a)`
    // pair must hit `VAR_RECURSION_LIMIT` instead of recursing forever.
    // Issue 463 moved the resolution to computed-value time, so that is
    // where the cycle is now broken.
    let style = computed_p_style(
        ":root { --a: var(--b); --b: var(--a); } p { color: var(--a); margin: 1pt; }",
    );
    assert_eq!(
        style.color,
        Color::Rgb(Rgb::new(0, 0, 0)),
        "cyclic var() is invalid at computed-value time",
    );
    assert_eq!(
        style.margin.top, 1.0,
        "the sibling declaration still applies"
    );
}

/// Issue 373 — `--w: 10pt; width: var(--w)` resolves the variable so the
/// typed `width` lands as a 10pt length (Issue 239's substitution), and the
/// bare `--w` declaration is a *valid* custom property — not an unknown
/// one. `is_custom_property_name` recognises it so the pipeline can skip
/// the spurious `E0003 UnknownProperty`.
#[test]
fn issue373_custom_property_resolves_and_is_not_unknown() {
    use crate::computed::style::SizeValue;
    let sheet = parse_stylesheet(":root { --w: 10pt; } a { width: var(--w); }");
    // Issue 463 — `width: var(--w)` resolves per element, so assert on the
    // computed value; the parse tree carries the pending declaration.
    let style = computed_p_style(":root { --w: 10pt; } p { width: var(--w); }");
    assert_eq!(style.width, SizeValue::Length(10.0));
    // The harvest still captures the custom property value on the
    // stylesheet — at-rules (`@page`, `@font-face`, …) resolve against it,
    // and it stays available for diagnostics.
    assert_eq!(
        sheet.custom_properties.get("--w").map(String::as_str),
        Some("10pt"),
    );
    // And the bare `--w` declaration is a valid custom property, not an
    // unknown one (Issue 373 — no spurious `E0003`).
    assert!(crate::css::parse::is_custom_property_name("--w"));
}

/// Issue 373 — `is_custom_property_name` accepts `--<ident>` per CSS
/// Variables 1 §2 and rejects single-dash vendor prefixes, plain idents,
/// and the bare `--` (no ident) — those must keep their `E0003`.
#[test]
fn issue373_is_custom_property_name_classifies() {
    use crate::css::parse::is_custom_property_name;
    assert!(is_custom_property_name("--w"));
    assert!(is_custom_property_name("--brand-color"));
    assert!(is_custom_property_name("--x"));
    assert!(!is_custom_property_name("-webkit-foo"));
    assert!(!is_custom_property_name("--")); // no ident after dashes
    assert!(!is_custom_property_name("-"));
    assert!(!is_custom_property_name("width"));
    assert!(!is_custom_property_name(""));
}

// -----------------------------------------------------------------------------
// Issue 240 — CSS GCPM 4 §6 bookmark properties + §8 `running`
// -----------------------------------------------------------------------------

/// `bookmark-label` accepts a `<content-list>` and rides the same
/// [`ContentItem`] grammar as `content:`. A literal string is the
/// happy path; `none` / `normal` collapse to the empty list (the implicit `content(text)` initial is materialised
/// post-cascade by the outline-emit pass).
#[test]
fn issue240_parse_bookmark_label_string_and_keywords() {
    use crate::css::property::ContentItem;
    let sheet = parse_stylesheet("h1 { bookmark-label: \"Chapter One\"; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BookmarkLabel(items) => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0], ContentItem::String("Chapter One".into()));
        }
        other => panic!("expected BookmarkLabel String, got {other:?}"),
    }
    for src in ["none", "normal"] {
        let sheet = parse_stylesheet(&format!("h1 {{ bookmark-label: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::BookmarkLabel(items) => assert!(
                items.is_empty(),
                "bookmark-label: {src} should collapse to empty content list",
            ),
            other => panic!("expected BookmarkLabel for {src}, got {other:?}"),
        }
    }
    assert_css_wide_keywords("bookmark-label");
}

/// `bookmark-label: counter(...)` survives the content-list grammar —
/// the typed `Counter` variant is what the resolver consumes once
/// outline emission lands. Smoke-test the round trip.
#[test]
fn issue240_parse_bookmark_label_counter() {
    use crate::css::property::{ContentItem, CounterStyle};
    let sheet = parse_stylesheet("h2 { bookmark-label: counter(chapter); }");
    match &sheet.rules[0].declarations[0].property {
        Property::BookmarkLabel(items) => {
            assert_eq!(items.len(), 1);
            match &items[0] {
                ContentItem::Counter { name, style } => {
                    assert_eq!(name, "chapter");
                    assert_eq!(*style, CounterStyle::Decimal);
                }
                other => panic!("expected Counter, got {other:?}"),
            }
        }
        other => panic!("expected BookmarkLabel, got {other:?}"),
    }
}

/// `bookmark-level: none | <integer>`. Integers `>= 1` survive
/// verbatim; `< 1` collapses to `None_` per the spec's "use 1 if less
/// than 1" recovery clause (we further fold `0` and negatives to
/// `None_` to preserve the no-outline-node initial behaviour).
#[test]
fn issue240_parse_bookmark_level_integer_and_none() {
    use crate::css::property::BookmarkLevelValue;
    let sheet = parse_stylesheet("h1 { bookmark-level: 1; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkLevel(BookmarkLevelValue::Integer(1)),
    ));
    let sheet = parse_stylesheet("h2 { bookmark-level: 3; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkLevel(BookmarkLevelValue::Integer(3)),
    ));
    let sheet = parse_stylesheet("h3 { bookmark-level: none; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkLevel(BookmarkLevelValue::None_),
    ));
    let sheet = parse_stylesheet("h4 { bookmark-level: 0; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkLevel(BookmarkLevelValue::None_),
    ));
    assert_css_wide_keywords("bookmark-level");
}

/// `bookmark-state: open | closed`. Unrecognised idents collapse to the
/// initial `Open`.
#[test]
fn issue240_parse_bookmark_state_keywords() {
    use crate::css::property::BookmarkStateValue;
    let sheet = parse_stylesheet("section { bookmark-state: open; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkState(BookmarkStateValue::Open),
    ));
    let sheet = parse_stylesheet("section { bookmark-state: closed; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::BookmarkState(BookmarkStateValue::Closed),
    ));
    assert_css_wide_keywords("bookmark-state");
}

/// `running: none | <custom-ident>`. The CSS-wide keywords are reserved
/// and must not surface as custom idents (CSS Values 4 §3.3).
#[test]
fn issue240_parse_running_value_forms() {
    use crate::css::property::RunningValue;
    let sheet = parse_stylesheet("header { running: chapter-header; }");
    match &sheet.rules[0].declarations[0].property {
        Property::Running(RunningValue::Name(n)) => assert_eq!(n, "chapter-header"),
        other => panic!("expected Running(Name), got {other:?}"),
    }
    let sheet = parse_stylesheet("header { running: none; }");
    assert!(matches!(
        &sheet.rules[0].declarations[0].property,
        Property::Running(RunningValue::None_),
    ));
    assert_css_wide_keywords("running");
}

/// Issue 329 — `target-counter()` parses into the typed
/// [`ContentItem::TargetCounter`] variant (auto TOC folios). The
/// canonical `target-counter(attr(href), page)` form resolves its
/// target spec to [`TargetSpec::Attr`] and its counter name to `page`.
/// `target-counters()` / `target-text()` remain in the
/// [`ContentItem::Other`] forward-compat sink (Issue 240 — out of scope
/// for Issue 329), which still keeps them from dropping to
/// `Property::Unknown` via cssparser error recovery.
#[test]
fn issue240_target_counter_functions_parse_into_content_list() {
    use crate::css::property::{ContentItem, ContentValue, TargetSpec};
    let css = r#"a::after {
        content: " (page " target-counter(attr(href), page) ")";
    }"#;
    let sheet = parse_stylesheet(css);
    let decl = &sheet.rules[0].declarations[0];
    let items = match &decl.property {
        Property::Content(ContentValue::Items(v)) => v,
        other => panic!("expected Content list, got {other:?}"),
    };
    let saw_target_counter = items.iter().any(|i| match i {
        ContentItem::TargetCounter(tc) => {
            tc.target == TargetSpec::Attr("href".to_owned()) && tc.counter_name == "page"
        }
        _ => false,
    });
    assert!(
        saw_target_counter,
        "target-counter(attr(href), page) should parse into a typed \
         TargetCounter{{Attr(\"href\"), \"page\"}}; items = {items:?}",
    );

    let css =
        r#"a::after { content: target-counters(section, ".") ", " target-text(attr(href)); }"#;
    let sheet = parse_stylesheet(css);
    let items = match &sheet.rules[0].declarations[0].property {
        Property::Content(ContentValue::Items(v)) => v.clone(),
        other => panic!("expected Content list, got {other:?}"),
    };
    let saw_counters = items
        .iter()
        .any(|i| matches!(i, ContentItem::Other(raw) if raw.starts_with("target-counters")));
    let saw_text = items
        .iter()
        .any(|i| matches!(i, ContentItem::Other(raw) if raw.starts_with("target-text")));
    assert!(
        saw_counters,
        "target-counters should land in Other; {items:?}"
    );
    assert!(saw_text, "target-text should land in Other; {items:?}");
}

// -----------------------------------------------------------------------------
// `@import` support (CSS Cascade 5 §6)
// -----------------------------------------------------------------------------

mod import {
    use super::*;
    use crate::css::parse::parse_stylesheet_with_resolver;
    use otisk_asset::{AssetResolver, FetchError, InMemoryResolver};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A resolver that maps URL → CSS bytes from a `HashMap`. Used by
    /// the `@import` tests to inline a controlled stylesheet without
    /// hitting the network.
    fn inmem(map: &[(&str, &str)]) -> InMemoryResolver {
        let mut r = InMemoryResolver::new();
        for (url, body) in map {
            r.add(*url, body.as_bytes().to_vec());
        }
        r
    }

    fn p_color_name(decl: &crate::css::parse::ParsedDeclaration) -> Option<&'static str> {
        // CSS named colors round-trip through `cssparser::parse_named_color`
        // into a `Color::Rgb` triple — `red` is (255, 0, 0), `blue` is
        // (0, 0, 255), `green` is the *darker* CSS green (0, 128, 0).
        if let Property::Color(CssValue::Color(Color::Rgb(rgb))) = &decl.property {
            return Some(match (rgb.r, rgb.g, rgb.b) {
                (255, 0, 0) => "red",
                (0, 0, 255) => "blue",
                (0, 128, 0) => "green",
                _ => return None,
            });
        }
        None
    }

    /// A bare `@import url("foo.css");` resolves through the supplied
    /// resolver and the imported rule appears in the final stylesheet.
    #[test]
    fn at_import_inlines_remote_rule() {
        let resolver = inmem(&[("foo.css", "p { color: red; }")]);
        let css = r#"@import url("foo.css");"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1, "imported rule must be present");
        let decl = &sheet.rules[0].declarations[0];
        assert_eq!(p_color_name(decl), Some("red"));
    }

    /// `@import` followed by a same-property rule: the later
    /// declaration wins at equal specificity. This is the "as if
    /// inlined" cascade contract from CSS Cascade 5 §6.
    #[test]
    fn at_import_source_order_later_wins() {
        let resolver = inmem(&[("a.css", "p { color: red; }")]);
        let css = "@import url(a.css); p { color: blue; }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        // The imported rule lands first, the inline rule lands second.
        // The cascade pass picks the later one for the same selector +
        // specificity, but the *parse output* already preserves source
        // order; both rules must be present in that order.
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("red"));
        assert_eq!(p_color_name(&sheet.rules[1].declarations[0]), Some("blue"));
        assert!(sheet.rules[0].source_order < sheet.rules[1].source_order);
    }

    /// Nested `@import` (A imports B imports C) — all three sheets
    /// contribute rules in textual order.
    #[test]
    fn at_import_nested_chain_three_deep() {
        let resolver = inmem(&[
            ("b.css", "@import url(c.css); p { color: blue; }"),
            ("c.css", "p { color: green; }"),
        ]);
        let css = "@import url(b.css); p { color: red; }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 3, "C, B, A rules in that order");
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("green"));
        assert_eq!(p_color_name(&sheet.rules[1].declarations[0]), Some("blue"));
        assert_eq!(p_color_name(&sheet.rules[2].declarations[0]), Some("red"));
    }

    /// Cycle: A imports B imports A. Per CSS Cascade 5 §6 the cycle
    /// truncates — A's rules appear once, the parser does not loop.
    #[test]
    fn at_import_cycle_does_not_loop() {
        let resolver = inmem(&[
            ("a.css", "@import url(b.css); h1 { color: red; }"),
            ("b.css", "@import url(a.css); h2 { color: blue; }"),
        ]);
        let css = "@import url(a.css);";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        // A's `h1` + B's `h2`. The re-import of A from B is dropped.
        let selectors: Vec<usize> = sheet.rules.iter().map(|r| r.declarations.len()).collect();
        assert_eq!(selectors.len(), 2, "exactly two qualified rules");
    }

    /// A failing fetch (NotFound / NotPermitted) drops the import
    /// silently — other rules in the same stylesheet are unaffected.
    #[test]
    fn at_import_missing_asset_drops_silently() {
        let resolver = InMemoryResolver::new(); // empty: every URL is NotFound
        let css = "@import url(missing.css); h1 { color: green; }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1, "only the inline rule survives");
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("green"));
    }

    /// With `resolver = None` the default behaviour is offline-safe:
    /// `@import` is dropped, the rest of the stylesheet parses normally.
    #[test]
    fn at_import_no_resolver_drops_silently() {
        let css = "@import url(a.css); h1 { color: red; }";
        let sheet = parse_stylesheet_with_resolver(css, None);
        assert_eq!(sheet.rules.len(), 1);
    }

    /// `@import url("…") screen` should be dropped: the print engine
    /// does not match the `screen` media. The author's own rule still
    /// applies.
    #[test]
    fn at_import_media_screen_is_dropped() {
        let resolver = inmem(&[("a.css", "p { color: red; }")]);
        let css = r#"@import url("a.css") screen; p { color: blue; }"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1, "screen-only import is dropped");
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("blue"));
    }

    /// `@import url("…") print` applies in the print engine; the
    /// imported rule lands in the stylesheet.
    #[test]
    fn at_import_media_print_applies() {
        let resolver = inmem(&[("a.css", "p { color: red; }")]);
        let css = r#"@import url("a.css") print;"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("red"));
    }

    /// Bare-string URL form (no `url(...)` wrapper) is accepted per
    /// CSS Cascade 5 §6 grammar.
    #[test]
    fn at_import_bare_string_url() {
        let resolver = inmem(&[("a.css", "p { color: red; }")]);
        let css = r#"@import "a.css";"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("red"));
    }

    /// `@import url(...) layer(foo);` — the `layer(...)` clause is
    /// parsed and ignored; the import still applies.
    #[test]
    fn at_import_layer_clause_ignored() {
        let resolver = inmem(&[("a.css", "p { color: red; }")]);
        let css = r#"@import url("a.css") layer(foo);"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(p_color_name(&sheet.rules[0].declarations[0]), Some("red"));
    }

    /// An imported `@font-face` rule must be folded into the parent
    /// stylesheet's `font_face_rules` — this is what makes Google
    /// Fonts work end-to-end (Google Fonts CSS is one giant
    /// `@font-face` list).
    #[test]
    fn at_import_inlines_font_face_rules() {
        let face = r#"@font-face { font-family: "Foo"; src: url("foo.ttf"); }"#;
        let resolver = inmem(&[("fonts.css", face)]);
        let css = r#"@import url("fonts.css");"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(
            sheet.font_face_rules.len(),
            1,
            "imported @font-face must surface"
        );
    }

    /// A resolver that records every URL it sees, used to assert that
    /// `@import` only consults the resolver when it actually needs the
    /// bytes (cycle short-circuit, depth bound).
    struct RecordingResolver {
        inner: InMemoryResolver,
        seen: Mutex<Vec<String>>,
    }

    impl AssetResolver for RecordingResolver {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            self.seen.lock().unwrap().push(url.to_string());
            self.inner.fetch(url)
        }
    }

    /// Depth bound: a chain longer than `MAX_IMPORT_DEPTH` truncates
    /// at the limit. We probe the bound by chaining 20 files (limit
    /// is 16) and verify the resolver was consulted at most 16 times.
    #[test]
    fn at_import_depth_bound_truncates() {
        let mut entries: HashMap<String, Vec<u8>> = HashMap::new();
        for i in 0..20 {
            let body = if i + 1 < 20 {
                format!("@import url(\"chain-{}.css\");", i + 1)
            } else {
                "p { color: red; }".to_string()
            };
            entries.insert(format!("chain-{i}.css"), body.into_bytes());
        }
        let mut inner = InMemoryResolver::new();
        for (k, v) in entries {
            inner.add(k, v);
        }
        let resolver = RecordingResolver {
            inner,
            seen: Mutex::new(Vec::new()),
        };
        let css = r#"@import url("chain-0.css");"#;
        let _ = parse_stylesheet_with_resolver(css, Some(&resolver));
        let seen = resolver.seen.lock().unwrap();
        assert!(
            seen.len() <= 16,
            "depth bound should cap fetches at MAX_IMPORT_DEPTH (16); got {}",
            seen.len()
        );
    }

    /// Network-dependent integration test: fetch the actual Google
    /// Fonts CSS through [`otisk_asset::HttpResolver`] and verify
    /// that at least one `@font-face` rule for "Ubuntu Condensed" lands
    /// in the resulting [`Stylesheet`]. Gated behind `#[ignore]` so CI
    /// stays offline-safe; run with
    /// `cargo test -p otisk-style --features http -- --ignored
    /// at_import_fetches_ubuntu_condensed_via_http`.
    #[test]
    #[ignore]
    #[cfg(feature = "http")]
    fn at_import_fetches_ubuntu_condensed_via_http() {
        use otisk_asset::HttpResolver;
        let resolver = HttpResolver::new(Box::new(InMemoryResolver::new()));
        let css = r#"@import url('https://fonts.googleapis.com/css2?family=Ubuntu+Condensed');"#;
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert!(
            !sheet.font_face_rules.is_empty(),
            "expected at least one @font-face rule from Google Fonts response"
        );
        let any_ubuntu = sheet
            .font_face_rules
            .iter()
            .any(|r| r.family.as_str().eq_ignore_ascii_case("Ubuntu Condensed"));
        assert!(
            any_ubuntu,
            "Ubuntu Condensed family missing from imported sheet"
        );
    }

    // -------------------------------------------------------------------------
    // Issue 392 — var() substitution across the @import boundary.
    //
    // Custom-property definitions are stylesheet-GLOBAL (CSS Cascade 5 §3.4):
    // a `--x` declared in ANY sheet (top-level or transitively imported) is
    // visible to `var()` in EVERY sheet. The harvest runs across all sheets
    // first, in document (depth-first, textual) order, so a later definition
    // wins; then every sheet is substituted against that union.
    // -------------------------------------------------------------------------

    /// Resolve `width: var(--w)` on an `<a>` element. Returns the computed
    /// length in `pt`, panicking if the declaration didn't resolve.
    ///
    /// Issue 463 — this resolves through the **computed-value** pass, not
    /// by inspecting the parse tree. `var()` in a qualified rule is no
    /// longer substituted textually at parse time; it survives as
    /// `Property::PendingVar` and resolves per element against that
    /// element's cascaded custom-property map. What Issue 392 pinned —
    /// that a `--w` declared in any sheet reaches a `var(--w)` in any
    /// other — still holds, and is what these tests still assert; it is
    /// now carried by inheritance from `:root` rather than by a
    /// stylesheet-global text substitution.
    fn first_width_pt(sheet: &crate::css::parse::Stylesheet) -> f32 {
        use crate::computed::style::SizeValue;
        use crate::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
        let doc = parse_html("<a>x</a>");
        let matched = cascade_with_ua(&doc, sheet);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let a_node = element_by_tag(&doc, "a");
        let style = styles.get(&a_node).expect("computed style for <a>");
        match style.width {
            SizeValue::Length(pt) => pt,
            other => panic!("expected a resolved width length, got {other:?}"),
        }
    }

    /// `--x` defined in the TOP-LEVEL sheet, used via `var()` in an IMPORTED
    /// sheet → substituted. Before Issue 392 the imported text was parsed
    /// raw, so this `var(--w)` never resolved and the `width` dropped.
    #[test]
    fn at_import_var_defined_top_level_used_in_import() {
        let resolver = inmem(&[("a.css", "a { width: var(--w); }")]);
        let css = ":root { --w: 10pt; } @import url(a.css);";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(first_width_pt(&sheet), 10.0);
    }

    /// `--x` defined in an IMPORTED sheet, used via `var()` in the TOP-LEVEL
    /// sheet → substituted. This is the mirror of the case above and proves
    /// the global harvest works in both directions.
    #[test]
    fn at_import_var_defined_in_import_used_top_level() {
        let resolver = inmem(&[("a.css", ":root { --w: 7pt; }")]);
        let css = "@import url(a.css); a { width: var(--w); }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(first_width_pt(&sheet), 7.0);
    }

    /// Document-order winner: when `--w` is defined BOTH in an import and
    /// top-level, the definition that appears LATER in the flattened
    /// document wins. The `@import` is inlined at its textual position
    /// (before the top-level `:root`), so the TOP-LEVEL definition is later
    /// and wins. This pins the chosen "later-definition-wins" order.
    #[test]
    fn at_import_var_top_level_redefinition_wins_over_import() {
        let resolver = inmem(&[("a.css", ":root { --w: 3pt; }")]);
        let css = "@import url(a.css); :root { --w: 11pt; } a { width: var(--w); }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(
            first_width_pt(&sheet),
            11.0,
            "top-level definition appears later in document order and must win"
        );
    }

    /// Mirror of the above: when the top-level definition appears BEFORE the
    /// `@import` and the import REDEFINES `--w`, the imported (later)
    /// definition wins — confirming the winner is purely positional, not
    /// "top-level always wins".
    #[test]
    fn at_import_later_import_redefinition_wins_over_top_level() {
        let resolver = inmem(&[("a.css", ":root { --w: 9pt; }")]);
        let css = ":root { --w: 2pt; } @import url(a.css); a { width: var(--w); }";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(
            first_width_pt(&sheet),
            9.0,
            "import is inlined after the top-level def, so its redefinition wins"
        );
    }

    /// var() inside an imported `@page` rule → substituted. The textual
    /// var() pass is context-blind, so `@page` bodies in imports must
    /// resolve just like any other declaration.
    #[test]
    fn at_import_var_in_imported_page_rule() {
        let resolver = inmem(&[("a.css", "@page { margin: var(--m); }")]);
        let css = ":root { --m: 20mm; } @import url(a.css);";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        let p = &sheet.page_rules[0];
        let expected = 20.0_f32 * 72.0 / 25.4;
        for side in [p.margin_top, p.margin_right, p.margin_bottom, p.margin_left] {
            let v = side.expect("var(--m) must resolve to 20mm on all four sides");
            assert!((v - expected).abs() < 1e-3, "expected {expected}, got {v}");
        }
    }

    /// An `@import` CYCLE that also exercises var() must TERMINATE (not hang)
    /// — the harvest pre-pass carries its own depth cap + cycle guard, just
    /// like the parse pass. A imports B, B imports A; the cycle truncates and
    /// the cross-sheet `var()` still resolves from the harvested union.
    #[test]
    fn at_import_cycle_with_var_terminates() {
        let resolver = inmem(&[
            ("a.css", "@import url(b.css); :root { --w: 5pt; }"),
            ("b.css", "@import url(a.css); a { width: var(--w); }"),
        ]);
        let css = "@import url(a.css);";
        // The assertion that matters most is that this call RETURNS at all
        // (no infinite loop). It also resolves `var(--w)` from the union.
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(
            first_width_pt(&sheet),
            5.0,
            "cycle must terminate and the harvested --w must still resolve"
        );
    }

    /// A self-referential `@import` (A imports A) with var() must also
    /// terminate — the tightest cycle. Pins that the harvest's own cycle
    /// guard fires on the very first re-entry.
    #[test]
    fn at_import_self_cycle_with_var_terminates() {
        let resolver = inmem(&[(
            "a.css",
            "@import url(a.css); :root { --w: 4pt; } a { width: var(--w); }",
        )]);
        let css = "@import url(a.css);";
        let sheet = parse_stylesheet_with_resolver(css, Some(&resolver));
        assert_eq!(first_width_pt(&sheet), 4.0);
    }
}

// -----------------------------------------------------------------------------
// Issue 275 — `rgba()` / `rgb()` alpha-channel parsing
// -----------------------------------------------------------------------------

/// Pins that every CSS Color 4 §4.1 alpha-bearing syntax for the sRGB
/// `rgb()` / `rgba()` functions populates `Rgb::a` end-to-end:
///
/// * legacy comma form: `rgba(R, G, B, A)` (`A` as `<number>`)
/// * legacy comma form: `rgb(R, G, B, A)` (the four-arg `rgb` is
///   permitted by CSS Color 4 §4.1 — alias of `rgba`)
/// * legacy comma form: `rgba(R, G, B, A%)` (`A` as `<percentage>`)
/// * modern slash form: `rgb(R G B / A)` (whitespace + `/`)
/// * modern slash form: `rgb(R G B / A%)` (percentage in the slash form)
/// * hex `#rrggbbaa` (and short `#rgba`)
///
/// Each case parses to `Color::Rgb(Rgb { r, g, b, a })` with `a` set to
/// `(declared_alpha * 255).round()` (numbers) or the equivalent
/// quantisation (percentages and hex digits). Issue 275 widened
/// [`Rgb`] from a 24-bit triple to a 32-bit RGBA quadruple and threaded
/// the channel through the cascade and the PDF emit pass.
#[test]
fn rgba_parses_alpha_channel() {
    fn extract_rgba(css: &str) -> Rgb {
        let sheet = parse_stylesheet(css);
        match &sheet.rules[0].declarations[0].property {
            Property::Color(CssValue::Color(Color::Rgb(rgb))) => *rgb,
            other => panic!("expected Color(Color::Rgb(...)), got {other:?}"),
        }
    }

    // 1. Legacy four-arg `rgba()` with a number alpha.
    let rgb = extract_rgba("a { color: rgba(10, 20, 30, 0.5); }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (10, 20, 30));
    // 0.5 * 255 = 127.5 -> round-half-to-even on most platforms returns
    // 128; the cssparser-style `.round()` is bankers' on f32 — assert
    // tolerance so we don't pin a single rounding mode here.
    assert!(
        rgb.a == 127 || rgb.a == 128,
        "rgba(_, _, _, 0.5) → alpha ≈ 128, got {}",
        rgb.a
    );

    // 2. Legacy four-arg `rgb()` (CSS Color 4 §4.1 aliases `rgb`/`rgba`).
    let rgb = extract_rgba("a { color: rgb(40, 50, 60, 0.25); }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (40, 50, 60));
    // 0.25 * 255 = 63.75 → 64.
    assert_eq!(rgb.a, 64);

    // 3. Legacy four-arg with a percentage alpha — `25%` ≡ `0.25`, so
    //    the same quantised byte as case 2.
    let rgb = extract_rgba("a { color: rgba(0, 0, 0, 25%); }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (0, 0, 0));
    assert_eq!(rgb.a, 64);

    // 4. Modern slash form with a number alpha. Whitespace-separated
    //    components + `/` alpha.
    let rgb = extract_rgba("a { color: rgb(70 80 90 / 0.75); }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (70, 80, 90));
    // 0.75 * 255 = 191.25 → 191.
    assert_eq!(rgb.a, 191);

    // 5. Modern slash form with a percentage alpha.
    let rgb = extract_rgba("a { color: rgb(100 110 120 / 50%); }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (100, 110, 120));
    assert!(
        rgb.a == 127 || rgb.a == 128,
        "rgb(_ _ _ / 50%) → alpha ≈ 128, got {}",
        rgb.a
    );

    // 6. Missing alpha defaults to fully opaque. The byte-identity guard
    //    on the PDF emit path (Issue 275) keys off `a == 255`.
    let rgb = extract_rgba("a { color: rgb(1, 2, 3); }");
    assert_eq!((rgb.r, rgb.g, rgb.b, rgb.a), (1, 2, 3, 255));
    let rgb = extract_rgba("a { color: rgb(1 2 3); }");
    assert_eq!((rgb.r, rgb.g, rgb.b, rgb.a), (1, 2, 3, 255));

    // 7. Hex `#rrggbbaa` and short `#rgba` carry alpha through the same
    //    code path (cssparser's `parse_hash_color` returns alpha as an
    //    f32 in 0.0..=1.0; Issue 275's `parse_hex` quantises back to
    //    `Rgb::a`).
    let rgb = extract_rgba("a { color: #11223380; }");
    assert_eq!((rgb.r, rgb.g, rgb.b), (0x11, 0x22, 0x33));
    // 0x80 = 128 — direct hex byte; no fractional rounding needed.
    assert_eq!(rgb.a, 0x80);

    // 8. Opaque hex remains alpha = 255.
    let rgb = extract_rgba("a { color: #112233; }");
    assert_eq!((rgb.r, rgb.g, rgb.b, rgb.a), (0x11, 0x22, 0x33, 255));
}

// ---------------------------------------------------------------------------
// Issue 155 — variable-font parser surface (CSS Fonts 4 §3.1 / §3.2 / §3.3 /
// §6). Pins for: continuous `font-weight: <number>`, `font-stretch:
// <percentage>`, `font-style: oblique <angle>` with angle capture, and the
// `font-variation-settings` round-trip helper already covered by Issue 244's
// pin (re-exercised here to confirm Issue 155's consolidation step does not
// regress the parse step).
// ---------------------------------------------------------------------------

/// Issue 155 — CSS Fonts 4 §3.1: `font-weight: <number>` parses to
/// `CssValue::Number`, allowing the cascade to resolve any value in
/// `[1, 1000]` to the numeric form (was keyword-only pre-Issue-155
/// for *visible* effect; the parser already admitted numbers).
#[test]
fn issue155_parse_font_weight_continuous_number() {
    use crate::css::value::CssValue;

    let sheet = parse_stylesheet("p { font-weight: 437; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontWeight(CssValue::Number(n)) => {
            assert!((n - 437.0).abs() < f32::EPSILON, "expected 437.0, got {n}",);
        }
        other => panic!("expected FontWeight(Number(437)), got {other:?}"),
    }

    // Boundary values per CSS Fonts 4 §3.1.
    for src_value in [1.0_f32, 100.0, 250.0, 700.0, 999.0] {
        let css = format!("p {{ font-weight: {src_value}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::FontWeight(CssValue::Number(n)) => {
                assert!(
                    (n - src_value).abs() < f32::EPSILON,
                    "expected {src_value}, got {n}",
                );
            }
            other => panic!("expected FontWeight(Number({src_value})), got {other:?}"),
        }
    }

    // `bold` / `normal` keyword forms still parse to `Ident`
    // — the cascade's `resolve_font_weight` collapses them to 700 / 400.
    let sheet = parse_stylesheet("p { font-weight: bold; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontWeight(CssValue::Ident(ident)) => {
            assert_eq!(ident.as_str(), "bold");
        }
        other => panic!("expected FontWeight(Ident(bold)), got {other:?}"),
    }
}

/// Issue 155 — CSS Fonts 4 §3.2: `font-stretch: <percentage>` parses
/// to a numeric percent on [`FontStretchValue`].
#[test]
fn issue155_parse_font_stretch_percentage() {
    use crate::css::property::FontStretchValue;

    let sheet = parse_stylesheet("p { font-stretch: 87.5%; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStretch(FontStretchValue { percentage }) => {
            assert!(
                (percentage - 87.5).abs() < f32::EPSILON,
                "expected 87.5%, got {percentage}",
            );
        }
        other => panic!("expected FontStretch(87.5%), got {other:?}"),
    }

    // Boundary checks.
    for (src, expected) in [
        ("50%", 50.0),
        ("100%", 100.0),
        ("150%", 150.0),
        ("200%", 200.0),
    ] {
        let css = format!("p {{ font-stretch: {src}; }}");
        let sheet = parse_stylesheet(&css);
        match &sheet.rules[0].declarations[0].property {
            Property::FontStretch(FontStretchValue { percentage }) => {
                assert!(
                    (percentage - expected).abs() < f32::EPSILON,
                    "expected {expected}, got {percentage} for src {src}",
                );
            }
            other => panic!("expected FontStretch({expected}), got {other:?}"),
        }
    }

    // Keyword forms still resolve to canonical percents per §1.5 / §3.2.
    let sheet = parse_stylesheet("p { font-stretch: condensed; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStretch(FontStretchValue { percentage }) => {
            assert!(
                (percentage - 75.0).abs() < f32::EPSILON,
                "condensed → 75%, got {percentage}",
            );
        }
        other => panic!("expected FontStretch keyword, got {other:?}"),
    }
}

/// Issue 155 — CSS Fonts 4 §3.3: `font-style: oblique <angle>` parses
/// with the angle captured into the `Oblique` variant's payload, in
/// degrees (other units fold to degrees at parse time). The cascade
/// step (`finalize_font_variation_axes`) then maps the angle onto the
/// `slnt` OT axis.
#[test]
fn issue155_parse_font_style_oblique_angle() {
    use crate::css::property::FontStyleValue;

    // 1. Explicit positive angle in degrees.
    let sheet = parse_stylesheet("p { font-style: oblique 14deg; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Oblique(Some(deg))) => {
            assert!((deg - 14.0).abs() < f32::EPSILON, "expected 14°, got {deg}");
        }
        other => panic!("expected Oblique(Some(14.0)), got {other:?}"),
    }

    // 2. Negative angle.
    let sheet = parse_stylesheet("p { font-style: oblique -7deg; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Oblique(Some(deg))) => {
            assert!((deg - -7.0).abs() < f32::EPSILON, "expected -7°, got {deg}",);
        }
        other => panic!("expected Oblique(Some(-7.0)), got {other:?}"),
    }

    // 3. Spec clamp to ±90° (out-of-range author angle clamps at parse time).
    let sheet = parse_stylesheet("p { font-style: oblique 100deg; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Oblique(Some(deg))) => {
            assert!(
                (deg - 90.0).abs() < f32::EPSILON,
                "expected clamp to 90°, got {deg}",
            );
        }
        other => panic!("expected Oblique(Some(90.0)), got {other:?}"),
    }

    // 4. `oblique` with no angle — None payload; cascade uses spec
    //    default 14°.
    let sheet = parse_stylesheet("p { font-style: oblique; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Oblique(None)) => {}
        other => panic!("expected Oblique(None), got {other:?}"),
    }

    // 5. `italic` does NOT carry an angle.
    let sheet = parse_stylesheet("p { font-style: italic; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Italic) => {}
        other => panic!("expected Italic, got {other:?}"),
    }

    // 6. Non-degree units fold to degrees.
    let sheet = parse_stylesheet("p { font-style: oblique 0.25turn; }");
    match &sheet.rules[0].declarations[0].property {
        Property::FontStyle(FontStyleValue::Oblique(Some(deg))) => {
            // 0.25turn = 90°.
            assert!(
                (deg - 90.0).abs() < f32::EPSILON,
                "0.25turn → 90°, got {deg}",
            );
        }
        other => panic!("expected Oblique(Some(90.0)) from 0.25turn, got {other:?}"),
    }
}

/// Issue 155 — `font-variation-settings: "tag" <number>#` round-trips
/// through the parser into a `Vec<FontVariationAxis>`. Issue 244
/// already pinned this; we re-pin against the typed payload to lock
/// the cascade-side consolidation behaviour ([`crate::computed::
/// compute::finalize_font_variation_axes`]).
#[test]
fn issue155_parse_font_variation_settings_round_trip() {
    use crate::css::property::FontVariationAxis;

    let sheet =
        parse_stylesheet(r#"p { font-variation-settings: "wght" 600, "wdth" 95, "XHGT" 0.85; }"#);
    match &sheet.rules[0].declarations[0].property {
        Property::FontVariationSettings(list) => {
            assert_eq!(list.len(), 3, "expected three axes, got {list:?}");
            assert_eq!(
                list[0],
                FontVariationAxis {
                    tag: "wght".to_string(),
                    value: 600.0,
                },
            );
            assert_eq!(
                list[1],
                FontVariationAxis {
                    tag: "wdth".to_string(),
                    value: 95.0,
                },
            );
            // Custom (uppercase) 4-byte tag preserved verbatim per OT.
            assert_eq!(
                list[2],
                FontVariationAxis {
                    tag: "XHGT".to_string(),
                    value: 0.85,
                },
            );
        }
        other => panic!("expected FontVariationSettings, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 364 — negative width/height/min/max/padding rejected at parse time.
//
// A negative `<length>` / `<percentage>` for a property whose grammar is
// non-negative (CSS 2.1 §10.2 / §8.4) is a parse error, not a clamp: the
// declaration is dropped and cssparser's recovery keeps the previously
// declared (valid) cascade value. Signed properties (margins, insets,
// text-indent, …) are unaffected.
// -----------------------------------------------------------------------------

/// Pull the single declared length (in its declared unit) out of a
/// one-declaration rule. Panics if the property is not length-valued.
fn sole_length(sheet: &crate::css::parse::Stylesheet) -> LengthValue {
    assert_eq!(sheet.rules.len(), 1, "expected exactly one rule");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls.len(),
        1,
        "expected exactly one surviving declaration, got {decls:?}"
    );
    match &decls[0].property {
        Property::Width(CssValue::Length(l))
        | Property::Height(CssValue::Length(l))
        | Property::MinWidth(CssValue::Length(l))
        | Property::MinHeight(CssValue::Length(l))
        | Property::MaxWidth(CssValue::Length(l))
        | Property::MaxHeight(CssValue::Length(l))
        | Property::Padding(CssValue::Length(l))
        | Property::PaddingTop(CssValue::Length(l))
        | Property::PaddingRight(CssValue::Length(l))
        | Property::PaddingBottom(CssValue::Length(l))
        | Property::PaddingLeft(CssValue::Length(l))
        | Property::Margin(CssValue::Length(l)) => *l,
        other => panic!("not a single length-valued declaration: {other:?}"),
    }
}

#[test]
fn issue364_width_negative_drops_keeps_prior_cascade() {
    // `width: 100pt; width: -5pt` → the negative declaration is dropped,
    // the cascade keeps 100pt.
    let sheet = parse_stylesheet("a { width: 100pt; width: -5pt; }");
    let l = sole_length(&sheet);
    assert_eq!((l.value, l.unit), (100.0, LengthUnit::Pt));
}

#[test]
fn issue364_min_width_negative_drops_keeps_prior_cascade() {
    let sheet = parse_stylesheet("a { min-width: 50pt; min-width: -10pt; }");
    let l = sole_length(&sheet);
    assert_eq!((l.value, l.unit), (50.0, LengthUnit::Pt));
}

#[test]
fn issue364_padding_negative_drops_keeps_prior_cascade() {
    let sheet = parse_stylesheet("a { padding: 10pt; padding: -5pt; }");
    let l = sole_length(&sheet);
    assert_eq!((l.value, l.unit), (10.0, LengthUnit::Pt));
}

#[test]
fn issue364_width_negative_percent_alone_falls_to_auto() {
    // `width: -50%` with no prior declaration: the only declaration is
    // dropped, so the rule carries nothing and width computes to its
    // initial `auto`.
    let sheet = parse_stylesheet("a { width: -50%; }");
    assert_eq!(sheet.rules.len(), 1);
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "negative percent width must be dropped, got {:?}",
        sheet.rules[0].declarations
    );
}

#[test]
fn issue364_padding_negative_percent_rejected() {
    // Issue 357 made padding percent-capable; a negative padding *percent*
    // must reject just like a negative length (margin percents stay signed).
    let sheet = parse_stylesheet("a { padding: 25%; padding: -5%; }");
    let l = sole_length(&sheet);
    assert_eq!((l.value, l.unit), (25.0, LengthUnit::Percent));
}

#[test]
fn issue364_margin_negative_still_signed_regression() {
    // Negative margins ARE valid (CSS 2.1 §8.3) — the signed parser must
    // keep them verbatim.
    let sheet = parse_stylesheet("a { margin: -5pt; }");
    let l = sole_length(&sheet);
    assert_eq!((l.value, l.unit), (-5.0, LengthUnit::Pt));
}

#[test]
fn issue364_negative_rejection_property_sweep() {
    // Every non-negative property: `prop: <valid>; prop: <neg>` keeps the
    // valid value (one surviving declaration). Covers the longhands, the
    // logical aliases, and the `padding` / `padding-block` / `padding-inline`
    // shorthands.
    let props = [
        "width",
        "height",
        "min-width",
        "min-height",
        "max-width",
        "max-height",
        "block-size",
        "inline-size",
        "min-block-size",
        "min-inline-size",
        "max-block-size",
        "max-inline-size",
        "padding",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
        "padding-block-start",
        "padding-block-end",
        "padding-inline-start",
        "padding-inline-end",
        "padding-block",
        "padding-inline",
    ];
    for prop in props {
        // Negative length form.
        let css = format!("a {{ {prop}: 20pt; {prop}: -3pt; }}");
        let sheet = parse_stylesheet(&css);
        assert_eq!(sheet.rules.len(), 1, "{prop}: one rule");
        assert_eq!(
            sheet.rules[0].declarations.len(),
            1,
            "{prop}: negative length must drop, leaving the valid declaration; got {:?}",
            sheet.rules[0].declarations
        );
        // Negative percentage form (percent-capable props only — min/max
        // and padding accept %; the sweep covers them all and a bare `%`
        // on a percent-less prop would already be invalid, still dropping).
        let css_pct = format!("a {{ {prop}: 20%; {prop}: -3%; }}");
        let sheet_pct = parse_stylesheet(&css_pct);
        assert!(
            sheet_pct.rules[0].declarations.len() <= 1,
            "{prop}: negative percent must never win the cascade; got {:?}",
            sheet_pct.rules[0].declarations
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 408 — negative `font-size` rejected at parse time.
//
// Per CSS Fonts 4 §3.5 `font-size` accepts only a non-negative
// `<length-percentage>`; a negative declaration (longhand or via the
// `font` shorthand size component) is a parse error that drops, so the
// cascade keeps the previously declared valid value. Zero stays valid.
// -----------------------------------------------------------------------------

#[test]
fn issue408_font_size_negative_drops_keeps_prior_cascade() {
    // `font-size: 12pt; font-size: -5pt` → the negative declaration is
    // dropped, the cascade keeps 12pt.
    let sheet = parse_stylesheet("a { font-size: 12pt; font-size: -5pt; }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls.len(),
        1,
        "negative font-size must drop, leaving the valid declaration; got {decls:?}"
    );
    match &decls[0].property {
        Property::FontSize(CssValue::Length(l)) => {
            assert_eq!((l.value, l.unit), (12.0, LengthUnit::Pt));
        }
        other => panic!("expected the surviving 12pt font-size, got {other:?}"),
    }
}

#[test]
fn issue408_font_size_negative_percent_alone_drops() {
    // `font-size: -50%` with no prior declaration: the sole declaration
    // drops, the rule carries nothing, and font-size inherits.
    let sheet = parse_stylesheet("a { font-size: -50%; }");
    assert_eq!(sheet.rules.len(), 1);
    assert!(
        sheet.rules[0].declarations.is_empty(),
        "negative percent font-size must be dropped, got {:?}",
        sheet.rules[0].declarations
    );
}

#[test]
fn issue408_font_shorthand_negative_size_drops_whole_declaration() {
    // The `font` shorthand's size component shares the non-negative
    // grammar — `font: -5pt serif` drops the ENTIRE shorthand and the
    // prior `font-size` declaration survives.
    let sheet = parse_stylesheet("a { font-size: 12pt; font: -5pt serif; }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls.len(),
        1,
        "font shorthand with negative size must drop, got {decls:?}"
    );
    match &decls[0].property {
        Property::FontSize(CssValue::Length(l)) => {
            assert_eq!((l.value, l.unit), (12.0, LengthUnit::Pt));
        }
        other => panic!("expected the surviving 12pt font-size, got {other:?}"),
    }
}

#[test]
fn issue408_font_size_zero_still_accepted() {
    // Zero is a valid font-size per CSS Fonts 4 §3.5 — both the bare-`0`
    // and dimensioned spellings must keep parsing.
    for css in ["a { font-size: 0; }", "a { font-size: 0pt; }"] {
        let sheet = parse_stylesheet(css);
        let decls = &sheet.rules[0].declarations;
        assert_eq!(decls.len(), 1, "{css}: zero font-size must parse");
        match &decls[0].property {
            Property::FontSize(CssValue::Length(l)) => {
                assert_eq!(l.value, 0.0, "{css}: expected a zero length");
            }
            other => panic!("{css}: expected a zero-length font-size, got {other:?}"),
        }
    }
}

// -----------------------------------------------------------------------------
// Issue 368 — calc() parser
// -----------------------------------------------------------------------------

/// Pull the sole `width` declaration off a single-rule stylesheet.
fn sole_width(sheet: &crate::css::parse::Stylesheet) -> &CssValue {
    let decls = &sheet.rules[0].declarations;
    assert_eq!(decls.len(), 1, "expected one declaration, got {decls:?}");
    match &decls[0].property {
        Property::Width(v) => v,
        other => panic!("not a width declaration: {other:?}"),
    }
}

#[test]
fn issue368_calc_absolute_folds_to_single_length_at_parse() {
    // `calc(100pt - 20pt)` folds entirely at parse → a plain 80pt length
    // (the audit probe's pure-absolute half). No `Calc` carrier survives.
    let sheet = parse_stylesheet("a { width: calc(100pt - 20pt); }");
    match sole_width(&sheet) {
        CssValue::Length(l) => assert_eq!((l.value, l.unit), (80.0, LengthUnit::Pt)),
        other => panic!("expected folded 80pt length, got {other:?}"),
    }
}

#[test]
fn issue368_calc_unit_mix_folds_absolute_terms() {
    // px/mm/in fold to points: 1in = 72pt, 96px = 72pt, 25.4mm = 72pt.
    let sheet = parse_stylesheet("a { width: calc(1in + 96px); }");
    match sole_width(&sheet) {
        CssValue::Length(l) => {
            assert_eq!(l.unit, LengthUnit::Pt);
            assert!((l.value - 144.0).abs() < 1e-3, "got {}", l.value);
        }
        other => panic!("expected 144pt, got {other:?}"),
    }
}

#[test]
fn issue368_calc_percent_minus_length_keeps_calc_carrier() {
    // The audit probe's symbolic half: `calc(100% - 20pt)` keeps a Calc
    // carrier with percent=100, pt=-20.
    let sheet = parse_stylesheet("a { width: calc(100% - 20pt); }");
    match sole_width(&sheet) {
        CssValue::Calc(c) => {
            assert_eq!(c.percent, 100.0);
            assert_eq!(c.pt, -20.0);
            assert_eq!(c.em, 0.0);
            assert_eq!(c.rem, 0.0);
        }
        other => panic!("expected Calc carrier, got {other:?}"),
    }
}

#[test]
fn issue368_calc_nesting_and_precedence() {
    // `calc(2 * (10pt + 5pt))` — nested parens, `*` binds a number to a
    // length, distributes: 2 * 15pt = 30pt.
    let sheet = parse_stylesheet("a { width: calc(2 * (10pt + 5pt)); }");
    match sole_width(&sheet) {
        CssValue::Length(l) => assert_eq!((l.value, l.unit), (30.0, LengthUnit::Pt)),
        other => panic!("expected 30pt, got {other:?}"),
    }
    // Precedence: `*` binds tighter than `+`. `10pt + 2 * 5pt` = 20pt.
    let sheet = parse_stylesheet("a { width: calc(10pt + 2 * 5pt); }");
    match sole_width(&sheet) {
        CssValue::Length(l) => assert_eq!((l.value, l.unit), (20.0, LengthUnit::Pt)),
        other => panic!("expected 20pt, got {other:?}"),
    }
}

#[test]
fn issue368_calc_number_times_length() {
    // `calc(50% / 2)` — division by a number halves the percent term.
    let sheet = parse_stylesheet("a { width: calc(50% / 2); }");
    match sole_width(&sheet) {
        CssValue::Calc(c) => {
            assert_eq!(c.percent, 25.0);
            assert_eq!(c.pt, 0.0);
        }
        other => panic!("expected Calc(25%), got {other:?}"),
    }
}

#[test]
fn issue368_calc_invalid_type_mixes_rejected() {
    // Each of these is a type error → the whole declaration drops, no
    // surviving width declaration.
    for css in [
        "a { width: calc(10pt * 2pt); }",      // length * length
        "a { width: calc(10pt / 2pt); }",      // length / length
        "a { width: calc(10pt + 5); }",        // length + number
        "a { width: calc(100% - 20pt + 1); }", // trailing number add
        "a { width: calc(10pt / 0); }",        // division by zero
        "a { width: calc(1px+2px); }",         // no whitespace around `-`/`+`
    ] {
        let sheet = parse_stylesheet(css);
        assert!(
            sheet.rules[0].declarations.is_empty(),
            "{css}: invalid calc must be dropped, got {:?}",
            sheet.rules[0].declarations
        );
    }
}

#[test]
fn issue368_calc_whitespace_required_around_plus_minus() {
    // `calc(100% - 20pt)` (spaces) is valid; `calc(100% -20pt)` (no
    // trailing space) parses `-20pt` as a signed dimension which is then
    // a stray token → drop.
    let ok = parse_stylesheet("a { width: calc(100% - 20pt); }");
    assert_eq!(ok.rules[0].declarations.len(), 1);
    let bad = parse_stylesheet("a { width: calc(100% -20pt); }");
    assert!(
        bad.rules[0].declarations.is_empty(),
        "missing whitespace after operator must drop the declaration"
    );
}

#[test]
fn issue368_calc_out_of_scope_property_becomes_marker() {
    // `color: calc(...)` is meaningless; the parser records a
    // CalcUnsupported marker (the pipeline turns it into W0027) instead
    // of dropping silently.
    let sheet = parse_stylesheet("a { color: calc(100% - 20pt); }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(decls.len(), 1);
    match &decls[0].property {
        Property::CalcUnsupported { name } => assert_eq!(name.as_str(), "color"),
        other => panic!("expected CalcUnsupported marker, got {other:?}"),
    }
}

#[test]
fn issue368_calc_in_scope_property_never_marks() {
    // A length-shaped property resolves calc — it must NOT become a
    // CalcUnsupported marker.
    let sheet = parse_stylesheet("a { padding-left: calc(10% + 4pt); }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(decls.len(), 1);
    assert!(
        !matches!(decls[0].property, Property::CalcUnsupported { .. }),
        "in-scope property must resolve calc, not mark it"
    );
}

#[test]
fn issue368_var_plus_calc_composes() {
    // Issue 239 substitutes `var(--w)` with its recorded text BEFORE
    // typed parsing, so `--w: calc(100% - 20pt); width: var(--w)` parses
    // exactly like a literal `width: calc(100% - 20pt)` — a Calc carrier
    // with percent=100, pt=-20. This composition is free, but pinned here.
    // Issue 463 — the composition still holds, observed at computed-value
    // time: substitution produces the literal `calc(100% - 20pt)` text and
    // the normal typed parser turns it into the Calc carrier.
    use crate::computed::style::SizeValue;
    let style = computed_p_style(":root { --w: calc(100% - 20pt); } p { width: var(--w); }");
    match style.width {
        SizeValue::Calc { percent, length } => {
            assert_eq!(percent, 100.0);
            assert_eq!(length, -20.0);
        }
        other => panic!("var()+calc must compose to a Calc carrier, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 407 — typed `border` shorthand + four-sided longhand 1–4 grammar
// -----------------------------------------------------------------------------

/// Issue 407 — `border: 1pt solid black !important` parses as a typed
/// shorthand AND keeps its `!important`. Pre-407 the raw-string capture
/// consumed the `!important` tokens into the value text, so the
/// declaration silently lost its priority.
#[test]
fn issue407_border_important_survives_typed_parse() {
    use crate::css::property::BorderStyleValue;
    let sheet = parse_stylesheet("p { border: 1pt solid black !important; }");
    let decl = &sheet.rules[0].declarations[0];
    assert!(
        decl.important,
        "issue407: `!important` on `border` must be preserved"
    );
    match &decl.property {
        Property::Border(short) => {
            assert_eq!(short.width, Some(LengthValue::new(1.0, LengthUnit::Pt)));
            assert_eq!(short.style, Some(BorderStyleValue::Solid));
            assert_eq!(short.color, Some(Color::Rgb(Rgb::new(0, 0, 0))));
        }
        other => panic!("expected typed Border components, got {other:?}"),
    }
}

/// Issue 407 — `border-width` accepts the named widths and the CSS 2.1
/// §8.5.1 1–4 value grammar. Pre-407 the four-sided form rejected
/// keywords (`thin`) and any 2–4 value list, dropping the declaration.
#[test]
fn issue407_border_width_named_keywords_and_multi_value_grammar() {
    let cases: [(&str, [f32; 4]); 5] = [
        ("thin", [1.0, 1.0, 1.0, 1.0]),
        ("2pt", [2.0, 2.0, 2.0, 2.0]),
        ("1pt 2pt", [1.0, 2.0, 1.0, 2.0]),
        ("1pt 2pt 3pt", [1.0, 2.0, 3.0, 2.0]),
        ("thin medium thick 4pt", [1.0, 3.0, 5.0, 4.0]),
    ];
    for (src, expected) in cases {
        let css = format!("p {{ border-width: {src}; }}");
        let sheet = parse_stylesheet(&css);
        let decl = sheet.rules[0]
            .declarations
            .first()
            .unwrap_or_else(|| panic!("border-width: {src} must parse"));
        match &decl.property {
            Property::BorderWidthShorthand(edges) => {
                let got: Vec<f32> = edges.iter().map(|l| l.value).collect();
                assert_eq!(got, expected, "border-width: {src}");
                assert!(
                    edges.iter().all(|l| l.unit == LengthUnit::Pt),
                    "border-width: {src} resolves named widths to pt"
                );
            }
            other => panic!("border-width: {src} → expected four edges, got {other:?}"),
        }
    }
}

/// Issue 407 — `border-style` accepts the CSS 2.1 §8.5.3 1–4 keyword
/// grammar with margin-style expansion.
#[test]
fn issue407_border_style_multi_value_expands_per_css21() {
    use crate::css::property::BorderStyleValue as S;
    let sheet = parse_stylesheet("p { border-style: solid dashed dotted; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderStyleShorthand(edges) => {
            assert_eq!(**edges, [S::Solid, S::Dashed, S::Dotted, S::Dashed]);
        }
        other => panic!("expected BorderStyleShorthand, got {other:?}"),
    }
}

/// Issue 407 — `border-color` accepts the CSS 2.1 §8.5.4 1–4 value
/// grammar; four values land on four distinct edges.
#[test]
fn issue407_border_color_four_values_distinct_edges() {
    let sheet = parse_stylesheet("p { border-color: red blue green yellow; }");
    match &sheet.rules[0].declarations[0].property {
        Property::BorderColorShorthand(edges) => {
            assert_eq!(edges[0], Color::Rgb(Rgb::new(255, 0, 0)), "top = red");
            assert_eq!(edges[1], Color::Rgb(Rgb::new(0, 0, 255)), "right = blue");
            assert_eq!(edges[2], Color::Rgb(Rgb::new(0, 128, 0)), "bottom = green");
            assert_eq!(edges[3], Color::Rgb(Rgb::new(255, 255, 0)), "left = yellow");
        }
        other => panic!("expected BorderColorShorthand, got {other:?}"),
    }
}

/// Issue 407: `grid-template-rows: 1fr 2fr !important` keeps both the
/// priority and exactly the two tracks, without trailing `!important`
/// junk. (Since GH #103 the track list is parsed, not raw-captured.)
#[test]
fn issue407_grid_template_rows_important_not_eaten_by_raw_capture() {
    use crate::css::property::GridTemplateValue;
    let sheet = parse_stylesheet("p { grid-template-rows: 1fr 2fr !important; }");
    let decl = &sheet.rules[0].declarations[0];
    assert!(
        decl.important,
        "issue407: `!important` on grid-template-rows must be preserved"
    );
    match &decl.property {
        Property::GridTemplateRows(GridTemplateValue::Tracks(t)) => {
            assert_eq!(t.len(), 2, "tracks must not include `!important`");
        }
        other => panic!("expected parsed grid tracks, got {other:?}"),
    }
}

/// Issue 407 — `Property::Unknown` raw capture also stops before the
/// top-level `!` (same `read_raw_value` fix as grid-template-*).
#[test]
fn issue407_unknown_property_important_not_eaten_by_raw_capture() {
    let sheet = parse_stylesheet("p { -x-custom: foo bar !important; }");
    let decl = &sheet.rules[0].declarations[0];
    assert!(decl.important, "issue407: `!important` must be preserved");
    match &decl.property {
        Property::Unknown { name, raw } => {
            assert_eq!(name.as_str(), "-x-custom");
            assert_eq!(
                raw.trim(),
                "foo bar",
                "raw text must not include `!important`"
            );
        }
        other => panic!("expected Property::Unknown, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 410 — MatchKey orders (origin, important) per CSS Cascade 4 §6.1,
// including the important-bucket origin reversal
// -----------------------------------------------------------------------------

/// Build a [`MatchKey`] with the given origin-importance bucket and
/// tie-breaker fields. Shared by the Issue 410 ordering pins below.
fn issue410_key(
    origin: crate::css::cascade::Origin,
    important: bool,
    specificity: u32,
    source_order: u32,
    decl_index: u32,
) -> crate::css::cascade::MatchKey {
    use crate::css::cascade::{MatchKey, Specificity};
    MatchKey {
        origin,
        important,
        specificity: Specificity(specificity),
        source_order,
        decl_index,
    }
}

/// Issue 410 — `MatchKey::precedence` maps the six engine buckets onto
/// the §6.1 ranks: normal buckets UA < user < author, then the
/// `!important` buckets above them in *reversed* origin order.
#[test]
fn issue410_precedence_ranks_match_cascade_4_section_6_1() {
    use crate::css::cascade::{MatchKey, Origin};
    assert_eq!(MatchKey::precedence(Origin::UserAgent, false), 0);
    assert_eq!(MatchKey::precedence(Origin::User, false), 1);
    assert_eq!(MatchKey::precedence(Origin::Author, false), 2);
    assert_eq!(MatchKey::precedence(Origin::Author, true), 3);
    assert_eq!(MatchKey::precedence(Origin::User, true), 4);
    assert_eq!(MatchKey::precedence(Origin::UserAgent, true), 5);
}

/// Issue 410 — the full six-bucket precedence chain in one ascending
/// sweep: UA normal < user normal < author normal < author `!important`
/// < user `!important` < UA `!important`. Each adjacent pair pins both
/// directions of the comparison.
#[test]
fn issue410_match_key_orders_six_origin_importance_buckets() {
    use crate::css::cascade::Origin;
    let chain = [
        issue410_key(Origin::UserAgent, false, 0, 0, 0),
        issue410_key(Origin::User, false, 0, 0, 0),
        issue410_key(Origin::Author, false, 0, 0, 0),
        issue410_key(Origin::Author, true, 0, 0, 0),
        issue410_key(Origin::User, true, 0, 0, 0),
        issue410_key(Origin::UserAgent, true, 0, 0, 0),
    ];
    for pair in chain.windows(2) {
        assert!(
            pair[0] < pair[1],
            "issue410: expected {:?} < {:?}",
            pair[0],
            pair[1]
        );
        assert!(
            pair[1] > pair[0],
            "issue410: expected {:?} > {:?}",
            pair[1],
            pair[0]
        );
    }
}

/// Issue 410 — the headline reversal: an author `!important` declaration
/// sorts *below* a UA `!important` one, even when the author key carries
/// maximal specificity / source order / declaration index. The derived
/// field-order `Ord` this replaced got this exactly backwards.
#[test]
fn issue410_ua_important_beats_author_important_despite_specificity() {
    use crate::css::cascade::Origin;
    let author = issue410_key(Origin::Author, true, u32::MAX, u32::MAX, u32::MAX);
    let ua = issue410_key(Origin::UserAgent, true, 0, 0, 0);
    assert!(
        author < ua,
        "issue410: author !important must lose to UA !important"
    );
    // And UA !important beats every normal bucket too — it is the
    // strongest of the six.
    let author_normal = issue410_key(Origin::Author, false, u32::MAX, u32::MAX, u32::MAX);
    assert!(
        author_normal < ua,
        "issue410: UA !important must beat author normal"
    );
}

/// Issue 410 — regression pins for the unchanged half of the order:
/// within one origin-importance bucket, ties still resolve by
/// specificity, then source order, then declaration index.
#[test]
fn issue410_equal_bucket_ties_resolve_by_specificity_order_decl() {
    use crate::css::cascade::Origin;
    // Specificity dominates source_order and decl_index.
    assert!(
        issue410_key(Origin::Author, false, 1, 9, 9) < issue410_key(Origin::Author, false, 2, 0, 0)
    );
    // Source order dominates decl_index.
    assert!(
        issue410_key(Origin::Author, false, 1, 1, 9) < issue410_key(Origin::Author, false, 1, 2, 0)
    );
    // decl_index is the final tie-breaker.
    assert!(
        issue410_key(Origin::Author, false, 1, 1, 0) < issue410_key(Origin::Author, false, 1, 1, 1)
    );
    // Identical keys compare equal (Ord consistent with PartialEq).
    assert_eq!(
        issue410_key(Origin::Author, false, 1, 1, 1),
        issue410_key(Origin::Author, false, 1, 1, 1)
    );
    assert_eq!(
        issue410_key(Origin::Author, false, 1, 1, 1).cmp(&issue410_key(
            Origin::Author,
            false,
            1,
            1,
            1
        )),
        std::cmp::Ordering::Equal
    );
}

/// Issue 410 — normal-bucket pins that were correct before and must
/// stay correct: UA normal < author normal regardless of specificity,
/// and within author, normal < `!important` (the corpus-observable
/// behaviour that must remain byte-identical).
#[test]
fn issue410_normal_buckets_keep_existing_order() {
    use crate::css::cascade::Origin;
    let ua_normal = issue410_key(Origin::UserAgent, false, u32::MAX, u32::MAX, u32::MAX);
    let author_normal = issue410_key(Origin::Author, false, 0, 0, 0);
    assert!(
        ua_normal < author_normal,
        "issue410: UA normal must lose to author normal"
    );
    let author_important = issue410_key(Origin::Author, true, 0, 0, 0);
    assert!(
        author_normal < author_important,
        "issue410: author normal must lose to author !important"
    );
}

// -----------------------------------------------------------------------------
// Issue 386 — invalid keyword values must DROP (not compute a default), so a
// valid earlier declaration of the same property survives the cascade.
// -----------------------------------------------------------------------------

/// Proven case 1: `overflow: hidden; overflow: bogus` — the invalid second
/// declaration must drop so `hidden` (which emits a clip) wins, instead of the
/// old `_ => Visible` catch-all letting `bogus` compute `Visible` (no clip).
#[test]
fn issue386_overflow_invalid_keyword_drops_prior_hidden_survives() {
    use crate::css::property::OverflowValue;
    let sheet = parse_stylesheet("div { overflow: hidden; overflow: bogus; }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls.len(),
        1,
        "the invalid `overflow: bogus` must drop, leaving only `hidden`: {decls:?}"
    );
    match &decls[0].property {
        Property::Overflow(OverflowValue::Hidden) => {}
        other => panic!("expected the surviving `overflow: hidden`, got {other:?}"),
    }
}

/// Proven case 2: `column-span: all; column-span: bogus` — `all` survives.
#[test]
fn issue386_column_span_invalid_keyword_drops_prior_all_survives() {
    use crate::css::property::ColumnSpanValue;
    let sheet = parse_stylesheet("div { column-span: all; column-span: bogus; }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(
        decls.len(),
        1,
        "the invalid `column-span: bogus` must drop, leaving only `all`: {decls:?}"
    );
    match &decls[0].property {
        Property::ColumnSpan(ColumnSpanValue::All) => {}
        other => panic!("expected the surviving `column-span: all`, got {other:?}"),
    }
}

/// `column-fill` was the same `_ => <default>` bug as the proven cases.
#[test]
fn issue386_column_fill_invalid_keyword_drops() {
    use crate::css::property::ColumnFillValue;
    // Valid values still parse, including `balance-all` folding to `Balance`.
    for (src, expected) in [
        ("auto", ColumnFillValue::Auto),
        ("balance", ColumnFillValue::Balance),
        ("balance-all", ColumnFillValue::Balance),
    ] {
        let sheet = parse_stylesheet(&format!("div {{ column-fill: {src}; }}"));
        match &sheet.rules[0].declarations[0].property {
            Property::ColumnFill(got) => assert_eq!(*got, expected, "column-fill: {src}"),
            other => panic!("expected ColumnFill, got {other:?}"),
        }
    }
    // Invalid keyword drops so a prior declaration survives.
    let sheet = parse_stylesheet("div { column-fill: auto; column-fill: bogus; }");
    let decls = &sheet.rules[0].declarations;
    assert_eq!(decls.len(), 1, "invalid `column-fill: bogus` must drop");
    match &decls[0].property {
        Property::ColumnFill(ColumnFillValue::Auto) => {}
        other => panic!("expected surviving `column-fill: auto`, got {other:?}"),
    }
}

/// One pin per additionally-fixed keyword parser: an invalid keyword drops the
/// declaration (so a prior declaration of the same property survives), while
/// every spec-valid keyword for that property still parses. Properties are
/// probed via `parse_stylesheet` so the fix is exercised end-to-end.
#[test]
fn issue386_swept_parsers_drop_invalid_keywords() {
    // (property name, an invalid keyword for that property).
    let cases: &[(&str, &str)] = &[
        ("overflow", "bogus"),
        ("overflow-x", "bogus"),
        ("overflow-y", "bogus"),
        ("column-span", "bogus"),
        ("column-fill", "bogus"),
        ("visibility", "bogus"),
        ("font-style", "bogus"),
        ("box-sizing", "bogus"),
        ("box-decoration-break", "bogus"),
        ("text-wrap", "bogus"),
        ("text-orientation", "bogus"),
        ("quotes", "bogus"),
        ("print-color-adjust", "bogus"),
        ("font-optical-sizing", "bogus"),
        ("font-palette", "bogus"),
        ("font-variant-emoji", "bogus"),
        ("text-spacing-trim", "bogus"),
        ("line-break", "bogus"),
        ("text-combine-upright", "bogus"),
        ("background-attachment", "bogus"),
        ("white-space-collapse", "bogus"),
        ("white-space", "bogus"),
        ("dominant-baseline", "bogus"),
        ("initial-letter-align", "bogus"),
        ("marker-side", "bogus"),
        ("footnote-display", "bogus"),
        ("footnote-policy", "bogus"),
        ("transform-box", "bogus"),
        ("transform-style", "bogus"),
        ("backface-visibility", "bogus"),
        ("isolation", "bogus"),
        ("all", "bogus"),
        ("text-decoration-style", "bogus"),
        ("text-underline-position", "bogus"),
        ("text-decoration-skip-ink", "bogus"),
        ("text-transform", "bogus"),
        ("break-before", "bogus"),
        ("break-after", "bogus"),
        ("break-inside", "bogus"),
        ("page-break-before", "bogus"),
        ("page-break-after", "bogus"),
        ("page-break-inside", "bogus"),
        ("bookmark-state", "bogus"),
    ];
    for (prop, bad) in cases {
        let sheet = parse_stylesheet(&format!("div {{ {prop}: {bad}; }}"));
        assert!(
            sheet.rules[0].declarations.is_empty(),
            "`{prop}: {bad}` must DROP the whole declaration, kept: {:?}",
            sheet.rules[0].declarations,
        );
    }
}

/// Issue 234 — the legacy `-webkit-mask-*` spellings are names the engine
/// **knows**: each aliases a standard `mask-*` longhand the parser already
/// recognises, and neither is implemented.
/// [`is_legacy_mask_alias`] is what keeps them out of the `W0003
/// UnknownProperty` stream so `W0037 MaskDeclarationIgnored` can speak for
/// them instead — the two must not contradict each other.
#[test]
fn issue234_is_legacy_mask_alias_classifies() {
    use crate::css::parse::{is_legacy_mask_alias, is_legacy_mask_reference_alias};
    for name in [
        "-webkit-mask",
        "-webkit-mask-image",
        "-webkit-mask-mode",
        "-webkit-mask-position",
        "-webkit-mask-repeat",
        "-webkit-mask-clip",
        "-webkit-mask-origin",
        "-webkit-mask-size",
        "-webkit-mask-composite",
        "-webkit-mask-box-image",
    ] {
        assert!(is_legacy_mask_alias(name), "`{name}` is a masking alias");
    }
    // The exemption is exactly as wide as the masking family: an
    // unrelated vendor prefix, and the standard properties themselves
    // (which reach the pipeline as typed `Property::Mask*`, never as
    // `Property::Unknown`), are not aliases.
    for name in [
        "-webkit-foo",
        "-webkit-font-smoothing",
        "mask-image",
        "mask",
        "",
    ] {
        assert!(
            !is_legacy_mask_alias(name),
            "`{name}` must not be treated as a masking alias",
        );
    }
    // Only the reference-bearing aliases can make an element masked, so
    // only those trigger the diagnostic; the rest merely get named by it.
    assert!(is_legacy_mask_reference_alias("-webkit-mask-image"));
    assert!(is_legacy_mask_reference_alias("-webkit-mask"));
    assert!(!is_legacy_mask_reference_alias("-webkit-mask-repeat"));
    assert!(!is_legacy_mask_reference_alias("-webkit-foo"));
}

/// Issue 234 — the alias values are deliberately **not** parsed: the
/// declaration stays [`Property::Unknown`] with its raw text intact, which
/// is what the diagnostic reads to tell `-webkit-mask-image: url(m.svg)`
/// from `-webkit-mask-image: none`. Keeping them unparsed also keeps the
/// cascade and every computed style byte-identical, and sidesteps
/// `-webkit-mask-composite`'s incompatible `source-over` grammar.
#[test]
fn issue234_legacy_mask_alias_keeps_its_raw_value() {
    let sheet = parse_stylesheet("div { -webkit-mask-image: url(m.svg); }");
    let decl = &sheet.rules[0].declarations[0];
    match &decl.property {
        crate::css::property::Property::Unknown { name, raw } => {
            assert_eq!(name.as_str(), "-webkit-mask-image");
            assert!(
                raw.contains("m.svg"),
                "the raw value must survive so `none` is distinguishable; got {raw:?}",
            );
        }
        other => panic!("expected Property::Unknown, got {other:?}"),
    }
}

/// CSS Inline 3 §5 — `text-box-trim`, `text-box-edge` and the `text-box`
/// shorthand parse to typed values; invalid values drop the declaration.
#[test]
fn text_box_properties_parse_to_typed_values() {
    use crate::css::property::{
        TextBoxEdgeValue as E, TextBoxOverEdge as O, TextBoxTrimValue as T, TextBoxUnderEdge as U,
    };
    let edge = |over, under| E { over, under };
    let one = |src: &str| {
        let sheet = parse_stylesheet(&format!("p {{ {src}; }}"));
        sheet.rules[0]
            .declarations
            .first()
            .map(|d| d.property.clone())
    };
    for (src, want) in [
        ("none", T::None),
        ("trim-start", T::TrimStart),
        ("trim-end", T::TrimEnd),
        ("TRIM-BOTH", T::TrimBoth),
    ] {
        assert!(
            matches!(one(&format!("text-box-trim: {src}")), Some(Property::TextBoxTrim(t)) if t == want),
            "text-box-trim: {src}"
        );
    }
    for (src, want) in [
        ("auto", edge(O::Text, U::Text)),
        ("text", edge(O::Text, U::Text)),
        ("cap", edge(O::Cap, U::Text)),
        ("ex alphabetic", edge(O::Ex, U::Alphabetic)),
        ("cap alphabetic", edge(O::Cap, U::Alphabetic)),
        ("ideographic", edge(O::Text, U::Text)),
    ] {
        assert!(
            matches!(one(&format!("text-box-edge: {src}")), Some(Property::TextBoxEdge(e)) if e == want),
            "text-box-edge: {src}"
        );
    }
    for (src, trim, e) in [
        ("normal", T::None, edge(O::Text, U::Text)),
        ("none", T::None, edge(O::Text, U::Text)),
        ("trim-start", T::TrimStart, edge(O::Text, U::Text)),
        ("cap alphabetic", T::TrimBoth, edge(O::Cap, U::Alphabetic)),
        ("trim-end cap", T::TrimEnd, edge(O::Cap, U::Text)),
        (
            "cap alphabetic trim-start",
            T::TrimStart,
            edge(O::Cap, U::Alphabetic),
        ),
    ] {
        assert!(
            matches!(one(&format!("text-box: {src}")), Some(Property::TextBox(t, got)) if t == trim && got == e),
            "text-box: {src} -> {:?}",
            one(&format!("text-box: {src}"))
        );
    }
    for src in [
        "text-box-trim: both",
        "text-box-edge: alphabetic",
        "text-box-edge: cap cap",
        "text-box: trim-start trim-end",
        "text-box: wibble",
    ] {
        assert!(
            one(src).is_none(),
            "`{src}` must be dropped, got {:?}",
            one(src)
        );
    }
    assert_css_wide_keywords("text-box-trim");
    assert_css_wide_keywords("text-box-edge");
    assert_css_wide_keywords("text-box");
}
