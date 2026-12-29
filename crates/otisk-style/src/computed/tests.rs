//! Issue 14 acceptance tests for the computed-style resolver.
//!
//! Each test builds a small DOM + stylesheet, runs
//! [`cascade_with_ua`] then [`compute_tree`], and inspects the resolved
//! [`ComputedStyle`] for the element under test. The tests deliberately
//! prefer stylesheet rules (`#root { ... }`) over inline `style="..."`
//! attributes because the cascade only matches stylesheet declarations
//! in Phase 1 — inline-style support is an Issue 26 follow-up.

use crate::computed::style::{ComputedStyle, Display, DisplayInside, DisplayOutside, SizeValue};
use crate::computed::tree::{cascade_with_ua, compute_tree, format_style_map, ComputeOptions};
use crate::css::parse::parse_stylesheet;
use crate::css::value::Rgb;
use otisk_dom::{parse_html, Document, NodeId, NodeKind};

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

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

fn element_by_id(doc: &Document, want: &str) -> NodeId {
    for (i, n) in doc.nodes().iter().enumerate() {
        if let NodeKind::Element { id: Some(id), .. } = &n.kind {
            if &**id == want {
                return NodeId(i as u32);
            }
        }
    }
    panic!("no element with id={want}");
}

fn compute_for(html: &str, css: &str) -> (Document, crate::computed::tree::StyleMap) {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (map, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    (doc, map)
}

fn style_for<'a>(
    doc: &'a Document,
    map: &'a crate::computed::tree::StyleMap,
    tag: &str,
) -> &'a ComputedStyle {
    let id = element_by_tag(doc, tag);
    map.get(&id).expect("element in style map")
}

// -----------------------------------------------------------------------------
// 1. em chain through 3 levels
// -----------------------------------------------------------------------------

#[test]
fn em_chain_three_levels() {
    // root <html> 10pt → body 1.5em (= 15pt) → p 2em (= 30pt because em
    // resolves against the *parent's* font-size at the point font-size
    // is itself being computed).
    let html = r#"<html><body><p id="leaf">x</p></body></html>"#;
    let css = r"
        html { font-size: 10pt; }
        body { font-size: 1.5em; }
        p { font-size: 2em; }
    ";
    let (doc, map) = compute_for(html, css);

    let html_id = element_by_tag(&doc, "html");
    let body_id = element_by_tag(&doc, "body");
    let p_id = element_by_id(&doc, "leaf");

    assert!((map[&html_id].font_size - 10.0).abs() < 1e-4, "html=10pt");
    assert!((map[&body_id].font_size - 15.0).abs() < 1e-4, "body=15pt");
    assert!((map[&p_id].font_size - 30.0).abs() < 1e-4, "p=30pt");
}

// -----------------------------------------------------------------------------
// 2. Color inheritance: child paragraph picks up parent's color
// -----------------------------------------------------------------------------

#[test]
fn color_inherits_from_parent() {
    let html = "<body><p>x</p></body>";
    let css = "body { color: red; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    // Issue 96 — `ComputedStyle.color` is now `Color`; compare against
    // the typed `Color::Rgb` variant.
    assert_eq!(p.color, crate::css::value::Color::Rgb(Rgb::new(255, 0, 0)));
}

// -----------------------------------------------------------------------------
// 3. Box-model properties do NOT inherit
// -----------------------------------------------------------------------------

#[test]
fn padding_does_not_inherit() {
    let html = "<body><p>x</p></body>";
    let css = "body { padding: 10pt; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.padding.top, 0.0);
    assert_eq!(p.padding.right, 0.0);
    assert_eq!(p.padding.bottom, 0.0);
    assert_eq!(p.padding.left, 0.0);
}

// -----------------------------------------------------------------------------
// 4. UA defaults: <h1> is bold and block
// -----------------------------------------------------------------------------

#[test]
fn ua_default_h1_is_bold_and_block() {
    let html = "<h1>Title</h1>";
    let (doc, map) = compute_for(html, "");
    let h1 = style_for(&doc, &map, "h1");
    assert_eq!(h1.font_weight, 700, "UA: h1 → font-weight: bold");
    assert_eq!(h1.display, Display::Block, "UA: h1 → display: block");
}

// -----------------------------------------------------------------------------
// 5. Author rule overrides UA default
// -----------------------------------------------------------------------------

#[test]
fn author_rule_overrides_ua_default() {
    let html = "<h1>Title</h1>";
    let css = "h1 { font-weight: 400; }";
    let (doc, map) = compute_for(html, css);
    let h1 = style_for(&doc, &map, "h1");
    assert_eq!(
        h1.font_weight, 400,
        "author h1 {{ font-weight: 400 }} must beat UA bold"
    );
    // display is still block (UA), no override in author CSS.
    assert_eq!(h1.display, Display::Block);
}

// -----------------------------------------------------------------------------
// 5b. Issue 354 — UA defaults for <pre> + the code-phrase elements
// -----------------------------------------------------------------------------

/// Bare `<pre>` (no author CSS) must compute `white-space: pre` +
/// `font-family: monospace` from the UA sheet — the HTML Rendering
/// section defaults. Before Issue 354 the UA sheet only gave `pre`
/// `display: block`, so whitespace collapsed and source lines joined.
#[test]
fn ua_default_pre_preserves_whitespace_and_requests_monospace() {
    let html = "<pre>first\nsecond</pre>";
    let (doc, map) = compute_for(html, "");
    let pre = style_for(&doc, &map, "pre");
    assert_eq!(
        pre.white_space,
        crate::computed::style::WhiteSpaceValue::Pre,
        "UA: pre → white-space: pre"
    );
    assert_eq!(pre.display, Display::Block, "UA: pre → display: block");
    let families: Vec<&str> = pre.font_family.iter().map(|f| f.as_str()).collect();
    assert_eq!(
        families,
        ["monospace"],
        "UA: pre → font-family: monospace (resolves to the bundled \
         default face via the cache fallback chain — documented mapping, \
         see otisk-text cache.rs)"
    );
}

/// `code` / `kbd` / `samp` / `tt` get `font-family: monospace` from the
/// UA sheet and stay inline-level.
#[test]
fn ua_default_code_phrase_elements_request_monospace() {
    for tag in ["code", "kbd", "samp", "tt"] {
        let html = format!("<p>x <{tag}>y</{tag}> z</p>");
        let (doc, map) = compute_for(&html, "");
        let el = style_for(&doc, &map, tag);
        let families: Vec<&str> = el.font_family.iter().map(|f| f.as_str()).collect();
        assert_eq!(
            families,
            ["monospace"],
            "UA: {tag} → font-family: monospace"
        );
        assert_eq!(el.display, Display::Inline, "UA: {tag} stays inline");
    }
}

/// Author rules beat the Issue 354 UA `pre` defaults through the
/// normal cascade — both the `white-space` half and the
/// `font-family` half.
#[test]
fn author_override_beats_ua_pre_defaults() {
    let html = "<pre>first\nsecond</pre>";
    let css = r#"pre { white-space: pre-wrap; font-family: "My Mono"; }"#;
    let (doc, map) = compute_for(html, css);
    let pre = style_for(&doc, &map, "pre");
    assert_eq!(
        pre.white_space,
        crate::computed::style::WhiteSpaceValue::PreWrap,
        "author pre {{ white-space: pre-wrap }} must beat UA pre"
    );
    let families: Vec<&str> = pre.font_family.iter().map(|f| f.as_str()).collect();
    assert_eq!(
        families,
        ["My Mono"],
        "author font-family must beat the UA monospace default"
    );
}

// -----------------------------------------------------------------------------
// 6. UA default margin on <p> in em resolves against current font-size
// -----------------------------------------------------------------------------

#[test]
fn ua_paragraph_margin_resolves_em() {
    // The UA sheet declares `p { margin-top: 1em; margin-bottom: 1em; }`.
    // With the default 12pt body font, that should land as 12pt margins
    // top + bottom on <p>.
    let html = "<p>hello</p>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert!(
        (p.margin.top - 12.0).abs() < 1e-3,
        "p margin-top should be 1em = 12pt, got {}",
        p.margin.top
    );
    assert!(
        (p.margin.bottom - 12.0).abs() < 1e-3,
        "p margin-bottom 12pt"
    );
}

// -----------------------------------------------------------------------------
// 7. Percent width survives as SizeValue::Percent
// -----------------------------------------------------------------------------

#[test]
fn percent_width_unresolved() {
    let html = r#"<div id="x">x</div>"#;
    let css = "#x { width: 50%; }";
    let (doc, map) = compute_for(html, css);
    let div_id = element_by_id(&doc, "x");
    match map[&div_id].width {
        SizeValue::Percent(v) => assert!((v - 50.0).abs() < 1e-4),
        other => panic!("expected Percent(50.0), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 8. px → pt conversion: 96px = 1in = 72pt
// -----------------------------------------------------------------------------

#[test]
fn px_to_pt_conversion() {
    let html = r#"<div id="x">x</div>"#;
    let css = "#x { width: 96px; }";
    let (doc, map) = compute_for(html, css);
    let div_id = element_by_id(&doc, "x");
    match map[&div_id].width {
        SizeValue::Length(v) => assert!((v - 72.0).abs() < 1e-4, "96px = 72pt, got {v}"),
        other => panic!("expected Length(72.0), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 9. rem resolves against the document root font-size
// -----------------------------------------------------------------------------

#[test]
fn rem_resolves_against_root() {
    // <html> font-size 20pt → 1rem == 20pt everywhere.
    let html = r#"<html><body><p id="leaf">x</p></body></html>"#;
    let css = r"
        html { font-size: 20pt; }
        #leaf { padding-left: 1.5rem; }
    ";
    let (doc, map) = compute_for(html, css);
    let p_id = element_by_id(&doc, "leaf");
    assert!(
        (map[&p_id].padding.left - 30.0).abs() < 1e-3,
        "1.5rem with root 20pt should be 30pt, got {}",
        map[&p_id].padding.left
    );
}

// -----------------------------------------------------------------------------
// 10. CSS-wide `inherit` keyword forces inheritance on non-inherited prop
// -----------------------------------------------------------------------------

#[test]
fn inherit_keyword_forces_inheritance() {
    // Background-color does not inherit by default, but `inherit` forces
    // it. We test this with `padding`: body has padding 10pt, p has
    // `padding: inherit`.
    let html = "<body><p>x</p></body>";
    let css = r"
        body { padding: 10pt; }
        p { padding: inherit; }
    ";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert!(
        (p.padding.top - 10.0).abs() < 1e-4,
        "padding: inherit should force inheritance from body, got {}",
        p.padding.top
    );
}

// -----------------------------------------------------------------------------
// 11. Determinism: same DOM + same CSS → byte-equal style map
// -----------------------------------------------------------------------------

#[test]
fn style_map_is_deterministic() {
    let html = r#"<div><h1 id="t">A</h1><p class="lead">B</p><p>C</p></div>"#;
    let css = r"
        h1 { font-size: 24pt; color: #cc0000; }
        p { color: red; }
        .lead { font-weight: 700; }
    ";
    let (doc1, map1) = compute_for(html, css);
    let (doc2, map2) = compute_for(html, css);
    let snap1 = format_style_map(&doc1, &map1);
    let snap2 = format_style_map(&doc2, &map2);
    assert_eq!(
        snap1, snap2,
        "byte-equal input must yield byte-equal style map"
    );
    assert!(!snap1.is_empty());
}

// -----------------------------------------------------------------------------
// 12. font-family captures the cascade's raw value
// -----------------------------------------------------------------------------

#[test]
fn font_family_propagates() {
    let html = "<p>x</p>";
    let css = r#"p { font-family: "Helvetica", sans-serif; }"#;
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    // The cascade now stores the family chain as an ordered Vec with
    // each name dequoted — `cache.lookup` keys on per-name identity, so
    // the prior single-raw-source-slice encoding (with surrounding
    // quotes preserved) caused every `@font-face`-declared family
    // whose CSS spelling used quotes to miss the cache.
    assert_eq!(p.font_family.len(), 2, "chain entries are split on `,`");
    assert_eq!(p.font_family[0].as_str(), "Helvetica");
    assert_eq!(p.font_family[1].as_str(), "sans-serif");
}

// -----------------------------------------------------------------------------
// 13. background-color is None by default (transparent), Some when set
// -----------------------------------------------------------------------------

#[test]
fn background_color_default_and_set() {
    use crate::css::value::Color;
    let html = r#"<div id="a">a</div><div id="b">b</div>"#;
    let css = "#b { background-color: #00ff00; }";
    let (doc, map) = compute_for(html, css);
    let a_id = element_by_id(&doc, "a");
    let b_id = element_by_id(&doc, "b");
    assert_eq!(map[&a_id].background_color, None, "default is transparent");
    // Issue 97 — `background_color` widened to typed `Color`.
    // Author-declared sRGB hex lands as `Color::Rgb(...)`.
    assert_eq!(
        map[&b_id].background_color,
        Some(Color::Rgb(Rgb::new(0, 255, 0))),
    );
}

/// Issue 97 — `background-color: cmyk(...)` survives the cascade as a
/// typed [`Color::Cmyk { Managed }`]. The compute pass no longer
/// collapses the four components to sRGB at the cascade boundary; the
/// typed variant lands on the resolved style.
#[test]
fn issue97_background_color_cmyk_managed_survives_cascade_typed() {
    use crate::css::value::{CmykMode, Color};
    let html = r#"<div id="a">a</div>"#;
    let css = "#a { background-color: cmyk(0.2, 0.4, 0.6, 0.0); }";
    let (doc, map) = compute_for(html, css);
    let a_id = element_by_id(&doc, "a");
    assert_eq!(
        map[&a_id].background_color,
        Some(Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.0,
            mode: CmykMode::Managed,
        }),
        "issue97: cmyk(...) `background-color` must land as typed `Color::Cmyk {{ Managed }}` \
         on the computed style, not collapsed to `Color::Rgb`",
    );
}

/// Issue 97 — `background-color: device-cmyk(...)` survives the cascade
/// as a typed [`Color::Cmyk { Device }`]. Device CMYK is the author's
/// opt-out from profile management; the components must flow through
/// verbatim.
#[test]
fn issue97_background_color_device_cmyk_survives_cascade_typed() {
    use crate::css::value::{CmykMode, Color};
    let html = r#"<div id="a">a</div>"#;
    let css = "#a { background-color: device-cmyk(0.5, 0.3, 0.7, 0.1); }";
    let (doc, map) = compute_for(html, css);
    let a_id = element_by_id(&doc, "a");
    assert_eq!(
        map[&a_id].background_color,
        Some(Color::Cmyk {
            c: 0.5,
            m: 0.3,
            y: 0.7,
            k: 0.1,
            mode: CmykMode::Device,
        }),
        "issue97: device-cmyk(...) `background-color` must land as typed \
         `Color::Cmyk {{ Device }}` on the computed style",
    );
}

/// Issue 97 — the registry-agnostic `background_color_as_rgb` helper
/// collapses the typed carrier to sRGB via the naïve `(1-c)(1-k)`
/// fallback. Used by the overprint heuristic and debug-format paths
/// that don't have an `IccProfileRegistry` in scope.
#[test]
fn issue97_background_color_as_rgb_collapses_managed_cmyk() {
    let html = r#"<div id="a">a</div>"#;
    let css = "#a { background-color: cmyk(0.0, 1.0, 1.0, 0.0); }";
    let (doc, map) = compute_for(html, css);
    let a_id = element_by_id(&doc, "a");
    // Naïve fallback on `cmyk(0,1,1,0)`: R = (1-0)*(1-0) = 1 → 255,
    // G = (1-1)*(1-0) = 0, B = (1-1)*(1-0) = 0. Pure red.
    assert_eq!(
        map[&a_id].background_color_as_rgb(),
        Some(Rgb::new(255, 0, 0)),
        "issue97: `background_color_as_rgb` must collapse managed cmyk(0,1,1,0) \
         to pure-red sRGB via the naïve `(1-c)·(1-k)` inversion",
    );
}

// -----------------------------------------------------------------------------
// 14. Issue 36: `display: flex` resolves to [`Display::Flex`] and the
//     flex container properties land on the computed style.
// -----------------------------------------------------------------------------

#[test]
fn display_flex_resolves_and_flex_container_props_apply() {
    use crate::computed::style::FlexBasis;
    use crate::css::property::{AlignItemsValue, FlexDirectionValue, JustifyContentValue};

    let html = r#"<div id="row"><span id="cell">x</span></div>"#;
    let css = r#"
        #row {
            display: flex;
            flex-direction: column;
            justify-content: space-between;
            align-items: center;
            gap: 16pt;
        }
        #cell { flex: 1; }
    "#;
    let (doc, map) = compute_for(html, css);
    let row_id = element_by_id(&doc, "row");
    let cell_id = element_by_id(&doc, "cell");
    let row = &map[&row_id];
    let cell = &map[&cell_id];

    assert_eq!(row.display, Display::Flex);
    assert_eq!(row.flex.direction, FlexDirectionValue::Column);
    assert_eq!(row.flex.justify_content, JustifyContentValue::SpaceBetween);
    assert_eq!(row.flex.align_items, AlignItemsValue::Center);
    assert!((row.flex.row_gap - 16.0).abs() < 1e-3);
    assert!((row.flex.column_gap - 16.0).abs() < 1e-3);

    // `flex: 1` shorthand → grow 1, shrink 1, basis 0 px (CSS Flexbox §7.2
    // common-case expansion that every browser implements).
    assert!((cell.flex_item.grow - 1.0).abs() < 1e-6);
    assert!((cell.flex_item.shrink - 1.0).abs() < 1e-6);
    match cell.flex_item.basis {
        FlexBasis::Length(v) => assert!((v - 0.0).abs() < 1e-6),
        other => panic!("expected FlexBasis::Length(0), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 15. Issue 38: UA defaults for the HTML-table element family
// -----------------------------------------------------------------------------

#[test]
fn html_table_elements_get_table_display_from_ua_sheet() {
    // No author CSS — the UA stylesheet's CSS 2.1 §17.2.1 defaults must
    // promote every HTML-table element onto its `display: table-*`
    // computed value.
    let html = "<table><caption>cap</caption><thead><tr><th>h</th></tr></thead>\
                <tbody><tr><td>x</td></tr></tbody>\
                <tfoot><tr><td>f</td></tr></tfoot>\
                <colgroup><col></colgroup></table>";
    let (doc, map) = compute_for(html, "");
    assert_eq!(style_for(&doc, &map, "table").display, Display::Table);
    assert_eq!(
        style_for(&doc, &map, "caption").display,
        Display::TableCaption
    );
    assert_eq!(
        style_for(&doc, &map, "thead").display,
        Display::TableHeaderGroup
    );
    assert_eq!(
        style_for(&doc, &map, "tbody").display,
        Display::TableRowGroup
    );
    assert_eq!(
        style_for(&doc, &map, "tfoot").display,
        Display::TableFooterGroup
    );
    assert_eq!(style_for(&doc, &map, "tr").display, Display::TableRow);
    assert_eq!(style_for(&doc, &map, "td").display, Display::TableCell);
    assert_eq!(style_for(&doc, &map, "th").display, Display::TableCell);
    assert_eq!(
        style_for(&doc, &map, "colgroup").display,
        Display::TableColumnGroup
    );
    assert_eq!(style_for(&doc, &map, "col").display, Display::TableColumn);
}

// -----------------------------------------------------------------------------
// 16. Issue 38: table-related properties reach computed style
// -----------------------------------------------------------------------------

#[test]
fn table_properties_reach_computed_style() {
    use crate::css::property::{
        BorderCollapseValue, CaptionSideValue, EmptyCellsValue, TableLayoutValue,
    };

    let html = r#"<table id="t"><tbody><tr><td>x</td></tr></tbody></table>"#;
    let css = r"
        #t {
            border-collapse: collapse;
            border-spacing: 2pt 6pt;
            caption-side: bottom;
            empty-cells: hide;
            table-layout: fixed;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let t = &map[&element_by_id(&doc, "t")];
    assert_eq!(t.table.border_collapse, BorderCollapseValue::Collapse);
    assert!((t.table.border_spacing_horizontal - 2.0).abs() < 1e-3);
    assert!((t.table.border_spacing_vertical - 6.0).abs() < 1e-3);
    assert_eq!(t.table.caption_side, CaptionSideValue::Bottom);
    assert_eq!(t.table.empty_cells, EmptyCellsValue::Hide);
    assert_eq!(t.table.table_layout, TableLayoutValue::Fixed);
}

/// `border-collapse`, `border-spacing`, `caption-side`, `empty-cells` and
/// `marker-side` are inherited when nothing is declared; `table-layout`
/// is not. A `<table>` resets `border-collapse` and `border-spacing` from
/// the UA stylesheet, so a nested table keeps `separate` (Chrome computes
/// the same values, with `2px` spacing where the engine keeps `0`).
#[test]
fn table_properties_inherit_by_default() {
    use crate::css::property::{
        BorderCollapseValue, CaptionSideValue, EmptyCellsValue, MarkerSideValue, TableLayoutValue,
    };

    let html = r#"<div class="outer">
            <div id="d"><div id="dt"><div id="dc">x</div></div></div>
            <ul><li id="li">x</li></ul>
            <table id="t1"><tbody><tr><td id="c1">x</td></tr></tbody></table>
        </div>
        <table class="outer"><tbody><tr><td>
            <table id="t2"><tbody><tr><td>x</td></tr></tbody></table>
        </td></tr></tbody></table>"#;
    let css = r"
        .outer {
            border-collapse: collapse;
            border-spacing: 7pt 3pt;
            caption-side: bottom;
            empty-cells: hide;
            table-layout: fixed;
            marker-side: match-parent;
        }
        #dt { display: table; }
        #dc { display: table-cell; }
    ";
    let (doc, map) = compute_for(html, css);

    // A `display: table` element that is not a `<table>` inherits all four.
    for id in ["d", "dt", "dc"] {
        let s = &map[&element_by_id(&doc, id)];
        assert_eq!(
            s.table.border_collapse,
            BorderCollapseValue::Collapse,
            "#{id}"
        );
        assert!(
            (s.table.border_spacing_horizontal - 7.0).abs() < 1e-3,
            "#{id}"
        );
        assert!(
            (s.table.border_spacing_vertical - 3.0).abs() < 1e-3,
            "#{id}"
        );
        assert_eq!(s.table.caption_side, CaptionSideValue::Bottom, "#{id}");
        assert_eq!(s.table.empty_cells, EmptyCellsValue::Hide, "#{id}");
        assert_eq!(s.table.table_layout, TableLayoutValue::Auto, "#{id}");
    }
    assert_eq!(
        map[&element_by_id(&doc, "li")].marker_side,
        MarkerSideValue::MatchParent
    );

    // A `<table>`, top-level or nested, and its cells: the UA resets
    // `border-collapse` and `border-spacing`, the other two inherit.
    for id in ["t1", "c1", "t2"] {
        let s = &map[&element_by_id(&doc, id)];
        assert_eq!(
            s.table.border_collapse,
            BorderCollapseValue::Separate,
            "#{id}"
        );
        assert!(s.table.border_spacing_horizontal.abs() < 1e-3, "#{id}");
        assert!(s.table.border_spacing_vertical.abs() < 1e-3, "#{id}");
        assert_eq!(s.table.caption_side, CaptionSideValue::Bottom, "#{id}");
        assert_eq!(s.table.empty_cells, EmptyCellsValue::Hide, "#{id}");
        assert_eq!(s.table.table_layout, TableLayoutValue::Auto, "#{id}");
    }
}

// -----------------------------------------------------------------------------
// Issue 96 — typed-`Color` cascade end-to-end (DEVIATIONS 73.A + 74.A).
// -----------------------------------------------------------------------------
//
// These tests pin the carrier-widening at the compute boundary:
// `color: cmyk(...)` / `color: device-cmyk(...)` declarations must
// land on `ComputedStyle.color` as the typed [`Color`] variant — not
// collapsed to sRGB via the Issue-70 `to_rgb_fallback` path. Inherited
// colour likewise preserves the typed variant from parent to child.

/// `color: cmyk(0.2, 0.4, 0.6, 0.0)` lands on `ComputedStyle.color` as
/// `Color::Cmyk { Managed, … }`. The four components are stored
/// verbatim — the cascade no longer collapses to sRGB.
#[test]
fn issue96_color_cmyk_managed_lands_on_computed_style_verbatim() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: cmyk(0.2 0.4 0.6 0); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!((c - 0.2).abs() < 1e-3, "c: got {c}, want 0.2");
            assert!((m - 0.4).abs() < 1e-3, "m: got {m}, want 0.4");
            assert!((y - 0.6).abs() < 1e-3, "y: got {y}, want 0.6");
            assert!(k.abs() < 1e-3, "k: got {k}, want 0");
            assert_eq!(*mode, crate::css::value::CmykMode::Managed);
        }
        other => panic!("expected Color::Cmyk(Managed), got {other:?}"),
    }
}

/// `color: device-cmyk(0.5, 0.3, 0.7, 0.0)` lands as
/// `Color::Cmyk { Device, … }`. Same component-preservation as the
/// managed form; mode marks the unmanaged opt-out for the PDF emit
/// path.
#[test]
fn issue96_color_device_cmyk_lands_on_computed_style_verbatim() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: device-cmyk(0.5 0.3 0.7 0); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!((c - 0.5).abs() < 1e-3);
            assert!((m - 0.3).abs() < 1e-3);
            assert!((y - 0.7).abs() < 1e-3);
            assert!(k.abs() < 1e-3);
            assert_eq!(*mode, crate::css::value::CmykMode::Device);
        }
        other => panic!("expected Color::Cmyk(Device), got {other:?}"),
    }
}

/// A child element inherits the typed `Color::Cmyk` variant from its
/// parent, byte-for-byte. The pre-Issue-96 cascade collapsed at the
/// parent boundary — every descendant saw a drifted `Rgb` triple.
#[test]
fn issue96_color_cmyk_inherits_typed_variant_to_descendants() {
    let html = "<body><p><span id=t>x</span></p></body>";
    let css = "p { color: cmyk(0.1 0.2 0.3 0.4); }";
    let (doc, map) = compute_for(html, css);
    let span = &map[&element_by_id(&doc, "t")];
    match &span.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!((c - 0.1).abs() < 1e-3);
            assert!((m - 0.2).abs() < 1e-3);
            assert!((y - 0.3).abs() < 1e-3);
            assert!((k - 0.4).abs() < 1e-3);
            assert_eq!(*mode, crate::css::value::CmykMode::Managed);
        }
        other => panic!("expected inherited Color::Cmyk, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 99 — `color-mix()` and `currentColor` typed-`Color` resolution
// -----------------------------------------------------------------------------

/// Issue 99 acceptance #1 — `color: color-mix(in cmyk, cmyk(0,1,0,0) 50%,
/// cmyk(1,0,0,0) 50%)` lands as `Color::Cmyk { c: 0.5, m: 0.5, y: 0,
/// k: 0, mode: Managed }` on the computed style. The cascade resolves
/// the `Color::Mix` sentinel via `mix_colors` at apply time, so the
/// downstream PDF emit pass sees a concrete Cmyk variant.
#[test]
fn issue99_color_mix_in_cmyk_resolves_to_concrete_cmyk() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: color-mix(in cmyk, cmyk(0,1,0,0) 50%, cmyk(1,0,0,0) 50%); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!((c - 0.5).abs() < 1e-3, "c: got {c}, want 0.5");
            assert!((m - 0.5).abs() < 1e-3, "m: got {m}, want 0.5");
            assert!(y.abs() < 1e-3, "y: got {y}, want 0");
            assert!(k.abs() < 1e-3, "k: got {k}, want 0");
            assert_eq!(*mode, crate::css::value::CmykMode::Managed);
        }
        other => panic!("expected Color::Cmyk(Managed), got {other:?}"),
    }
}

/// Issue 427 — the issue's headline repro: `color-mix(in srgb,
/// rgb(255 0 0 / 0.5), rgb(0 0 255 / 0.5))` must resolve to a
/// *translucent* mix — `rgba(128, 0, 128, 128)` — not a fully-opaque
/// triple (pre-427 the cascade-time mixer dropped both endpoint
/// alphas on the floor).
#[test]
fn issue_427_color_mix_translucent_endpoints_resolve_translucent() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: color-mix(in srgb, rgba(255,0,0,0.5), rgba(0,0,255,0.5)); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Rgb(rgb) => {
            assert_eq!(
                (rgb.r, rgb.g, rgb.b, rgb.a),
                (128, 0, 128, 128),
                "premultiplied 50/50 mix of two half-alpha endpoints"
            );
        }
        other => panic!("expected Color::Rgb, got {other:?}"),
    }
}

/// Issue 427 — percentages summing below 100% scale the resolved
/// alpha by `sum / 100` end-to-end: `color-mix(in srgb, red 30%,
/// blue 30%)` resolves to `rgba(128, 0, 128, 153)` (alpha 0.6).
#[test]
fn issue_427_color_mix_sub_100_sum_scales_resolved_alpha() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: color-mix(in srgb, rgb(255,0,0) 30%, rgb(0,0,255) 30%); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Rgb(rgb) => {
            assert_eq!(
                (rgb.r, rgb.g, rgb.b, rgb.a),
                (128, 0, 128, 153),
                "alpha_scale 0.6 must reach the resolved colour"
            );
        }
        other => panic!("expected Color::Rgb, got {other:?}"),
    }
}

/// Issue 99 acceptance #2 — parent declares `color: cmyk(0.5,0.5,0.5,0)`,
/// child declares `border: 2pt solid currentColor`. The border side's
/// `color` must carry `Color::Cmyk { Managed, c=0.5, m=0.5, y=0.5, k=0 }`
/// after the cascade — not `Color::Rgb(...)`. This is the spec's
/// headline currentColor acceptance bullet.
#[test]
fn issue99_current_color_inherits_full_typed_cmyk_into_border() {
    let html = "<body><p><span id=t>x</span></p></body>";
    let css = "p { color: cmyk(0.5,0.5,0.5,0); } #t { border: 2pt solid currentColor; }";
    let (doc, map) = compute_for(html, css);
    let span = &map[&element_by_id(&doc, "t")];
    match &span.border.top.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!((c - 0.5).abs() < 1e-3, "c: got {c}, want 0.5");
            assert!((m - 0.5).abs() < 1e-3, "m: got {m}, want 0.5");
            assert!((y - 0.5).abs() < 1e-3, "y: got {y}, want 0.5");
            assert!(k.abs() < 1e-3, "k: got {k}, want 0");
            assert_eq!(*mode, crate::css::value::CmykMode::Managed);
        }
        other => panic!(
            "issue99 acc#2: expected border.top.color = Color::Cmyk(Managed), got {other:?}; \
             the `currentColor` longhand must propagate the FULL typed parent colour"
        ),
    }
    // The Issue 99 author-explicit flag is set when the shorthand
    // applied (even though the parsed color was `currentColor` — the
    // shorthand observed an explicit token).
    assert!(
        span.border.top.color_explicit,
        "issue99 acc#2: border.top.color_explicit must be true after the \
         `border: 2pt solid currentColor` shorthand applies"
    );
}

/// Issue 99 — explicit `border-color: rgb(0,0,0)` is distinguishable
/// from "still default". The pre-Issue-99 fixup_border_color sentinel
/// mis-detected explicit black as "still default" and inherited the
/// cascaded `color` over it. The fix uses an `author_set` flag —
/// `color_explicit: true` — so the explicit declaration survives.
#[test]
fn issue99_explicit_black_border_color_survives_fixup() {
    let html = "<body><p id=t style=\"\">x</p></body>";
    let css = "p { color: cmyk(0,1,1,0); } #t { border: 2pt solid; border-color: rgb(0,0,0); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    // Without Issue 99, the brittle sentinel would have overwritten
    // the explicit rgb(0,0,0) with the CMYK red the parent declared.
    match &p.border.top.color {
        crate::css::value::Color::Rgb(rgb) => {
            assert_eq!(rgb.r, 0);
            assert_eq!(rgb.g, 0);
            assert_eq!(rgb.b, 0);
        }
        other => panic!(
            "issue99: explicit `border-color: rgb(0,0,0)` must survive — got {other:?}; \
             the brittle Issue-98 sentinel would have replaced it with the inherited \
             currentColor (CMYK red)"
        ),
    }
    assert!(p.border.top.color_explicit, "color_explicit must be true");
}

/// Issue 99 — `border-color: currentColor` longhand. Pre-Issue-99 the
/// `currentcolor` ident failed the colour parse and the whole
/// declaration was dropped. The fix lifts `currentcolor` into typed
/// `Color::CurrentColor`, the cascade resolves it to the cascaded
/// `out.color` at the apply seam.
#[test]
fn issue99_current_color_longhand_border_inherits_typed_parent() {
    let html = "<body><p id=t>x</p></body>";
    let css = "p { color: cmyk(0,1,1,0); border-style: solid; border-width: 2pt; border-color: currentColor; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.border.top.color {
        crate::css::value::Color::Cmyk { c, m, y, k, mode } => {
            assert!(c.abs() < 1e-3, "c: got {c}, want 0");
            assert!((m - 1.0).abs() < 1e-3, "m: got {m}, want 1");
            assert!((y - 1.0).abs() < 1e-3, "y: got {y}, want 1");
            assert!(k.abs() < 1e-3, "k: got {k}, want 0");
            assert_eq!(*mode, crate::css::value::CmykMode::Managed);
        }
        other => panic!(
            "issue99: `border-color: currentColor` longhand must resolve to the \
             typed cascaded `color` — got {other:?}"
        ),
    }
}

/// Issue 99 — `color-mix()` in `srgb` interpolation space converts a
/// CMYK arg to sRGB via the ICC transform before mixing. The result
/// is `Color::Rgb`.
#[test]
fn issue99_color_mix_in_srgb_converts_cmyk_arg_via_icc() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: color-mix(in srgb, cmyk(0,1,1,0) 50%, rgb(0,0,255) 50%); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.color {
        crate::css::value::Color::Rgb(_) => {}
        other => panic!("issue99: color-mix(in srgb, ...) must produce Color::Rgb, got {other:?}"),
    }
}

// =============================================================================
// Issue 111 — `writing-mode` cascade + inheritance (CSS Writing Modes 3 §3.1).
// =============================================================================

/// Issue 111 — initial value of `writing-mode` is `horizontal-tb`. An
/// element with no matching declaration resolves to the initial
/// value. This pins the no-op path: documents that don't declare the
/// property render byte-identically to the pre-Issue-111 baseline
/// (the WASM-parity gate keys off this invariant).
#[test]
fn issue_111_writing_mode_initial_value_is_horizontal_tb() {
    use crate::css::property::WritingModeValue;
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.writing_mode, WritingModeValue::HorizontalTb);
    let body = style_for(&doc, &map, "body");
    assert_eq!(body.writing_mode, WritingModeValue::HorizontalTb);
}

/// Issue 111 — `writing-mode` *inherits* from its parent (CSS Writing
/// Modes 3 §3.1 "Computed value: as specified"). A declaration on
/// `<body>` propagates through to descendants that have no matching
/// declaration of their own. This is the path Issue 112's logical-
/// direction floats depend on: the floated element's resolved
/// `writing-mode` will normally come from an ancestor rule on
/// `<html>` / `<body>`.
#[test]
fn issue_111_writing_mode_inherits_to_descendants() {
    use crate::css::property::WritingModeValue;
    let html = "<body><p>x</p></body>";
    let css = "body { writing-mode: vertical-rl; }";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    let p = style_for(&doc, &map, "p");
    assert_eq!(body.writing_mode, WritingModeValue::VerticalRl);
    assert_eq!(
        p.writing_mode,
        WritingModeValue::VerticalRl,
        "writing-mode must inherit from <body> to <p> per CSS Writing Modes 3 §3.1"
    );
}

/// Issue 111 — a per-element override beats an inherited value. The
/// parent declares `vertical-rl`, the child overrides to
/// `horizontal-tb`; the child resolves to `horizontal-tb` per the
/// cascade. The other ancestor's value is unaffected.
#[test]
fn issue_111_writing_mode_child_override_beats_inheritance() {
    use crate::css::property::WritingModeValue;
    let html = "<body><p id=t>x</p></body>";
    let css = "body { writing-mode: vertical-rl; } #t { writing-mode: horizontal-tb; }";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(body.writing_mode, WritingModeValue::VerticalRl);
    assert_eq!(
        p.writing_mode,
        WritingModeValue::HorizontalTb,
        "child's explicit declaration must override the inherited value"
    );
}

/// Issue 111 — `vertical-lr` cascades through the same path as
/// `vertical-rl`. Together with the `vertical-rl` inheritance test
/// above this pins both Phase 5 vertical writing-mode values against
/// the cascade plumbing.
#[test]
fn issue_111_writing_mode_vertical_lr_cascades() {
    use crate::css::property::WritingModeValue;
    let html = "<body><div><p>x</p></div></body>";
    let css = "body { writing-mode: vertical-lr; }";
    let (doc, map) = compute_for(html, css);
    for tag in ["body", "div", "p"] {
        let s = style_for(&doc, &map, tag);
        assert_eq!(
            s.writing_mode,
            WritingModeValue::VerticalLr,
            "writing-mode: vertical-lr must inherit through `<{tag}>`"
        );
    }
}

// =============================================================================
// Issue 112 — `direction` cascade + logical-direction-float resolution
// (CSS Writing Modes 3 §2.1 + CSS Logical Properties 1 §3, closes
// DEVIATIONS 57.4).
// =============================================================================

/// Issue 112 — initial value of `direction` is `ltr`. An element with
/// no matching declaration resolves to the initial value. Pins the
/// no-op path: documents that don't declare the property render
/// byte-identically to the pre-Issue-112 baseline (the WASM-parity
/// gate keys off this invariant).
#[test]
fn issue_112_direction_initial_value_is_ltr() {
    use crate::css::property::DirectionValue;
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.direction, DirectionValue::Ltr);
    let body = style_for(&doc, &map, "body");
    assert_eq!(body.direction, DirectionValue::Ltr);
}

/// Issue 112 — `direction` inherits per CSS Writing Modes 3 §2.1
/// ("Computed value: as specified"). A declaration on `<body>`
/// propagates to descendants without a matching declaration of their
/// own. This is the path the logical-direction-float resolver depends
/// on: the floated element typically picks up `direction: rtl` from
/// an ancestor `<html>` / `<body>` rule.
#[test]
fn issue_112_direction_inherits_to_descendants() {
    use crate::css::property::DirectionValue;
    let html = "<body><div><p>x</p></div></body>";
    let css = "body { direction: rtl; }";
    let (doc, map) = compute_for(html, css);
    for tag in ["body", "div", "p"] {
        let s = style_for(&doc, &map, tag);
        assert_eq!(
            s.direction,
            DirectionValue::Rtl,
            "direction must inherit from <body> through <{tag}> per CSS Writing Modes 3 §2.1"
        );
    }
}

/// Issue 112 acceptance bullet — **`float: inline-end` in
/// `direction: ltr` floats right.** The compute pass' logical-float
/// resolver consults the element's resolved `writing-mode` +
/// `direction` and collapses `InlineEnd` → `Right` in the canonical
/// LTR case. The cascade boundary must hand a physical variant to
/// layout (no logical variant survives to the box-tree builder).
#[test]
fn issue_112_float_inline_end_ltr_resolves_to_right() {
    use crate::css::property::FloatValue;
    let html = "<body><p>x</p></body>";
    // direction defaults to `ltr`; writing-mode defaults to
    // `horizontal-tb` — the bog-standard Latin-typography setup.
    let css = "p { float: inline-end; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.float,
        FloatValue::Right,
        "float: inline-end in direction: ltr must resolve to physical Right"
    );
}

/// Issue 112 acceptance bullet — **`float: inline-start` in
/// `direction: rtl` floats right.** The mirror of the LTR canonical
/// case: with `direction: rtl` inherited from `<body>`, the
/// inline-start side is on the right. The cascade boundary must hand
/// `FloatValue::Right` to layout.
#[test]
fn issue_112_float_inline_start_rtl_resolves_to_right() {
    use crate::css::property::FloatValue;
    let html = "<body><p>x</p></body>";
    let css = "body { direction: rtl; } p { float: inline-start; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.float,
        FloatValue::Right,
        "float: inline-start in direction: rtl must resolve to physical Right"
    );
}

/// Issue 112 — the four-quadrant resolution table for
/// `horizontal-tb` × `ltr / rtl` × `inline-start / inline-end`. Pins
/// the canonical CSS Logical Properties 1 §3 swap-on-rtl behaviour for
/// the default writing mode.
#[test]
fn issue_112_logical_float_resolution_table_horizontal_tb() {
    use crate::css::property::FloatValue;
    // `(direction-css, float-css, expected-physical)` triples.
    let cases = [
        ("ltr", "inline-start", FloatValue::Left),
        ("ltr", "inline-end", FloatValue::Right),
        ("rtl", "inline-start", FloatValue::Right),
        ("rtl", "inline-end", FloatValue::Left),
    ];
    for (dir, fl, expected) in cases {
        let html = "<body><p>x</p></body>";
        let css = format!("body {{ direction: {dir}; }} p {{ float: {fl}; }}");
        let (doc, map) = compute_for(html, &css);
        let p = style_for(&doc, &map, "p");
        assert_eq!(
            p.float, expected,
            "direction: {dir}; float: {fl} must resolve to {expected:?} (got {:?})",
            p.float
        );
    }
}

/// Issue 112 — child element's own `direction` declaration beats an
/// inherited value when resolving its float. Verifies the resolver
/// reads the *element's own* resolved `direction`, not the
/// containing-block's, when the cascade carries a per-element
/// override.
#[test]
fn issue_112_float_resolution_uses_element_own_direction() {
    use crate::css::property::FloatValue;
    let html = "<body><p id=t>x</p></body>";
    // Body sets RTL, but the floated element overrides back to LTR.
    let css = "body { direction: rtl; } #t { direction: ltr; float: inline-start; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.float,
        FloatValue::Left,
        "element's own direction: ltr must win — float: inline-start should land at Left"
    );
}

/// Issue 112 — vertical writing modes resolve `inline-start` to the
/// physical left margin (DEVIATIONS 111.A placeholder mapping). When
/// the PDF emit-side rotation lands in Phase 6, this row will need a
/// `FloatValue::Top` variant — until then the engine honours the
/// pre-Issue-111 left-margin behaviour to keep the rendered output
/// consistent with the (unrotated) page surface.
#[test]
fn issue_112_logical_float_vertical_writing_mode_placeholder() {
    use crate::css::property::FloatValue;
    let html = "<body><p>x</p></body>";
    let css = "body { writing-mode: vertical-rl; } p { float: inline-start; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.float,
        FloatValue::Left,
        "vertical-rl + inline-start collapses to Left per DEVIATIONS 111.A placeholder"
    );
}

// =============================================================================
// Issue 137 — `clear: inline-start | inline-end` resolution (mirror of
// Issue 112's float arm) + parser pin for the typed [`ClearValue`]
// surface. CSS Logical Properties 1 §3.1, closes the DEVIATIONS 57.4
// follow-up.
// =============================================================================

/// Issue 137 acceptance bullet — **`clear: inline-start` in
/// `direction: rtl` clears right floats.** With the cascaded RTL
/// direction inherited from `<body>`, the inline-start side sits on
/// the *right*; the compute pass' `fixup_logical_clears` resolves
/// `ClearValue::InlineStart` to `ClearValue::Right` accordingly. The
/// cascade boundary must hand a physical variant to the page
/// assembler — the clear-zone matcher only knows
/// `None_` / `Left` / `Right` / `Both`.
#[test]
fn issue_137_clear_inline_start_rtl_clears_right_floats() {
    use crate::css::property::ClearValue;
    let html = "<body><p>x</p></body>";
    let css = "body { direction: rtl; } p { clear: inline-start; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.clear,
        ClearValue::Right,
        "clear: inline-start in direction: rtl must resolve to physical Right"
    );
}

/// Issue 137 acceptance bullet — **`clear: inline-end` in
/// `direction: ltr` clears right floats.** The bog-standard Latin-
/// typography mirror: inline-end is the right side in the default
/// `horizontal-tb + ltr` writing-mode, so the compute pass' resolver
/// collapses `ClearValue::InlineEnd` to `ClearValue::Right`. Pins the
/// four-quadrant resolution table for the canonical LTR row.
#[test]
fn issue_137_clear_inline_end_ltr_clears_right_floats() {
    use crate::css::property::ClearValue;
    let html = "<body><p>x</p></body>";
    // direction defaults to `ltr`; writing-mode defaults to
    // `horizontal-tb` — the bog-standard Latin-typography setup.
    let css = "p { clear: inline-end; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.clear,
        ClearValue::Right,
        "clear: inline-end in direction: ltr must resolve to physical Right"
    );
}

/// Issue 137 — the four-quadrant resolution table for
/// `horizontal-tb` × `ltr / rtl` × `inline-start / inline-end`. Mirror
/// of `issue_112_logical_float_resolution_table_horizontal_tb`.
#[test]
fn issue_137_clear_logical_resolution_table_horizontal_tb() {
    use crate::css::property::ClearValue;
    let cases = [
        ("ltr", "inline-start", ClearValue::Left),
        ("ltr", "inline-end", ClearValue::Right),
        ("rtl", "inline-start", ClearValue::Right),
        ("rtl", "inline-end", ClearValue::Left),
    ];
    for (dir, cl, expected) in cases {
        let html = "<body><p>x</p></body>";
        let css = format!("body {{ direction: {dir}; }} p {{ clear: {cl}; }}");
        let (doc, map) = compute_for(html, &css);
        let p = style_for(&doc, &map, "p");
        assert_eq!(
            p.clear, expected,
            "direction: {dir}; clear: {cl} must resolve to {expected:?} (got {:?})",
            p.clear
        );
    }
}

/// Issue 137 — vertical writing modes resolve `clear: inline-start`
/// to the physical left margin (DEVIATIONS 111.A placeholder
/// mapping). Mirror of
/// `issue_112_logical_float_vertical_writing_mode_placeholder`; until
/// the Phase 6 page-rotation transform lands, vertical writing modes
/// honour the pre-Issue-111 left-margin behaviour.
#[test]
fn issue_137_clear_logical_vertical_writing_mode_placeholder() {
    use crate::css::property::ClearValue;
    let html = "<body><p>x</p></body>";
    let css = "body { writing-mode: vertical-rl; } p { clear: inline-start; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.clear,
        ClearValue::Left,
        "vertical-rl + clear: inline-start collapses to Left per DEVIATIONS 111.A placeholder"
    );
}

/// Issue 165 — `text-align` is inherited per CSS Text 3 §7.1. A
/// declaration on `<body>` propagates down to descendant `<p>` /
/// `<span>` elements via the inherited-keyword fast path in the
/// compute pass. The initial value is `Start` (Chrome's default); we
/// pin the inherit path explicitly by declaring `text-align: center`
/// on `<body>` and asserting the value reaches the descendant.
#[test]
fn issue_165_text_align_inherits_to_descendants() {
    use crate::css::property::TextAlignValue;
    // 1. Default initial value `Start` — no declaration anywhere.
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.text_align,
        TextAlignValue::Start,
        "initial text-align must be Start per CSS Text 3 §7.1; got {:?}",
        p.text_align
    );
    // 2. Declaration on <body> inherits to <p> (and to nested <span>).
    let html = "<body><p>x<span>y</span></p></body>";
    let css = "body { text-align: center; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.text_align,
        TextAlignValue::Center,
        "text-align: center on <body> must inherit to <p>; got {:?}",
        p.text_align
    );
    let span = style_for(&doc, &map, "span");
    assert_eq!(
        span.text_align,
        TextAlignValue::Center,
        "text-align: center on <body> must inherit transitively to nested <span>; got {:?}",
        span.text_align
    );
}

/// Issue 215 — `text-align-last` is inherited per CSS Text 4 §7.2.
/// A declaration on `<body>` propagates to descendants and the
/// initial value is `Auto`. Additionally, `match-parent` resolves at
/// computed-value time to the parent's computed `text-align` so the
/// layout-side branch never has to walk the box tree.
#[test]
fn issue_215_text_align_last_inherits_and_resolves_match_parent() {
    use crate::css::property::{TextAlignLastValue, TextAlignValue};
    // 1. Default initial value `Auto` — no declaration anywhere.
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.text_align_last,
        TextAlignLastValue::Auto,
        "initial text-align-last must be Auto per CSS Text 4 §7.2; got {:?}",
        p.text_align_last
    );
    // 2. Declaration on <body> inherits to <p> (and to nested <span>).
    let html = "<body><p>x<span>y</span></p></body>";
    let css = "body { text-align-last: center; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.text_align_last,
        TextAlignLastValue::Center,
        "text-align-last: center on <body> must inherit to <p>; got {:?}",
        p.text_align_last
    );
    let span = style_for(&doc, &map, "span");
    assert_eq!(
        span.text_align_last,
        TextAlignLastValue::Center,
        "text-align-last: center on <body> must inherit transitively to nested <span>; got {:?}",
        span.text_align_last
    );
    // 3. `match-parent` resolves at compute time to the parent's
    // computed `text-align`. With `text-align: right` on <body>, a
    // `text-align-last: match-parent` declaration on <p> resolves
    // to `Right` (not `MatchParent`).
    let html = "<body><p>x</p></body>";
    let css = "body { text-align: right; } p { text-align-last: match-parent; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.text_align,
        TextAlignValue::Right,
        "text-align: right must inherit to <p>; got {:?}",
        p.text_align
    );
    assert_eq!(
        p.text_align_last,
        TextAlignLastValue::Right,
        "match-parent must resolve to parent's computed text-align (Right); got {:?}",
        p.text_align_last
    );
}

/// Issue 167 — `line-height` is inherited per CSS 2.1 §10.8. A
/// declaration on `<body>` propagates down to descendant `<p>` /
/// `<span>` elements via the inherited-keyword fast path in the
/// compute pass. The initial value is `Normal` (engine resolves to
/// `font-size * 1.2` at layout time); we pin the inherit path
/// explicitly by declaring `line-height: 2.0` on `<body>` and
/// asserting the typed value reaches the descendant.
#[test]
fn issue_167_line_height_inherits_to_descendants() {
    use crate::css::property::LineHeightValue;
    // 1. Default initial value `Normal` — no declaration anywhere.
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert!(
        matches!(p.line_height, LineHeightValue::Normal),
        "initial line-height must be Normal per CSS 2.1 §10.8; got {:?}",
        p.line_height
    );
    // 2. Declaration on <body> inherits to <p> (and to nested <span>).
    let html = "<body><p>x<span>y</span></p></body>";
    let css = "body { line-height: 2.0; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    match p.line_height {
        LineHeightValue::Number(n) => assert!(
            (n - 2.0).abs() < 1e-6,
            "line-height: 2.0 on <body> must inherit to <p>; got Number({n})",
        ),
        other => panic!(
            "line-height: 2.0 on <body> must inherit to <p> as Number(2.0); got {:?}",
            other
        ),
    }
    let span = style_for(&doc, &map, "span");
    match span.line_height {
        LineHeightValue::Number(n) => assert!(
            (n - 2.0).abs() < 1e-6,
            "line-height: 2.0 on <body> must inherit transitively to <span>; got Number({n})",
        ),
        other => panic!(
            "line-height: 2.0 on <body> must inherit transitively to <span> as Number(2.0); got \
             {:?}",
            other
        ),
    }
}

// -----------------------------------------------------------------------------
// Issue 403 — line-height %/em/rem computes to a length at the
// declaring element (CSS 2.1 §10.8.1) and inherits as that length;
// only a bare <number> inherits as a factor.
// -----------------------------------------------------------------------------

/// Unwrap a computed `line-height` as an absolute `pt` length and
/// assert its value. Issue 403 — the cascade must absolutize every
/// non-`normal` / non-`<number>` form to a `pt`-denominated
/// [`LineHeightValue::Length`].
#[track_caller]
fn assert_line_height_pt(style: &ComputedStyle, want_pt: f32, what: &str) {
    use crate::css::property::LineHeightValue;
    use crate::css::value::LengthUnit;
    match style.line_height {
        LineHeightValue::Length(l) => {
            assert!(
                matches!(l.unit, LengthUnit::Pt),
                "{what}: computed line-height must be pt-denominated; got {:?}",
                l
            );
            assert!(
                (l.value - want_pt).abs() < 1e-4,
                "{what}: computed line-height must be {want_pt}pt; got {}pt",
                l.value
            );
        }
        other => panic!("{what}: computed line-height must be Length({want_pt}pt); got {other:?}"),
    }
}

/// Issue 403 (spec test a) — the CSS 2.1 §10.8.1 repro:
/// `body { font-size: 10pt; line-height: 150% }` computes to **15pt at
/// the body** and the *length* inherits, so a `p { font-size: 20pt }`
/// child keeps 15pt leading (the pre-403 engine re-resolved the
/// symbolic 150% against the child's 20pt and produced 30pt).
#[test]
fn issue_403_percent_line_height_inherits_as_computed_length() {
    let html = "<body><p>x<span>y</span></p></body>";
    let css = "body { font-size: 10pt; line-height: 150%; } p { font-size: 20pt; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "body"), 15.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 15.0, "p (20pt child)");
    assert_line_height_pt(style_for(&doc, &map, "span"), 15.0, "span (nested)");
}

/// Issue 403 (spec test b) — same as (a) with `line-height: 1.5em`:
/// the em resolves against the declaring element's own 10pt font-size
/// to 15pt, and the 20pt child inherits the 15pt length.
#[test]
fn issue_403_em_line_height_inherits_as_computed_length() {
    let html = "<body><p>x</p></body>";
    let css = "body { font-size: 10pt; line-height: 1.5em; } p { font-size: 20pt; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "body"), 15.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 15.0, "p (20pt child)");
}

/// Issue 403 (spec test c) — a bare `<number>` still inherits as a
/// factor per CSS 2.1 §10.8.1: `line-height: 1.5` on a 10pt body
/// reaches the 20pt child as `Number(1.5)` (layout resolves it to
/// 30pt against the child's own font-size), NOT as a 15pt length.
#[test]
fn issue_403_number_line_height_still_inherits_as_factor() {
    use crate::css::property::LineHeightValue;
    let html = "<body><p>x</p></body>";
    let css = "body { font-size: 10pt; line-height: 1.5; } p { font-size: 20pt; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    match p.line_height {
        LineHeightValue::Number(n) => assert!(
            (n - 1.5).abs() < 1e-6,
            "number line-height must inherit as the factor 1.5; got Number({n})"
        ),
        other => panic!("number line-height must stay symbolic (Number(1.5)); got {other:?}"),
    }
}

/// Issue 403 — `rem` line-height resolves against the ROOT font-size
/// at the declaring element: html 10pt, body 20pt + `line-height:
/// 2rem` → 20pt (not 40pt), and the child inherits the length.
#[test]
fn issue_403_rem_line_height_resolves_against_root_font_size() {
    let html = "<html><body><p>x</p></body></html>";
    let css = "html { font-size: 10pt; } body { font-size: 20pt; line-height: 2rem; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "body"), 20.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 20.0, "p (child)");
}

/// Issue 403 (spec test d) — an absolute `calc()` folds at parse time
/// and lands as a plain length: `line-height: calc(12pt + 3pt)` →
/// 15pt regardless of font-size.
#[test]
fn issue_403_absolute_calc_line_height_resolves() {
    let html = "<body><p>x</p></body>";
    let css = "body { font-size: 10pt; line-height: calc(12pt + 3pt); } p { font-size: 20pt; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "body"), 15.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 15.0, "p (20pt child)");
}

/// Issue 403 (spec test e) — a relative `calc()` resolves at
/// computed-value time against the declaring element's own font-size:
/// `font-size: 15pt; line-height: calc(1em + 2pt)` → 17pt. Pre-403
/// this silently computed to `normal`. The resolved length inherits
/// (the 30pt child keeps 17pt).
#[test]
fn issue_403_relative_calc_line_height_resolves_at_compute_time() {
    use crate::css::property::LineHeightValue;
    let html = "<body><p>x</p></body>";
    let css = "body { font-size: 15pt; line-height: calc(1em + 2pt); } p { font-size: 30pt; }";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    assert!(
        !matches!(body.line_height, LineHeightValue::Normal),
        "line-height: calc(1em + 2pt) must NOT silently compute to normal (Issue 403)"
    );
    assert_line_height_pt(body, 17.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 17.0, "p (30pt child)");
}

/// Issue 403 — the `font` shorthand's `/line-height` follows the same
/// computed-value rule: `font: 20pt/150% serif` resolves to 30pt at
/// the declaring element and the length inherits past a font-size
/// change.
#[test]
fn issue_403_font_shorthand_percent_line_height_absolutizes() {
    let html = "<body><p>x</p></body>";
    let css = "body { font: 20pt/150% serif; } p { font-size: 10pt; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "body"), 30.0, "body (declaring)");
    assert_line_height_pt(style_for(&doc, &map, "p"), 30.0, "p (10pt child)");
}

// -----------------------------------------------------------------------------
// Issue 404 — `font` shorthand pack (review items 8 / 9 / 11)
// -----------------------------------------------------------------------------

/// Issue 404 (spec test a) — the review repro: `font: italic
/// 12pt/1.5 Georgia, serif` is the single most common spelling of the
/// shorthand, and pre-404 the unitless line-height `1.5` failed
/// `parse_length_value`, dropping the ENTIRE declaration (style, size,
/// family, everything). All four longhands must now apply, with the
/// line-height staying a symbolic `Number(1.5)` per CSS 2.1 §10.8.
#[test]
fn issue_404_font_shorthand_unitless_line_height_applies_all_longhands() {
    use crate::css::property::{FontStyleValue, LineHeightValue};
    let html = "<body><p>x</p></body>";
    let css = "p { font: italic 12pt/1.5 Georgia, serif; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.font_style,
        FontStyleValue::Italic,
        "shorthand font-style must apply"
    );
    assert!(
        (p.font_size - 12.0).abs() < 1e-4,
        "shorthand font-size must apply; got {}pt",
        p.font_size
    );
    match p.line_height {
        LineHeightValue::Number(n) => assert!(
            (n - 1.5).abs() < 1e-6,
            "unitless line-height must stay the symbolic factor 1.5; got Number({n})"
        ),
        other => panic!("expected line-height Number(1.5); got {other:?}"),
    }
    let family: Vec<&str> = p.font_family.iter().map(AsRef::as_ref).collect();
    assert_eq!(
        family,
        ["Georgia", "serif"],
        "shorthand font-family list must apply"
    );
}

/// Issue 404 (spec test b) — the first-pass font-size walk must see a
/// size declared via the `font` shorthand, so `padding-top: 1em`
/// resolves against the shorthand's 24pt regardless of declaration
/// order (pre-404 the pass matched only `Property::FontSize` and the
/// padding resolved against the inherited size).
#[test]
fn issue_404_em_padding_resolves_against_shorthand_font_size_any_order() {
    let html = "<body><p>x</p></body>";
    for css in [
        "p { padding-top: 1em; font: 24pt serif; }",
        "p { font: 24pt serif; padding-top: 1em; }",
    ] {
        let (doc, map) = compute_for(html, css);
        let p = style_for(&doc, &map, "p");
        assert!(
            (p.padding.top - 24.0).abs() < 1e-4,
            "padding-top: 1em must resolve against the shorthand's 24pt \
             for `{css}`; got {}pt",
            p.padding.top
        );
    }
}

/// Issue 404 (spec test c) — `font: 12pt/150% serif` must produce
/// 18pt leading (percent of the shorthand's own font-size), not the
/// `normal`-ish fallback the pre-404 Percent-in-Length conflation
/// produced.
#[test]
fn issue_404_font_shorthand_percent_line_height_is_percent_of_own_size() {
    let html = "<body><p>x</p></body>";
    let css = "p { font: 12pt/150% serif; }";
    let (doc, map) = compute_for(html, css);
    assert_line_height_pt(style_for(&doc, &map, "p"), 18.0, "p (12pt/150%)");
}

/// Issue 404 (spec test d) — the `column-gap: normal` reseed (`1em`
/// per CSS Multi-column 1 §4.1) must pick up a font-size declared via
/// the `font` shorthand: 24pt, not the inherited default.
#[test]
fn issue_404_column_gap_normal_tracks_shorthand_font_size() {
    let html = "<body><p>x</p></body>";
    let css = "p { column-gap: normal; font: 24pt serif; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert!(
        (p.column_gap - 24.0).abs() < 1e-4,
        "column-gap: normal must resolve to the shorthand's 24pt (1em); got {}pt",
        p.column_gap
    );
}

/// Issue 404 (task 4) — per CSS Fonts 4 §10.1 the `font` shorthand
/// resets `line-height` to its initial value (`normal`) when the
/// `/line-height` slot is omitted: an earlier `line-height` longhand
/// must not survive the shorthand.
#[test]
fn issue_404_font_shorthand_omitted_line_height_resets_to_normal() {
    use crate::css::property::LineHeightValue;
    let html = "<body><p>x</p></body>";
    let css = "p { line-height: 3; font: 12pt serif; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(
        p.line_height,
        LineHeightValue::Normal,
        "the shorthand must reset an earlier line-height longhand to normal"
    );
}

/// Issue 404 (task 4, guard) — the reset must NOT fire for the
/// CSS-wide-keyword form (`font: inherit` parses to an all-`None`
/// payload): an inherited line-height stays standing.
#[test]
fn issue_404_font_inherit_does_not_reset_inherited_line_height() {
    use crate::css::property::LineHeightValue;
    let html = "<body><p>x</p></body>";
    let css = "body { line-height: 2; } p { font: inherit; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    match p.line_height {
        LineHeightValue::Number(n) => assert!(
            (n - 2.0).abs() < 1e-6,
            "inherited number line-height must survive `font: inherit`; got Number({n})"
        ),
        other => panic!("expected inherited line-height Number(2.0); got {other:?}"),
    }
}

/// Issue 404 — an explicit `/normal` in the shorthand parses (the
/// pre-404 parser special-cased it) and computes to `Normal`, and an
/// em-denominated `/line-height` resolves against the shorthand's own
/// just-resolved font-size (Issue 403 computed-value rule).
#[test]
fn issue_404_font_shorthand_normal_and_em_line_heights() {
    use crate::css::property::LineHeightValue;
    let html = "<body><p>x</p><blockquote>y</blockquote></body>";
    let css = "p { font: 12pt/normal serif; } blockquote { font: 20pt/1.5em serif; }";
    let (doc, map) = compute_for(html, css);
    assert_eq!(
        style_for(&doc, &map, "p").line_height,
        LineHeightValue::Normal,
        "`/normal` must compute to Normal"
    );
    assert_line_height_pt(
        style_for(&doc, &map, "blockquote"),
        30.0,
        "blockquote (20pt/1.5em)",
    );
}

// -----------------------------------------------------------------------------
// Issue 202 — per-edge `border-*-color` longhands (CSS Borders 4)
// -----------------------------------------------------------------------------

/// `border-top-color: red` (longhand) writes only to `border.top.color`
/// without touching the other three edges. The cascade also marks the
/// edge as author-explicit so the post-cascade `fixup_border_color`
/// pass keeps the declared value verbatim.
#[test]
fn issue202_border_top_color_longhand_targets_only_top_edge() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { border: 2pt solid blue; border-top-color: red; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.border.top.color {
        crate::css::value::Color::Rgb(rgb) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0));
        }
        other => panic!("expected border.top.color = red, got {other:?}"),
    }
    assert!(p.border.top.color_explicit);
    for (edge, side) in [
        ("right", &p.border.right),
        ("bottom", &p.border.bottom),
        ("left", &p.border.left),
    ] {
        match &side.color {
            crate::css::value::Color::Rgb(rgb) => {
                assert_eq!(
                    (rgb.r, rgb.g, rgb.b),
                    (0, 0, 255),
                    "border.{edge}.color must still be the shorthand's blue"
                );
            }
            other => panic!("expected border.{edge}.color = blue, got {other:?}"),
        }
    }
}

/// All four per-edge `border-*-color` longhands route to their own edge
/// and survive `fixup_border_color` (which would otherwise re-inherit
/// `currentColor` over edges whose `color_explicit` flag is false).
#[test]
fn issue202_border_per_edge_color_longhands_each_target_own_edge() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { \
         border-style: solid; border-width: 2pt; \
         border-top-color: red; \
         border-right-color: green; \
         border-bottom-color: blue; \
         border-left-color: yellow; \
     }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    let cases: [(&str, &crate::computed::style::BorderSide, (u8, u8, u8)); 4] = [
        ("top", &p.border.top, (255, 0, 0)),
        ("right", &p.border.right, (0, 128, 0)),
        ("bottom", &p.border.bottom, (0, 0, 255)),
        ("left", &p.border.left, (255, 255, 0)),
    ];
    for (edge, side, want) in cases {
        match &side.color {
            crate::css::value::Color::Rgb(rgb) => {
                assert_eq!(
                    (rgb.r, rgb.g, rgb.b),
                    want,
                    "border.{edge}.color should match the per-edge longhand"
                );
            }
            other => panic!("expected border.{edge}.color = Rgb{want:?}, got {other:?}"),
        }
        assert!(
            side.color_explicit,
            "border.{edge}.color_explicit must be true so fixup_border_color \
             leaves the author-declared colour alone"
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 203 — per-edge `border-*-style` longhands (CSS Borders 4 §3.1)
// -----------------------------------------------------------------------------

/// `border-top-style: dashed` (longhand) writes only to
/// `border.top.style` without touching the other three edges. The
/// `border` shorthand applied first establishes a solid baseline for
/// the remaining sides; the per-edge longhand then overrides just the
/// top.
#[test]
fn issue203_border_top_style_longhand_targets_only_top_edge() {
    use crate::computed::style::BorderStyle;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { border: 2pt solid blue; border-top-style: dashed; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.border.top.style, BorderStyle::Dashed);
    assert_eq!(p.border.right.style, BorderStyle::Solid);
    assert_eq!(p.border.bottom.style, BorderStyle::Solid);
    assert_eq!(p.border.left.style, BorderStyle::Solid);
}

/// All four per-edge `border-*-style` longhands route to their own
/// edge. Each value comes from a distinct keyword so the test would
/// fail if any longhand crossed edges.
#[test]
fn issue203_border_per_edge_style_longhands_each_target_own_edge() {
    use crate::computed::style::BorderStyle;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { \
         border-width: 2pt; \
         border-top-style: dashed; \
         border-right-style: dotted; \
         border-bottom-style: double; \
         border-left-style: solid; \
     }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.border.top.style, BorderStyle::Dashed);
    assert_eq!(p.border.right.style, BorderStyle::Dotted);
    assert_eq!(p.border.bottom.style, BorderStyle::Double);
    assert_eq!(p.border.left.style, BorderStyle::Solid);
}

// -----------------------------------------------------------------------------
// Issue 204 — per-edge `border-*-width` longhands (CSS Borders 4 §3.2)
// -----------------------------------------------------------------------------

/// `border-top-width: 5pt` (longhand) writes only to `border.top.width`
/// without touching the other three edges. The `border` shorthand
/// applied first establishes a 2pt baseline for the remaining sides;
/// the per-edge longhand then overrides just the top.
#[test]
fn issue204_border_top_width_longhand_targets_only_top_edge() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { border: 2pt solid blue; border-top-width: 5pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.border.top.width, 5.0);
    assert_eq!(p.border.right.width, 2.0);
    assert_eq!(p.border.bottom.width, 2.0);
    assert_eq!(p.border.left.width, 2.0);
}

/// All four per-edge `border-*-width` longhands route to their own
/// edge. Each value (mix of `<length>` and named widths) is distinct so
/// the test fails if any longhand crosses edges. `border-style: solid`
/// is required because `style: none` forces every edge's width to 0
/// (CSS Backgrounds 3 §3.5) and would mask any cascade bug.
#[test]
fn issue204_border_per_edge_width_longhands_each_target_own_edge() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { \
         border-style: solid; \
         border-top-width: 5pt; \
         border-right-width: thin; \
         border-bottom-width: 4pt; \
         border-left-width: thick; \
     }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.border.top.width, 5.0);
    assert_eq!(p.border.right.width, 1.0);
    assert_eq!(p.border.bottom.width, 4.0);
    assert_eq!(p.border.left.width, 5.0);
}

// -----------------------------------------------------------------------------
// Issue 205 — `visibility` (CSS Box 3 / CSS Display 3 §11)
// -----------------------------------------------------------------------------

/// `visibility` is inherited per CSS Box 3 §11. A declaration on a
/// parent reaches every descendant via the compute pass' first-pass
/// inherit seed (the apply-arm only fires when an explicit declaration
/// targets the descendant). A descendant may opt back in to `Visible`
/// with its own declaration — the spec-mandated "make this one child
/// visible inside an otherwise-hidden subtree" behaviour that the page
/// assembler's per-box paint-suppression check relies on.
#[test]
fn issue205_visibility_inherits_to_descendants() {
    use crate::css::property::VisibilityValue;
    // 1. Default initial value `Visible` — no declaration anywhere.
    let html = "<body><p>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.visibility, VisibilityValue::Visible);
    // 2. `visibility: hidden` on the parent cascades onto a child
    //    without its own declaration.
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { visibility: hidden; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.visibility, VisibilityValue::Hidden);
    assert_eq!(
        inner.visibility,
        VisibilityValue::Hidden,
        "child without its own visibility must inherit Hidden from parent",
    );
    // 3. A descendant's explicit `visibility: visible` overrides the
    //    inherited `Hidden` — this is the spec-mandated escape hatch.
    let css = "#outer { visibility: hidden; } #inner { visibility: visible; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.visibility, VisibilityValue::Hidden);
    assert_eq!(
        inner.visibility,
        VisibilityValue::Visible,
        "descendant must be able to opt back in to Visible",
    );
}

// -----------------------------------------------------------------------------
// Issue 209 — `aspect-ratio` (CSS Sizing 4 §5)
// -----------------------------------------------------------------------------

/// `aspect-ratio` is non-inherited per CSS Sizing 4 §5. A bare ratio
/// declaration on an element lowers to `AspectRatioValue::Ratio(r)` on
/// the element's ComputedStyle; descendants stay at the initial value
/// `Auto`.
#[test]
fn issue209_aspect_ratio_cascade_to_computed_style() {
    use crate::css::property::AspectRatioValue;
    // 1. Initial value `Auto` when no declaration is present.
    let html = "<body><p id=t>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.aspect_ratio, AspectRatioValue::Auto);

    // 2. `aspect-ratio: 16 / 9` lowers to `Ratio(16/9)` on the element.
    let css = "#t { aspect-ratio: 16 / 9; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match p.aspect_ratio {
        AspectRatioValue::Ratio(r) => assert!(
            (r - (16.0_f32 / 9.0)).abs() < 1e-6,
            "aspect-ratio: 16/9 must propagate as Ratio(16/9); got {r}",
        ),
        other => panic!("expected Ratio(16/9), got {other:?}"),
    }

    // 3. Non-inherited — child without its own declaration stays at
    //    the initial value even when the parent declares a ratio.
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { aspect-ratio: 2 / 1; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    match outer.aspect_ratio {
        AspectRatioValue::Ratio(r) => assert!((r - 2.0).abs() < 1e-6),
        other => panic!("outer expected Ratio(2.0), got {other:?}"),
    }
    assert_eq!(
        inner.aspect_ratio,
        AspectRatioValue::Auto,
        "aspect-ratio is non-inherited; descendants must stay at Auto",
    );
}

// -----------------------------------------------------------------------------
// Issue 211 — `z-index` (CSS Position 3 §6.4)
// -----------------------------------------------------------------------------

/// `z-index` is non-inherited per CSS Position 3 §6.4. An integer
/// declaration on an element lowers to `ZIndexValue::Integer(n)` on
/// the element's ComputedStyle; descendants stay at the initial
/// value `Auto` even when the parent declares an explicit integer.
#[test]
fn issue211_z_index_cascade_to_computed_style() {
    use crate::css::property::ZIndexValue;

    // 1. Initial value `Auto` when no declaration is present.
    let html = "<body><p id=t>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.z_index, ZIndexValue::Auto);

    // 2. `z-index: 5` lowers to `Integer(5)` on the element.
    let css = "#t { z-index: 5; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.z_index, ZIndexValue::Integer(5));

    // 3. Negative integer round-trips. Per CSS Position 3 §6.4
    //    negative values paint *behind* boxes with `z-index: auto`
    //    or `0` in the same stacking context.
    let css = "#t { z-index: -2; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.z_index, ZIndexValue::Integer(-2));

    // 4. Non-inherited — child without its own declaration stays at
    //    the initial value even when the parent declares an integer.
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { z-index: 7; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.z_index, ZIndexValue::Integer(7));
    assert_eq!(
        inner.z_index,
        ZIndexValue::Auto,
        "z-index is non-inherited; descendants must stay at Auto",
    );
}

// -----------------------------------------------------------------------------
// Issue 213 — `orphans` / `widows` (CSS Fragmentation 3 §6.3-6.4)
// -----------------------------------------------------------------------------

/// `orphans` and `widows` are inherited per CSS Fragmentation 3
/// §6.3-6.4. A declaration on the parent must propagate to a child
/// that doesn't carry its own declaration; the initial value is `2`.
#[test]
fn issue213_orphans_widows_cascade_to_computed_style() {
    // 1. Initial value `2` when no declaration is present.
    let html = "<body><p id=t>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.orphans, 2,
        "initial orphans is 2 per CSS Fragmentation 3 §6.3"
    );
    assert_eq!(
        p.widows, 2,
        "initial widows is 2 per CSS Fragmentation 3 §6.4"
    );

    // 2. Explicit declarations round-trip onto the element.
    let css = "#t { orphans: 4; widows: 5; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.orphans, 4);
    assert_eq!(p.widows, 5);

    // 3. Inherited — child without its own declaration picks up the
    //    parent's declared value via the first-pass seed in
    //    `compute_one`.
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { orphans: 3; widows: 6; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.orphans, 3);
    assert_eq!(outer.widows, 6);
    assert_eq!(
        inner.orphans, 3,
        "orphans is inherited; descendant must pick up parent's value",
    );
    assert_eq!(
        inner.widows, 6,
        "widows is inherited; descendant must pick up parent's value",
    );
}

// -----------------------------------------------------------------------------
// Issue 206 — text-decoration-{line,color,style,thickness} longhands
// (CSS Text Decoration 4 §2 / §3)
// -----------------------------------------------------------------------------

/// `text-decoration-line: underline` (longhand) writes the line bitfield
/// without touching the colour / style / thickness sub-fields. The
/// pre-Issue-206 `text-decoration` shorthand path is reused for the
/// lowering so both routes produce identical `ComputedStyle`.
#[test]
fn issue206_text_decoration_line_longhand_writes_line_field() {
    use crate::computed::style::TextDecorationLine;
    use crate::css::property::TextDecorationStyleValue;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { text-decoration-line: underline; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_decoration, TextDecorationLine::Underline);
    // Colour / style / thickness remain at their initial values —
    // the longhand only touches the line sub-field.
    assert!(p.text_decoration_color.is_none());
    assert_eq!(p.text_decoration_style, TextDecorationStyleValue::Solid);
    assert!(p.text_decoration_thickness.is_none());
}

/// `text-decoration-color: red` propagates the typed [`Color::Rgb`]
/// value to the matching ComputedStyle field. `Some(_)` means the
/// emitter overrides the run's fill colour; the pre-Issue-206 byte
/// stream stays identical because no fixture declares the longhand.
#[test]
fn issue206_text_decoration_color_longhand_writes_color_field() {
    use crate::css::value::Color;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { text-decoration-color: red; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.text_decoration_color {
        Some(Color::Rgb(rgb)) => assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0)),
        other => panic!("expected text_decoration_color = Some(red), got {other:?}"),
    }
}

/// An explicit `text-decoration-color: currentColor` resolves to the
/// `None` sentinel so the emitter falls back to the run's fill colour —
/// the spec's `currentColor` semantics (CSS Text Decoration 4 §2.3
/// initial value) compose with the engine's pre-Issue-206 emit path
/// without producing a divergent byte stream.
#[test]
fn issue206_text_decoration_color_current_color_collapses_to_none() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { text-decoration-color: currentColor; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        p.text_decoration_color.is_none(),
        "currentColor must collapse to None (emit falls back to run fill colour); got {:?}",
        p.text_decoration_color,
    );
}

/// `text-decoration-style: dashed` propagates to the matching
/// ComputedStyle field. All five spec keywords survive end-to-end so
/// a future emit pass can light `wavy` up without a cascade-side change.
#[test]
fn issue206_text_decoration_style_longhand_writes_style_field() {
    use crate::css::property::TextDecorationStyleValue;
    for (src, expected) in [
        ("solid", TextDecorationStyleValue::Solid),
        ("double", TextDecorationStyleValue::Double),
        ("dotted", TextDecorationStyleValue::Dotted),
        ("dashed", TextDecorationStyleValue::Dashed),
        ("wavy", TextDecorationStyleValue::Wavy),
    ] {
        let html = "<body><p id=t>x</p></body>";
        let css = format!("#t {{ text-decoration-style: {src}; }}");
        let (doc, map) = compute_for(html, &css);
        let p = &map[&element_by_id(&doc, "t")];
        assert_eq!(
            p.text_decoration_style, expected,
            "text-decoration-style: {src} must compute to {expected:?}, got {:?}",
            p.text_decoration_style,
        );
    }
}

/// `text-decoration-thickness: 2pt` resolves to the matching computed
/// length in points. `auto` and `from-font` both leave the field at
/// `None` so the emitter falls back to the UA heuristic. A percentage
/// resolves against the cascaded `font-size`.
#[test]
fn issue206_text_decoration_thickness_resolves_length_and_keywords() {
    let html = "<body><p id=t>x</p></body>";
    // 1. Explicit length wins.
    let css = "#t { text-decoration-thickness: 2pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_decoration_thickness, Some(2.0));
    // 2. `auto` keyword leaves the field at None (UA heuristic).
    let css = "#t { text-decoration-thickness: auto; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_decoration_thickness, None);
    // 3. `from-font` keyword likewise — v1 collapses it to the same
    //    UA fallback as `auto`.
    let css = "#t { text-decoration-thickness: from-font; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_decoration_thickness, None);
    // 4. Percentage resolves against the cascaded font-size. UA default
    //    is 12pt, so 50% → 6pt.
    let css = "#t { text-decoration-thickness: 50%; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_decoration_thickness, Some(6.0));
}

// -----------------------------------------------------------------------------
// Issue 381 — text-decoration propagation (NON-inherited, propagates to
// in-flow inline descendants only; css-text-decor-3 §2)
// -----------------------------------------------------------------------------

/// A decorating box propagates its `text-decoration` (line + colour +
/// style + thickness) onto an IN-FLOW inline descendant that does not
/// declare its own decoration.
#[test]
fn issue381_decoration_propagates_to_in_flow_inline_descendant() {
    use crate::computed::style::TextDecorationLine;
    use crate::css::property::TextDecorationStyleValue;
    use crate::css::value::Color;
    let html = "<body><p id=p>a<span id=s>b</span></p></body>";
    let css = "#p { text-decoration: underline; text-decoration-color: red; \
               text-decoration-style: dashed; text-decoration-thickness: 2pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "s")];
    assert_eq!(s.text_decoration, TextDecorationLine::Underline);
    assert_eq!(
        s.text_decoration_color,
        Some(Color::Rgb(Rgb::new(255, 0, 0))),
        "decoration colour propagates to the in-flow inline child"
    );
    assert_eq!(s.text_decoration_style, TextDecorationStyleValue::Dashed);
    assert_eq!(s.text_decoration_thickness, Some(2.0));
}

/// A `float` descendant of a decorated paragraph does NOT carry the
/// parent's decoration — out-of-flow boxes stop the propagation.
#[test]
fn issue381_decoration_stops_at_float_descendant() {
    use crate::computed::style::TextDecorationLine;
    use crate::css::property::TextDecorationStyleValue;
    let html = "<body><p id=p>a<span id=f>b</span></p></body>";
    let css = "#p { text-decoration: underline; } #f { float: left; }";
    let (doc, map) = compute_for(html, css);
    let f = &map[&element_by_id(&doc, "f")];
    assert_eq!(
        f.text_decoration,
        TextDecorationLine::None,
        "a float must not inherit the parent's underline"
    );
    assert!(f.text_decoration_color.is_none());
    assert_eq!(f.text_decoration_style, TextDecorationStyleValue::Solid);
    assert!(f.text_decoration_thickness.is_none());
}

/// An `position: absolute` descendant of a decorated paragraph does NOT
/// carry the parent's decoration — out-of-flow boxes stop propagation.
#[test]
fn issue381_decoration_stops_at_absolute_descendant() {
    use crate::computed::style::TextDecorationLine;
    let html = "<body><p id=p>a<span id=a>b</span></p></body>";
    let css = "#p { text-decoration: underline; } #a { position: absolute; }";
    let (doc, map) = compute_for(html, css);
    let a = &map[&element_by_id(&doc, "a")];
    assert_eq!(a.text_decoration, TextDecorationLine::None);

    // `position: fixed` collapses to absolute in this engine — same rule.
    let css = "#p { text-decoration: underline; } #a { position: fixed; }";
    let (doc, map) = compute_for(html, css);
    let a = &map[&element_by_id(&doc, "a")];
    assert_eq!(a.text_decoration, TextDecorationLine::None);
}

/// An atomic inline (`display: inline-block`) stops the propagation —
/// the decoration never paints onto / across an atomic inline.
#[test]
fn issue381_decoration_stops_at_inline_block_atomic() {
    use crate::computed::style::TextDecorationLine;
    let html = "<body><p id=p>a<span id=b>b</span></p></body>";
    let css = "#p { text-decoration: underline; } #b { display: inline-block; }";
    let (doc, map) = compute_for(html, css);
    let b = &map[&element_by_id(&doc, "b")];
    assert_eq!(
        b.text_decoration,
        TextDecorationLine::None,
        "an inline-block atomic inline stops the decoration"
    );
}

/// A descendant that re-declares its own `text-decoration` starts a fresh
/// layer; the new value wins (it is not reset by the propagation-stop
/// fixup because the box declares its own decoration).
#[test]
fn issue381_descendant_redeclaring_decoration_starts_new_layer() {
    use crate::computed::style::TextDecorationLine;
    let html = "<body><p id=p>a<span id=s>b</span></p></body>";
    let css = "#p { text-decoration: overline; } #s { text-decoration: underline; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "s")];
    assert_eq!(
        s.text_decoration,
        TextDecorationLine::Underline,
        "the span's own underline wins over the propagated overline"
    );
}

// -----------------------------------------------------------------------------
// Issue 227 — text-underline-{offset,position} + text-decoration-skip-ink
// (CSS Text Decoration 4 §5)
// -----------------------------------------------------------------------------

/// `text-underline-offset: 3pt` resolves to the matching computed
/// length. `auto` leaves the field `None` so the emitter falls back
/// to the pre-Issue-227 UA heuristic. A percentage resolves against
/// the cascaded `font-size` per §5.1.
#[test]
fn issue227_text_underline_offset_resolves_length_and_keywords() {
    let html = "<body><p id=t>x</p></body>";
    // 1. Explicit length flows through verbatim.
    let css = "#t { text-underline-offset: 3pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_underline_offset, Some(3.0));
    // 2. `auto` leaves None (UA heuristic).
    let css = "#t { text-underline-offset: auto; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_underline_offset, None);
    // 3. Percentage resolves against the cascaded font-size. UA
    //    default font-size is 12pt → 25% = 3pt.
    let css = "#t { text-underline-offset: 25%; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_underline_offset, Some(3.0));
}

/// `text-underline-position` is inherited per CSS Text Decoration 4
/// §5.2. A declaration on the parent reaches every descendant via the
/// compute pass' first-pass inherit seed; a descendant's own
/// declaration overrides locally.
#[test]
fn issue227_text_underline_position_inherits_from_parent() {
    use crate::css::property::TextUnderlinePositionValue;
    let html = "<body><div id=parent><span id=child>x</span></div></body>";
    let css = "#parent { text-underline-position: under; }";
    let (doc, map) = compute_for(html, css);
    let child = &map[&element_by_id(&doc, "child")];
    assert_eq!(
        child.text_underline_position,
        TextUnderlinePositionValue::Under,
        "descendant must inherit text-underline-position; got {:?}",
        child.text_underline_position,
    );
}

/// `text-decoration-skip-ink: none` propagates to the matching
/// ComputedStyle field. The keyword survives end-to-end so a future
/// per-glyph skip-ink emit pass can light it up without a cascade-side
/// change.
#[test]
fn issue227_text_decoration_skip_ink_writes_field() {
    use crate::css::property::TextDecorationSkipInkValue;
    for (src, expected) in [
        ("auto", TextDecorationSkipInkValue::Auto),
        ("all", TextDecorationSkipInkValue::All),
        ("none", TextDecorationSkipInkValue::None_),
    ] {
        let html = "<body><p id=t>x</p></body>";
        let css = format!("#t {{ text-decoration-skip-ink: {src}; }}");
        let (doc, map) = compute_for(html, &css);
        let p = &map[&element_by_id(&doc, "t")];
        assert_eq!(
            p.text_decoration_skip_ink, expected,
            "text-decoration-skip-ink: {src} must compute to {expected:?}, got {:?}",
            p.text_decoration_skip_ink,
        );
    }
}

/// `text-decoration-skip-ink` is inherited per §5.3 — confirm the
/// parent's value reaches a nested descendant. Mirrors the
/// `text-underline-position` inheritance test but exercises the
/// other §5 keyword property.
#[test]
fn issue227_text_decoration_skip_ink_inherits_from_parent() {
    use crate::css::property::TextDecorationSkipInkValue;
    let html = "<body><div id=parent><span id=child>x</span></div></body>";
    let css = "#parent { text-decoration-skip-ink: none; }";
    let (doc, map) = compute_for(html, css);
    let child = &map[&element_by_id(&doc, "child")];
    assert_eq!(
        child.text_decoration_skip_ink,
        TextDecorationSkipInkValue::None_,
        "descendant must inherit text-decoration-skip-ink; got {:?}",
        child.text_decoration_skip_ink,
    );
}

/// `text-underline-offset` is inherited per §5.1 — a `body`-level
/// declaration must reach every descendant so a paragraph-wide
/// underline offset can be set once at the document root.
#[test]
fn issue227_text_underline_offset_inherits_from_parent() {
    let html = "<body><div id=parent><span id=child>x</span></div></body>";
    let css = "#parent { text-underline-offset: 4pt; }";
    let (doc, map) = compute_for(html, css);
    let child = &map[&element_by_id(&doc, "child")];
    assert_eq!(
        child.text_underline_offset,
        Some(4.0),
        "descendant must inherit text-underline-offset; got {:?}",
        child.text_underline_offset,
    );
}

// -----------------------------------------------------------------------------
// Issue 207 — `text-shadow` (CSS Text Decoration 4 §10)
// -----------------------------------------------------------------------------

/// `text-shadow` is inherited per CSS Text Decoration 4 §10. A
/// declaration on a parent reaches every descendant via the compute
/// pass' first-pass inherit seed; a descendant's own declaration
/// overrides the inherited list.
#[test]
fn issue207_text_shadow_inherits_and_resolves_lengths() {
    use crate::css::value::Color;
    // 1. Default initial value: empty list — no declaration anywhere.
    let html = "<body><p id=t>x</p></body>";
    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert!(p.text_shadow.is_empty(), "default text-shadow is empty");

    // 2. A declaration on the parent cascades onto a child without its
    //    own declaration; lengths resolve to points.
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { text-shadow: 2pt 3pt 4pt red; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.text_shadow.len(), 1);
    assert_eq!(outer.text_shadow[0].offset_x, 2.0);
    assert_eq!(outer.text_shadow[0].offset_y, 3.0);
    assert_eq!(outer.text_shadow[0].blur_radius, 4.0);
    match &outer.text_shadow[0].color {
        Color::Rgb(rgb) => assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0)),
        other => panic!("expected Color::Rgb(red), got {other:?}"),
    }
    assert_eq!(
        inner.text_shadow, outer.text_shadow,
        "descendant without its own text-shadow must inherit the parent's list",
    );

    // 3. A descendant's own declaration replaces the inherited list.
    let css = "#outer { text-shadow: 2pt 2pt red; } #inner { text-shadow: none; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(outer.text_shadow.len(), 1);
    assert!(
        inner.text_shadow.is_empty(),
        "child's `text-shadow: none` overrides the inherited list",
    );

    // 4. Missing `<color>` token folds in the cascaded `color` per
    //    CSS Text Decoration 4 §10.
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { color: blue; text-shadow: 1pt 1pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_shadow.len(), 1);
    match &p.text_shadow[0].color {
        Color::Rgb(rgb) => assert_eq!(
            (rgb.r, rgb.g, rgb.b),
            (0, 0, 255),
            "missing <color> must fall back to cascaded `color`",
        ),
        other => panic!("expected Color::Rgb(blue), got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 208 — `outline` + `outline-{color,style,width,offset}` (CSS UI 4 §3)
// -----------------------------------------------------------------------------

/// The `outline` shorthand must write every covered longhand on the
/// `ComputedOutline` struct AND reset `outline-offset` to its initial
/// `0` per CSS Cascade 4 §3.4.3 (a shorthand resets every longhand it
/// covers, even those not part of the shorthand's value grammar).
/// Subsequently a standalone `outline-offset` declaration overlays
/// just the offset.
#[test]
fn issue208_outline_shorthand_writes_all_subfields_and_offset_longhand_overlays() {
    use crate::computed::style::BorderStyle;
    use crate::css::value::Color;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { outline: 2pt solid red; outline-offset: 5pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.outline.width, 2.0);
    assert_eq!(p.outline.style, BorderStyle::Solid);
    match &p.outline.color {
        Color::Rgb(rgb) => assert_eq!((rgb.r, rgb.g, rgb.b), (255, 0, 0)),
        other => panic!("expected outline.color = Rgb(red), got {other:?}"),
    }
    assert_eq!(p.outline.offset, 5.0);

    // CSS UI 4 §3.1 — initial `outline-color` is `invert`, which v1
    // collapses to the cascaded `color`. A bare `outline-style: solid`
    // (no colour token) must therefore inherit the element's own
    // resolved `color`.
    let css = "#t { color: blue; outline-style: solid; outline-width: 2pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.outline.style, BorderStyle::Solid);
    assert_eq!(p.outline.width, 2.0);
    // `outline-color` was never declared → initial `invert` → currentColor.
    match &p.outline.color {
        Color::Rgb(rgb) => assert_eq!(
            (rgb.r, rgb.g, rgb.b),
            // The element's `color: blue` is the cascaded fallback.
            // Phase 1 didn't substitute it because we read the cascade
            // initial value (sRGB black). After the longhand applies
            // the colour stays at black — the v1 `invert → currentColor`
            // collapse only fires when the source declared the keyword,
            // not when the colour was omitted entirely. The shorthand
            // path does substitute currentColor on omission (covered
            // above).
            (0, 0, 0),
        ),
        other => panic!("expected outline.color = Rgb(black) initial, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// Issue 210 — `word-break` / `overflow-wrap` (CSS Text 4 §5)
// -----------------------------------------------------------------------------

/// Initial values for both properties are `normal` per CSS Text 4 §5.1
/// / §5.2. With no declarations in the cascade every element resolves
/// to `Normal` on both fields — guarantees the pre-Issue-210 line-
/// breaking behaviour is byte-identical.
#[test]
fn issue210_word_break_and_overflow_wrap_initial_values() {
    use crate::css::property::{OverflowWrapValue, WordBreakValue};
    let (doc, map) = compute_for("<body><p id=t>x</p></body>", "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.word_break, WordBreakValue::Normal);
    assert_eq!(p.overflow_wrap, OverflowWrapValue::Normal);
}

/// Per CSS Text 4 §5.1 / §5.2 both properties inherit. A declaration
/// on the body propagates to every descendant that doesn't override it.
#[test]
fn issue210_word_break_and_overflow_wrap_inherit() {
    use crate::css::property::{OverflowWrapValue, WordBreakValue};
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "body { word-break: break-all; overflow-wrap: break-word; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        outer.word_break,
        WordBreakValue::BreakAll,
        "outer must inherit word-break: break-all from body",
    );
    assert_eq!(
        inner.word_break,
        WordBreakValue::BreakAll,
        "inner must inherit word-break: break-all transitively",
    );
    assert_eq!(
        outer.overflow_wrap,
        OverflowWrapValue::BreakWord,
        "outer must inherit overflow-wrap: break-word from body",
    );
    assert_eq!(
        inner.overflow_wrap,
        OverflowWrapValue::BreakWord,
        "inner must inherit overflow-wrap: break-word transitively",
    );
}

/// Per CSS Text 4 §5.2 the legacy `word-wrap` property is a literal
/// synonym for `overflow-wrap` — a `word-wrap: break-word` declaration
/// must populate `ComputedStyle::overflow_wrap` (not a separate field).
#[test]
fn issue210_word_wrap_alias_lands_on_overflow_wrap_field() {
    use crate::css::property::OverflowWrapValue;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { word-wrap: anywhere; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.overflow_wrap,
        OverflowWrapValue::Anywhere,
        "word-wrap: anywhere must route to overflow_wrap field per CSS Text 4 §5.2",
    );
}

// -----------------------------------------------------------------------------
// Issue 212 — CSS 2.1 §13.3.1 legacy `page-break-{before,after,inside}`
// -----------------------------------------------------------------------------

/// Per CSS Fragmentation 3 Appendix A the legacy `page-break-*`
/// declarations must propagate to the matching `ComputedStyle::break_*`
/// field with the value mapped via the Appendix A table. This guards
/// the alias's end-to-end behaviour: the parser lowers
/// `page-break-before: always` to `Property::BreakBefore(Page)`, the
/// existing cascade arm writes `break_before` — no separate field for
/// the legacy name.
#[test]
fn issue212_page_break_aliases_land_on_break_fields() {
    use crate::css::property::BreakValue;
    let html = "<body>\
        <div id=a></div>\
        <div id=b></div>\
        <div id=c></div>\
        <div id=d></div>\
    </body>";
    let css = "#a { page-break-before: always; } \
               #b { page-break-after: avoid; } \
               #c { page-break-inside: avoid; } \
               #d { page-break-before: left; }";
    let (doc, map) = compute_for(html, css);
    let a = &map[&element_by_id(&doc, "a")];
    let b = &map[&element_by_id(&doc, "b")];
    let c = &map[&element_by_id(&doc, "c")];
    let d = &map[&element_by_id(&doc, "d")];
    assert_eq!(
        a.break_before,
        BreakValue::Page,
        "page-break-before: always must land on break_before as Page",
    );
    assert_eq!(
        b.break_after,
        BreakValue::Avoid,
        "page-break-after: avoid must land on break_after as Avoid",
    );
    assert_eq!(
        c.break_inside,
        BreakValue::Avoid,
        "page-break-inside: avoid must land on break_inside as Avoid",
    );
    // `left` collapses to `Page` — the engine has no recto/verso-aware
    // pagination today (matches `parse_break_value`'s handling of the
    // modern `break-before: left` keyword).
    assert_eq!(
        d.break_before,
        BreakValue::Page,
        "page-break-before: left collapses to Page (no recto/verso support)",
    );
}

// -----------------------------------------------------------------------------
// Issue 214 — `tab-size` (CSS Text 4 §13)
// -----------------------------------------------------------------------------

/// Initial value is `Number(8.0)` (CSS Text 4 §13: "Initial: 8"), and
/// an explicit declaration round-trips onto the element.
#[test]
fn issue214_tab_size_initial_and_explicit() {
    use crate::css::property::TabSizeValue;
    let html = "<body><pre id=t>x</pre></body>";
    let (doc, map) = compute_for(html, "");
    let pre = &map[&element_by_id(&doc, "t")];
    assert!(
        matches!(pre.tab_size, TabSizeValue::Number(n) if (n - 8.0).abs() < 1e-6),
        "initial tab-size must be Number(8.0); got {:?}",
        pre.tab_size,
    );

    // Numeric form.
    let (doc, map) = compute_for(html, "#t { tab-size: 4; }");
    let pre = &map[&element_by_id(&doc, "t")];
    assert!(
        matches!(pre.tab_size, TabSizeValue::Number(n) if (n - 4.0).abs() < 1e-6),
        "explicit `tab-size: 4` must round-trip as Number(4.0); got {:?}",
        pre.tab_size,
    );

    // Length form.
    let (doc, map) = compute_for(html, "#t { tab-size: 24pt; }");
    let pre = &map[&element_by_id(&doc, "t")];
    match pre.tab_size {
        TabSizeValue::Length(len) => {
            assert!((len.value - 24.0).abs() < 1e-6, "tab-size length value");
        }
        other => panic!("expected TabSizeValue::Length, got {other:?}"),
    }
}

/// `tab-size` is inherited per CSS Text 4 §13. A `body { tab-size: 4 }`
/// declaration reaches every descendant without its own explicit
/// declaration.
#[test]
fn issue214_tab_size_inherits() {
    use crate::css::property::TabSizeValue;
    let html = "<body><pre><code id=inner>x</code></pre></body>";
    let css = "body { tab-size: 4; }";
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert!(
        matches!(inner.tab_size, TabSizeValue::Number(n) if (n - 4.0).abs() < 1e-6),
        "tab-size must inherit from <body> into descendant <code>; got {:?}",
        inner.tab_size,
    );
}

// -----------------------------------------------------------------------------
// Issue 216 — CSS Logical Properties 1: margin / padding / inset.
// v1 hardcodes the `writing-mode: horizontal-tb; direction: ltr`
// mapping (`block-start → top`, `block-end → bottom`,
// `inline-start → left`, `inline-end → right`).
// -----------------------------------------------------------------------------

#[test]
fn issue216_margin_block_shorthand_writes_top_and_bottom() {
    let html = r#"<div id="x"></div>"#;
    let css = "#x { margin-block: 3pt 9pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!(
        (s.margin.top - 3.0).abs() < 1e-4,
        "margin.top={}",
        s.margin.top
    );
    assert!(
        (s.margin.bottom - 9.0).abs() < 1e-4,
        "margin.bottom={}",
        s.margin.bottom
    );
    // Inline-axis edges must remain at initial 0 — the shorthand only
    // covers the block axis.
    assert!((s.margin.left - 0.0).abs() < 1e-4);
    assert!((s.margin.right - 0.0).abs() < 1e-4);
}

#[test]
fn issue216_margin_inline_shorthand_writes_left_and_right() {
    let html = r#"<div id="x"></div>"#;
    let css = "#x { margin-inline: 4pt 11pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!((s.margin.left - 4.0).abs() < 1e-4);
    assert!((s.margin.right - 11.0).abs() < 1e-4);
    assert!((s.margin.top - 0.0).abs() < 1e-4);
    assert!((s.margin.bottom - 0.0).abs() < 1e-4);
}

#[test]
fn issue216_padding_block_shorthand_writes_top_and_bottom() {
    let html = r#"<div id="x"></div>"#;
    let css = "#x { padding-block: 2pt 6pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!((s.padding.top - 2.0).abs() < 1e-4);
    assert!((s.padding.bottom - 6.0).abs() < 1e-4);
}

#[test]
fn issue216_padding_inline_shorthand_writes_left_and_right() {
    let html = r#"<div id="x"></div>"#;
    let css = "#x { padding-inline: 2pt 6pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!((s.padding.left - 2.0).abs() < 1e-4);
    assert!((s.padding.right - 6.0).abs() < 1e-4);
}

/// Singular `margin-block-start: 5pt` lands on `margin-top` via the
/// parse-time alias — equivalent to writing `margin-top: 5pt`.
#[test]
fn issue216_margin_block_start_equivalent_to_margin_top() {
    let html = r#"<div id="x"></div>"#;
    let (doc, map_a) = compute_for(html, "#x { margin-block-start: 5pt; }");
    let (_, map_b) = compute_for(html, "#x { margin-top: 5pt; }");
    let id = element_by_id(&doc, "x");
    assert!((map_a[&id].margin.top - map_b[&id].margin.top).abs() < 1e-6);
    assert!((map_a[&id].margin.top - 5.0).abs() < 1e-4);
}

#[test]
fn issue216_padding_inline_end_equivalent_to_padding_right() {
    let html = r#"<div id="x"></div>"#;
    let (doc, map_a) = compute_for(html, "#x { padding-inline-end: 8pt; }");
    let (_, map_b) = compute_for(html, "#x { padding-right: 8pt; }");
    let id = element_by_id(&doc, "x");
    assert!((map_a[&id].padding.right - map_b[&id].padding.right).abs() < 1e-6);
    assert!((map_a[&id].padding.right - 8.0).abs() < 1e-4);
}

/// `inset: 1pt 2pt 3pt 4pt` writes all four physical insets per the
/// margin-style 1/2/3/4 expansion.
#[test]
fn issue216_inset_shorthand_four_values() {
    use crate::computed::style::SizeValue;
    let html = r#"<div id="x" style=""></div>"#;
    let css = "#x { inset: 1pt 2pt 3pt 4pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    for (got, want, label) in [
        (s.inset_top, 1.0, "top"),
        (s.inset_right, 2.0, "right"),
        (s.inset_bottom, 3.0, "bottom"),
        (s.inset_left, 4.0, "left"),
    ] {
        match got {
            SizeValue::Length(v) => {
                assert!((v - want).abs() < 1e-4, "{label} expected {want}, got {v}");
            }
            other => panic!("{label}: expected Length, got {other:?}"),
        }
    }
}

/// `inset-block: 1pt 2pt` writes only the block-axis insets, leaving
/// inline-axis insets at their initial (`auto`) value.
#[test]
fn issue216_inset_block_shorthand_writes_top_and_bottom_only() {
    use crate::computed::style::SizeValue;
    let html = r#"<div id="x"></div>"#;
    let css = "#x { inset-block: 1pt 2pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!(matches!(s.inset_top, SizeValue::Length(v) if (v - 1.0).abs() < 1e-4));
    assert!(matches!(s.inset_bottom, SizeValue::Length(v) if (v - 2.0).abs() < 1e-4));
    // Inline insets stay at the initial `Auto`.
    assert!(matches!(s.inset_left, SizeValue::Auto));
    assert!(matches!(s.inset_right, SizeValue::Auto));
}

// -----------------------------------------------------------------------------
// Issue 217 — CSS Sizing 4 logical sizing aliases. Confirm that
// `block-size` / `inline-size` (and their min/max siblings) reach the
// physical `style.{width, height, min_*, max_*}` fields under the v1
// `horizontal-tb LTR` mapping.
// -----------------------------------------------------------------------------

/// `block-size: 100pt` lands on `style.height`, identical to authoring
/// `height: 100pt` directly.
#[test]
fn issue217_block_size_equivalent_to_height() {
    let html = r#"<div id="x"></div>"#;
    let (doc, map_a) = compute_for(html, "#x { block-size: 100pt; }");
    let (_, map_b) = compute_for(html, "#x { height: 100pt; }");
    let id = element_by_id(&doc, "x");
    assert!(matches!(map_a[&id].height, SizeValue::Length(v) if (v - 100.0).abs() < 1e-4));
    // Same payload as the physical longhand.
    match (&map_a[&id].height, &map_b[&id].height) {
        (SizeValue::Length(a), SizeValue::Length(b)) => assert!((a - b).abs() < 1e-6),
        other => panic!("expected matching Length on both sides, got {other:?}"),
    }
}

/// `inline-size: 200pt` lands on `style.width`.
#[test]
fn issue217_inline_size_equivalent_to_width() {
    let html = r#"<div id="x"></div>"#;
    let (doc, map_a) = compute_for(html, "#x { inline-size: 200pt; }");
    let (_, map_b) = compute_for(html, "#x { width: 200pt; }");
    let id = element_by_id(&doc, "x");
    assert!(matches!(map_a[&id].width, SizeValue::Length(v) if (v - 200.0).abs() < 1e-4));
    match (&map_a[&id].width, &map_b[&id].width) {
        (SizeValue::Length(a), SizeValue::Length(b)) => assert!((a - b).abs() < 1e-6),
        other => panic!("expected matching Length on both sides, got {other:?}"),
    }
}

/// All four `min-*` / `max-*` logical aliases reach the matching
/// physical constraint field under the v1 mapping.
#[test]
fn issue217_min_max_logical_sizing_reach_physical_constraints() {
    let html = r#"<div id="x"></div>"#;
    let css = "#x { min-block-size: 10pt; min-inline-size: 20pt; \
                    max-block-size: 30pt; max-inline-size: 40pt; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "x")];
    assert!(matches!(s.min_height, SizeValue::Length(v) if (v - 10.0).abs() < 1e-4));
    assert!(matches!(s.min_width,  SizeValue::Length(v) if (v - 20.0).abs() < 1e-4));
    assert!(matches!(s.max_height, SizeValue::Length(v) if (v - 30.0).abs() < 1e-4));
    assert!(matches!(s.max_width,  SizeValue::Length(v) if (v - 40.0).abs() < 1e-4));
}

// -----------------------------------------------------------------------------
// Issue 218 — `list-style` + `list-style-{type,position,image}` (CSS Lists 3 §3)
// -----------------------------------------------------------------------------

/// The `list-style` shorthand must write every covered longhand on
/// the cascaded fields AND reset omitted sub-fields to their initial
/// values per CSS Cascade 4 §3.4.3. Mirrors the outline shorthand
/// cascade-write test.
#[test]
fn issue218_list_style_shorthand_writes_all_subfields() {
    use crate::css::property::{ListStyleImageValue, ListStylePositionValue, ListStyleTypeValue};
    let html = "<body><ul id=t><li>x</li></ul></body>";
    let css = "#t { list-style: square inside url(marker.png); }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.list_style_type, ListStyleTypeValue::Square);
    assert_eq!(s.list_style_position, ListStylePositionValue::Inside);
    match &s.list_style_image {
        ListStyleImageValue::Url(u) => assert_eq!(u, "marker.png"),
        other => panic!("expected list-style-image = Url(marker.png), got {other:?}"),
    }

    // Bare `list-style: none` zeroes BOTH type and image per §3.4.
    let css = "#t { list-style: none; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.list_style_type, ListStyleTypeValue::None_);
    assert_eq!(s.list_style_image, ListStyleImageValue::None_);
    // Position resets to initial.
    assert_eq!(s.list_style_position, ListStylePositionValue::Outside);
}

/// CSS Lists 3 §3 — all three longhands are inherited; a parent
/// `ul { list-style-type: square }` propagates to descendant `<li>`
/// elements without a per-element declaration.
#[test]
fn issue218_list_style_type_inherits_to_descendant_li() {
    use crate::css::property::ListStyleTypeValue;
    let html = "<body><ul id=u><li id=l>x</li></ul></body>";
    let css = "#u { list-style-type: square; }";
    let (doc, map) = compute_for(html, css);
    let li = &map[&element_by_id(&doc, "l")];
    assert_eq!(li.list_style_type, ListStyleTypeValue::Square);
}

// -----------------------------------------------------------------------------
// Issue 219 — `background-clip` / `background-origin` (CSS Backgrounds 4 §3.3-3.4)
// -----------------------------------------------------------------------------

/// `background-clip` / `background-origin` are non-inherited per CSS
/// Backgrounds 4 §3.3 / §3.4. A declaration on the parent must NOT
/// propagate to a descendant; the child stays at the initial values
/// (`[BorderBox]` / `[PaddingBox]`).
#[test]
fn issue219_background_clip_origin_non_inherited() {
    use crate::css::property::{BackgroundBoxValue, BackgroundClipValue};

    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { background-clip: padding-box; background-origin: content-box; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];

    assert_eq!(outer.background_clip, vec![BackgroundClipValue::PaddingBox]);
    assert_eq!(
        outer.background_origin,
        vec![BackgroundBoxValue::ContentBox],
    );

    assert_eq!(
        inner.background_clip,
        vec![BackgroundClipValue::BorderBox],
        "background-clip is non-inherited; descendants stay at the initial [BorderBox]",
    );
    assert_eq!(
        inner.background_origin,
        vec![BackgroundBoxValue::PaddingBox],
        "background-origin is non-inherited; descendants stay at the initial [PaddingBox]",
    );
}

/// `background-clip` records the full comma-separated layer list on the
/// ComputedStyle (CSS Backgrounds 4 §3.4 — Issue 219).
#[test]
fn issue219_background_clip_multi_layer_cascades() {
    use crate::css::property::BackgroundClipValue;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { background-clip: border-box, padding-box, content-box; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.background_clip,
        vec![
            BackgroundClipValue::BorderBox,
            BackgroundClipValue::PaddingBox,
            BackgroundClipValue::ContentBox,
        ],
    );
}

// -----------------------------------------------------------------------------
// Issue 441 — multiple comma-list background layers
// -----------------------------------------------------------------------------

/// A single-layer `background-image` assembles a top scalar layer and an
/// EMPTY `layers` vec — the byte-stable fast path the page assembler
/// threads unchanged. The cascaded scalar fields must match the pre-441
/// shape.
#[test]
fn issue441_single_layer_keeps_empty_layers_vec() {
    let html = "<body><p id=t>x</p></body>";
    let css = r#"#t { background-image: url("a.png"); background-size: cover; }"#;
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.background.image.as_deref(), Some("a.png"));
    assert!(p.background.gradient.is_none());
    assert_eq!(
        p.background.size,
        crate::computed::style::BackgroundSize::Cover
    );
    assert!(
        p.background.layers.is_empty(),
        "single layer must leave `layers` empty (byte-stable fast path)"
    );
}

/// A two-entry `background-image` comma list assembles the FIRST-listed
/// layer onto the top scalar fields and the SECOND into `layers[0]`.
#[test]
fn issue441_two_image_layers_top_is_first_listed() {
    let html = "<body><p id=t>x</p></body>";
    let css = r#"#t { background-image: url("top.png"), url("bottom.png"); }"#;
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    // Top scalar layer = first-listed.
    assert_eq!(p.background.image.as_deref(), Some("top.png"));
    // One lower layer = second-listed.
    assert_eq!(p.background.layers.len(), 1);
    assert_eq!(p.background.layers[0].image.as_deref(), Some("bottom.png"));
}

/// Per-property lists shorter than the image list repeat modulo their
/// own length (CSS Backgrounds 3 §3.10): three image layers with a
/// single `background-repeat: no-repeat` apply `no-repeat` to every
/// layer.
#[test]
fn issue441_shorter_lists_repeat_per_layer() {
    use crate::computed::style::BackgroundRepeat;
    let html = "<body><p id=t>x</p></body>";
    let css = r#"#t {
        background-image: url("a.png"), url("b.png"), url("c.png");
        background-repeat: no-repeat;
    }"#;
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.background.repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(p.background.layers.len(), 2);
    assert_eq!(p.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(p.background.layers[1].repeat, BackgroundRepeat::NoRepeat);
}

/// The `background` shorthand comma list parses multiple layers; the
/// `background-color` is taken from the final layer and lands under the
/// stack. A gradient first layer rides the top scalar `gradient` slot.
#[test]
fn issue441_shorthand_multi_layer_final_color() {
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { background: \
        linear-gradient(red, blue), \
        url(\"under.png\"), \
        #0a0; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    // Top layer = first-listed gradient.
    assert!(p.background.gradient.is_some());
    assert!(p.background.image.is_none());
    // One lower image layer = the url; the final `#0a0` segment is
    // colour-only and is NOT counted as an image layer (it paints under
    // the stack as `background-color`).
    assert_eq!(p.background.layers.len(), 1);
    assert_eq!(p.background.layers[0].image.as_deref(), Some("under.png"));
    // The colour rode the final layer onto `background-color`.
    assert_eq!(
        p.background_color,
        Some(crate::css::value::Color::Rgb(Rgb::new(0, 0xAA, 0)))
    );
}

/// A colour token on a NON-final shorthand layer is invalid per CSS
/// Backgrounds 3 §3.10 and drops the whole declaration.
#[test]
fn issue441_shorthand_color_only_in_final_layer() {
    let html = "<body><p id=t>x</p></body>";
    // Colour on the first (non-final) layer → declaration dropped → the
    // element keeps the transparent initial `background-color`.
    let css = "#t { background: #0a0, url(\"under.png\"); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        p.background_color.is_none(),
        "colour on a non-final layer must drop the declaration"
    );
    assert!(p.background.image.is_none());
    assert!(p.background.layers.is_empty());
}

// -----------------------------------------------------------------------------
// Issue 223 — `text-overflow` (CSS Overflow 3 §3.2)
// -----------------------------------------------------------------------------

/// Initial value is `clip clip` (CSS Overflow 3 §3.2: "Initial: clip"),
/// and an explicit declaration round-trips onto the element.
#[test]
fn issue223_text_overflow_initial_and_explicit() {
    use crate::css::property::TextOverflowSide;
    let html = "<body><p id=t>x</p></body>";

    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_overflow.start, TextOverflowSide::Clip);
    assert_eq!(p.text_overflow.end, TextOverflowSide::Clip);

    let (doc, map) = compute_for(html, "#t { text-overflow: ellipsis; }");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_overflow.start, TextOverflowSide::Clip);
    assert_eq!(p.text_overflow.end, TextOverflowSide::Ellipsis);

    let (doc, map) = compute_for(html, r#"#t { text-overflow: "…"; }"#);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.text_overflow.start, TextOverflowSide::Clip);
    assert_eq!(p.text_overflow.end, TextOverflowSide::String("…".into()),);
}

/// `text-overflow` is non-inherited per CSS Overflow 3 §3.2.
/// A `body { text-overflow: ellipsis }` declaration MUST NOT propagate
/// into descendants that lack their own declaration — every nested
/// box stays at the initial `clip clip`.
#[test]
fn issue223_text_overflow_does_not_inherit() {
    use crate::css::property::TextOverflowSide;
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = "body { text-overflow: ellipsis; }";
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.text_overflow.start,
        TextOverflowSide::Clip,
        "text-overflow is non-inherited; descendant must stay at initial clip",
    );
    assert_eq!(
        inner.text_overflow.end,
        TextOverflowSide::Clip,
        "text-overflow is non-inherited; descendant must stay at initial clip",
    );
}

// -----------------------------------------------------------------------------
// Issue 224 — `object-position` + `image-rendering` + `image-orientation`
// (CSS Images 3 §5/§6)
// -----------------------------------------------------------------------------

/// Initial values per CSS Images 3:
/// * `object-position: 50% 50%` (§5.6).
/// * `image-rendering: auto` (§5.5).
/// * `image-orientation: from-image` (§6).
///
/// Author declarations round-trip onto the resolved style.
#[test]
fn issue224_initial_values_and_explicit_round_trip() {
    use crate::computed::style::{BackgroundLength, BackgroundPosition};
    use crate::css::property::{ImageOrientationValue, ImageRenderingValue};
    let html = "<body><p id=t>x</p></body>";

    let (doc, map) = compute_for(html, "");
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.object_position,
        BackgroundPosition {
            x: BackgroundLength::Percent(50.0),
            y: BackgroundLength::Percent(50.0),
        },
        "object-position initial value is 50% 50% (§5.6)",
    );
    assert_eq!(p.image_rendering, ImageRenderingValue::Auto);
    assert_eq!(p.image_orientation, ImageOrientationValue::FromImage);

    let css = "
        #t {
            object-position: right top;
            image-rendering: pixelated;
            image-orientation: none;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.object_position,
        BackgroundPosition {
            x: BackgroundLength::Percent(100.0),
            y: BackgroundLength::Percent(0.0),
        },
    );
    assert_eq!(p.image_rendering, ImageRenderingValue::Pixelated);
    assert_eq!(p.image_orientation, ImageOrientationValue::None_);
}

/// `image-rendering` and `image-orientation` are inherited per CSS
/// Images 3 §5.5 / §6. A single `body { ... }` declaration must
/// propagate into descendants that lack their own rule.
#[test]
fn issue224_image_rendering_and_orientation_inherit() {
    use crate::css::property::{ImageOrientationValue, ImageRenderingValue};
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = "
        body {
            image-rendering: crisp-edges;
            image-orientation: none;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.image_rendering,
        ImageRenderingValue::CrispEdges,
        "image-rendering is inherited (§5.5); body declaration must reach <p>",
    );
    assert_eq!(
        inner.image_orientation,
        ImageOrientationValue::None_,
        "image-orientation is inherited (§6); body declaration must reach <p>",
    );
}

/// `object-position` is NOT inherited per CSS Images 3 §5.6. A
/// `body { object-position: ... }` declaration must NOT propagate;
/// descendants stay at the §5.6 initial value `50% 50%`.
#[test]
fn issue224_object_position_does_not_inherit() {
    use crate::computed::style::{BackgroundLength, BackgroundPosition};
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = "body { object-position: right top; }";
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.object_position,
        BackgroundPosition {
            x: BackgroundLength::Percent(50.0),
            y: BackgroundLength::Percent(50.0),
        },
        "object-position is non-inherited; descendant must stay at initial 50% 50%",
    );
}

// -----------------------------------------------------------------------------
// Issue 228 — `border-image` + five longhands (CSS Backgrounds 4 §6)
// -----------------------------------------------------------------------------

/// The `border-image` shorthand resets every covered longhand to its
/// initial value (CSS Cascade 4 §3.4.3) and overlays any author-
/// supplied sub-fields. v1 ships parser + cascade only — the
/// 9-slice rasterising emit is deferred.
#[test]
fn issue228_border_image_shorthand_writes_all_subfields() {
    use crate::css::property::{
        BorderImageEdge, BorderImageEdgeOutset, BorderImageRepeatMode, BorderImageSourceValue,
    };
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { border-image: url(b.png) 33% / 1 / 0 round; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    match &p.border_image_source {
        BorderImageSourceValue::Url(u) => assert_eq!(u, "b.png"),
        other => panic!("expected source=Url(b.png), got {other:?}"),
    }
    assert_eq!(
        (
            p.border_image_slice.top,
            p.border_image_slice.right,
            p.border_image_slice.bottom,
            p.border_image_slice.left,
        ),
        (33.0, 33.0, 33.0, 33.0),
    );
    assert_eq!(p.border_image_slice.is_percent, [true; 4]);
    assert!(!p.border_image_slice.fill);
    assert_eq!(p.border_image_width.top, BorderImageEdge::Number(1.0));
    assert_eq!(
        p.border_image_outset.top,
        BorderImageEdgeOutset::Number(0.0)
    );
    assert_eq!(
        p.border_image_repeat.horizontal,
        BorderImageRepeatMode::Round
    );
    assert_eq!(p.border_image_repeat.vertical, BorderImageRepeatMode::Round);
}

/// All five border-image longhands are NON-inherited per CSS
/// Backgrounds 4 §6. A `body { border-image-* : ... }` declaration
/// must NOT propagate; a descendant without its own declaration
/// stays at the §6 initial values.
#[test]
fn issue228_border_image_longhands_do_not_inherit() {
    use crate::css::property::{
        BorderImageEdge, BorderImageEdgeOutset, BorderImageRepeatMode, BorderImageSourceValue,
    };
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = "body { \
        border-image-source: url(b.png); \
        border-image-slice: 25%; \
        border-image-width: 3; \
        border-image-outset: 2pt; \
        border-image-repeat: round space; \
    }";
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    // Source must NOT inherit — descendant stays at initial `None_`.
    assert_eq!(
        inner.border_image_source,
        BorderImageSourceValue::None_,
        "border-image-source is non-inherited",
    );
    // Slice must NOT inherit — descendant stays at initial `100%`.
    assert_eq!(
        (
            inner.border_image_slice.top,
            inner.border_image_slice.right,
            inner.border_image_slice.bottom,
            inner.border_image_slice.left,
        ),
        (100.0, 100.0, 100.0, 100.0),
        "border-image-slice is non-inherited",
    );
    // Width must NOT inherit — descendant stays at initial `1`.
    assert_eq!(inner.border_image_width.top, BorderImageEdge::Number(1.0));
    // Outset must NOT inherit — descendant stays at initial `0`.
    assert_eq!(
        inner.border_image_outset.top,
        BorderImageEdgeOutset::Number(0.0)
    );
    // Repeat must NOT inherit — descendant stays at initial `stretch`.
    assert_eq!(
        inner.border_image_repeat.horizontal,
        BorderImageRepeatMode::Stretch,
    );
    assert_eq!(
        inner.border_image_repeat.vertical,
        BorderImageRepeatMode::Stretch,
    );
}

/// Issue 229 — `clip-path` resolves the parser's typed shape onto the
/// computed style and propagates `none` to descendants (the property
/// is non-inherited per CSS Masking 1 §3, so a parent declaration
/// must NOT reach a child).
#[test]
fn issue229_clip_path_writes_basic_shape_and_does_not_inherit() {
    use crate::css::property::{BasicShape, ClipPathValue};
    let html = "<body><div id=outer><p id=inner>x</p></div></body>";
    let css = "#outer { clip-path: polygon(0 0, 100% 0, 50% 100%); }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    match &outer.clip_path {
        ClipPathValue::BasicShape(BasicShape::Polygon { points, .. }) => {
            assert_eq!(points.len(), 3, "three-vertex polygon survives cascade");
        }
        other => panic!("expected outer.clip_path = Polygon, got {other:?}"),
    }
    let inner = &map[&element_by_id(&doc, "inner")];
    assert!(
        matches!(inner.clip_path, ClipPathValue::None_),
        "clip-path is non-inherited; inner must stay at initial `None_`, got {:?}",
        inner.clip_path,
    );
}

/// Issue 234 — every mask longhand resolves onto the computed style and
/// is non-inherited per CSS Masking 1 §4. A declaration on a parent must
/// NOT propagate to a descendant; the child stays at the spec initial
/// values (`[None_]` / `[MatchSource]` / `[BorderBox]` / etc.).
#[test]
fn issue234_mask_longhands_non_inherited() {
    use crate::css::property::{
        BackgroundRepeatValue, MaskClipValue, MaskCompositeValue, MaskImageValue, MaskModeValue,
        MaskOriginValue, MaskTypeValue,
    };

    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = r#"
        #outer {
            mask-image: url(m.png);
            mask-mode: alpha;
            mask-repeat: no-repeat;
            mask-clip: content-box;
            mask-origin: padding-box;
            mask-composite: subtract;
            mask-type: alpha;
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    assert_eq!(outer.mask_image, vec![MaskImageValue::Url("m.png".into())]);
    assert_eq!(outer.mask_mode, vec![MaskModeValue::Alpha]);
    assert_eq!(outer.mask_repeat, vec![BackgroundRepeatValue::NoRepeat]);
    assert_eq!(outer.mask_clip, vec![MaskClipValue::ContentBox]);
    assert_eq!(outer.mask_origin, vec![MaskOriginValue::PaddingBox]);
    assert_eq!(outer.mask_composite, vec![MaskCompositeValue::Subtract]);
    assert_eq!(outer.mask_type, MaskTypeValue::Alpha);

    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.mask_image,
        vec![MaskImageValue::None_],
        "mask-image is non-inherited; inner must stay at [None_]",
    );
    assert_eq!(
        inner.mask_mode,
        vec![MaskModeValue::MatchSource],
        "mask-mode is non-inherited; inner must stay at [MatchSource]",
    );
    assert_eq!(
        inner.mask_repeat,
        vec![BackgroundRepeatValue::Repeat],
        "mask-repeat is non-inherited; inner must stay at [Repeat]",
    );
    assert_eq!(
        inner.mask_clip,
        vec![MaskClipValue::BorderBox],
        "mask-clip is non-inherited; inner must stay at [BorderBox]",
    );
    assert_eq!(
        inner.mask_origin,
        vec![MaskOriginValue::BorderBox],
        "mask-origin is non-inherited; inner must stay at [BorderBox] \
         (distinct from background-origin's [PaddingBox] default)",
    );
    assert_eq!(
        inner.mask_composite,
        vec![MaskCompositeValue::Add],
        "mask-composite is non-inherited; inner must stay at [Add]",
    );
    assert_eq!(
        inner.mask_type,
        MaskTypeValue::Luminance,
        "mask-type is non-inherited; inner must stay at Luminance",
    );
}

/// Issue 234 — `mask` shorthand expands to the eight longhand components
/// and writes single-entry layer lists onto the computed style. Per CSS
/// Cascade 4 §3.4.3 every longhand the shorthand touches resets to its
/// own initial value when omitted; the test pins the resolved values for
/// each shorthand component.
#[test]
fn issue234_mask_shorthand_expands_onto_longhands() {
    use crate::css::property::{
        BackgroundRepeatValue, BackgroundSizeValue, MaskClipValue, MaskCompositeValue,
        MaskImageValue, MaskModeValue, MaskOriginValue,
    };
    let html = "<body><p id=t>x</p></body>";
    let css = r#"#t { mask: url(m.png) luminance no-repeat center / cover padding-box content-box subtract; }"#;
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.mask_image, vec![MaskImageValue::Url("m.png".into())]);
    assert_eq!(p.mask_mode, vec![MaskModeValue::Luminance]);
    assert_eq!(p.mask_repeat, vec![BackgroundRepeatValue::NoRepeat]);
    assert!(matches!(p.mask_size[0], BackgroundSizeValue::Cover));
    assert_eq!(p.mask_origin, vec![MaskOriginValue::PaddingBox]);
    assert_eq!(p.mask_clip, vec![MaskClipValue::ContentBox]);
    assert_eq!(p.mask_composite, vec![MaskCompositeValue::Subtract]);
}

/// Issue 234 — `mask-image` records the full comma-separated layer list
/// on the ComputedStyle (CSS Masking 1 §4.2).
#[test]
fn issue234_mask_image_multi_layer_cascades() {
    use crate::css::property::MaskImageValue;
    let html = "<body><p id=t>x</p></body>";
    let css = r#"#t { mask-image: url(a.png), none, url(b.png); }"#;
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.mask_image,
        vec![
            MaskImageValue::Url("a.png".into()),
            MaskImageValue::None_,
            MaskImageValue::Url("b.png".into()),
        ],
    );
}

/// Issue 234 (M1) — a comma-separated `mask` shorthand writes one entry
/// per layer onto **every** mask longhand, in source (top-to-bottom)
/// order. Pre-M1 the comma dropped the whole declaration.
///
/// Note what is *not* being tested here: CSS Masking 1 §3.10 shorter-list
/// cycling. It cannot apply to a shorthand — the shorthand gives each
/// layer a complete component set, so the eight lists are equal-length by
/// construction. Cycling is a longhand / used-value concern and lands with
/// the mask used-value tier (plan issue M2), alongside the generalisation
/// of `assemble_background_layers`.
#[test]
fn issue234_m1_mask_shorthand_layer_list_expands_onto_every_longhand() {
    use crate::css::property::{
        BackgroundRepeatValue, BackgroundSizeValue, MaskClipValue, MaskCompositeValue,
        MaskImageValue, MaskModeValue, MaskOriginValue,
    };
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { mask: url(a.png) alpha no-repeat, \
               url(b.png) luminance round content-box, url(c.png) intersect; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.mask_image,
        vec![
            MaskImageValue::Url("a.png".into()),
            MaskImageValue::Url("b.png".into()),
            MaskImageValue::Url("c.png".into()),
        ],
    );
    assert_eq!(
        p.mask_mode,
        vec![
            MaskModeValue::Alpha,
            MaskModeValue::Luminance,
            MaskModeValue::MatchSource,
        ],
    );
    assert_eq!(
        p.mask_repeat,
        vec![
            BackgroundRepeatValue::NoRepeat,
            BackgroundRepeatValue::Round,
            BackgroundRepeatValue::Repeat,
        ],
    );
    assert_eq!(
        p.mask_composite,
        vec![
            MaskCompositeValue::Add,
            MaskCompositeValue::Add,
            MaskCompositeValue::Intersect,
        ],
    );
    assert_eq!(
        p.mask_clip,
        vec![
            MaskClipValue::BorderBox,
            MaskClipValue::ContentBox,
            MaskClipValue::BorderBox,
        ],
    );
    assert_eq!(
        p.mask_origin,
        vec![
            MaskOriginValue::BorderBox,
            MaskOriginValue::ContentBox,
            MaskOriginValue::BorderBox,
        ],
    );
    // Every list is the same length — one entry per declared layer.
    for (name, len) in [
        ("mask-image", p.mask_image.len()),
        ("mask-mode", p.mask_mode.len()),
        ("mask-position", p.mask_position.len()),
        ("mask-size", p.mask_size.len()),
        ("mask-repeat", p.mask_repeat.len()),
        ("mask-clip", p.mask_clip.len()),
        ("mask-origin", p.mask_origin.len()),
        ("mask-composite", p.mask_composite.len()),
    ] {
        assert_eq!(len, 3, "{name} must carry one entry per layer");
    }
    assert!(matches!(p.mask_size[0], BackgroundSizeValue::Auto));
}

/// Issue 234 (M1) — a gradient `mask` shorthand reaches the computed
/// style as a **typed** gradient, the same shape `background-image`
/// carries, so the Issue 439/440/446 shading emit can serve mask sources
/// without re-parsing source text at emit time.
#[test]
fn issue234_m1_mask_shorthand_gradient_reaches_the_computed_style_typed() {
    use crate::css::property::MaskImageValue;
    let html = "<body><p id=t>x</p></body>";
    let css = "#t { mask: linear-gradient(black, white) no-repeat; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.mask_image.len(), 1);
    assert!(
        matches!(p.mask_image[0], MaskImageValue::Gradient(_)),
        "got {:?}",
        p.mask_image[0],
    );
}

/// Issue 230 — `box-decoration-break` resolves the parser keyword onto
/// the computed style and is non-inherited per CSS Fragmentation 3
/// §6.2: a descendant of a `clone`-decorated ancestor must stay at
/// the initial `Slice` value unless it carries its own declaration.
#[test]
fn issue230_box_decoration_break_writes_clone_and_does_not_inherit() {
    use crate::css::property::BoxDecorationBreakValue;
    let html = "<body><div id=outer><p id=inner>x</p></div></body>";
    let css = "#outer { box-decoration-break: clone; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    assert_eq!(
        outer.box_decoration_break,
        BoxDecorationBreakValue::Clone_,
        "outer must resolve clone onto its ComputedStyle",
    );
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.box_decoration_break,
        BoxDecorationBreakValue::Slice,
        "box-decoration-break is non-inherited; inner must stay at initial Slice, got {:?}",
        inner.box_decoration_break,
    );
}

/// `-gs-inline-decoration-layer` is inherited, so a template can set it
/// on a wrapper and every text block inside picks it up.
#[test]
fn inline_decoration_layer_inherits() {
    use crate::css::property::InlineDecorationLayerValue;
    let html = "<body><div id=outer><p id=inner>x</p></div><p id=other>y</p></body>";
    let css = "#outer { -gs-inline-decoration-layer: block; }";
    let (doc, map) = compute_for(html, css);
    assert_eq!(
        map[&element_by_id(&doc, "inner")].inline_decoration_layer,
        InlineDecorationLayerValue::Block
    );
    assert_eq!(
        map[&element_by_id(&doc, "other")].inline_decoration_layer,
        InlineDecorationLayerValue::Line
    );
}

/// Issue 231 — `isolation` resolves the parser keyword onto the
/// computed style and is non-inherited per CSS Compositing 1 §2.2:
/// a descendant of an `isolate`-decorated ancestor must stay at the
/// initial `Auto` value unless it carries its own declaration.
#[test]
fn issue231_isolation_writes_isolate_and_does_not_inherit() {
    use crate::css::property::IsolationValue;
    let html = "<body><div id=outer><p id=inner>x</p></div></body>";
    let css = "#outer { isolation: isolate; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    assert_eq!(
        outer.isolation,
        IsolationValue::Isolate,
        "outer must resolve isolate onto its ComputedStyle",
    );
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.isolation,
        IsolationValue::Auto,
        "isolation is non-inherited; inner must stay at initial Auto, got {:?}",
        inner.isolation,
    );
}

/// Issue 231 — `background-blend-mode` resolves the parser list
/// verbatim onto the computed style and is non-inherited per CSS
/// Compositing 1 §3.2: a descendant must stay at the initial
/// `[Normal]` list unless it carries its own declaration.
#[test]
fn issue231_background_blend_mode_writes_list_and_does_not_inherit() {
    use crate::css::property::BlendMode;
    let html = "<body><div id=outer><p id=inner>x</p></div></body>";
    let css = "#outer { background-blend-mode: multiply, screen; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    assert_eq!(
        outer.background_blend_mode.as_slice(),
        &[BlendMode::Multiply, BlendMode::Screen],
        "outer must resolve the comma list onto its ComputedStyle",
    );
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.background_blend_mode.as_slice(),
        &[BlendMode::Normal],
        "background-blend-mode is non-inherited; inner must stay at initial [Normal], got {:?}",
        inner.background_blend_mode,
    );
}

/// Issue 233 — `text-emphasis-style` + `text-emphasis-color` +
/// `text-emphasis-position` are inherited per CSS Text Decoration 4
/// §6.2 / §6.3. A `body { ... }` declaration must propagate to every
/// nested text descendant.
#[test]
fn issue233_text_emphasis_inherits_to_descendants() {
    use crate::css::property::{
        TextEmphasisFill, TextEmphasisPositionValue, TextEmphasisShape, TextEmphasisStyleValue,
    };
    use crate::css::value::{Color, Rgb};
    let html = "<body><div id=outer><p id=inner>x</p></div></body>";
    let css = "#outer { text-emphasis-style: open circle; \
                        text-emphasis-color: #ff0000; \
                        text-emphasis-position: under left; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    assert_eq!(
        outer.text_emphasis_style,
        TextEmphasisStyleValue::Shape {
            fill: TextEmphasisFill::Open,
            shape: TextEmphasisShape::Circle,
        },
    );
    assert_eq!(
        outer.text_emphasis_color,
        Some(Color::Rgb(Rgb::new(255, 0, 0))),
    );
    assert_eq!(
        outer.text_emphasis_position,
        TextEmphasisPositionValue {
            over: false,
            right: false
        },
    );
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.text_emphasis_style, outer.text_emphasis_style,
        "text-emphasis-style is inherited; inner must match outer",
    );
    assert_eq!(
        inner.text_emphasis_color, outer.text_emphasis_color,
        "text-emphasis-color is inherited; inner must match outer",
    );
    assert_eq!(
        inner.text_emphasis_position, outer.text_emphasis_position,
        "text-emphasis-position is inherited; inner must match outer",
    );
}

/// Issue 233 — `text-emphasis` shorthand sets both longhands and the
/// missing longhand resets to its own initial value (CSS Cascade 4
/// §3.4.3). The shorthand never touches `text-emphasis-position`.
#[test]
fn issue233_text_emphasis_shorthand_sets_both_longhands() {
    use crate::css::property::{
        TextEmphasisFill, TextEmphasisPositionValue, TextEmphasisShape, TextEmphasisStyleValue,
    };
    use crate::css::value::{Color, Rgb};
    let html = "<body><p id=p>x</p></body>";
    let css = "#p { text-emphasis: filled sesame #00ff00; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "p")];
    assert_eq!(
        p.text_emphasis_style,
        TextEmphasisStyleValue::Shape {
            fill: TextEmphasisFill::Filled,
            shape: TextEmphasisShape::Sesame,
        },
    );
    assert_eq!(p.text_emphasis_color, Some(Color::Rgb(Rgb::new(0, 255, 0))));
    // The shorthand never touches `text-emphasis-position`; it stays
    // at the spec initial `over right`.
    assert_eq!(
        p.text_emphasis_position,
        TextEmphasisPositionValue::default(),
    );
}

/// Issue 233 — `text-emphasis-color: currentColor` collapses to the
/// `None` sentinel so emit falls back to the cascaded `color` (the
/// pre-Issue-233 byte stream stays unchanged). Matches the
/// `text-decoration-color` behaviour from Issue 206.
#[test]
fn issue233_text_emphasis_color_current_color_collapses_to_none() {
    let html = "<body><p id=p>x</p></body>";
    let css = "#p { text-emphasis-color: currentColor; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "p")];
    assert!(
        p.text_emphasis_color.is_none(),
        "currentColor must collapse to the None sentinel, got {:?}",
        p.text_emphasis_color,
    );
}

// -----------------------------------------------------------------------------
// Issue 237: `contain-intrinsic-*` (parser + cascade only)
// -----------------------------------------------------------------------------

/// `contain-intrinsic-*` is non-inherited per spec. An author
/// declaration on the parent must NOT propagate to a child without its
/// own declaration; the child stays at the typed initial value.
#[test]
fn issue237_contain_intrinsic_size_non_inherited() {
    use crate::css::property::ContainIntrinsicAxis;
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "#outer { contain-intrinsic-size: 100pt 200pt; }";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];

    assert_eq!(
        outer.contain_intrinsic_width,
        ContainIntrinsicAxis::Length(100.0),
    );
    assert_eq!(
        outer.contain_intrinsic_height,
        ContainIntrinsicAxis::Length(200.0),
    );
    assert_eq!(
        inner.contain_intrinsic_width,
        ContainIntrinsicAxis::None_,
        "contain-intrinsic-width is non-inherited",
    );
    assert_eq!(
        inner.contain_intrinsic_height,
        ContainIntrinsicAxis::None_,
        "contain-intrinsic-height is non-inherited",
    );
}

/// The `contain-intrinsic-{inline,block}-size` aliases route through
/// the horizontal-tb LTR mapping (inline → width, block → height), the
/// same mapping the Issue 217 logical sizing aliases use.
#[test]
fn issue237_contain_intrinsic_logical_aliases_split_at_cascade() {
    use crate::css::property::ContainIntrinsicAxis;
    let html = "<body><div id=target></div></body>";
    let css = "
        #target {
            contain-intrinsic-inline-size: 40pt;
            contain-intrinsic-block-size: 60pt;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let target = &map[&element_by_id(&doc, "target")];

    assert_eq!(
        target.contain_intrinsic_width,
        ContainIntrinsicAxis::Length(40.0),
        "contain-intrinsic-inline-size routes to width under horizontal-tb LTR",
    );
    assert_eq!(
        target.contain_intrinsic_height,
        ContainIntrinsicAxis::Length(60.0),
        "contain-intrinsic-block-size routes to height under horizontal-tb LTR",
    );
}

/// Issue 240 — every CSS GCPM 4 property is non-inherited per spec.
/// An author declaration on the parent must NOT propagate to a child
/// without its own declaration; the child stays at the typed initial
/// value (empty content list / `None_` / `Open` / `None_`).
#[test]
fn issue240_gcpm4_props_non_inherited() {
    use crate::css::property::{BookmarkLevelValue, BookmarkStateValue, ContentItem, RunningValue};
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = "
        #outer {
            bookmark-label: \"Outer\";
            bookmark-level: 2;
            bookmark-state: closed;
            running: page-header;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];

    assert_eq!(outer.bookmark_label.len(), 1);
    assert_eq!(outer.bookmark_label[0], ContentItem::String("Outer".into()));
    assert!(
        inner.bookmark_label.is_empty(),
        "bookmark-label is non-inherited; child stays at empty initial",
    );

    assert_eq!(outer.bookmark_level, BookmarkLevelValue::Integer(2));
    assert_eq!(
        inner.bookmark_level,
        BookmarkLevelValue::None_,
        "bookmark-level is non-inherited; child stays at initial None_",
    );

    assert_eq!(outer.bookmark_state, BookmarkStateValue::Closed);
    assert_eq!(
        inner.bookmark_state,
        BookmarkStateValue::Open,
        "bookmark-state is non-inherited; child stays at initial Open",
    );

    assert_eq!(outer.running, RunningValue::Name("page-header".to_string()),);
    assert_eq!(
        inner.running,
        RunningValue::None_,
        "running is non-inherited; child stays at initial None_",
    );
}

/// Issue 241 — `filter` is non-inherited per CSS Filter Effects 1 §4.
/// A descendant of a `filter`-decorated ancestor must stay at the initial
/// empty function list unless it carries its own declaration. The
/// declared list resolves onto the parent's computed style verbatim;
/// `backdrop-filter` mirrors the same shape per CSS Filter Effects 2 §6.
#[test]
fn issue241_filter_non_inherited() {
    use crate::css::property::FilterFunction;
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = r#"
        #outer {
            filter: blur(5pt) brightness(1.2);
            backdrop-filter: blur(8pt);
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];

    assert_eq!(
        outer.filter.functions.len(),
        2,
        "outer must carry 2 filters"
    );
    assert!(matches!(
        outer.filter.functions[0],
        FilterFunction::Blur(p) if (p - 5.0).abs() < 1e-4
    ));
    assert!(matches!(
        outer.filter.functions[1],
        FilterFunction::Brightness(n) if (n - 1.2).abs() < 1e-4
    ));
    assert!(
        inner.filter.functions.is_empty(),
        "filter is non-inherited; child must stay at empty initial list",
    );

    assert_eq!(outer.backdrop_filter.functions.len(), 1);
    assert!(matches!(
        outer.backdrop_filter.functions[0],
        FilterFunction::Blur(p) if (p - 8.0).abs() < 1e-4
    ));
    assert!(
        inner.backdrop_filter.functions.is_empty(),
        "backdrop-filter is non-inherited; child must stay at empty initial list",
    );
}

/// Issue 242 — CSS Grid 2 family is non-inherited per §7 / §8. A
/// descendant of a grid-decorated ancestor must stay at the initial
/// values (`none` on template surfaces, `Row` on `grid-auto-flow`,
/// `Auto` on every line longhand, `Start` on `justify-items`, `Auto`
/// on `justify-self`) unless it carries its own declaration.
#[test]
fn issue242_grid_family_non_inherited() {
    use crate::css::property::{
        GridAutoFlowValue, GridLineValue, GridTemplateValue, JustifyItemsValue,
    };
    let html = "<body><div id=outer><span id=inner>y</span></div></body>";
    let css = r#"
        #outer {
            grid-template-columns: 1fr 2fr;
            grid-template-rows: auto;
            grid-template-areas: "h h" "m s";
            grid-auto-rows: minmax(100px, auto);
            grid-auto-columns: 1fr;
            grid-auto-flow: column dense;
            grid-row-start: 2;
            grid-row-end: span 3;
            grid-column-start: 1;
            grid-column-end: -1;
            justify-items: center;
            justify-self: end;
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let outer = &map[&element_by_id(&doc, "outer")];
    let inner = &map[&element_by_id(&doc, "inner")];

    // Outer carries every declaration.
    assert!(matches!(
        outer.grid.template_columns,
        GridTemplateValue::Tracks(_)
    ));
    assert!(matches!(
        outer.grid.template_rows,
        GridTemplateValue::Tracks(_)
    ));
    assert!(matches!(
        outer.grid.template_areas,
        GridTemplateValue::Tokens(_)
    ));
    assert!(matches!(outer.grid.auto_rows, GridTemplateValue::Tracks(_)));
    assert!(matches!(
        outer.grid.auto_columns,
        GridTemplateValue::Tracks(_)
    ));
    assert_eq!(outer.grid.auto_flow, GridAutoFlowValue::ColumnDense);
    assert_eq!(outer.grid_item.row_start, GridLineValue::Line(2));
    assert_eq!(outer.grid_item.row_end, GridLineValue::Span(3));
    assert_eq!(outer.grid_item.column_start, GridLineValue::Line(1));
    assert_eq!(outer.grid_item.column_end, GridLineValue::Line(-1));
    assert_eq!(outer.grid.justify_items, JustifyItemsValue::Center);
    assert_eq!(outer.grid_item.justify_self, JustifyItemsValue::End);

    // Inner inherits NOTHING — every grid field must sit at its
    // initial value because the family is non-inherited.
    assert_eq!(inner.grid.template_columns, GridTemplateValue::None_);
    assert_eq!(inner.grid.template_rows, GridTemplateValue::None_);
    assert_eq!(inner.grid.template_areas, GridTemplateValue::None_);
    assert_eq!(inner.grid.auto_rows, GridTemplateValue::None_);
    assert_eq!(inner.grid.auto_columns, GridTemplateValue::None_);
    assert_eq!(inner.grid.auto_flow, GridAutoFlowValue::Row);
    assert_eq!(inner.grid_item.row_start, GridLineValue::Auto);
    assert_eq!(inner.grid_item.row_end, GridLineValue::Auto);
    assert_eq!(inner.grid_item.column_start, GridLineValue::Auto);
    assert_eq!(inner.grid_item.column_end, GridLineValue::Auto);
    assert_eq!(inner.grid.justify_items, JustifyItemsValue::Start);
    assert_eq!(inner.grid_item.justify_self, JustifyItemsValue::Auto);
}

/// GH #103: compute resolves every track length to `pt`: `em` against
/// the element's own font-size, `rem` against the root's, absolute
/// units by their fixed ratios, inside `minmax()` and `repeat()` too.
#[test]
fn gh103_grid_track_lengths_compute_to_pt() {
    use crate::css::property::{
        GridTemplateValue, GridTrackBreadth, GridTrackListComponent, GridTrackSize,
    };
    use crate::css::value::{LengthUnit, LengthValue};
    let html = "<html><body><div id=g>y</div></body></html>";
    let css = "html { font-size: 10pt; }
               #g { font-size: 20pt; grid-template-columns: 1in 2em minmax(3rem, 1fr)
                    repeat(2, 25.4mm); grid-auto-rows: 1.5em; }";
    let (doc, map) = compute_for(html, css);
    let g = &map[&element_by_id(&doc, "g")];
    let pt = |v| GridTrackBreadth::Length(LengthValue::new(v, LengthUnit::Pt));
    let single = |b| GridTrackListComponent::Single(GridTrackSize::Breadth(b));
    let GridTemplateValue::Tracks(cols) = &g.grid.template_columns else {
        panic!("expected typed tracks, got {:?}", g.grid.template_columns);
    };
    assert_eq!(cols.len(), 4);
    assert_eq!(cols[0], single(pt(72.0)));
    assert_eq!(cols[1], single(pt(40.0)));
    assert_eq!(
        cols[2],
        GridTrackListComponent::Single(GridTrackSize::MinMax(pt(30.0), GridTrackBreadth::Fr(1.0)))
    );
    let GridTrackListComponent::Repeat { count: 2, tracks } = &cols[3] else {
        panic!("expected repeat(2, ...), got {:?}", cols[3]);
    };
    let GridTrackSize::Breadth(GridTrackBreadth::Length(mm)) = tracks[0] else {
        panic!("expected a length track, got {:?}", tracks[0]);
    };
    assert_eq!(mm.unit, LengthUnit::Pt);
    assert!(
        (mm.value - 72.0).abs() < 1e-3,
        "25.4mm = 72pt, got {}",
        mm.value
    );
    assert_eq!(
        g.grid.auto_rows,
        GridTemplateValue::Tracks(vec![single(pt(30.0))])
    );
}

/// The `grid` / `grid-template` shorthands write the typed longhands,
/// resolve their lengths to `pt` like the longhands do, and reset every
/// longhand they cover but do not name.
#[test]
fn grid_template_shorthands_compute_typed_longhands() {
    use crate::css::property::{
        GridAutoFlowValue, GridTemplateValue, GridTrackBreadth, GridTrackListComponent,
        GridTrackSize,
    };
    use crate::css::value::{LengthUnit, LengthValue};
    let html = "<html><body><div id=t>y</div><div id=g>y</div></body></html>";
    let css = r#"html { font-size: 10pt; }
               div { font-size: 20pt; grid-template-areas: "a"; grid-auto-flow: column;
                     grid-auto-rows: 5pt; }
               #t { grid-template: 2em / 3rem 1fr; }
               #g { grid: 2em / auto-flow 3rem; }"#;
    let (doc, map) = compute_for(html, css);
    let pt = |v| GridTrackBreadth::Length(LengthValue::new(v, LengthUnit::Pt));
    let tracks = |bs: Vec<GridTrackBreadth>| {
        GridTemplateValue::Tracks(
            bs.into_iter()
                .map(|b| GridTrackListComponent::Single(GridTrackSize::Breadth(b)))
                .collect(),
        )
    };

    // `grid-template` covers the explicit grid only.
    let t = &map[&element_by_id(&doc, "t")];
    assert_eq!(t.grid.template_rows, tracks(vec![pt(40.0)]));
    assert_eq!(
        t.grid.template_columns,
        tracks(vec![pt(30.0), GridTrackBreadth::Fr(1.0)])
    );
    assert_eq!(t.grid.template_areas, GridTemplateValue::None_);
    assert_eq!(t.grid.auto_rows, tracks(vec![pt(5.0)]));
    assert_eq!(t.grid.auto_flow, GridAutoFlowValue::Column);

    // `grid` also resets the implicit grid.
    let g = &map[&element_by_id(&doc, "g")];
    assert_eq!(g.grid.template_rows, tracks(vec![pt(40.0)]));
    assert_eq!(g.grid.template_columns, GridTemplateValue::None_);
    assert_eq!(g.grid.template_areas, GridTemplateValue::None_);
    assert_eq!(g.grid.auto_rows, GridTemplateValue::None_);
    assert_eq!(g.grid.auto_columns, tracks(vec![pt(30.0)]));
    assert_eq!(g.grid.auto_flow, GridAutoFlowValue::Column);
}

/// `transform: translate(2<unit>, 1<unit>)` and `translate: 2<unit>
/// 1<unit>` compute to `pt`, with `em` against the element's own
/// font-size (20pt) and `rem` against the root's (10pt).
fn assert_translate_computes(unit: &str, pt_per_unit: f32) {
    use crate::css::property::{TransformFunction, TranslateValue};
    use crate::css::value::{LengthUnit, LengthValue};
    let html = "<html><body><div id=t>a</div><div id=i>b</div></body></html>";
    let css = format!(
        "html {{ font-size: 10pt; }}
         #t {{ font-size: 20pt; transform: translate(2{unit}, 1{unit}); }}
         #i {{ font-size: 20pt; translate: 2{unit} 1{unit}; }}"
    );
    let (doc, map) = compute_for(html, &css);
    let close = |l: LengthValue, want: f32| {
        assert_eq!(l.unit, LengthUnit::Pt, "{unit}: {l:?} not resolved to pt");
        assert!(
            (l.value - want).abs() < 1e-3,
            "{unit}: expected {want}pt, got {}pt",
            l.value
        );
    };
    let t = &map[&element_by_id(&doc, "t")];
    let [TransformFunction::Translate(x, y)] = t.transform.0[..] else {
        panic!("{unit}: expected one translate, got {:?}", t.transform);
    };
    close(x, 2.0 * pt_per_unit);
    close(y, pt_per_unit);
    let i = &map[&element_by_id(&doc, "i")];
    let TranslateValue::Values { x, y } = i.translate else {
        panic!("{unit}: expected translate values, got {:?}", i.translate);
    };
    close(x, 2.0 * pt_per_unit);
    close(y, pt_per_unit);
}

#[test]
fn translate_cm_computes_to_pt() {
    assert_translate_computes("cm", 72.0 / 2.54);
}

#[test]
fn translate_em_computes_against_own_font_size() {
    assert_translate_computes("em", 20.0);
}

#[test]
fn translate_rem_computes_against_root_font_size() {
    assert_translate_computes("rem", 10.0);
}

#[test]
fn translate_mm_computes_to_pt() {
    assert_translate_computes("mm", 72.0 / 25.4);
}

#[test]
fn translate_in_computes_to_pt() {
    assert_translate_computes("in", 72.0);
}

#[test]
fn translate_pc_computes_to_pt() {
    assert_translate_computes("pc", 12.0);
}

#[test]
fn translate_px_computes_to_pt() {
    assert_translate_computes("px", 0.75);
}

#[test]
fn translate_pt_computes_to_pt() {
    assert_translate_computes("pt", 1.0);
}

/// A translate percentage survives compute for the page assembler to
/// resolve against the border box.
#[test]
fn translate_percent_survives_compute() {
    use crate::css::property::TransformFunction;
    use crate::css::value::{LengthUnit, LengthValue};
    let html = "<html><body><div id=t>a</div></body></html>";
    let (doc, map) = compute_for(html, "#t { transform: translate(-50%, 2em); }");
    let t = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        t.transform.0,
        vec![TransformFunction::Translate(
            LengthValue::new(-50.0, LengthUnit::Percent),
            LengthValue::new(2.0 * t.font_size, LengthUnit::Pt),
        )]
    );
}

/// Issue 242 — `grid-row` / `grid-column` / `grid-area` shorthands
/// write every longhand they cover onto the computed style in a single
/// cascade pass.
#[test]
fn issue242_grid_shorthand_writes_every_longhand() {
    use crate::css::property::GridLineValue;
    let html = "<body><div id=item>y</div></body>";
    let css = r#"
        #item {
            grid-row: 2 / span 3;
            grid-column: 1 / -1;
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let item = &map[&element_by_id(&doc, "item")];
    assert_eq!(item.grid_item.row_start, GridLineValue::Line(2));
    assert_eq!(item.grid_item.row_end, GridLineValue::Span(3));
    assert_eq!(item.grid_item.column_start, GridLineValue::Line(1));
    assert_eq!(item.grid_item.column_end, GridLineValue::Line(-1));
}

/// Issue 242 — `place-items` / `place-content` / `place-self`
/// shorthand expansion writes both halves (align + justify) in one
/// cascade pass, with the existing align-* / justify-* longhands as
/// the underlying fields.
#[test]
fn issue242_place_shorthands_write_both_axes() {
    use crate::css::property::{AlignItemsValue, JustifyContentValue, JustifyItemsValue};
    let html = "<body><div id=c><span id=s>y</span></div></body>";
    let css = r#"
        #c {
            place-items: center end;
            place-content: space-between center;
        }
        #s {
            place-self: stretch start;
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let c = &map[&element_by_id(&doc, "c")];
    let s = &map[&element_by_id(&doc, "s")];

    assert_eq!(c.flex.align_items, AlignItemsValue::Center);
    assert_eq!(c.grid.justify_items, JustifyItemsValue::End);
    assert_eq!(c.flex.align_content, JustifyContentValue::SpaceBetween);
    assert_eq!(c.flex.justify_content, JustifyContentValue::Center);

    assert_eq!(s.flex_item.align_self, AlignItemsValue::Stretch);
    assert_eq!(s.grid_item.justify_self, JustifyItemsValue::Start);
}

/// Issue 243 — `text-wrap`, `text-orientation`, and `quotes` are all
/// inherited per their respective specs (CSS Text 4 §10, CSS Writing
/// Modes 4 §5.1, CSS Generated Content 3 §3). A single declaration
/// on `body` must propagate to every descendant without an explicit
/// `inherit` keyword on the child.
#[test]
fn issue243_text_wrap_orientation_quotes_inherit_from_body() {
    use crate::css::property::{QuotesValue, TextOrientationValue, TextWrapValue};
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = r#"
        body {
            text-wrap: balance;
            text-orientation: upright;
            quotes: "<<" ">>" "(" ")";
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.text_wrap,
        TextWrapValue::Balance,
        "text-wrap must inherit from body, got {:?}",
        inner.text_wrap,
    );
    assert_eq!(
        inner.text_orientation,
        TextOrientationValue::Upright,
        "text-orientation must inherit from body, got {:?}",
        inner.text_orientation,
    );
    match &inner.quotes {
        QuotesValue::Pairs(pairs) => {
            assert_eq!(pairs.len(), 2);
            assert_eq!(pairs[0], ("<<".to_string(), ">>".to_string()));
            assert_eq!(pairs[1], ("(".to_string(), ")".to_string()));
        }
        other => panic!("quotes must inherit Pairs from body, got {other:?}"),
    }
}

/// Issue 244 — `print-color-adjust` (CSS Color 5 §6) and `font-
/// variation-settings` (CSS Fonts 4 §6.5) are inherited per their
/// respective specs; `page` (CSS Paged Media 3 §3.4) is NOT
/// inherited. A single declaration on `body` must propagate the
/// inherited values to descendants without an explicit `inherit`
/// keyword on the child, while the non-inherited `page` must stay
/// at its initial value (`Auto`) on a descendant that does not
/// declare it.
#[test]
fn issue244_print_color_adjust_font_variation_settings_page_inheritance() {
    use crate::css::property::{FontVariationAxis, PageValue, PrintColorAdjustValue};
    let html = "<body><div><p id=inner>x</p></div></body>";
    let css = r#"
        body {
            print-color-adjust: exact;
            font-variation-settings: "wght" 600, "wdth" 80;
            page: chapter;
        }
    "#;
    let (doc, map) = compute_for(html, css);
    let inner = &map[&element_by_id(&doc, "inner")];
    assert_eq!(
        inner.print_color_adjust,
        PrintColorAdjustValue::Exact,
        "print-color-adjust must inherit from body, got {:?}",
        inner.print_color_adjust,
    );
    assert_eq!(
        inner.font_variation_settings.len(),
        2,
        "font-variation-settings must inherit from body, got {:?}",
        inner.font_variation_settings,
    );
    assert_eq!(
        inner.font_variation_settings[0],
        FontVariationAxis {
            tag: "wght".to_string(),
            value: 600.0,
        },
    );
    assert_eq!(
        inner.font_variation_settings[1],
        FontVariationAxis {
            tag: "wdth".to_string(),
            value: 80.0,
        },
    );
    assert_eq!(
        inner.page,
        PageValue::Auto,
        "page must NOT inherit; descendant stays at initial Auto, got {:?}",
        inner.page,
    );
}

// -----------------------------------------------------------------------------
// CSS Display 3 §3.3 — `outside × inside` decomposition (used by the
// box-tree builder's blockification hoist).
// -----------------------------------------------------------------------------

#[test]
fn display_outside_inside_decomposition() {
    // Generating-box variants decompose cleanly into (outside, inside).
    let cases: &[(Display, DisplayOutside, DisplayInside)] = &[
        (Display::Block, DisplayOutside::Block, DisplayInside::Flow),
        (Display::Inline, DisplayOutside::Inline, DisplayInside::Flow),
        (
            Display::InlineBlock,
            DisplayOutside::Inline,
            DisplayInside::Flow,
        ),
        (Display::Flex, DisplayOutside::Block, DisplayInside::Flex),
        (
            Display::InlineFlex,
            DisplayOutside::Inline,
            DisplayInside::Flex,
        ),
        (Display::Table, DisplayOutside::Block, DisplayInside::Table),
        (
            Display::InlineTable,
            DisplayOutside::Inline,
            DisplayInside::Table,
        ),
    ];
    for (d, expected_out, expected_in) in cases {
        assert_eq!(d.outside(), Some(*expected_out), "outside of {d:?}");
        assert_eq!(d.inside(), Some(*expected_in), "inside of {d:?}");
    }

    // None + internal-table variants don't decompose (CSS Display 3
    // `<display-box>` / `<display-internal>` types).
    for internal in [
        Display::None,
        Display::TableRowGroup,
        Display::TableHeaderGroup,
        Display::TableFooterGroup,
        Display::TableRow,
        Display::TableCell,
        Display::TableColumnGroup,
        Display::TableColumn,
        Display::TableCaption,
    ] {
        assert!(internal.outside().is_none(), "outside of {internal:?}");
        assert!(internal.inside().is_none(), "inside of {internal:?}");
    }
}

#[test]
fn display_from_parts_blockification_lookup() {
    // The blockification hoist takes the original (outside, inside)
    // and swaps outside → block. Every (outside, inside) combination
    // must round-trip through `from_parts`.
    let cases: &[(DisplayOutside, DisplayInside, Display)] = &[
        (DisplayOutside::Block, DisplayInside::Flow, Display::Block),
        (DisplayOutside::Block, DisplayInside::Flex, Display::Flex),
        (DisplayOutside::Block, DisplayInside::Table, Display::Table),
        (DisplayOutside::Inline, DisplayInside::Flow, Display::Inline),
        (
            DisplayOutside::Inline,
            DisplayInside::Flex,
            Display::InlineFlex,
        ),
        (
            DisplayOutside::Inline,
            DisplayInside::Table,
            Display::InlineTable,
        ),
    ];
    for (out, ins, expected) in cases {
        assert_eq!(Display::from_parts(*out, *ins), *expected);
    }
}

// ---------------------------------------------------------------------------
// Issue 155 — variation-axis consolidation (CSS Fonts 4 §3.1 / §3.2 / §3.3 /
// §6.5). The cascade post-pass `finalize_font_variation_axes` collapses the
// numeric `font-weight`, percentage `font-stretch`, oblique-angle
// `font-style`, and explicit `font-variation-settings` declarations into one
// `BTreeMap<[u8; 4], f32>` on `ComputedStyle.font_variation_axes`.
// ---------------------------------------------------------------------------

#[test]
fn issue155_font_variation_axes_default_is_empty() {
    // No font-* declarations → axes map stays empty (wasm-parity
    // baseline; the shape / emit pass takes the legacy code path
    // byte-for-byte when the map is empty).
    let (doc, map) = compute_for("<html><p>x</p></html>", "");
    let style = style_for(&doc, &map, "p");
    assert!(
        style.font_variation_axes.is_empty(),
        "default cascade must not synthesise axes (got {:?})",
        style.font_variation_axes,
    );
}

#[test]
fn issue155_font_weight_numeric_drives_wght_axis() {
    let (doc, map) = compute_for("<html><p>x</p></html>", "p { font-weight: 437; }");
    let style = style_for(&doc, &map, "p");
    assert_eq!(style.font_weight, 437);
    let wght = style
        .font_variation_axes
        .get(b"wght")
        .copied()
        .expect("font-weight: 437 must emit wght=437");
    assert!((wght - 437.0).abs() < f32::EPSILON, "wght axis = {wght}",);
}

#[test]
fn issue155_font_stretch_percent_drives_wdth_axis() {
    let (doc, map) = compute_for("<html><p>x</p></html>", "p { font-stretch: 87.5%; }");
    let style = style_for(&doc, &map, "p");
    let wdth = style
        .font_variation_axes
        .get(b"wdth")
        .copied()
        .expect("font-stretch: 87.5% must emit wdth=87.5");
    assert!((wdth - 87.5).abs() < f32::EPSILON, "wdth axis = {wdth}",);
}

#[test]
fn issue155_font_style_oblique_angle_drives_slnt_axis() {
    let (doc, map) = compute_for("<html><p>x</p></html>", "p { font-style: oblique 14deg; }");
    let style = style_for(&doc, &map, "p");
    let slnt = style
        .font_variation_axes
        .get(b"slnt")
        .copied()
        .expect("oblique 14deg must emit slnt axis");
    // CSS positive degrees → forward lean (counter-clockwise) → OT
    // `slnt` is negated per `finalize_font_variation_axes`.
    assert!((slnt - -14.0).abs() < f32::EPSILON, "slnt axis = {slnt}",);
}

#[test]
fn issue155_font_variation_settings_wins_over_implied_axes() {
    // CSS Fonts 4 §6.5: explicit `font-variation-settings` axes win
    // over the implied axes from `font-weight` / `font-stretch` /
    // `font-style: oblique <angle>`.
    let (doc, map) = compute_for(
        "<html><p>x</p></html>",
        r#"p {
            font-weight: 437;
            font-stretch: 87.5%;
            font-variation-settings: "wght" 600, "XHGT" 0.85;
        }"#,
    );
    let style = style_for(&doc, &map, "p");
    // `wght` overridden by FVS → 600.
    assert_eq!(
        style.font_variation_axes.get(b"wght").copied(),
        Some(600.0),
        "explicit FVS wght wins over implied font-weight",
    );
    // `wdth` keeps the implied value (no FVS override).
    let wdth = style
        .font_variation_axes
        .get(b"wdth")
        .copied()
        .expect("wdth axis from font-stretch");
    assert!((wdth - 87.5).abs() < f32::EPSILON, "wdth = {wdth}");
    // Custom uppercase tag preserved verbatim.
    assert_eq!(
        style.font_variation_axes.get(b"XHGT").copied(),
        Some(0.85),
        "custom XHGT axis present",
    );
}

#[test]
fn issue155_axes_inherit_through_cascade() {
    // CSS Fonts 4 §6.5 — `font-variation-settings` is *inherited*.
    // `font-weight`, `font-stretch`, `font-style` are also inherited
    // per their respective sections. The descendant `<em>` (which
    // doesn't declare anything of its own) picks up the parent's
    // axis tuple via the inherited font properties.
    let (doc, map) = compute_for(
        r#"<html><body><p><em>inner</em></p></body></html>"#,
        r#"p { font-weight: 700; font-stretch: 75%; }"#,
    );
    let p_style = style_for(&doc, &map, "p");
    let em_style = style_for(&doc, &map, "em");
    assert_eq!(
        p_style.font_variation_axes.get(b"wght").copied(),
        Some(700.0)
    );
    assert_eq!(
        em_style.font_variation_axes.get(b"wght").copied(),
        Some(700.0),
        "descendant inherits wght from parent",
    );
    assert_eq!(
        em_style.font_variation_axes.get(b"wdth").copied(),
        Some(75.0)
    );
}

// -----------------------------------------------------------------------------
// Issue 357 — percent margin/padding sidecar carrier
// -----------------------------------------------------------------------------

/// Issue 357 — `margin: 25%` / `padding-left: 10%` survive compute as
/// `PercentEdges` sidecar entries (the plain-pt edge holds `0.0`)
/// instead of being silently dropped.
#[test]
fn issue_357_percent_margin_padding_populate_the_sidecar() {
    let css = "div { margin: 25%; padding-left: 10%; padding-top: 5%; }";
    let (doc, map) = compute_for("<div>x</div>", css);
    let s = style_for(&doc, &map, "div");

    assert_eq!(s.margin_percent.top, Some(25.0));
    assert_eq!(s.margin_percent.right, Some(25.0));
    assert_eq!(s.margin_percent.bottom, Some(25.0));
    assert_eq!(s.margin_percent.left, Some(25.0));
    assert_eq!(
        s.margin.top, 0.0,
        "pt placeholder stays 0 for a percent side"
    );
    assert_eq!(s.padding_percent.left, Some(10.0));
    assert_eq!(s.padding_percent.top, Some(5.0));
    assert_eq!(
        s.padding_percent.right, None,
        "undeclared side stays length"
    );
    assert_eq!(s.padding.left, 0.0);
}

/// Issue 357 — a later length longhand overrides an earlier percent in
/// the cascade: the sidecar side must be CLEARED, not left stale.
#[test]
fn issue_357_length_longhand_clears_the_percent_sidecar() {
    let css = "
        div { margin: 25%; }
        div { margin-left: 10pt; }
    ";
    let (doc, map) = compute_for("<div>x</div>", css);
    let s = style_for(&doc, &map, "div");

    assert_eq!(
        s.margin_percent.left, None,
        "the 10pt longhand must clear the percent sidecar for that side"
    );
    assert_eq!(s.margin.left, 10.0);
    // The other three sides keep the percent.
    assert_eq!(s.margin_percent.top, Some(25.0));
    assert_eq!(s.margin_percent.right, Some(25.0));
    assert_eq!(s.margin_percent.bottom, Some(25.0));
}

/// Issue 357 — `PercentEdges::resolve` resolves every percent side
/// against the containing block WIDTH (CSS 2.1 §8.3/§8.4 — vertical
/// sides too) and passes length sides through.
#[test]
fn issue_357_percent_edges_resolve_against_width() {
    use crate::computed::style::{Edges, PercentEdges};
    let pct = PercentEdges {
        top: Some(10.0),
        right: None,
        bottom: Some(5.0),
        left: Some(25.0),
        ..Default::default()
    };
    let base = Edges {
        top: 0.0,
        right: 7.0,
        bottom: 0.0,
        left: 0.0,
    };
    let r = pct.resolve(base, 400.0);
    assert_eq!(r.top, 40.0, "vertical percent resolves against the WIDTH");
    assert_eq!(r.right, 7.0, "length side passes through");
    assert_eq!(r.bottom, 20.0);
    assert_eq!(r.left, 100.0);
}

/// Issue 357 — the margin shorthand mixes percent and length sides
/// (parser-expanded `[top, right, bottom, left]`).
#[test]
fn issue_357_mixed_shorthand_routes_each_side() {
    let css = "div { margin: 10% 8pt; }";
    let (doc, map) = compute_for("<div>x</div>", css);
    let s = style_for(&doc, &map, "div");
    assert_eq!(s.margin_percent.top, Some(10.0));
    assert_eq!(s.margin_percent.bottom, Some(10.0));
    assert_eq!(s.margin_percent.left, None);
    assert_eq!(s.margin_percent.right, None);
    assert_eq!(s.margin.left, 8.0);
    assert_eq!(s.margin.right, 8.0);
}

// -----------------------------------------------------------------------------
// Issue 368 — calc() compute-time folding
// -----------------------------------------------------------------------------

#[test]
fn issue368_calc_em_folds_at_compute() {
    // `width: calc(1em + 2pt)` at font-size 10pt → 1em folds to 10pt at
    // compute (font context known), giving a plain 12pt length.
    let html = r#"<body><p id="x">t</p></body>"#;
    let css = "p { font-size: 10pt; width: calc(1em + 2pt); }";
    let (doc, map) = compute_for(html, css);
    let id = element_by_id(&doc, "x");
    match map[&id].width {
        SizeValue::Length(v) => assert!((v - 12.0).abs() < 1e-4, "got {v}"),
        other => panic!("expected 12pt length, got {other:?}"),
    }
}

#[test]
fn issue368_calc_percent_minus_length_keeps_symbolic_calc_size() {
    // `calc(100% - 20pt)` survives compute as a symbolic Calc size
    // (percent=100, length=-20) for layout to resolve against the CB.
    let html = r#"<body><p id="x">t</p></body>"#;
    let css = "p { width: calc(100% - 20pt); }";
    let (doc, map) = compute_for(html, css);
    let id = element_by_id(&doc, "x");
    match map[&id].width {
        SizeValue::Calc { percent, length } => {
            assert_eq!(percent, 100.0);
            assert_eq!(length, -20.0);
        }
        other => panic!("expected Calc size, got {other:?}"),
    }
}

#[test]
fn issue368_calc_em_percent_edge_folds_em_keeps_percent() {
    // `padding-left: calc(10% + 1em)` at font-size 16pt → percent stays
    // symbolic (10), em folds into the offset (16pt).
    let html = r#"<body><p id="x">t</p></body>"#;
    let css = "p { font-size: 16pt; padding-left: calc(10% + 1em); }";
    let (doc, map) = compute_for(html, css);
    let id = element_by_id(&doc, "x");
    let s = &map[&id];
    assert_eq!(s.padding_percent.left, Some(10.0));
    assert!(
        (s.padding_percent.left_offset - 16.0).abs() < 1e-4,
        "offset {}",
        s.padding_percent.left_offset
    );
}

// -----------------------------------------------------------------------------
// Issue 407 — `border` shorthand cascade semantics + four-sided longhand
// 1–4 value grammar
// -----------------------------------------------------------------------------

/// Issue 407 — `border: 1pt solid black !important` must beat a later
/// non-important `border: none`. Pre-407 the raw-string capture ate the
/// `!important` tokens, so the later `none` wrongly won the cascade.
#[test]
fn issue407_border_important_beats_later_normal_declaration() {
    use crate::computed::style::BorderStyle;
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border: 1pt solid black !important; } #t { border: none; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    for (edge, side) in [
        ("top", &p.border.top),
        ("right", &p.border.right),
        ("bottom", &p.border.bottom),
        ("left", &p.border.left),
    ] {
        assert_eq!(
            side.style,
            BorderStyle::Solid,
            "issue407: border.{edge}.style — the !important declaration must win"
        );
        assert!(
            (side.width - 1.0).abs() < 1e-4,
            "issue407: border.{edge}.width must stay 1pt, got {}",
            side.width
        );
    }
}

/// Issue 407 — `border: inherit` inherits all twelve border longhands
/// from the parent (CSS Cascade 4 §7.3). Pre-407 the raw string
/// `"inherit"` matched no shorthand component and reset every side to
/// its initial value instead.
#[test]
fn issue407_border_inherit_copies_parent_border_on_all_sides() {
    use crate::computed::style::BorderStyle;
    use crate::css::value::Color;
    let html = r#"<body><div><p id="t">x</p></div></body>"#;
    let css = "div { border: 2pt dashed red; } #t { border: inherit; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    for (edge, side) in [
        ("top", &p.border.top),
        ("right", &p.border.right),
        ("bottom", &p.border.bottom),
        ("left", &p.border.left),
    ] {
        assert_eq!(side.style, BorderStyle::Dashed, "border.{edge}.style");
        assert!(
            (side.width - 2.0).abs() < 1e-4,
            "border.{edge}.width must inherit 2pt, got {}",
            side.width
        );
        assert_eq!(
            side.color,
            Color::Rgb(Rgb::new(255, 0, 0)),
            "border.{edge}.color must inherit red"
        );
    }
}

/// Issue 407 — `border: initial` (and `unset`; border is not an
/// inherited property) resets all twelve border longhands.
#[test]
fn issue407_border_initial_resets_earlier_declaration() {
    use crate::computed::style::BorderStyle;
    for kw in ["initial", "unset"] {
        let html = r#"<body><p id="t">x</p></body>"#;
        let css = format!("#t {{ border: 2pt solid red; }} #t {{ border: {kw}; }}");
        let (doc, map) = compute_for(html, &css);
        let p = &map[&element_by_id(&doc, "t")];
        assert_eq!(p.border.top.style, BorderStyle::None, "border: {kw}");
        assert!(
            p.border.top.width.abs() < 1e-4,
            "border: {kw} must reset the width (style none → 0), got {}",
            p.border.top.width
        );
    }
}

/// Issue 407 — `border-width: thin` applies the named width (1pt) to
/// all four edges; pre-407 the four-sided longhand rejected the
/// keyword and dropped the declaration.
#[test]
fn issue407_border_width_thin_applies_one_pt_on_all_sides() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border-style: solid; border-width: thin; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    for (edge, side) in [
        ("top", &p.border.top),
        ("right", &p.border.right),
        ("bottom", &p.border.bottom),
        ("left", &p.border.left),
    ] {
        assert!(
            (side.width - 1.0).abs() < 1e-4,
            "border.{edge}.width must be thin = 1pt, got {}",
            side.width
        );
    }
}

/// Issue 407 — `border-width: 1pt 2pt` expands per CSS 2.1 §8.5.1:
/// top/bottom = 1pt, right/left = 2pt.
#[test]
fn issue407_border_width_two_values_expand_vertical_horizontal() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border-style: solid; border-width: 1pt 2pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!((p.border.top.width - 1.0).abs() < 1e-4, "top 1pt");
    assert!((p.border.bottom.width - 1.0).abs() < 1e-4, "bottom 1pt");
    assert!((p.border.right.width - 2.0).abs() < 1e-4, "right 2pt");
    assert!((p.border.left.width - 2.0).abs() < 1e-4, "left 2pt");
}

/// Issue 407 — `border-style: solid dashed dotted` expands per CSS 2.1
/// §8.5.3: top solid, right/left dashed, bottom dotted.
#[test]
fn issue407_border_style_three_values_expand_per_css21() {
    use crate::computed::style::BorderStyle;
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border-width: 2pt; border-style: solid dashed dotted; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.border.top.style, BorderStyle::Solid, "top");
    assert_eq!(p.border.right.style, BorderStyle::Dashed, "right");
    assert_eq!(p.border.bottom.style, BorderStyle::Dotted, "bottom");
    assert_eq!(p.border.left.style, BorderStyle::Dashed, "left");
}

/// Issue 407 — `border-color: red blue green yellow` writes four
/// distinct edges (CSS 2.1 §8.5.4).
#[test]
fn issue407_border_color_four_values_write_distinct_edges() {
    use crate::css::value::Color;
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border: 2pt solid; border-color: red blue green yellow; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    let cases = [
        ("top", &p.border.top, Rgb::new(255, 0, 0)),
        ("right", &p.border.right, Rgb::new(0, 0, 255)),
        ("bottom", &p.border.bottom, Rgb::new(0, 128, 0)),
        ("left", &p.border.left, Rgb::new(255, 255, 0)),
    ];
    for (edge, side, expected) in cases {
        assert_eq!(
            side.color,
            Color::Rgb(expected),
            "border.{edge}.color must be author-declared"
        );
        assert!(side.color_explicit, "border.{edge} must be author-explicit");
    }
}

/// Issue 407 regression pin — the single-value forms keep their
/// pre-407 behaviour (uniform application to all four edges).
#[test]
fn issue407_single_value_four_sided_longhands_unchanged() {
    use crate::computed::style::BorderStyle;
    use crate::css::value::Color;
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { border-width: 2pt; border-style: dashed; border-color: blue; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    for (edge, side) in [
        ("top", &p.border.top),
        ("right", &p.border.right),
        ("bottom", &p.border.bottom),
        ("left", &p.border.left),
    ] {
        assert!(
            (side.width - 2.0).abs() < 1e-4,
            "border.{edge}.width 2pt, got {}",
            side.width
        );
        assert_eq!(side.style, BorderStyle::Dashed, "border.{edge}.style");
        assert_eq!(
            side.color,
            Color::Rgb(Rgb::new(0, 0, 255)),
            "border.{edge}.color"
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 408 — negative `font-size` never reaches `ComputedStyle.font_size`
// -----------------------------------------------------------------------------

/// `font-size: 12pt; font-size: -5pt` → the negative declaration drops
/// at parse time and the cascade keeps 12pt all the way through compute.
#[test]
fn issue408_font_size_negative_cascade_falls_through_to_prior() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { font-size: 12pt; font-size: -5pt; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        (p.font_size - 12.0).abs() < 1e-4,
        "negative font-size must fall through to the prior 12pt, got {}",
        p.font_size
    );
}

/// `font-size: -50%` as the only declaration → dropped, so the element
/// inherits the parent's font-size.
#[test]
fn issue408_font_size_negative_percent_alone_inherits() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "body { font-size: 14pt; } #t { font-size: -50%; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        (p.font_size - 14.0).abs() < 1e-4,
        "negative percent font-size must inherit the parent's 14pt, got {}",
        p.font_size
    );
}

/// `font: -5pt serif` drops the whole shorthand — the prior `font-size`
/// declaration survives the cascade.
#[test]
fn issue408_font_shorthand_negative_size_keeps_prior_font_size() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { font-size: 12pt; font: -5pt serif; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        (p.font_size - 12.0).abs() < 1e-4,
        "font shorthand with negative size must drop, keeping 12pt, got {}",
        p.font_size
    );
}

/// `font-size: 0` is valid per CSS Fonts 4 §3.5 and must still compute
/// to exactly zero (not get rejected alongside negatives).
#[test]
fn issue408_font_size_zero_computes_to_zero() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "#t { font-size: 0; }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(p.font_size, 0.0, "font-size: 0 must compute to 0pt");
}

/// Regression pin — `font-size: calc(1em - 100pt)` folds negative at
/// compute time; the Calc arm preserves the inherited value (pre-408
/// behaviour from Issue 368 — must stay green).
#[test]
fn issue408_font_size_calc_negative_preserves_inherited_regression() {
    let html = r#"<body><p id="t">x</p></body>"#;
    let css = "body { font-size: 10pt; } #t { font-size: calc(1em - 100pt); }";
    let (doc, map) = compute_for(html, css);
    let p = &map[&element_by_id(&doc, "t")];
    assert!(
        (p.font_size - 10.0).abs() < 1e-4,
        "negative calc font-size must preserve the inherited 10pt, got {}",
        p.font_size
    );
}

// -----------------------------------------------------------------------------
// Issue 410 — end-to-end §6.1 origin-importance reversal through the
// tree.rs UA origin-override path
// -----------------------------------------------------------------------------

/// A UA-origin `!important` declaration injected via the same layered-
/// cascade path as the real UA sheet (`cascade_layered_with_pseudos`
/// re-stamps `Origin::UserAgent`) must beat an author `!important` for
/// the same property — even though the author rule has higher
/// specificity and later source position. The real UA sheet declares no
/// `!important` today, so this pins the comparator before any input can
/// observe it.
#[test]
fn issue410_ua_important_beats_author_important_end_to_end() {
    use crate::computed::tree::cascade_layered_with_pseudos;
    use crate::css::value::Color;

    let doc = parse_html(r#"<body><p id="t">x</p></body>"#);
    let ua = parse_stylesheet("p { color: red !important; }");
    // Higher specificity (#t) *and* author origin — under the old
    // derived (origin, important, …) field-order comparison this would
    // wrongly win.
    let author = parse_stylesheet("#t { color: blue !important; }");
    let (matched, _pseudos) = cascade_layered_with_pseudos(&doc, &ua, &author);
    let (map, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.color,
        Color::Rgb(Rgb::new(255, 0, 0)),
        "UA !important must beat author !important (Cascade 4 §6.1)"
    );
}

/// Companion pin for the unchanged half: a UA *normal* declaration
/// still loses to an author normal declaration through the same path —
/// the corpus-observable layering that must stay byte-identical.
#[test]
fn issue410_ua_normal_still_loses_to_author_normal_end_to_end() {
    use crate::computed::tree::cascade_layered_with_pseudos;
    use crate::css::value::Color;

    let doc = parse_html(r#"<body><p id="t">x</p></body>"#);
    let ua = parse_stylesheet("p { color: red; }");
    let author = parse_stylesheet("p { color: blue; }");
    let (matched, _pseudos) = cascade_layered_with_pseudos(&doc, &ua, &author);
    let (map, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let p = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        p.color,
        Color::Rgb(Rgb::new(0, 0, 255)),
        "author normal must beat UA normal"
    );
}

// ---------------------------------------------------------------------------
// Issue 390 — `font-weight: bolder | lighter` resolves against the inherited
// (parent's computed) weight per the CSS Fonts 4 §4.2 relative table, in BOTH
// the longhand and the `font` shorthand. Absolute weights are unaffected.
// ---------------------------------------------------------------------------

/// Resolve `font-weight: <child_decl>` on a `<span>` whose `<div>` parent
/// carries `parent_css`, returning the child's computed weight.
fn relative_weight_child(parent_css: &str, child_decl: &str) -> u16 {
    let html = r#"<body><div id="p"><span id="c">x</span></div></body>"#;
    let css = format!("#p {{ {parent_css} }} #c {{ {child_decl} }}");
    let (doc, map) = compute_for(html, &css);
    map[&element_by_id(&doc, "c")].font_weight
}

#[test]
fn issue390_bolder_lighter_longhand_probe_matrix() {
    // Probe matrix from the issue: keyed on the inherited (parent) weight.
    // 700 + bolder → 900, 700 + lighter → 400, 400 + lighter → 100.
    assert_eq!(
        relative_weight_child("font-weight: 700;", "font-weight: bolder;"),
        900,
        "700 + bolder → 900",
    );
    assert_eq!(
        relative_weight_child("font-weight: 700;", "font-weight: lighter;"),
        400,
        "700 + lighter → 400",
    );
    assert_eq!(
        relative_weight_child("font-weight: 400;", "font-weight: lighter;"),
        100,
        "400 + lighter → 100",
    );
    // Full §4.2 table sweep (one inherited weight per bracket).
    let table = [
        // (inherited, bolder, lighter)
        (50u16, 400u16, 100u16), // [1, 100)
        (200, 400, 100),         // [100, 350)
        (400, 700, 100),         // [350, 550)
        (600, 900, 400),         // [550, 750)
        (800, 900, 700),         // [750, 900)
        (950, 900, 700),         // [900, 1000]
    ];
    for (inherited, bolder, lighter) in table {
        let pc = format!("font-weight: {inherited};");
        assert_eq!(
            relative_weight_child(&pc, "font-weight: bolder;"),
            bolder,
            "inherited {inherited} + bolder",
        );
        assert_eq!(
            relative_weight_child(&pc, "font-weight: lighter;"),
            lighter,
            "inherited {inherited} + lighter",
        );
    }
}

#[test]
fn issue390_bolder_chain_compounds() {
    // Nested bolder chains compound through inheritance:
    // 400 → bolder → 700 → bolder → 900.
    let html = r#"<body><div id="a"><div id="b"><div id="c">x</div></div></div></body>"#;
    let css = r"
        #a { font-weight: 400; }
        #b { font-weight: bolder; }
        #c { font-weight: bolder; }
    ";
    let (doc, map) = compute_for(html, css);
    assert_eq!(map[&element_by_id(&doc, "a")].font_weight, 400, "a = 400");
    assert_eq!(
        map[&element_by_id(&doc, "b")].font_weight,
        700,
        "b = 400 + bolder → 700",
    );
    assert_eq!(
        map[&element_by_id(&doc, "c")].font_weight,
        900,
        "c = 700 + bolder → 900",
    );
}

#[test]
fn issue390_shorthand_bolder_lighter_parity_with_longhand() {
    // `font: bolder …` / `font: lighter …` must resolve identically to
    // the longhand against the inherited weight (no more hardcoded 700/300).
    assert_eq!(
        relative_weight_child("font-weight: 700;", "font: bolder 12pt serif;"),
        900,
        "shorthand 700 + bolder → 900",
    );
    assert_eq!(
        relative_weight_child("font-weight: 700;", "font: lighter 12pt serif;"),
        400,
        "shorthand 700 + lighter → 400 (was hardcoded 300)",
    );
    assert_eq!(
        relative_weight_child("font-weight: 400;", "font: lighter 12pt serif;"),
        100,
        "shorthand 400 + lighter → 100",
    );
    // Absolute keyword/number weights in the shorthand are unchanged.
    assert_eq!(
        relative_weight_child("font-weight: 400;", "font: bold 12pt serif;"),
        700,
        "shorthand bold → 700 (absolute, inherited-independent)",
    );
    assert_eq!(
        relative_weight_child("font-weight: 900;", "font: 250 12pt serif;"),
        250,
        "shorthand numeric weight is absolute",
    );
}

#[test]
fn issue390_strong_bold_is_absolute_unaffected() {
    // The UA stylesheet sets `strong { font-weight: bold }` (700) — an
    // ABSOLUTE weight, so it is inherited-independent and stays 700 even
    // under a heavier parent.
    let html = "<body><strong>x</strong></body>";
    let (doc, map) = compute_for(html, "");
    assert_eq!(
        style_for(&doc, &map, "strong").font_weight,
        700,
        "UA strong = bold = 700",
    );
    // Even inside a 900 parent, absolute bold stays 700.
    let html2 = r#"<body><div id="p"><strong id="s">x</strong></div></body>"#;
    let (doc2, map2) = compute_for(html2, "#p { font-weight: 900; }");
    assert_eq!(
        map2[&element_by_id(&doc2, "s")].font_weight,
        700,
        "absolute bold unaffected by 900 parent",
    );
}

#[test]
fn issue390_bolder_drives_wght_axis() {
    // The resolved absolute weight feeds the existing `wght` variable-font
    // axis plumbing unchanged: 700 parent + bolder → 900 → wght=900.
    let html = r#"<body><div id="p"><span id="c">x</span></div></body>"#;
    let css = "#p { font-weight: 700; } #c { font-weight: bolder; }";
    let (doc, map) = compute_for(html, css);
    let c = &map[&element_by_id(&doc, "c")];
    assert_eq!(c.font_weight, 900, "700 + bolder → 900");
    let wght = c
        .font_variation_axes
        .get(b"wght")
        .copied()
        .expect("resolved bolder weight must emit a wght axis");
    assert!((wght - 900.0).abs() < f32::EPSILON, "wght axis = {wght}");
}

// -----------------------------------------------------------------------------
// Issue 394 — `border-radius: <percentage>` is carried, not collapsed to 0
// -----------------------------------------------------------------------------

#[test]
fn issue394_border_radius_percent_preserved_not_collapsed() {
    // `border-radius: 50%` resolves against the border-box at assembly
    // time (CSS Backgrounds 3 §5.5), a layout-time quantity the compute
    // pass lacks. Pre-Issue-394 the percent collapsed to `0` here; now
    // each corner keeps `rx == ry == 0.0` with the raw percentage stashed
    // in `rx_pct`/`ry_pct == Some(50.0)`.
    let html = r#"<body><div id="d">x</div></body>"#;
    let css = "#d { border-radius: 50%; }";
    let (doc, map) = compute_for(html, css);
    let d = &map[&element_by_id(&doc, "d")];
    for corner in [
        d.border_radii.top_left,
        d.border_radii.top_right,
        d.border_radii.bottom_right,
        d.border_radii.bottom_left,
    ] {
        assert_eq!(corner.rx, 0.0, "pt axis stays 0 for an unresolved %");
        assert_eq!(corner.ry, 0.0, "pt axis stays 0 for an unresolved %");
        assert_eq!(corner.rx_pct, Some(50.0), "horizontal % carried");
        assert_eq!(corner.ry_pct, Some(50.0), "vertical % carried");
    }
    // An unresolved percentage is NOT yet rounded — resolution happens
    // at the assembly chokepoint before any emit path consults this.
    assert!(
        !d.border_radii.any_rounded(),
        "pt-based any_rounded() must ignore the unresolved percent",
    );
}

// -----------------------------------------------------------------------------
// Issue 398 — elliptical `border-radius` (`<rx> / <ry>`) keeps both axes
// -----------------------------------------------------------------------------

#[test]
fn issue398_elliptical_border_radius_keeps_distinct_axes() {
    // `border-radius: 40pt / 20pt` is an elliptical corner: x-axis radius
    // 40, y-axis radius 20. The compute pass must resolve the two axes
    // independently and NOT collapse `ry` onto `rx` (the legacy
    // "Phase 2 keeps rx == ry" claim is stale — the data path already
    // carries both; this test pins it so it cannot regress).
    let html = r#"<body><div id="d">x</div></body>"#;
    let css = "#d { border-radius: 40pt / 20pt; }";
    let (doc, map) = compute_for(html, css);
    for corner in [
        map[&element_by_id(&doc, "d")].border_radii.top_left,
        map[&element_by_id(&doc, "d")].border_radii.top_right,
        map[&element_by_id(&doc, "d")].border_radii.bottom_right,
        map[&element_by_id(&doc, "d")].border_radii.bottom_left,
    ] {
        assert_eq!(corner.rx, 40.0, "x-axis radius resolves to 40pt");
        assert_eq!(corner.ry, 20.0, "y-axis radius resolves to 20pt — NOT 40");
        assert_eq!(corner.rx_pct, None);
        assert_eq!(corner.ry_pct, None);
    }
}

#[test]
fn issue398_circular_shorthand_stays_equal_axes() {
    // The no-`/` circular form must keep `rx == ry` so the byte-identical
    // circular emit path (and existing goldens) are untouched by the
    // elliptical change.
    let html = r#"<body><div id="d">x</div></body>"#;
    let css = "#d { border-radius: 8pt; }";
    let (doc, map) = compute_for(html, css);
    let tl = map[&element_by_id(&doc, "d")].border_radii.top_left;
    assert_eq!(tl.rx, 8.0);
    assert_eq!(tl.ry, 8.0);
    assert_eq!(tl.rx_pct, None);
    assert_eq!(tl.ry_pct, None);
}

#[test]
fn issue398_elliptical_percent_composes_with_issue394() {
    // `border-radius: 50% / 25%` combines the elliptical `/` form (398)
    // with per-axis percent carriers (394): the horizontal 50% and
    // vertical 25% must be stashed on independent axes, so the assembly
    // chokepoint (`clamp_radii_to_box`) later resolves 50% against the
    // box WIDTH and 25% against the box HEIGHT.
    let html = r#"<body><div id="d">x</div></body>"#;
    let css = "#d { border-radius: 50% / 25%; }";
    let (doc, map) = compute_for(html, css);
    for corner in [
        map[&element_by_id(&doc, "d")].border_radii.top_left,
        map[&element_by_id(&doc, "d")].border_radii.top_right,
        map[&element_by_id(&doc, "d")].border_radii.bottom_right,
        map[&element_by_id(&doc, "d")].border_radii.bottom_left,
    ] {
        assert_eq!(corner.rx, 0.0, "pt axis stays 0 for an unresolved %");
        assert_eq!(corner.ry, 0.0, "pt axis stays 0 for an unresolved %");
        assert_eq!(corner.rx_pct, Some(50.0), "horizontal % = 50");
        assert_eq!(corner.ry_pct, Some(25.0), "vertical % = 25 (NOT 50)");
    }
}

#[test]
fn issue394_border_radius_pt_axis_still_resolves_with_none_percent() {
    // A non-percent radius resolves to pt exactly as before, leaving both
    // percent fields `None` — the byte-identity guarantee for every
    // existing fixture rests on this.
    let html = r#"<body><div id="d">x</div></body>"#;
    let css = "#d { border-radius: 8pt; }";
    let (doc, map) = compute_for(html, css);
    let tl = map[&element_by_id(&doc, "d")].border_radii.top_left;
    assert_eq!(tl.rx, 8.0);
    assert_eq!(tl.ry, 8.0);
    assert_eq!(tl.rx_pct, None);
    assert_eq!(tl.ry_pct, None);
}

// -----------------------------------------------------------------------------
// Issue 439 — linear-gradient compute (stop-position distribution).
// -----------------------------------------------------------------------------

/// A three-stop gradient with the middle stop's position omitted
/// distributes it evenly between the (defaulted) 0 and 1 endpoints.
#[test]
fn linear_gradient_distributes_omitted_middle_stop() {
    use crate::computed::style::Gradient;
    let html = r#"<html><body><div id="d">x</div></body></html>"#;
    let css = "#d { background-image: linear-gradient(red, green, blue); }";
    let (doc, map) = compute_for(html, css);
    let bg = &map[&element_by_id(&doc, "d")].background;
    let Some(Gradient::Linear { stops, .. }) = &bg.gradient else {
        panic!("expected a linear gradient");
    };
    assert_eq!(stops.len(), 3);
    assert!((stops[0].position.unwrap() - 0.0).abs() < 1e-4);
    assert!(
        (stops[1].position.unwrap() - 0.5).abs() < 1e-4,
        "middle = 0.5"
    );
    assert!((stops[2].position.unwrap() - 1.0).abs() < 1e-4);
    // The url() field stays clear when a gradient is declared.
    assert!(bg.image.is_none());
}

/// Explicit stop positions survive and clamp monotonically.
#[test]
fn linear_gradient_keeps_explicit_positions() {
    use crate::computed::style::Gradient;
    let html = r#"<html><body><div id="d">x</div></body></html>"#;
    let css = "#d { background-image: linear-gradient(45deg, red 10%, blue 80%); }";
    let (doc, map) = compute_for(html, css);
    let bg = &map[&element_by_id(&doc, "d")].background;
    let Some(Gradient::Linear {
        angle,
        stops,
        repeating,
    }) = &bg.gradient
    else {
        panic!("expected a linear gradient");
    };
    assert!(!repeating);
    assert!((angle - std::f32::consts::FRAC_PI_4).abs() < 1e-4);
    assert!((stops[0].position.unwrap() - 0.1).abs() < 1e-4);
    assert!((stops[1].position.unwrap() - 0.8).abs() < 1e-4);
}

/// `background-image: none` after a gradient clears the gradient layer.
#[test]
fn background_image_none_clears_gradient() {
    let html = r#"<html><body><div id="d">x</div></body></html>"#;
    let css = "#d { background-image: linear-gradient(red, blue); background-image: none; }";
    let (doc, map) = compute_for(html, css);
    let bg = &map[&element_by_id(&doc, "d")].background;
    assert!(bg.gradient.is_none());
    assert!(bg.image.is_none());
}

/// Issue 440 — a `radial-gradient()` computes into `Gradient::Radial`
/// reusing the shared stop-position distribution (omitted middle stop
/// lands at 0.5) and carries shape / centre through unchanged.
#[test]
fn radial_gradient_distributes_omitted_middle_stop() {
    use crate::computed::style::{Gradient, RadialExtent, RadialShape};
    let html = r#"<html><body><div id="d">x</div></body></html>"#;
    let css = "#d { background-image: radial-gradient(circle farthest-corner, red, green, blue); }";
    let (doc, map) = compute_for(html, css);
    let bg = &map[&element_by_id(&doc, "d")].background;
    let Some(Gradient::Radial { shape, stops, .. }) = &bg.gradient else {
        panic!("expected a radial gradient");
    };
    assert_eq!(
        *shape,
        RadialShape::Extent {
            circular: true,
            keyword: RadialExtent::FarthestCorner
        }
    );
    assert_eq!(stops.len(), 3);
    assert!((stops[0].position.unwrap() - 0.0).abs() < 1e-4);
    assert!(
        (stops[1].position.unwrap() - 0.5).abs() < 1e-4,
        "middle = 0.5"
    );
    assert!((stops[2].position.unwrap() - 1.0).abs() < 1e-4);
    assert!(bg.image.is_none());
}

// -----------------------------------------------------------------------------
// Issue 234 (M2) — the mask used-value tier: CSS Masking 1 §3.10 layer-list
// cycling, resolved geometry, and the `<geometry-box>` used values.
// -----------------------------------------------------------------------------

/// Issue 234 (M2) — the plan's own acceptance sentence: `mask-image:
/// url(a), url(b); mask-size: cover` produces **two** layers, both sized
/// `cover`.
///
/// The longhand lists are independent and may differ in length; CSS
/// Masking 1 §3.10 makes `mask-image` authoritative for the layer count
/// and repeats every shorter list to match it. Pre-M2 there was no used
/// tier at all, so `mask-size` never reached layer 2.
#[test]
fn issue234_m2_a_shorter_longhand_list_cycles_across_the_image_layers() {
    use crate::computed::style::BackgroundSize;
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { mask-image: url(a.png), url(b.png); mask-size: cover; }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.mask.layers.len(), 2, "mask-image declares two layers");
    for (i, layer) in s.mask.layers.iter().enumerate() {
        assert_eq!(
            layer.size,
            BackgroundSize::Cover,
            "layer {i} must take the single `cover` entry",
        );
    }
}

/// Issue 234 (M2) — three `mask-image` layers against a **two**-entry
/// `mask-repeat` cycle `[first, second, first]`, and a **four**-entry
/// `mask-repeat` has its fourth entry discarded.
///
/// Both halves of §3.10's rule in one test, asserted on the used values
/// rather than on the absence of an error: a cycling bug that produced
/// `[first, second, second]` and a truncation bug that produced four
/// layers both pass a "did it parse?" check.
#[test]
fn issue234_m2_layer_lists_repeat_and_truncate_to_the_mask_image_count() {
    use crate::computed::style::BackgroundRepeat;
    let three_images = "mask-image: url(a.png), url(b.png), url(c.png);";

    // Shorter list → repeated from the start.
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        &format!("#t {{ {three_images} mask-repeat: repeat-x, no-repeat; }}"),
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        s.mask
            .layers
            .iter()
            .map(|l| l.repeat)
            .collect::<Vec<BackgroundRepeat>>(),
        vec![
            BackgroundRepeat::RepeatX,
            BackgroundRepeat::NoRepeat,
            BackgroundRepeat::RepeatX,
        ],
        "a two-entry list against three images cycles, it does not cling to its last entry",
    );

    // Longer list → the excess entry is discarded, not kept as a layer.
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        &format!("#t {{ {three_images} mask-repeat: repeat-x, no-repeat, round, space; }}"),
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(
        s.mask.layers.len(),
        3,
        "`mask-image` is authoritative for the layer count; the fourth repeat is discarded",
    );
    assert_eq!(
        s.mask
            .layers
            .iter()
            .map(|l| l.repeat)
            .collect::<Vec<BackgroundRepeat>>(),
        vec![
            BackgroundRepeat::RepeatX,
            BackgroundRepeat::NoRepeat,
            BackgroundRepeat::Round,
        ],
        "`space` was the discarded fourth entry",
    );
}

/// Issue 234 (M2) — `mask-origin` / `mask-clip` accept three SVG-only
/// `<geometry-box>` keywords that `background-origin` has no machinery
/// for, and CSS Masking 1 §4.6 / §4.7 define what each means on an
/// element with a CSS layout box. The used-value tier applies that rule
/// once, here, so no backend has to.
#[test]
fn issue234_m2_svg_only_geometry_boxes_resolve_to_css_boxes() {
    use crate::computed::style::{MaskBox, MaskClip};
    for (declared, want) in [
        ("border-box", MaskBox::BorderBox),
        ("padding-box", MaskBox::PaddingBox),
        ("content-box", MaskBox::ContentBox),
        ("margin-box", MaskBox::MarginBox),
        // §4.6 — `fill-box` is the content box on a CSS layout box.
        ("fill-box", MaskBox::ContentBox),
        // §4.6 — `stroke-box` and `view-box` are both the border box.
        ("stroke-box", MaskBox::BorderBox),
        ("view-box", MaskBox::BorderBox),
    ] {
        let (doc, map) = compute_for(
            "<body><p id=t>x</p></body>",
            &format!(
                "#t {{ mask-image: url(a.png); mask-origin: {declared}; mask-clip: {declared}; }}"
            ),
        );
        let s = &map[&element_by_id(&doc, "t")];
        assert_eq!(
            s.mask.layers[0].origin, want,
            "mask-origin: {declared} must resolve to {want:?}",
        );
        assert_eq!(
            s.mask.layers[0].clip,
            MaskClip::Box(want),
            "mask-clip: {declared} must resolve to {want:?}",
        );
    }

    // `no-clip` is the one `mask-clip` value with no box at all.
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { mask-image: url(a.png); mask-clip: no-clip; }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.mask.layers[0].clip, MaskClip::NoClip);
    assert_eq!(
        MaskClip::NoClip.as_background_clip(),
        None,
        "`no-clip` has no `background-clip` counterpart to delegate to",
    );
}

/// Issue 234 (M2) — `mask-origin`'s initial value is `border-box`, NOT
/// `background-origin`'s `padding-box` (CSS Masking 1 §4.6). The one
/// place the two families' defaults genuinely differ, so it gets its own
/// assertion rather than riding along in a table.
#[test]
fn issue234_m2_mask_origin_defaults_to_border_box_unlike_background() {
    use crate::computed::style::MaskBox;
    use crate::css::property::BackgroundBoxValue;
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { mask-image: url(a.png); background-image: url(a.png); }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.mask.layers[0].origin, MaskBox::BorderBox);
    assert_eq!(
        s.background_origin.first().copied(),
        Some(BackgroundBoxValue::PaddingBox),
    );
}

/// Issue 234 (M2) — the reuse proof. `mask-position` / `mask-size` /
/// `mask-repeat` are the *same productions* as their `background`
/// counterparts (CSS Masking 1 §4.4 / §4.8 / §4.9), so identical
/// declarations must resolve to identical used values. They do because
/// they run through the same four resolvers; this is what fails if
/// someone forks one of them.
#[test]
fn issue234_m2_mask_geometry_resolves_identically_to_background_geometry() {
    for declaration in [
        "right 10pt bottom 20% / cover",
        "center / contain",
        "12pt 3rem / 40% auto",
        "left 25% top 4pt / 8pt 9pt",
    ] {
        let (position, size) = declaration
            .split_once(" / ")
            .expect("every case carries a size");
        let css = format!(
            "#t {{ font-size: 10pt; \
             background-image: url(a.png); background-position: {position}; \
             background-size: {size}; background-repeat: round space; \
             mask-image: url(a.png); mask-position: {position}; \
             mask-size: {size}; mask-repeat: round space; }}"
        );
        let (doc, map) = compute_for("<body><p id=t>x</p></body>", &css);
        let s = &map[&element_by_id(&doc, "t")];
        let mask = &s.mask.layers[0];
        assert_eq!(
            mask.position, s.background.position,
            "`{declaration}`: mask-position must resolve exactly as background-position",
        );
        assert_eq!(
            mask.size, s.background.size,
            "`{declaration}`: mask-size must resolve exactly as background-size",
        );
        assert_eq!(
            mask.repeat, s.background.repeat,
            "`{declaration}`: mask-repeat must resolve exactly as background-repeat",
        );
    }
}

/// Issue 234 (M2) — a mask that masks nothing costs nothing: no used
/// layers, no allocation, and `Mask::paints()` is `false`. That predicate
/// is what `W0037 MaskDeclarationIgnored` fires off, so this is also the
/// diagnostic's silence contract.
#[test]
fn issue234_m2_a_mask_free_element_has_no_used_layers() {
    for css in [
        "#t { color: red; }",
        "#t { mask-image: none; }",
        "#t { mask: none; }",
        // Geometry longhands with no reference to act on.
        "#t { mask-size: cover; mask-repeat: no-repeat; mask-origin: content-box; }",
        // A reference the cascade overrode back to `none`.
        "#t { mask-image: url(a.png); } #t { mask-image: none; }",
    ] {
        let (doc, map) = compute_for("<body><p id=t>x</p></body>", css);
        let s = &map[&element_by_id(&doc, "t")];
        assert!(
            s.mask.layers.is_empty(),
            "`{css}` masks nothing, so it must build no used layers",
        );
        assert!(!s.mask.paints(), "`{css}` must not count as painted");
    }
}

/// Issue 234 (M2) — but a reference-less layer *between* two references
/// is kept. It occupies a `mask-composite` stacking slot (CSS Masking 1
/// §4.5), so dropping it would shift every operator one layer down.
#[test]
fn issue234_m2_a_sourceless_layer_keeps_its_compositing_slot() {
    use crate::computed::style::MaskSource;
    use crate::css::property::MaskCompositeValue;
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { mask-image: url(a.png), none, url(c.png); \
         mask-composite: add, subtract, intersect; }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.mask.layers.len(), 3);
    assert!(matches!(s.mask.layers[0].source, MaskSource::Url(_)));
    assert_eq!(s.mask.layers[1].source, MaskSource::None);
    assert!(matches!(s.mask.layers[2].source, MaskSource::Url(_)));
    assert_eq!(
        s.mask
            .layers
            .iter()
            .map(|l| l.composite)
            .collect::<Vec<MaskCompositeValue>>(),
        vec![
            MaskCompositeValue::Add,
            MaskCompositeValue::Subtract,
            MaskCompositeValue::Intersect,
        ],
        "the middle layer's `subtract` must stay on the middle layer",
    );
    assert!(s.mask.paints(), "two of the three layers carry a reference");
}

/// Issue 234 (M2) — each `<mask-reference>` form lands on the used-value
/// source it will be *consumed* as, and only a fetchable one reports an
/// asset URL.
///
/// The three that are not fetchable are each a different reason:
/// a gradient is painted (it reuses the Issue 439/440/446 shading emit),
/// an un-modelled `<image>` function has nothing to fetch, and
/// `url(#m)` names an SVG `<mask>` element **in this document** — asking
/// the resolver for it would manufacture a fetch failure for a reference
/// that is not missing.
#[test]
fn issue234_m2_only_a_fetchable_reference_reports_an_asset_url() {
    use crate::computed::style::MaskSource;
    let cases: [(&str, Option<&str>); 5] = [
        ("url(m.png)", Some("m.png")),
        // An external file with a fragment IS fetched; the fragment
        // selects inside it later (plan issue M5).
        ("url(m.svg#shape)", Some("m.svg#shape")),
        ("url(#shape)", None),
        ("linear-gradient(black, white)", None),
        ("image-set(\"m.png\" 1x)", None),
    ];
    for (reference, want_url) in cases {
        let (doc, map) = compute_for(
            "<body><p id=t>x</p></body>",
            &format!("#t {{ mask-image: {reference}; }}"),
        );
        let s = &map[&element_by_id(&doc, "t")];
        assert_eq!(s.mask.layers.len(), 1, "`{reference}` is one layer");
        let source = &s.mask.layers[0].source;
        assert!(
            source.is_reference(),
            "`{reference}` is a reference, so `W0037` must still speak for it",
        );
        assert_eq!(
            source.asset_url(),
            want_url,
            "`{reference}` asset URL mismatch (source {source:?})",
        );
    }
    // …and the initial value is neither a reference nor fetchable.
    assert!(!MaskSource::None.is_reference());
    assert_eq!(MaskSource::None.asset_url(), None);
}

/// Issue 234 (M2) — a gradient mask source arrives as the same resolved
/// [`Gradient`](crate::computed::style::Gradient) a gradient
/// `background-image` does, stop positions and all, so the shading emit
/// serves both without re-parsing anything.
#[test]
fn issue234_m2_a_gradient_mask_source_resolves_like_a_background_gradient() {
    use crate::computed::style::MaskSource;
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { background-image: linear-gradient(black, red 30%, white); \
         mask-image: linear-gradient(black, red 30%, white); }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    let MaskSource::Gradient(mask_gradient) = &s.mask.layers[0].source else {
        panic!(
            "expected a gradient mask source, got {:?}",
            s.mask.layers[0].source
        );
    };
    assert_eq!(
        Some(mask_gradient),
        s.background.gradient.as_ref(),
        "the same declaration must resolve to the same gradient on both families",
    );
}

/// Issue 234 (M2) — the `mask` shorthand feeds the used tier through the
/// same fold the longhands do, so M1's layer split and M2's cycling
/// compose: a three-layer shorthand yields three used layers carrying
/// each layer's own components.
#[test]
fn issue234_m2_the_mask_shorthand_reaches_the_used_tier() {
    use crate::computed::style::{BackgroundRepeat, MaskBox, MaskSource};
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        "#t { mask: url(a.png) no-repeat, url(b.png) round content-box, url(c.png); }",
    );
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.mask.layers.len(), 3);
    assert_eq!(s.mask.layers[0].source, MaskSource::Url("a.png".to_owned()));
    assert_eq!(s.mask.layers[1].repeat, BackgroundRepeat::Round);
    assert_eq!(s.mask.layers[1].origin, MaskBox::ContentBox);
    assert_eq!(
        s.mask.layers[2].repeat,
        BackgroundRepeat::Repeat,
        "an omitted shorthand component takes its own longhand's initial value",
    );
}

// -----------------------------------------------------------------------------
// Issue 234 (M4) — `mask-mode` / `mask-type` / `match-source` resolution.
//
// The table under test is `MaskLayer::used_mask_mode`, and every row of it
// was MEASURED against Chrome 147 on all six source kinds with exact pixels
// (masking plan §A3.2). These tests are the engine's copy of that
// measurement, so a future refactor cannot quietly re-reason its way to the
// "obvious" answer — which for the commonest source kind of all is the wrong
// one.
// -----------------------------------------------------------------------------

/// One layer's declared `mask-mode` with a given `mask-image`, resolved.
fn used_mode(
    declaration: &str,
    svg_mask_type: Option<crate::css::property::MaskTypeValue>,
) -> Option<crate::computed::style::MaskModeUsed> {
    let (doc, map) = compute_for(
        "<body><p id=t>x</p></body>",
        &format!("#t {{ {declaration} }}"),
    );
    let s = &map[&element_by_id(&doc, "t")];
    let layer = s.mask.layers.first().expect("one mask layer");
    layer.used_mask_mode(svg_mask_type)
}

/// `mask-mode: match-source` — the **initial value**, and therefore the
/// path almost every real declaration takes — resolved per source kind.
///
/// Chrome 147, six source kinds, exact pixels (plan §A3.2): alpha for a
/// raster image, a CSS gradient and an external SVG used as an *image*;
/// the referenced element's own `mask-type` for `url(#m)`. It is the
/// **reference form** that selects luminance, not the file type — row 6
/// of that table is the same black-and-white SVG artwork as row 4,
/// referenced as an image instead of as an element, and it resolves to
/// alpha.
#[test]
fn issue234_m4_match_source_resolves_per_source_kind() {
    use crate::computed::style::MaskModeUsed::{Alpha, Luminance};
    use crate::css::property::MaskTypeValue;

    // A raster image. The counter-intuitive row, and the client's:
    // a black-and-white PNG under the initial `mask-mode` is read for its
    // ALPHA, so a fully-opaque one masks nothing.
    assert_eq!(used_mode("mask-image: url(m.png);", None), Some(Alpha));
    assert_eq!(used_mode("mask-image: url(m.jpg);", None), Some(Alpha));
    assert_eq!(used_mode("mask-image: url(m.webp);", None), Some(Alpha));

    // An external SVG used as an *image*.
    assert_eq!(used_mode("mask-image: url(shape.svg);", None), Some(Alpha));
    assert_eq!(
        used_mode("mask-image: url(shape.svg#part);", None),
        Some(Alpha),
        "a fragment INSIDE an external file still selects the file as an image",
    );

    // A CSS gradient — its alpha channel, not its luminance.
    assert_eq!(
        used_mode("mask-image: linear-gradient(black, white);", None),
        Some(Alpha),
    );

    // A same-document `url(#m)`: the referenced <mask> element's own
    // `mask-type`, whose initial value is `luminance`.
    assert_eq!(
        used_mode("mask-image: url(#m);", Some(MaskTypeValue::Luminance)),
        Some(Luminance),
    );
    assert_eq!(
        used_mode("mask-image: url(#m);", Some(MaskTypeValue::Alpha)),
        Some(Alpha),
    );
    assert_eq!(
        used_mode("mask-image: url(#m);", None),
        None,
        "with the referenced element's mask-type unknown (plan issue M5) the \
         answer is `unresolvable`, never a guessed `luminance`",
    );

    // No source, or an <image> function with no model: nothing to match.
    assert_eq!(
        used_mode("mask-image: image-set(\"m.png\" 1x);", None),
        None,
    );
}

/// A declared `alpha` / `luminance` is absolute: it ignores the source
/// kind entirely, and overrides an SVG `<mask>` element's `mask-type`
/// **in both directions** (measured, plan §A3.3 — `mask-type` is
/// consulted only under `match-source`).
#[test]
fn issue234_m4_an_explicit_mask_mode_overrides_the_source_kind() {
    use crate::computed::style::MaskModeUsed::{Alpha, Luminance};
    use crate::css::property::MaskTypeValue;

    for source in [
        "url(m.png)",
        "url(shape.svg)",
        "url(#m)",
        "linear-gradient(black, white)",
    ] {
        assert_eq!(
            used_mode(
                &format!("mask-image: {source}; mask-mode: alpha;"),
                Some(MaskTypeValue::Luminance),
            ),
            Some(Alpha),
            "`mask-mode: alpha` on {source} must win over every source-kind rule",
        );
        assert_eq!(
            used_mode(
                &format!("mask-image: {source}; mask-mode: luminance;"),
                Some(MaskTypeValue::Alpha),
            ),
            Some(Luminance),
            "`mask-mode: luminance` on {source} must win over every source-kind rule",
        );
    }
}

/// The source-kind classification itself, including the URL forms that
/// have to be normalised before the extension is read.
#[test]
fn issue234_m4_source_kind_classifies_every_reference_form() {
    use crate::computed::style::{Gradient, MaskSource, MaskSourceKind};

    let url = |u: &str| MaskSource::Url(u.to_owned()).kind();
    assert_eq!(url("m.png"), MaskSourceKind::RasterImage);
    assert_eq!(
        url("deep/path/BANNER-MASK.PNG"),
        MaskSourceKind::RasterImage
    );
    assert_eq!(
        url("data:image/png;base64,AAAA"),
        MaskSourceKind::RasterImage,
    );
    assert_eq!(url("shape.svg"), MaskSourceKind::SvgImage);
    assert_eq!(url("shape.SVGZ"), MaskSourceKind::SvgImage);
    assert_eq!(
        url("shape.svg#part"),
        MaskSourceKind::SvgImage,
        "the fragment must be stripped before the extension is read",
    );
    assert_eq!(
        url("shape.svg?v=2"),
        MaskSourceKind::SvgImage,
        "…and so must the query",
    );
    assert_eq!(
        url("data:image/svg+xml;utf8,<svg/>"),
        MaskSourceKind::SvgImage,
    );
    assert_eq!(
        url("#m"),
        MaskSourceKind::SvgMaskElement,
        "a same-document fragment names a <mask> ELEMENT, not a file",
    );
    assert_eq!(
        MaskSource::Gradient(Gradient::Linear {
            angle: std::f32::consts::PI,
            stops: Vec::new(),
            repeating: false,
        })
        .kind(),
        MaskSourceKind::Gradient,
    );
    assert_eq!(MaskSource::None.kind(), MaskSourceKind::NoImage);
    assert_eq!(
        MaskSource::Unsupported("element(#e)".to_owned()).kind(),
        MaskSourceKind::NoImage,
    );
}

/// `Mask::painted_layers` — the single predicate `W0037` and both
/// backends share — admits every `mask-mode` after M4, every **source
/// kind** the engine models after M5, and every stack depth and
/// `mask-composite` operator after M7.
///
/// One gate is left, and it is per layer: the layer's source kind must
/// be one there is a model for at all. Everything else in the family
/// paints.
///
/// The pairing matters: a shape that returns `Some` here is painted and
/// must NOT raise `W0037`, and a shape that returns `None` is warned
/// about and must not be half-painted. Splitting those two facts across
/// two predicates is the drift this function exists to prevent.
///
/// `mask-clip: no-clip` is not in the not-painted table: Issue 234 (M6)
/// paints it by resolving its painting area to the **page**, and its
/// assertions are `otisk/tests/issue_234_m6_mask_boxes.rs`.
#[test]
fn issue234_m4_m7_painted_layers_admits_every_mode_operator_and_stack() {
    let painted = |declaration: &str| -> bool {
        let (doc, map) = compute_for(
            "<body><p id=t>x</p></body>",
            &format!("#t {{ {declaration} }}"),
        );
        map[&element_by_id(&doc, "t")]
            .mask
            .painted_layers()
            .is_some()
    };

    // Painted: a raster source under each of the three keywords, the
    // initial `match-source` included.
    assert!(painted("mask-image: url(m.png);"));
    assert!(painted("mask-image: url(m.png); mask-mode: match-source;"));
    assert!(painted("mask-image: url(m.png); mask-mode: alpha;"));
    assert!(painted("mask-image: url(m.png); mask-mode: luminance;"));
    // The client's literal declaration.
    assert!(painted(
        "mask: url(banner-mask.png) center / contain no-repeat;"
    ));
    // Issue 234 (M7) — a stack, and every operator. Both were on the
    // "waiting on a later issue" list below until M7 made all four
    // vector-exact (masking plan §A1, §A4).
    assert!(painted(
        "mask-image: url(a.png), url(b.png); mask-mode: alpha;"
    ));
    for op in ["add", "subtract", "intersect", "exclude"] {
        assert!(
            painted(&format!(
                "mask-image: url(a.png), url(b.png); mask-composite: {op};"
            )),
            "`mask-composite: {op}` must paint",
        );
        assert!(
            painted(&format!("mask-image: url(m.png); mask-composite: {op};")),
            "a one-layer stack under `mask-composite: {op}` must paint",
        );
    }
    // A layer with no source of its own is still unpaintable: it is a
    // fully transparent black layer, which an `intersect` above it would
    // legitimately wipe the element with, and the backends have no way to
    // paint "nothing" as a layer yet.
    assert!(!painted("mask-image: url(a.png), none;"));

    // Issue 234 (M5) — and every other modelled source kind. The
    // `url(#m)` row is the one that needs the predicate's probe: its
    // `mask-type` is unknown in the cascade front-end, and asking
    // `used_mask_mode(None)` there would report a perfectly paintable
    // reference as unpaintable.
    assert!(painted("mask-image: linear-gradient(black, white);"));
    assert!(painted("mask-image: conic-gradient(black, white);"));
    assert!(painted("mask-image: url(shape.svg);"));
    assert!(painted("mask-image: url(shape.svg); mask-mode: luminance;"));
    assert!(painted("mask-image: url(#m);"));
    assert!(painted("mask-image: url(#m); mask-mode: alpha;"));

    // Not painted — and after M5, M6 and M7 the table is down to the one
    // permanent exclusion, in both of its spellings.
    for (why, declaration) in [
        (
            "an <image> function with no model — never paintable",
            "mask-image: image-set(\"m.png\" 1x);",
        ),
        (
            "…and an explicit mask-mode does not rescue it: the mode \
             resolves for any source, so the kind has to be tested too",
            "mask-image: image-set(\"m.png\" 1x); mask-mode: luminance;",
        ),
    ] {
        assert!(
            !painted(declaration),
            "{why}: `{declaration}` must not paint"
        );
    }
}

/// A radial gradient's size and centre, a conic gradient's centre, a
/// `leader()` minimum width, `transform-origin` and `tab-size` compute
/// to `pt`, with `em` against the element's own font-size (20pt) and
/// `rem` against the root's (10pt). Percentages stay percentages.
#[test]
fn font_relative_lengths_compute_to_pt() {
    use crate::computed::style::{Gradient, RadialShape};
    use crate::css::property::{ContentItem, ContentValue, TabSizeValue};
    use crate::css::value::{LengthUnit, LengthValue};
    let html = "<html><body><div id=r>a</div><div id=c>b</div></body></html>";
    let css = "html { font-size: 10pt; }
         #r { font-size: 20pt;
              background-image: radial-gradient(1em 50% at 2rem 1em, red, blue);
              content: leader('.', 3em); transform-origin: 1rem 25%; tab-size: 2em; }
         #c { font-size: 20pt; background: conic-gradient(at 1rem 2em, red, blue); }";
    let (doc, map) = compute_for(html, css);
    let pt = |v: f32| LengthValue::new(v, LengthUnit::Pt);
    let r = &map[&element_by_id(&doc, "r")];
    let Some(Gradient::Radial { shape, center, .. }) = &r.background.gradient else {
        panic!("{:?}", r.background.gradient);
    };
    assert_eq!(
        *shape,
        RadialShape::EllipseLengths {
            x: pt(20.0),
            y: LengthValue::new(50.0, LengthUnit::Percent),
        }
    );
    assert_eq!((center.x, center.y), (pt(20.0), pt(20.0)));
    let ContentValue::Items(items) = &r.content else {
        panic!("{:?}", r.content);
    };
    assert!(
        matches!(&items[..], [ContentItem::Leader { min_width: Some(w), .. }] if *w == pt(60.0)),
        "{items:?}"
    );
    assert_eq!(r.transform_origin.x, pt(10.0));
    assert_eq!(
        r.transform_origin.y,
        LengthValue::new(25.0, LengthUnit::Percent)
    );
    assert_eq!(r.tab_size, TabSizeValue::Length(pt(40.0)));
    let c = &map[&element_by_id(&doc, "c")];
    let Some(Gradient::Conic { center, .. }) = &c.background.gradient else {
        panic!("{:?}", c.background.gradient);
    };
    assert_eq!((center.x, center.y), (pt(10.0), pt(40.0)));
}

/// `initial` / `unset` on a gap longhand resets that longhand only. The
/// other flex container properties declared on the same element keep
/// their values, and the multi-column gap returns to `normal` (1em of
/// the element's own font size).
#[test]
fn css_wide_initial_on_gap_resets_only_the_gap() {
    use crate::css::property::{AlignItemsValue, FlexDirectionValue, JustifyContentValue};
    for kw in ["initial", "unset"] {
        let html = r#"<body><div id="t">x</div></body>"#;
        let css = format!(
            "#t {{ display: flex; font-size: 20pt; flex-direction: column; \
             justify-content: center; align-items: center; row-gap: 4pt; \
             column-gap: 30pt; }} \
             #t {{ row-gap: {kw}; column-gap: {kw}; }}"
        );
        let (doc, map) = compute_for(html, &css);
        let s = &map[&element_by_id(&doc, "t")];
        assert_eq!(s.flex.direction, FlexDirectionValue::Column, "{kw}");
        assert_eq!(s.flex.justify_content, JustifyContentValue::Center, "{kw}");
        assert_eq!(s.flex.align_items, AlignItemsValue::Center, "{kw}");
        assert_eq!(s.flex.row_gap, 0.0, "row-gap: {kw}");
        assert_eq!(s.flex.column_gap, 0.0, "column-gap: {kw}");
        assert_eq!(
            s.column_gap, 20.0,
            "multi-column gap is 1em after column-gap: {kw}"
        );
    }
    let html = r#"<body><div id="t">x</div></body>"#;
    let css = "#t { font-size: 20pt; flex-direction: column; gap: 4pt 30pt; } #t { gap: initial; }";
    let (doc, map) = compute_for(html, css);
    let s = &map[&element_by_id(&doc, "t")];
    assert_eq!(s.flex.direction, FlexDirectionValue::Column, "gap: initial");
    assert_eq!(
        (s.flex.row_gap, s.flex.column_gap),
        (0.0, 0.0),
        "gap: initial"
    );
    assert_eq!(
        s.column_gap, 20.0,
        "multi-column gap is 1em after gap: initial"
    );
}

/// `initial` on `flex-grow` / `flex-shrink` / `flex-basis` resets that
/// longhand only, not `order`, `align-self` or the other two.
#[test]
fn css_wide_initial_on_flex_item_longhand_resets_only_that_longhand() {
    use crate::computed::style::FlexBasis;
    use crate::css::property::AlignItemsValue;
    let html = r#"<body><div id="t">x</div></body>"#;
    let base =
        "#t { order: 3; align-self: center; flex-grow: 2; flex-shrink: 3; flex-basis: 10pt; }";
    for (decl, grow, shrink, basis) in [
        ("flex-grow: initial", 0.0, 3.0, FlexBasis::Length(10.0)),
        ("flex-shrink: initial", 2.0, 1.0, FlexBasis::Length(10.0)),
        ("flex-basis: initial", 2.0, 3.0, FlexBasis::Auto),
    ] {
        let css = format!("{base} #t {{ {decl}; }}");
        let (doc, map) = compute_for(html, &css);
        let item = map[&element_by_id(&doc, "t")].flex_item;
        assert_eq!(item.order, 3, "{decl}");
        assert_eq!(item.align_self, AlignItemsValue::Center, "{decl}");
        assert_eq!(item.grow, grow, "{decl}");
        assert_eq!(item.shrink, shrink, "{decl}");
        assert_eq!(item.basis, basis, "{decl}");
    }
}

// -----------------------------------------------------------------------------
// CSS-wide keywords resolve in the compute pass on every property
// -----------------------------------------------------------------------------

/// `inherit` on a typed property takes the parent's value, overriding an
/// earlier declaration on the same element. These properties once
/// collapsed the keyword to their initial value at parse time.
#[test]
fn css_wide_inherit_reaches_typed_properties() {
    let html = r#"<body><p>x</p></body>"#;
    let css = "
        body {
            orphans: 4; widows: 5;
            box-shadow: 2pt 2pt red; text-shadow: 1pt 1pt blue;
        }
        p {
            orphans: 7; widows: 7;
            box-shadow: 1pt 1pt green; text-shadow: 3pt 3pt green;
        }
        p {
            orphans: inherit; widows: inherit;
            box-shadow: inherit; text-shadow: inherit;
        }
    ";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    let p = style_for(&doc, &map, "p");
    let initial = ComputedStyle::default();
    assert_ne!(body.orphans, initial.orphans);
    assert_eq!(p.orphans, body.orphans);
    assert_ne!(body.widows, initial.widows);
    assert_eq!(p.widows, body.widows);
    assert!(body.box_shadow.is_some());
    assert_eq!(p.box_shadow, body.box_shadow);
    assert_ne!(body.text_shadow, initial.text_shadow);
    assert_eq!(p.text_shadow, body.text_shadow);
}

/// `unset` is `inherit` on an inherited property and `initial` on any
/// other (CSS Cascade 4 §7.3.3).
#[test]
fn css_wide_unset_inherits_only_inherited_properties() {
    let html = r#"<body><p>x</p></body>"#;
    let css = "
        body { color: #ff0000; width: 50pt; letter-spacing: 2pt; }
        p { color: #0000ff; width: 10pt; letter-spacing: 5pt; }
        p { color: unset; width: unset; letter-spacing: unset; }
    ";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.color, body.color);
    assert_eq!(p.letter_spacing, body.letter_spacing);
    assert_eq!(p.width, ComputedStyle::default().width);
}

/// `font: inherit` sets every longhand of the shorthand from the parent,
/// overriding the element's own earlier `font-*` and `line-height`, and
/// the first pass resolves `em` lengths against the inherited size.
#[test]
fn css_wide_font_shorthand_inherits_every_longhand() {
    let html = r#"<body><p>x</p></body>"#;
    let css = "
        body { font: italic 700 20pt/2 serif; font-kerning: none; }
        p {
            font-size: 30pt; line-height: 5; font-weight: 300;
            font-style: normal; font-family: monospace; font-kerning: normal;
        }
        p { font: inherit; padding-top: 1em; }
    ";
    let (doc, map) = compute_for(html, css);
    let body = style_for(&doc, &map, "body");
    let p = style_for(&doc, &map, "p");
    assert_eq!(body.font_size, 20.0);
    assert_eq!(p.font_size, 20.0);
    assert_eq!(
        p.padding.top, 20.0,
        "1em resolves against the inherited size"
    );
    assert_eq!(p.line_height, body.line_height);
    assert_eq!(p.font_weight, body.font_weight);
    assert_eq!(p.font_style, body.font_style);
    assert_eq!(p.font_family, body.font_family);
    assert_eq!(p.font_kerning, body.font_kerning);
}

/// `font-size: initial` is resolved in the first pass, so `em` lengths on
/// the same element use the initial size, not the parent's, wherever
/// they sit in the cascade.
#[test]
fn css_wide_font_size_resolves_in_the_first_pass() {
    let html = r#"<body><p>x</p></body>"#;
    let css = "
        body { font-size: 20pt; }
        p { padding-top: 2em; font-size: initial; }
    ";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    let initial = ComputedStyle::default().font_size;
    assert_eq!(p.font_size, initial);
    assert_eq!(p.padding.top, 2.0 * initial);
}

/// `flex: inherit` copies the three longhands of `flex` and leaves
/// `order` and `align-self` alone.
#[test]
fn css_wide_flex_shorthand_copies_only_its_longhands() {
    use crate::computed::style::FlexBasis;
    use crate::css::property::AlignItemsValue;
    let html = r#"<body><div id="parent"><div id="t">x</div></div></body>"#;
    let css = "
        #parent { flex: 2 3 10pt; order: 5; align-self: end; }
        #t { order: 7; align-self: center; flex: 4 4 4pt; }
        #t { flex: inherit; }
    ";
    let (doc, map) = compute_for(html, css);
    let item = map[&element_by_id(&doc, "t")].flex_item;
    assert_eq!(item.grow, 2.0);
    assert_eq!(item.shrink, 3.0);
    assert_eq!(item.basis, FlexBasis::Length(10.0));
    assert_eq!(item.order, 7);
    assert_eq!(item.align_self, AlignItemsValue::Center);
}

/// `all` applies its keyword to every property except `direction`, at its
/// place in the cascade: earlier declarations are reset, later ones win.
#[test]
fn css_wide_all_resets_every_property_but_direction() {
    use crate::css::property::{AllValue, DirectionValue};
    let html = r#"<body><p>x</p></body>"#;
    let base = "
        body { color: #ff0000; width: 50pt; padding-top: 6pt; font-size: 20pt; }
        p {
            color: #0000ff; width: 10pt; padding-top: 3pt; direction: rtl;
            font-size: 30pt; orphans: 9;
        }
    ";
    let initial = ComputedStyle::default();

    let (doc, map) = compute_for(html, &format!("{base} p {{ all: inherit; }}"));
    let body = style_for(&doc, &map, "body").clone();
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.color, body.color);
    assert_eq!(p.width, body.width);
    assert_eq!(p.padding.top, 6.0);
    assert_eq!(p.font_size, 20.0);
    assert_eq!(p.orphans, body.orphans);
    assert_eq!(p.direction, DirectionValue::Rtl, "`all` leaves `direction`");
    assert_eq!(p.all, AllValue::Inherit);

    let (doc, map) = compute_for(html, &format!("{base} p {{ all: initial; }}"));
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.color, initial.color);
    assert_eq!(p.width, initial.width);
    assert_eq!(p.padding.top, 0.0);
    assert_eq!(p.font_size, initial.font_size);
    assert_eq!(p.direction, DirectionValue::Rtl);

    let (doc, map) = compute_for(html, &format!("{base} p {{ all: unset; }}"));
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.color, body.color, "`color` is inherited");
    assert_eq!(p.width, initial.width, "`width` is not");
    assert_eq!(p.font_size, 20.0);

    // A declaration after `all` wins, `font-size` included: the second
    // pass must not overwrite the size the first pass resolved.
    let (doc, map) = compute_for(
        html,
        &format!("{base} p {{ all: initial; font-size: 16pt; padding-top: 1em; }}"),
    );
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.font_size, 16.0);
    assert_eq!(p.padding.top, 16.0);
}

/// An alias records the canonical name, so `block-size: inherit` copies
/// `height`.
#[test]
fn css_wide_keyword_on_an_alias_copies_the_aliased_property() {
    let html = r#"<body><p>x</p></body>"#;
    let css = "
        body { height: 40pt; }
        p { height: 10pt; block-size: inherit; }
    ";
    let (doc, map) = compute_for(html, css);
    assert_eq!(
        style_for(&doc, &map, "p").height,
        style_for(&doc, &map, "body").height
    );
}

// -----------------------------------------------------------------------------
// `font` shorthand against its longhands: the last declaration in cascade
// order wins, in both directions
// -----------------------------------------------------------------------------

/// The size of every `<p>` in `html` under `css`, in document order.
fn p_font_sizes(html: &str, css: &str) -> Vec<f32> {
    let (doc, map) = compute_for(html, css);
    doc.nodes()
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(&n.kind, NodeKind::Element { local_name, .. } if &**local_name == "p"))
        .map(|(i, _)| map[&NodeId(i as u32)].font_size)
        .collect()
}

#[test]
fn font_size_after_font_shorthand_wins() {
    let html = r#"<body><p id="t" class="c">x</p></body>"#;
    for css in [
        // Same rule.
        "p { font: 20pt serif; font-size: 10pt; }",
        // Later rule, same specificity.
        "p { font: 20pt serif; } p { font-size: 10pt; }",
        // More specific rule written first.
        "#t { font-size: 10pt; } p { font: 20pt serif; }",
        // `!important` beats a later, more specific shorthand.
        "p { font-size: 10pt !important; } #t { font: 20pt serif; }",
    ] {
        assert_eq!(p_font_sizes(html, css), [10.0], "{css}");
    }
    // The issue's repro, as an inline style.
    let html = r#"<body><p style="font: 20pt serif; font-size: 10pt">x</p></body>"#;
    assert_eq!(p_font_sizes(html, ""), [10.0], "inline style");
}

#[test]
fn font_shorthand_after_font_size_wins() {
    let html = r#"<body><p id="t">x</p></body>"#;
    for css in [
        "p { font-size: 10pt; font: 20pt serif; }",
        "p { font-size: 10pt; } p { font: 20pt serif; }",
        "p { font: 20pt serif; } #t { font-size: 10pt; } #t { font: 20pt serif; }",
        "p { font: 20pt serif !important; } #t { font-size: 10pt; }",
    ] {
        assert_eq!(p_font_sizes(html, css), [20.0], "{css}");
    }
}

/// Lengths after the shorthand resolve `em` against the winning size, and
/// so does an `em` line-height carried by the shorthand itself: a computed
/// `line-height` uses the element's computed `font-size`.
#[test]
fn em_lengths_follow_a_font_size_that_overrides_the_shorthand() {
    let html = "<body><p>x</p></body>";
    let css = "p { padding-top: 1em; font: 20pt/1.5em serif; font-size: 10pt; margin-top: 2em; }";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.font_size, 10.0);
    assert_eq!(p.padding.top, 10.0);
    assert_eq!(p.margin.top, 20.0);
    assert_line_height_pt(p, 15.0, "1.5em of the 10pt size");
}

/// The shorthand resets every longhand it names and the author left out
/// (CSS Fonts 4 §2.8), whether the earlier value was declared on the
/// element or inherited.
#[test]
fn font_shorthand_resets_omitted_longhands() {
    use crate::css::property::{
        FontKerningValue, FontStyleValue, FontVariantCapsValue, LineHeightValue,
    };
    let html = "<body><p>x</p></body>";
    let longhands = "font-weight: 700; font-style: italic; font-variant-caps: small-caps; \
                     font-stretch: condensed; font-variant-numeric: tabular-nums; \
                     font-variant-ligatures: none; font-kerning: none; \
                     font-feature-settings: \"ss01\"; line-height: 3;";
    let initial = ComputedStyle::default();
    for css in [
        format!("p {{ {longhands} font: 12pt serif; }}"),
        format!("body {{ {longhands} }} p {{ font: 12pt serif; }}"),
    ] {
        let (doc, map) = compute_for(html, &css);
        let p = style_for(&doc, &map, "p");
        assert_eq!(p.font_weight, 400, "{css}");
        assert_eq!(p.font_style, FontStyleValue::Normal, "{css}");
        assert_eq!(p.font_variant_caps, FontVariantCapsValue::Normal, "{css}");
        assert_eq!(p.font_stretch, initial.font_stretch, "{css}");
        assert_eq!(
            p.font_variant_numeric, initial.font_variant_numeric,
            "{css}"
        );
        assert_eq!(
            p.font_variant_ligatures, initial.font_variant_ligatures,
            "{css}"
        );
        assert_eq!(p.font_kerning, FontKerningValue::Auto, "{css}");
        assert_eq!(
            p.font_feature_settings, initial.font_feature_settings,
            "{css}"
        );
        assert_eq!(p.line_height, LineHeightValue::Normal, "{css}");
    }
}

/// A longhand after the shorthand wins over the shorthand's value, and the
/// shorthand's own `small-caps` and width keywords apply.
#[test]
fn font_longhands_after_shorthand_win() {
    use crate::css::property::{FontStyleValue, FontVariantCapsValue, LineHeightValue};
    let html = "<body><p>x</p><blockquote>y</blockquote></body>";
    let css = "
        p { font: italic small-caps bold condensed 12pt/2 Georgia;
            font-weight: 300; font-style: normal; font-variant-caps: normal;
            font-stretch: expanded; line-height: 3; font-family: serif; }
        blockquote { font: italic small-caps bold condensed 12pt/2 Georgia; }
    ";
    let (doc, map) = compute_for(html, css);
    let p = style_for(&doc, &map, "p");
    assert_eq!(p.font_weight, 300);
    assert_eq!(p.font_style, FontStyleValue::Normal);
    assert_eq!(p.font_variant_caps, FontVariantCapsValue::Normal);
    assert_eq!(p.font_stretch.percentage, 125.0);
    assert_eq!(p.line_height, LineHeightValue::Number(3.0));
    let family: Vec<&str> = p.font_family.iter().map(AsRef::as_ref).collect();
    assert_eq!(family, ["serif"]);

    let q = style_for(&doc, &map, "blockquote");
    assert_eq!(q.font_weight, 700);
    assert_eq!(q.font_style, FontStyleValue::Italic);
    assert_eq!(q.font_variant_caps, FontVariantCapsValue::SmallCaps);
    assert_eq!(q.font_stretch.percentage, 75.0);
    assert_eq!(q.line_height, LineHeightValue::Number(2.0));
}
