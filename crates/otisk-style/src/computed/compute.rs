//! Declared → computed value resolution for one element.
//!
//! Input: a sorted [`Vec<MatchedDeclaration>`] from the cascade plus the
//! parent's already-computed style. Output: a fully resolved
//! [`ComputedStyle`].
//!
//! The function walks the declarations in *cascade order* (lowest
//! precedence first, highest last) — the same order the cascade produces.
//! For each property we keep overwriting; the final write wins. We
//! resolve units against the parent's already-computed `font-size`, so
//! the caller (tree.rs) must walk the DOM in document order to populate
//! parents first.

use std::sync::{Arc, LazyLock};

use crate::atom::AtomString;
use crate::computed::style::{
    BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundRepeatAxis, BackgroundSize,
    BorderRadii, BorderSide, BorderStyle, BoxShadow, ComputedOutline, ComputedStyle, CornerRadius,
    Display, FlexBasis, SizeValue, Table, TextShadow,
};
use crate::css::cascade::MatchedDeclaration;
use crate::css::property::{
    AlignItemsValue, BackgroundPositionAxis, BackgroundPositionValue, BackgroundRepeatKeyword,
    BackgroundRepeatValue, BackgroundSizeValue, BorderImageOutsetValue, BorderImageRepeatValue,
    BorderImageShorthand, BorderImageSliceValue, BorderImageSourceValue, BorderImageWidthValue,
    BorderRadiusCorner, BorderRadiusValue, BorderShorthand, BorderStyleValue, BoxShadowValue,
    ContentItem, ContentValue, DirectionValue, DisplayValue, GridTemplateValue, GridTrackBreadth,
    GridTrackListComponent, GridTrackSize, JustifyItemsValue, OutlineShorthand, Property,
    TabSizeValue, TableLayoutValue, TextAlignLastValue, TextAlignValue, TextShadowValue,
    TransformFunction, TransformList, TransformOrigin, TranslateValue, WritingModeValue,
};
use crate::css::value::{Color, CssValue, CssWideKeyword, KeywordValue, LengthUnit, LengthValue};
use otisk_color::IccProfileRegistry;

/// CSS `1px` in points. 96 px == 1 inch, 72 pt == 1 inch, so
/// `1px = 72/96 pt = 0.75 pt`. CSS Values 3 §6.1 fixes this ratio and
/// SPECIFICATION.md §4.4 confirms the print-oriented engine uses the
/// same convention.
pub const PX_TO_PT: f32 = 0.75;

/// CSS `1mm` in points. `1 in = 25.4 mm = 72 pt` ⇒ `1 mm = 72/25.4 pt`.
/// Issue 33 added the absolute print units to the cascade.
pub const MM_TO_PT: f32 = 72.0 / 25.4;

/// CSS `1cm` in points. `1 cm = 10 mm` so the multiplier is `10 ×
/// MM_TO_PT`. Materialised as a constant rather than `10.0 *
/// MM_TO_PT` so the rounding path is fixed at compile time.
pub const CM_TO_PT: f32 = 10.0 * MM_TO_PT;

/// CSS `1in` in points. Exact: 72 pt per inch (CSS Values 3 §6.1).
pub const IN_TO_PT: f32 = 72.0;

/// CSS `1pc` (pica) in points. `1 pc = 12 pt`.
pub const PC_TO_PT: f32 = 12.0;

/// Issue 463 — resolve one element's custom properties, then substitute
/// and re-type every pending `var()` declaration against them.
///
/// Returns `(rewritten_declarations, resolved_map)`. The first is `None`
/// whenever the element has neither a `--*` declaration nor a pending
/// `var()` one — the common case, which must stay allocation-free and
/// byte-identical to the pre-463 path.
///
/// Three spec points are implemented here:
///
/// 1. **Custom properties are inherited** (CSS Variables 1 §2): the map
///    starts as the parent's and the element's own declarations layer on
///    top in cascade order, so a redefinition shadows the ancestor's for
///    that subtree only.
/// 2. **`var()` resolves at computed-value time, per element** (§3): the
///    declared text is substituted against *this* element's map and then
///    re-parsed through the normal typed grammar.
/// 3. **Invalid at computed-value time** (§3.2): when substitution fails
///    (an unresolvable reference) or the substituted text does not parse,
///    the property becomes unset — it must fall back to inherited/initial,
///    **not** to an earlier declaration that the pending one outranked.
///    That is why the earlier same-name declarations are dropped rather
///    than the pending one simply being skipped.
fn resolve_custom_properties(
    declared: &[MatchedDeclaration],
    parent: &ComputedStyle,
) -> (
    Option<Vec<MatchedDeclaration>>,
    Arc<std::collections::BTreeMap<String, String>>,
) {
    let mut has_custom = false;
    let mut has_pending = false;
    for d in declared {
        match d.property {
            Property::CustomProperty { .. } => has_custom = true,
            Property::PendingVar { .. } => has_pending = true,
            _ => {}
        }
    }
    if !has_custom && !has_pending {
        return (None, parent.custom_properties.clone());
    }

    // 1. Build the element's map. `declared` is already sorted by cascade
    //    precedence (see `MatchKey`), so a plain insert loop leaves the
    //    winning declaration for each name in place.
    let map = if has_custom {
        let mut m = (*parent.custom_properties).clone();
        for d in declared {
            if let Property::CustomProperty { name, value } = &d.property {
                m.insert(name.to_string(), value.clone());
            }
        }
        Arc::new(m)
    } else {
        // Only pending declarations — the parent's map is already the
        // right answer, so share it instead of cloning.
        parent.custom_properties.clone()
    };
    if !has_pending {
        return (None, map);
    }

    // 2. Substitute + re-parse. `kept` carries each surviving declaration
    //    with its original index so step 3 can tell "earlier than the
    //    invalid one" from "later, and therefore still the winner".
    let mut kept: Vec<(usize, MatchedDeclaration)> = Vec::with_capacity(declared.len());
    let mut invalid_at: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for (i, d) in declared.iter().enumerate() {
        let Property::PendingVar { name, value } = &d.property else {
            kept.push((i, d.clone()));
            continue;
        };
        let substituted = crate::css::parse::substitute_vars_in_value(value, &map);
        let parsed = if crate::css::parse::value_is_var_invalid(&substituted) {
            None
        } else {
            crate::css::parse::reparse_declaration_value(name.as_str(), &substituted)
        };
        match parsed {
            Some(property) => kept.push((
                i,
                MatchedDeclaration {
                    property,
                    ..d.clone()
                },
            )),
            None => {
                // Later entry wins over an earlier one for the same name —
                // `declared` is in ascending precedence order.
                invalid_at.insert(name.to_string(), i);
            }
        }
    }

    // 3. Guaranteed-invalid: drop every *earlier* declaration of a property
    //    whose winning declaration failed substitution.
    if !invalid_at.is_empty() {
        kept.retain(|(i, d)| match invalid_at.get(d.property.name()) {
            Some(&bad) => *i > bad,
            None => true,
        });
    }

    (Some(kept.into_iter().map(|(_, d)| d).collect()), map)
}

/// Compute one element's [`ComputedStyle`].
///
/// `declared` must be sorted in cascade order (lowest precedence first,
/// last write wins). `parent` is the parent element's already-computed
/// style; pass [`ComputedStyle::default`] for the root element.
/// `root_font_size` is the `font-size` of the document root element,
/// resolved before this call (so `<html>` itself gets its own
/// `font_size` as `root_font_size`).
///
/// With `registry`, `cmyk(...)` and `color(--name ...)` declarations
/// land on `ComputedStyle.color` through the ICC transform; with `None`
/// the naive `(1-c)(1-k)` collapse runs. With `spot_registry`, a
/// `background-color` that resolves to a `Color::Spot` naming a
/// registered ink fills `ComputedStyle::background_spot` with the
/// [`otisk_color::SpotPaint`] the PDF emit pass needs.
#[must_use]
pub fn compute(
    declared: &[MatchedDeclaration],
    parent: &ComputedStyle,
    root_font_size: f32,
    registry: Option<&IccProfileRegistry>,
    spot_registry: Option<&otisk_color::SpotColorRegistry>,
) -> ComputedStyle {
    // Issue 463 — resolve this element's custom properties and substitute
    // every pending `var()` declaration against them *before* the apply
    // passes run. `rewritten` is `None` on the fast path (no `--*`
    // declaration, no `var()` in the cascade for this element), in which
    // case nothing below can observe a difference from the pre-463 code.
    let (rewritten, custom_properties) = resolve_custom_properties(declared, parent);
    let declared: &[MatchedDeclaration] = rewritten.as_deref().unwrap_or(declared);

    // Start from defaults, then overlay default inheritance from the
    // parent for the four inherited properties (CSS Cascade §6.5).
    // The cascade may overwrite these below; this is the fallback if
    // no rule declares them.
    let mut out = ComputedStyle {
        // Issue 463 — custom properties are inherited properties; the
        // resolved map is handed to descendants through the style tree.
        custom_properties,
        font_size: parent.font_size,
        font_family: parent.font_family.clone(),
        font_weight: parent.font_weight,
        // Issue 96 — `color` is now `Color` (was `Rgb`). Cloning is
        // cheap for `Rgb(_)` / `Cmyk{..}` (Copy-equivalent) and
        // bounded for `Named` (one String + small Vec).
        color: parent.color.clone(),
        // Issue 44 — `hyphens` is an inherited property per CSS Text 3
        // §6.4. The fallback when no rule sets it is the parent's
        // resolved value; the second pass overwrites if the cascade
        // emits a `hyphens: …` declaration.
        hyphens: parent.hyphens,
        // Issue 45 — `text-justify` is an inherited property per CSS
        // Text 3 §7.3. Same pattern as `hyphens`.
        text_justify: parent.text_justify,
        // Issue 210 — `word-break` / `overflow-wrap` are inherited per
        // CSS Text 4 §5.1 / §5.2. Seed from the parent's resolved
        // value; the second pass overwrites if an explicit declaration
        // fires.
        word_break: parent.word_break,
        overflow_wrap: parent.overflow_wrap,
        // Issue 165 — `text-align` is an inherited property per CSS
        // Text 3 §7.1. Seed from the parent's resolved value; an
        // explicit declaration in the cascade overwrites below.
        text_align: parent.text_align,
        // Issue 215 — `text-align-last` is inherited per CSS Text 4
        // §7.2. Seed from the parent's resolved value; an explicit
        // declaration in the cascade overwrites below. `MatchParent`
        // was already folded into a concrete align when the parent
        // computed its style, so the inherited value is always one
        // of the seven non-`MatchParent` variants.
        text_align_last: parent.text_align_last,
        // Issue 308 — `hanging-punctuation` is inherited per CSS Text 4
        // §9.2. Seed from the parent's resolved flags; an explicit
        // declaration in the cascade overwrites below.
        hanging_punctuation: parent.hanging_punctuation,
        // Issue 167 / 403 — `line-height` is an inherited property
        // per CSS 2.1 §10.8, and what inherits is the **computed
        // value**, which is per-variant (§10.8.1): `normal` and a
        // bare `<number>` are symbolic (the number re-multiplies each
        // descendant's own `font-size`), while `<percentage>` and
        // `<length>` (incl. `em`/`rem`) already collapsed to an
        // absolute `pt` length at the declaring element in the
        // cascade-apply arm below. Copying the parent's computed
        // variant verbatim therefore implements both rules: a factor
        // stays a factor, a length stays the declaring element's
        // resolved length.
        line_height: parent.line_height,
        // Issue 58 — `font-feature-settings` is an inherited property
        // per CSS Fonts 4 §6.4. Seed with the parent's resolved list;
        // an explicit declaration in the cascade overwrites below.
        font_feature_settings: parent.font_feature_settings.clone(),
        // Issue 83 — `font-variant-alternates` is inherited per CSS
        // Fonts 4 §6.2. Same seed-from-parent pattern as
        // `font-feature-settings`.
        font_variant_alternates: parent.font_variant_alternates.clone(),
        // Issue 221 — `font-variant-{caps,ligatures,numeric,position}`
        // are inherited per CSS Fonts 4 §4 ("Computed value: as
        // specified"). Seed from the parent; the second pass
        // overwrites if an explicit declaration matches.
        font_variant_caps: parent.font_variant_caps,
        font_variant_ligatures: parent.font_variant_ligatures,
        font_variant_numeric: parent.font_variant_numeric,
        font_variant_position: parent.font_variant_position,
        // Issue 77 — `-gs-overprint-fill` / `-gs-overprint-stroke` /
        // `-gs-overprint-mode` are *inherited* otisk extensions (a
        // single declaration on `:root` / `body` / `@page` propagates
        // the policy through every descendant). Seed from the parent;
        // the second pass overwrites if the cascade carries an
        // explicit declaration.
        overprint_fill: parent.overprint_fill,
        overprint_stroke: parent.overprint_stroke,
        overprint_mode: parent.overprint_mode,
        inline_decoration_layer: parent.inline_decoration_layer,
        // `text-box-edge` is inherited (CSS Inline 3 §5.2); `text-box-trim`
        // is not, so it keeps the initial value from `..default()`.
        text_box_edge: parent.text_box_edge,
        // Issue 111 — `writing-mode` is *inherited* per CSS Writing
        // Modes 3 §3.1 ("Computed value: as specified"). A single
        // declaration on `:root` / `<html>` / `<body>` propagates the
        // writing mode through every descendant unless an explicit
        // declaration further down the cascade overrides it. The
        // second pass overwrites this field if an explicit
        // `Property::WritingMode` declaration matches.
        writing_mode: parent.writing_mode,
        // Issue 112 — `direction` is *inherited* per CSS Writing
        // Modes 3 §2.1 (same shape as `writing-mode`). The second
        // pass overwrites this field if an explicit
        // `Property::Direction` declaration matches.
        direction: parent.direction,
        // Issue 175 — `white-space` is *inherited* per CSS 2.1 §16.6.
        // Seed from parent so an `address { white-space: pre }` at
        // the block level propagates to its descendant text nodes
        // (which is exactly the inline-pipeline consumer).
        white_space: parent.white_space,
        // Issue 185 — `text-indent` is *inherited* per CSS 2.1 §16.1.
        // Seed from parent so a `body { text-indent: 1em }` declaration
        // propagates to every paragraph descendant.
        text_indent: parent.text_indent,
        // Issue 194 — `font-style` is *inherited* per CSS Fonts 4 §1.3.
        // Seed from parent so a `body { font-style: italic }` cascades
        // into every text descendant.
        font_style: parent.font_style,
        // Issue 226 — `font-stretch` / `font-kerning` / `font-synthesis-*`
        // are *inherited* per CSS Fonts 4 §1.5 / §6.5 / §6.6 ("Computed
        // value: as specified"). Seed from the parent; the second pass
        // overwrites if an explicit declaration matches.
        font_stretch: parent.font_stretch,
        font_kerning: parent.font_kerning,
        font_synthesis_weight: parent.font_synthesis_weight,
        font_synthesis_style: parent.font_synthesis_style,
        font_synthesis_small_caps: parent.font_synthesis_small_caps,
        // Issue 227 — CSS Text Decoration 4 §5.1 / §5.2 / §5.3: all
        // three properties are inherited. Seed from the parent so a
        // `body { text-underline-offset: 2pt }` cascades into every
        // text descendant.
        text_underline_offset: parent.text_underline_offset,
        text_underline_position: parent.text_underline_position,
        text_decoration_skip_ink: parent.text_decoration_skip_ink,
        // Issue 233 — CSS Text Decoration 4 §6.2 / §6.3 inherit per
        // spec. Seeding from the parent so a `body { text-emphasis:
        // filled dot red }` cascades to every nested text descendant.
        text_emphasis_style: parent.text_emphasis_style.clone(),
        text_emphasis_color: parent.text_emphasis_color.clone(),
        text_emphasis_position: parent.text_emphasis_position,
        // Issue 198 — `letter-spacing` is *inherited* per CSS Text 4
        // §6.4. Seed from parent so a `body { letter-spacing: 0.05em }`
        // cascades into every text descendant.
        letter_spacing: parent.letter_spacing,
        // Issue 200 — `text-transform` is *inherited* per CSS Text 4
        // §4. Seed from parent so a `h1 { text-transform: uppercase }`
        // cascades into nested `<span>` runs inside the heading.
        text_transform: parent.text_transform,
        // Issue 243 — `text-wrap` is *inherited* per CSS Text 4 §10
        // ("Computed value: as specified"). Seed from parent so a
        // `body { text-wrap: balance }` propagates to every text-
        // bearing descendant.
        text_wrap: parent.text_wrap,
        // Issue 243 — `text-orientation` is *inherited* per CSS
        // Writing Modes 4 §5.1. Seed from parent so a single
        // `body { writing-mode: vertical-rl; text-orientation:
        // upright }` propagates the per-glyph orientation hint to
        // every descendant text run.
        text_orientation: parent.text_orientation,
        // Issue 243 — `quotes` is *inherited* per CSS Generated
        // Content 3 §3. Seeding from the parent is what implements
        // the spec semantic that a single `body { quotes: ... }`
        // declaration applies to every nested `<q>` /
        // `<blockquote>`.
        quotes: parent.quotes.clone(),
        // Issue 244 — `print-color-adjust` is *inherited* per CSS
        // Color 5 §6. Seed from parent so a single
        // `body { print-color-adjust: exact }` declaration carries
        // through to every descendant background.
        print_color_adjust: parent.print_color_adjust,
        // Issue 244 — `font-variation-settings` is *inherited* per
        // CSS Fonts 4 §6.5 ("Computed value: as specified"). Seed
        // from the parent so a single `body { font-variation-
        // settings: "wght" 400 }` propagates to every descendant
        // text run.
        font_variation_settings: parent.font_variation_settings.clone(),
        // Issue 155 — the *resolved* per-axis map is consolidated at
        // the end of cascade-apply from `font_variation_settings` +
        // the §3.1/3.2/3.3 implied axes. Inherit the parent's
        // pre-consolidation snapshot so a `body { font-weight: 437 }`
        // (numeric) reaches every descendant without re-consolidation;
        // [`finalize_font_variation_axes`] still re-runs at the end
        // so any descendant-side font-weight / font-stretch /
        // font-style override picks up the right tuple.
        font_variation_axes: parent.font_variation_axes.clone(),
        // Issue 245 — `font-language-override`, `font-optical-
        // sizing`, `font-palette`, `font-variant-emoji`,
        // `text-spacing`, `text-spacing-trim`, `line-break`, and
        // `text-combine-upright` are all *inherited* per their
        // respective specs (CSS Fonts 4 §6.4/§6.6/§6.7/§11.4, CSS
        // Text 4 draft + §6, CSS Writing Modes 4 §9.1). Seeding from
        // the parent is what lets a single `body { ... }` declaration
        // propagate to every descendant without an explicit `inherit`
        // keyword on the child.
        font_language_override: parent.font_language_override.clone(),
        font_optical_sizing: parent.font_optical_sizing,
        font_palette: parent.font_palette.clone(),
        font_variant_emoji: parent.font_variant_emoji,
        text_spacing: parent.text_spacing.clone(),
        text_spacing_trim: parent.text_spacing_trim,
        line_break: parent.line_break,
        text_combine_upright: parent.text_combine_upright,
        // Issue 246 — final P2/P3 sweep inherited properties:
        // `text-align-all` (CSS Text 4 §7.1), `white-space-collapse` (§4), `dominant-baseline`
        // (CSS Inline 3 §4), `initial-letter-align` (§5.2),
        // `initial-letter-wrap` (§5.3), `line-height-step` (CSS
        // Line Grid draft), `font-size-adjust` (CSS Fonts 4 §3.7),
        // `font-variant-east-asian` (§6.10). Seed from the parent
        // so a single `body { ... }` declaration propagates without
        // an explicit `inherit` keyword on descendants.
        text_align_all: parent.text_align_all,
        white_space_collapse: parent.white_space_collapse,
        dominant_baseline: parent.dominant_baseline,
        initial_letter_align: parent.initial_letter_align,
        initial_letter_wrap: parent.initial_letter_wrap,
        line_height_step: parent.line_height_step,
        font_size_adjust: parent.font_size_adjust,
        font_variant_east_asian: parent.font_variant_east_asian.clone(),
        // Issue 205 — `visibility` is *inherited* per CSS Box 3 / CSS
        // Display 3 §11. Seeding from the parent is what implements the
        // spec semantics that descendants of a hidden ancestor are also
        // hidden unless they explicitly opt back in with their own
        // `visibility: visible` declaration.
        visibility: parent.visibility,
        // Issue 201 — `word-spacing` is *inherited* per CSS Text 4
        // §6.3. Seed from parent.
        word_spacing: parent.word_spacing,
        // Issue 214 — `tab-size` is *inherited* per CSS Text 4 §13.
        // Seed from parent so a `body { tab-size: 4 }` cascades into
        // every preserved-whitespace descendant `<pre>` / `<code>`.
        tab_size: parent.tab_size,
        // Issue 213 — `orphans` / `widows` are *inherited* per CSS
        // Fragmentation 3 §6.3-6.4. Seed from parent so a
        // `body { orphans: 3; widows: 3 }` cascades to every
        // descendant paragraph.
        orphans: parent.orphans,
        widows: parent.widows,
        // Issue 381 — `text-decoration-line` (and its associated
        // `text-decoration-{color,style,thickness}` longhands describing
        // the *same* decoration) are NON-inherited but *propagate* to
        // in-flow inline descendants per CSS Text Decoration 3 §2. We
        // seed the four fields from the parent here so a decorating box's
        // decoration flows onto its in-flow inline descendants, then
        // `stop_text_decoration_propagation` (called after the cascade
        // resolves `position` / `float` / `display`) RESETS them back to
        // their initial values on boxes that the decoration must NOT
        // cross: out-of-flow boxes (`position: absolute|fixed`, floats),
        // atomic inlines (`display: inline-block`), and any box that sets
        // its own `text-decoration` (which starts a fresh decoration
        // layer, so the cascade's own write already overwrote the seed).
        // The earlier Issue 182 model implemented this as plain
        // inheritance — that mis-stated the spec (the property is
        // non-inherited) and leaked the decoration across atomic inlines
        // and into floats / abs descendants.
        text_decoration: parent.text_decoration,
        // Issue 381 — propagate the decoration's colour / style /
        // thickness alongside the line so a `body { text-decoration:
        // underline wavy red 2pt }` reaches descendant glyphs intact, and
        // gets reset at the same boundaries as the line.
        text_decoration_color: parent.text_decoration_color.clone(),
        text_decoration_style: parent.text_decoration_style,
        text_decoration_thickness: parent.text_decoration_thickness,
        // Issue 207 — `text-shadow` is *inherited* per CSS Text
        // Decoration 4 §10. A single `body { text-shadow: ... }`
        // propagates the shadow stack to every text-bearing
        // descendant unless explicitly overridden.
        text_shadow: parent.text_shadow.clone(),
        // Issue 218 — `list-style-type` / `list-style-position` /
        // `list-style-image` are *inherited* per CSS Lists 3 §3. A
        // `ul { list-style-type: square }` propagates the marker
        // style through every nested `<li>` unless an inner element
        // overrides it. v1 ships parser + cascade only — the page-
        // assembler marker-emit surface is deferred so the wasm_parity
        // `nested_list_counters` fixture stays byte-identical against
        // the pre-Issue-218 baseline.
        list_style_type: parent.list_style_type.clone(),
        list_style_position: parent.list_style_position,
        list_style_image: parent.list_style_image.clone(),
        // Issue 224 — `image-rendering` and `image-orientation` are
        // *inherited* per CSS Images 3 §5.5 / §6. A
        // `body { image-rendering: pixelated }` propagates the hint
        // through every `<img>` descendant unless a more-specific rule
        // overrides it. `object-position` is non-inherited per §5.6, so
        // it falls through to the `..ComputedStyle::default()` rest.
        image_rendering: parent.image_rendering,
        image_orientation: parent.image_orientation,
        // `border-collapse`, `border-spacing`, `caption-side` and
        // `empty-cells` are inherited (CSS 2.1 §17); `table-layout` is
        // not. An HTML `<table>` still starts from `separate` and `0`:
        // the UA stylesheet sets both on it, as browsers do.
        table: Table {
            table_layout: TableLayoutValue::Auto,
            ..parent.table
        },
        // `marker-side` is inherited (CSS Lists 3).
        marker_side: parent.marker_side,
        ..ComputedStyle::default()
    };

    // -------------------------------------------------------------------
    // First pass: resolve `font-size` because every `em` length below
    // depends on it. We walk all declarations and pick the last one that
    // targets font-size; cascade ordering guarantees that's the winner.
    // Issue 404 — the `font` shorthand carries a font-size too: it must
    // participate in this pass (in the same cascade order, last winner
    // across longhand and shorthand) or `p { padding-top: 1em; font:
    // 24pt serif }` would resolve the padding against the *inherited*
    // size and become declaration-order-dependent. The `column_gap`
    // reseed below then picks up the right value automatically.
    // -------------------------------------------------------------------
    for decl in declared {
        match &decl.property {
            Property::FontSize(value) => {
                out.font_size = resolve_font_size(value, parent.font_size, root_font_size);
            }
            Property::Font(shorthand) => {
                if let Some(value) = &shorthand.font_size {
                    out.font_size = resolve_font_size(value, parent.font_size, root_font_size);
                }
            }
            // `font-size` is inherited, so `unset` inherits it.
            Property::CssWide { name, keyword }
                if matches!(*name, "font-size" | "font" | "all") =>
            {
                out.font_size = match keyword {
                    CssWideKeyword::Initial => INITIAL_STYLE.font_size,
                    CssWideKeyword::Inherit | CssWideKeyword::Unset => parent.font_size,
                };
            }
            _ => {}
        }
    }

    // Issue 37: `column-gap: normal` resolves to `1em` (CSS Multi-column
    // 1 §4.1). The initial value field on `ComputedStyle` carries the
    // 12pt sentinel; recompute it now that the real font-size is known
    // so a non-default `font-size` propagates into the default gap.
    // Any explicit `column-gap: <length>` overwrites this in the second
    // pass.
    out.column_gap = out.font_size;

    // -------------------------------------------------------------------
    // Second pass: everything else, in cascade order. Last write wins
    // per property name; we don't need explicit "have we seen this?"
    // tracking because the cascade pre-sorted the declarations.
    // -------------------------------------------------------------------
    for decl in declared {
        apply_one(
            decl,
            &mut out,
            parent,
            root_font_size,
            registry,
            spot_registry,
        );
    }

    // Border colour fallback: if a side has a non-`None` style but the
    // colour is still the all-zero default, inherit `currentColor`. This
    // is the CSS Backgrounds 3 §3.5 initial behaviour.
    fixup_border_color(&mut out);

    // Issue 112 — resolve logical-direction floats (`inline-start` /
    // `inline-end`) to physical [`FloatValue::Left`] / [`FloatValue::Right`]
    // now that both `writing-mode` and `direction` have settled on
    // `out`. Layout / page-assemble must never see a logical variant —
    // the rest of the engine pattern-matches only on the physical
    // variants. See [`fixup_logical_floats`] for the resolution table.
    fixup_logical_floats(&mut out);

    // Issue 137 — same fixup for `clear: inline-start | inline-end`,
    // mirroring the float resolution table. The page assembler's
    // clear-zone matcher only knows the four physical variants, so
    // logical clears must collapse before the computed style leaves
    // this boundary.
    fixup_logical_clears(&mut out);

    // Issue 220 — fold the individual `translate` / `rotate` / `scale`
    // properties into `out.transform` when the shorthand is identity.
    // Per CSS Transforms 2 §3 the composition order is
    // `translate · rotate · scale · transform`; v1 takes the
    // shorthand verbatim when it is non-identity (the common author
    // case) and only synthesises a list from the individuals when the
    // shorthand is at its initial value. This keeps the emit path
    // (page assembler / `compose_transform_matrix`) unchanged.
    fold_individual_transforms(&mut out);

    // Issue 155 — consolidate the resolved OpenType variation axes.
    // Runs after every property has settled so the implied axes from
    // `font-weight` / `font-stretch` / `font-style: oblique <angle>`
    // pick up the cascaded values, then layers the explicit
    // `font-variation-settings` overrides on top per CSS Fonts 4 §6.5.
    finalize_font_variation_axes(&mut out);

    // Issue 381 — stop `text-decoration` propagation at the spec
    // boundaries now that `position` / `float` / `display` have settled.
    // Runs last so the boundary test sees the cascaded box type.
    stop_text_decoration_propagation(&mut out, declared);

    // Issue 441 — fold the declared `background-*` comma lists (recorded
    // as cascade scratch on `out.background`) into the top scalar layer +
    // `background.layers`, repeating shorter lists per CSS Backgrounds 3
    // §3.10. Runs after the full cascade has settled so the final declared
    // lists win. A single-layer background assembles a byte-identical top
    // layer and an empty `layers` vec — the page assembler then threads
    // the unchanged pre-441 paint path.
    assemble_background_layers(&mut out);

    // Issue 234 (M2) — the same fold for the CSS Masking 1 §4 family:
    // the declared `mask-*` longhand lists become one resolved
    // `MaskLayer` per layer, sharing the §3.10 shorter-list cycling and
    // the four value resolvers with the background assembler above. A
    // document with no mask reference leaves `out.mask.layers` empty and
    // allocates nothing.
    assemble_mask_layers(&mut out, root_font_size);

    out
}

/// Issue 441 — assemble the resolved background layer stack from the
/// declared `background-*` comma lists (CSS Backgrounds 3 §3.10).
///
/// The number of layers is the length of the `background-image` list
/// (`decl_images`); when no image was declared there is exactly one layer
/// with no image. Each of the other per-layer lists (`size` / `position`
/// / `repeat` / `clip` / `origin`) is repeated modulo its own length so a
/// shorter list cycles across the image layers, matching the spec's
/// "lists are truncated or repeated to match the longest list" rule (the
/// image list is authoritative for the layer count).
///
/// The **first-listed** layer is the top layer and rides the scalar
/// fields on [`crate::computed::style::Background`]; the remaining layers
/// (top-to-bottom) land in `background.layers`. For a single declared
/// image (or none) the top scalars are byte-identical to the pre-441
/// single-layer path and `background.layers` is empty.
fn assemble_background_layers(out: &mut ComputedStyle) {
    use crate::computed::style::BackgroundLayer;

    // The §3.10 cycling rule itself lives in `cycle_layer_component`,
    // shared with `assemble_mask_layers` — CSS Masking 1 §3.10 defines
    // the mask longhands' list behaviour *by reference to* this one, so
    // one rule stays one function.
    use cycle_layer_component as pick;

    // Snapshot the element-level clip / origin lists (separate fields from
    // `out.background`) so the layer build below holds a single &mut
    // borrow of `out.background`.
    let clip_list = out.background_clip.clone();
    let origin_list = out.background_origin.clone();

    let bg = &mut out.background;

    // Layer count: driven by the declared image list. With no declared
    // image the background is a single (image-less) layer carrying the
    // declared size / position / repeat (which may still be set ahead of
    // an inherited / descendant image — the pre-441 invariant).
    let layer_count = bg.decl_images.len().max(1);

    // Top (first-listed) layer → scalar fields. The cascade arms record
    // only the declared lists, so seed the scalar top layer here; for a
    // single declared image (or none) this is byte-identical to the
    // pre-441 single-layer assembly.
    let (top_image, top_gradient) = bg.decl_images.first().cloned().unwrap_or((None, None));
    bg.image = top_image;
    bg.gradient = top_gradient;
    bg.size = pick(&bg.decl_sizes, 0);
    bg.position = pick(&bg.decl_positions, 0);
    bg.repeat = pick(&bg.decl_repeats, 0);

    // Lower layers (indices 1..n) → `background.layers`, top-to-bottom.
    let mut layers: Vec<BackgroundLayer> = Vec::new();
    for i in 1..layer_count {
        let (image, gradient) = bg.decl_images.get(i).cloned().unwrap_or((None, None));
        layers.push(BackgroundLayer {
            image,
            gradient,
            size: pick(&bg.decl_sizes, i),
            position: pick(&bg.decl_positions, i),
            repeat: pick(&bg.decl_repeats, i),
            origin: pick(&origin_list, i),
            clip: pick(&clip_list, i),
        });
    }
    bg.layers = layers;
}

/// CSS Backgrounds 3 §3.10 / CSS Masking 1 §3.10 — pick the `index`-th
/// entry of a per-layer longhand list, **repeating** the list from the
/// start when it is shorter than the layer count.
///
/// One function, two families, because it is one spec rule: CSS Masking
/// 1 §3.10 defines the mask longhands' list behaviour by reference to
/// the background one. Layers *beyond* the count are simply never asked
/// for, which is how the "excess values are discarded" half of the rule
/// falls out — the caller derives the count from the `*-image` list.
///
/// An empty list yields the type's default: a longhand that was never
/// declared contributes its initial value to every layer.
fn cycle_layer_component<T: Clone + Default>(list: &[T], index: usize) -> T {
    if list.is_empty() {
        T::default()
    } else {
        list[index % list.len()].clone()
    }
}

/// Issue 234 (M2) — assemble the resolved mask layer stack from the
/// declared `mask-*` longhand lists (CSS Masking 1 §3.10, §4).
///
/// The sibling of [`assemble_background_layers`], sharing its §3.10
/// cycling rule ([`cycle_layer_component`]) and its four value
/// resolvers ([`resolve_background_size`], [`resolve_background_position`],
/// [`resolve_background_repeat`], [`resolve_gradient`]) — CSS Masking 1
/// §4.4 / §4.8 / §4.9 define `mask-position` / `mask-repeat` /
/// `mask-size` as the very same productions as their background
/// counterparts, so resolving them twice is how the two would drift.
///
/// Three rules, spelled out because each is a place an implementation
/// silently goes wrong:
///
/// 1. **`mask-image` is authoritative for the layer count.** Every
///    other longhand list is cycled to that length …
/// 2. **… and truncated to it.** A four-entry `mask-repeat` against
///    three images never has its fourth entry read, so it is discarded
///    exactly as §3.10 requires.
/// 3. **No reference anywhere ⇒ no used layers.** A mask that masks
///    nothing must cost nothing: `out.mask.layers` stays empty (no
///    allocation, no emit-side state, no byte movement) unless some
///    layer carries a `mask-image` reference. When one does, *every*
///    layer is kept — including the reference-less ones, which still
///    occupy a `mask-composite` stacking slot (§4.5).
///
/// `root_font_size` is threaded in because `mask-size` / `mask-position`
/// may carry `rem` lengths; `out.font_size` has already settled by the
/// time this runs (it is resolved in the compute pass's first pass).
fn assemble_mask_layers(out: &mut ComputedStyle, root_font_size: f32) {
    use crate::computed::style::{Mask, MaskBox, MaskClip, MaskLayer, MaskSource};
    use crate::css::property::MaskImageValue;

    // Rule 3, the fast path: nothing references a mask, so there is no
    // used-value tier to build. This is every element of every document
    // that does not use masking.
    if !out
        .mask_image
        .iter()
        .any(|v| !matches!(v, MaskImageValue::None_))
    {
        out.mask = Mask::default();
        return;
    }

    // Rule 1 — `mask-image` drives the layer count.
    let layer_count = out.mask_image.len();
    let font_size = out.font_size;
    let mut layers: Vec<MaskLayer> = Vec::with_capacity(layer_count);
    for i in 0..layer_count {
        let source = match &out.mask_image[i] {
            MaskImageValue::None_ => MaskSource::None,
            MaskImageValue::Url(url) => MaskSource::Url(url.clone()),
            MaskImageValue::Gradient(g) => {
                MaskSource::Gradient(resolve_gradient(g, font_size, root_font_size))
            }
            MaskImageValue::Image(raw) => MaskSource::Unsupported(raw.clone()),
        };
        layers.push(MaskLayer {
            source,
            mode: cycle_layer_component(&out.mask_mode, i),
            composite: cycle_layer_component(&out.mask_composite, i),
            size: resolve_background_size(
                &cycle_layer_component(&out.mask_size, i),
                font_size,
                root_font_size,
            ),
            position: resolve_background_position(
                &cycle_layer_component(&out.mask_position, i),
                font_size,
                root_font_size,
            ),
            repeat: resolve_background_repeat(&cycle_layer_component(&out.mask_repeat, i)),
            origin: MaskBox::from_origin(cycle_layer_component(&out.mask_origin, i)),
            clip: MaskClip::from_clip(cycle_layer_component(&out.mask_clip, i)),
        });
    }
    out.mask = Mask { layers };
}

/// Resolve a [`Property::CssWide`] declaration: copy the fields the
/// property sets from the parent or from the initial style (see
/// [`crate::property_table`]).
fn apply_css_wide(
    name: &str,
    keyword: CssWideKeyword,
    out: &mut ComputedStyle,
    parent: &ComputedStyle,
) {
    use crate::css::property::AllValue;

    // The first pass resolved `font-size` from every declaration, this one
    // included, and the lengths applied so far used that value.
    let font_size = out.font_size;
    if name == "all" {
        crate::property_table::copy_all(keyword, out, parent, &INITIAL_STYLE);
        out.all = match keyword {
            CssWideKeyword::Inherit => AllValue::Inherit,
            CssWideKeyword::Initial => AllValue::Initial,
            CssWideKeyword::Unset => AllValue::Unset,
        };
    } else {
        crate::property_table::copy_css_wide(name, keyword, out, parent, &INITIAL_STYLE);
    }
    out.font_size = font_size;
    // `column-gap: normal` is 1em for multi-column layout, so its initial
    // value depends on this element's font size and cannot come from the
    // shared default. `column-gap` is not inherited, so only `inherit`
    // takes the parent's.
    if matches!(name, "column-gap" | "gap" | "all") && keyword != CssWideKeyword::Inherit {
        out.column_gap = out.font_size;
    }
}

/// Issue 381 — CSS Text Decoration 3 §2: `text-decoration` is NOT
/// inherited but *propagates* to a box's IN-FLOW inline descendants. The
/// struct seed in `compute` copies the parent's four
/// decoration fields unconditionally (cheap, branch-free); this fixup
/// then UNDOES that seed on boxes the decoration must not cross:
///
///   * out-of-flow boxes — `position: absolute | fixed` and floats
///     (`float: left | right`); the spec says a decorating box does not
///     decorate out-of-flow descendants,
///   * atomic inlines — `display: inline-block` (and the other atomic
///     inline display types); a decoration line never paints across or
///     onto an atomic inline,
///
/// UNLESS the box declares its own `text-decoration` (line / colour /
/// style / thickness) — that starts a fresh decoration layer, and the
/// cascade's own write has already replaced the seed, so we leave it.
///
/// Inline `<svg>` / `<img>` replaced content is the other atomic-inline
/// boundary; those generate no glyph runs of their own (the SVG is a
/// separate `Fragment::Image`, never a `Fragment::Glyph`), so there is
/// nothing to reset here — the boundary is enforced at emit time by the
/// run-break in the PDF content pass. This fixup covers the *style*
/// half (floats / abs / inline-block); the emit half covers the
/// *painted-stroke* half (don't draw across the SVG gap).
fn stop_text_decoration_propagation(out: &mut ComputedStyle, declared: &[MatchedDeclaration]) {
    use crate::computed::style::{Display, TextDecorationLine};
    use crate::css::property::{FloatValue, PositionValue, TextDecorationStyleValue};

    // A box that declares its own decoration starts a new layer; the
    // cascade already overwrote the seed, so leave it untouched.
    let declares_own_decoration = declared.iter().any(|d| {
        matches!(
            d.property,
            Property::TextDecoration(_)
                | Property::TextDecorationLine(_)
                | Property::TextDecorationColor(_)
                | Property::TextDecorationStyle(_)
                | Property::TextDecorationThickness(_)
                | Property::CssWide {
                    name: "text-decoration"
                        | "text-decoration-line"
                        | "text-decoration-color"
                        | "text-decoration-style"
                        | "text-decoration-thickness"
                        | "all",
                    ..
                }
        )
    });
    if declares_own_decoration {
        return;
    }

    let is_out_of_flow = matches!(out.position, PositionValue::Absolute | PositionValue::Fixed)
        || matches!(out.float, FloatValue::Left | FloatValue::Right);
    let is_atomic_inline = matches!(
        out.display,
        Display::InlineBlock | Display::InlineFlex | Display::InlineTable
    );

    if is_out_of_flow || is_atomic_inline {
        // Reset all four decoration fields to their CSS initial values so
        // the parent's propagated decoration does not cross this box.
        out.text_decoration = TextDecorationLine::None;
        out.text_decoration_color = None;
        out.text_decoration_style = TextDecorationStyleValue::Solid;
        out.text_decoration_thickness = None;
    }
}

/// Issue 220 — collapse the individual `translate` / `rotate` / `scale`
/// properties into [`ComputedStyle::transform`] when the shorthand is
/// identity. See the call site in `compute` for the
/// composition rationale.
fn fold_individual_transforms(out: &mut ComputedStyle) {
    use crate::css::property::{RotateValue, ScaleValue};

    if !out.transform.is_identity() {
        // Author declared `transform: ...`. Per the v1 simplification
        // documented at the call site, ignore the individuals.
        return;
    }
    let mut funcs: Vec<TransformFunction> = Vec::new();
    // Order: translate · rotate · scale, applied to the box on the
    // right (CSS Transforms 2 §3 — "as if applied in this order").
    if let TranslateValue::Values { x, y } = out.translate {
        funcs.push(TransformFunction::Translate(x, y));
    }
    if let RotateValue::Angle(rad) = out.rotate {
        funcs.push(TransformFunction::Rotate(rad));
    }
    if let ScaleValue::Values { x, y } = out.scale {
        funcs.push(TransformFunction::Scale(x, y));
    }
    if !funcs.is_empty() {
        out.transform = TransformList(funcs);
    }
}

/// Issue 206 — lower the parser's [`TextDecorationLineRaw`] into the
/// ComputedStyle [`TextDecorationLine`]. Shared between the legacy
/// `text-decoration` shorthand arm and the new `text-decoration-line`
/// longhand arm so both routes produce identical bytes.
fn lower_text_decoration_line_raw(
    v: crate::css::property::TextDecorationLineRaw,
) -> crate::computed::style::TextDecorationLine {
    use crate::computed::style::TextDecorationLine;
    use crate::css::property::TextDecorationLineRaw;
    match v {
        TextDecorationLineRaw::None_ => TextDecorationLine::None,
        TextDecorationLineRaw::Underline => TextDecorationLine::Underline,
        TextDecorationLineRaw::LineThrough => TextDecorationLine::LineThrough,
        TextDecorationLineRaw::Overline => TextDecorationLine::Overline,
    }
}

/// Apply one declaration to `out`. `font-size` was resolved by
/// [`compute`]'s first pass from every declaration, `font` included, so
/// no arm here writes it.
fn apply_one(
    decl: &MatchedDeclaration,
    out: &mut ComputedStyle,
    parent: &ComputedStyle,
    root_font_size: f32,
    registry: Option<&IccProfileRegistry>,
    spot_registry: Option<&otisk_color::SpotColorRegistry>,
) {
    match &decl.property {
        Property::CssWide { name, keyword } => apply_css_wide(name, *keyword, out, parent),

        // Already resolved in the first pass; nothing more to do.
        Property::FontSize(_) => {}

        Property::Color(CssValue::Color(color)) => {
            // Issue 96 — `ComputedStyle.color` widened to typed `Color`
            // (closes DEVIATION 73.A + 74.A). `cmyk(...)` /
            // `device-cmyk(...)` survive end-to-end down to the PDF
            // emit pass instead of being collapsed to sRGB here. A
            // `Color::Named { … }` reference is resolved against the
            // registry when one is in scope (so the typed variant
            // already reflects the named profile's data colour space);
            // missing-profile / no-registry hits fall through to the
            // declared fallback inside `resolve_named_against`.
            //
            // Issue 99 — `currentColor` for the `color` property
            // resolves to the *parent's* cascaded `color` (CSS Color 5
            // §19; equivalent to `color: inherit`); `color-mix(...)`
            // evaluates against the registry at apply time so the
            // resolved typed variant lands here verbatim.
            let resolved_sentinels = resolve_color_sentinels(color, &parent.color, registry);
            out.color = match (&resolved_sentinels, registry) {
                (Color::Named { .. }, Some(reg)) => {
                    resolved_sentinels.resolve_named_against(reg.profiles_view())
                }
                _ => resolved_sentinels,
            };
        }
        Property::Color(_) => {} // bad value — ignore (parser shouldn't emit this)

        Property::FontFamily(CssValue::Ident(raw)) => {
            // `parse_font_family_value` packs the comma-separated chain
            // into one AtomString joined by `,` (family names cannot
            // contain a literal comma per CSS Fonts 4 §2.2). Split and
            // trim to recover the ordered fallback chain so the font
            // cache lookup sees each name independently — prior to this
            // the cascade stored the whole raw source slice (quotes and
            // all) as a single chain entry, and the cache lookup missed
            // every author-registered face whose CSS spelling was
            // `font-family: "Foo"`.
            let names: Vec<AtomString> = raw
                .as_str()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(AtomString::from)
                .collect();
            if !names.is_empty() {
                out.font_family = std::sync::Arc::new(names);
            }
        }
        Property::FontFamily(_) => {}

        Property::FontWeight(value) => {
            // Relative keywords (`bolder` / `lighter`) resolve against
            // the inherited (parent's computed) weight per CSS Fonts 4
            // §4.2 — not against any earlier declaration on this element.
            if let Some(w) = resolve_font_weight(value, parent.font_weight) {
                out.font_weight = w;
            }
        }

        Property::Padding(value) => {
            // Single-value `padding: <x>` applies to all four sides.
            // Issue 357 — a percent survives into the sidecar instead
            // of being silently dropped.
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.top,
                &mut out.padding_percent.top,
                &mut out.padding_percent.top_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.right,
                &mut out.padding_percent.right,
                &mut out.padding_percent.right_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.bottom,
                &mut out.padding_percent.bottom,
                &mut out.padding_percent.bottom_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.left,
                &mut out.padding_percent.left,
                &mut out.padding_percent.left_offset,
            );
        }
        Property::PaddingShorthand(edges) => {
            // CSS 2.1 §8.5.4 — 2-4 declared values pre-expanded by the
            // parser into `[top, right, bottom, left]`. Each side is its
            // own `<length | percentage>`, resolved independently so
            // `em` keys off this element's font-size.
            apply_edge(
                &edges[0],
                out.font_size,
                root_font_size,
                &mut out.padding.top,
                &mut out.padding_percent.top,
                &mut out.padding_percent.top_offset,
            );
            apply_edge(
                &edges[1],
                out.font_size,
                root_font_size,
                &mut out.padding.right,
                &mut out.padding_percent.right,
                &mut out.padding_percent.right_offset,
            );
            apply_edge(
                &edges[2],
                out.font_size,
                root_font_size,
                &mut out.padding.bottom,
                &mut out.padding_percent.bottom,
                &mut out.padding_percent.bottom_offset,
            );
            apply_edge(
                &edges[3],
                out.font_size,
                root_font_size,
                &mut out.padding.left,
                &mut out.padding_percent.left,
                &mut out.padding_percent.left_offset,
            );
        }
        Property::PaddingTop(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.top,
                &mut out.padding_percent.top,
                &mut out.padding_percent.top_offset,
            );
        }
        Property::PaddingRight(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.right,
                &mut out.padding_percent.right,
                &mut out.padding_percent.right_offset,
            );
        }
        Property::PaddingBottom(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.bottom,
                &mut out.padding_percent.bottom,
                &mut out.padding_percent.bottom_offset,
            );
        }
        Property::PaddingLeft(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.padding.left,
                &mut out.padding_percent.left,
                &mut out.padding_percent.left_offset,
            );
        }

        Property::Margin(value) => {
            // Single-value `margin: <x>` applies to all four sides; if
            // that value is `auto`, all four edges are auto (Issue 301
            // for the horizontal pair, GH issue #99 for the vertical
            // pair that flex items consume). Issue 357: a percent survives into the
            // sidecar instead of being silently dropped.
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.top,
                &mut out.margin_percent.top,
                &mut out.margin_percent.top_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.right,
                &mut out.margin_percent.right,
                &mut out.margin_percent.right_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.bottom,
                &mut out.margin_percent.bottom,
                &mut out.margin_percent.bottom_offset,
            );
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.left,
                &mut out.margin_percent.left,
                &mut out.margin_percent.left_offset,
            );
            if edge_applies(value) {
                let is_auto = css_value_is_auto(value);
                out.margin_left_auto = is_auto;
                out.margin_right_auto = is_auto;
                out.margin_top_auto = is_auto;
                out.margin_bottom_auto = is_auto;
            }
        }
        Property::MarginShorthand(edges) => {
            // CSS 2.1 §8.3 — same expansion + resolution shape as
            // [`Property::PaddingShorthand`]. `edges` is the expanded
            // `[top, right, bottom, left]`; track left/right auto-ness
            // for Issue 301.
            apply_edge(
                &edges[0],
                out.font_size,
                root_font_size,
                &mut out.margin.top,
                &mut out.margin_percent.top,
                &mut out.margin_percent.top_offset,
            );
            apply_edge(
                &edges[1],
                out.font_size,
                root_font_size,
                &mut out.margin.right,
                &mut out.margin_percent.right,
                &mut out.margin_percent.right_offset,
            );
            apply_edge(
                &edges[2],
                out.font_size,
                root_font_size,
                &mut out.margin.bottom,
                &mut out.margin_percent.bottom,
                &mut out.margin_percent.bottom_offset,
            );
            apply_edge(
                &edges[3],
                out.font_size,
                root_font_size,
                &mut out.margin.left,
                &mut out.margin_percent.left,
                &mut out.margin_percent.left_offset,
            );
            if edge_applies(&edges[0]) {
                out.margin_top_auto = css_value_is_auto(&edges[0]);
            }
            if edge_applies(&edges[1]) {
                out.margin_right_auto = css_value_is_auto(&edges[1]);
            }
            if edge_applies(&edges[2]) {
                out.margin_bottom_auto = css_value_is_auto(&edges[2]);
            }
            if edge_applies(&edges[3]) {
                out.margin_left_auto = css_value_is_auto(&edges[3]);
            }
        }
        Property::MarginTop(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.top,
                &mut out.margin_percent.top,
                &mut out.margin_percent.top_offset,
            );
            if edge_applies(value) {
                out.margin_top_auto = css_value_is_auto(value);
            }
        }
        Property::MarginRight(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.right,
                &mut out.margin_percent.right,
                &mut out.margin_percent.right_offset,
            );
            if edge_applies(value) {
                out.margin_right_auto = css_value_is_auto(value);
            }
        }
        Property::MarginBottom(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.bottom,
                &mut out.margin_percent.bottom,
                &mut out.margin_percent.bottom_offset,
            );
            if edge_applies(value) {
                out.margin_bottom_auto = css_value_is_auto(value);
            }
        }
        Property::MarginLeft(value) => {
            apply_edge(
                value,
                out.font_size,
                root_font_size,
                &mut out.margin.left,
                &mut out.margin_percent.left,
                &mut out.margin_percent.left_offset,
            );
            if edge_applies(value) {
                out.margin_left_auto = css_value_is_auto(value);
            }
        }

        // Issue 216 — CSS Logical Properties 1 §4. v1 hardcodes the
        // `horizontal-tb` + `ltr` axis mapping (block = vertical,
        // inline = horizontal; start = top/left, end = bottom/right);
        // dynamic resolution against per-element `writing-mode` /
        // `direction` is a future follow-up. The cascade routes each
        // pair to two physical edges.
        Property::MarginBlock(pair) => {
            apply_edge(
                &pair.start,
                out.font_size,
                root_font_size,
                &mut out.margin.top,
                &mut out.margin_percent.top,
                &mut out.margin_percent.top_offset,
            );
            if edge_applies(&pair.start) {
                out.margin_top_auto = css_value_is_auto(&pair.start);
            }
            apply_edge(
                &pair.end,
                out.font_size,
                root_font_size,
                &mut out.margin.bottom,
                &mut out.margin_percent.bottom,
                &mut out.margin_percent.bottom_offset,
            );
            if edge_applies(&pair.end) {
                out.margin_bottom_auto = css_value_is_auto(&pair.end);
            }
        }
        Property::MarginInline(pair) => {
            // v1 `horizontal-tb` + `ltr` mapping: inline-start = left,
            // inline-end = right. Track auto-ness for Issue 301.
            apply_edge(
                &pair.start,
                out.font_size,
                root_font_size,
                &mut out.margin.left,
                &mut out.margin_percent.left,
                &mut out.margin_percent.left_offset,
            );
            if edge_applies(&pair.start) {
                out.margin_left_auto = css_value_is_auto(&pair.start);
            }
            apply_edge(
                &pair.end,
                out.font_size,
                root_font_size,
                &mut out.margin.right,
                &mut out.margin_percent.right,
                &mut out.margin_percent.right_offset,
            );
            if edge_applies(&pair.end) {
                out.margin_right_auto = css_value_is_auto(&pair.end);
            }
        }
        Property::PaddingBlock(pair) => {
            apply_edge(
                &pair.start,
                out.font_size,
                root_font_size,
                &mut out.padding.top,
                &mut out.padding_percent.top,
                &mut out.padding_percent.top_offset,
            );
            apply_edge(
                &pair.end,
                out.font_size,
                root_font_size,
                &mut out.padding.bottom,
                &mut out.padding_percent.bottom,
                &mut out.padding_percent.bottom_offset,
            );
        }
        Property::PaddingInline(pair) => {
            apply_edge(
                &pair.start,
                out.font_size,
                root_font_size,
                &mut out.padding.left,
                &mut out.padding_percent.left,
                &mut out.padding_percent.left_offset,
            );
            apply_edge(
                &pair.end,
                out.font_size,
                root_font_size,
                &mut out.padding.right,
                &mut out.padding_percent.right,
                &mut out.padding_percent.right_offset,
            );
        }
        Property::InsetBlock(pair) => {
            out.inset_top = resolve_size(&pair.start, out.font_size, root_font_size);
            out.inset_bottom = resolve_size(&pair.end, out.font_size, root_font_size);
        }
        Property::InsetInline(pair) => {
            out.inset_left = resolve_size(&pair.start, out.font_size, root_font_size);
            out.inset_right = resolve_size(&pair.end, out.font_size, root_font_size);
        }
        Property::Inset(s) => {
            out.inset_top = resolve_size(&s.top, out.font_size, root_font_size);
            out.inset_right = resolve_size(&s.right, out.font_size, root_font_size);
            out.inset_bottom = resolve_size(&s.bottom, out.font_size, root_font_size);
            out.inset_left = resolve_size(&s.left, out.font_size, root_font_size);
        }

        Property::Width(value) => {
            out.width = resolve_size(value, out.font_size, root_font_size);
        }
        Property::Height(value) => {
            out.height = resolve_size(value, out.font_size, root_font_size);
        }

        Property::BackgroundColor(CssValue::Color(color)) => {
            // Issue 97 (Phase 5 — closes DEVIATIONS 73.B) — typed
            // `Color` end-to-end for `background-color`. Replaces the
            // Issue 73 sRGB collapse so `cmyk(...)` / `device-cmyk(...)`
            // / `color(--name …)` declarations survive into the PDF
            // emit pass instead of being double-converted through
            // sRGB. `Color::Named` is resolved against the registry
            // here so the typed carrier lands as a concrete variant
            // (`Rgb` / `Cmyk` / `Spot`) for downstream consumers; the
            // PDF emit pass re-resolves defensively too.
            //
            // Issue 76 — when the cascade resolved to a
            // `spot-color(...)` reference AND the spot registry knows
            // the ink, also populate `background_spot` so the PDF
            // emit path switches to a `/Separation` colour space.
            // The `background_color` field stays populated (with the
            // resolved fallback) so the rasteriser preview / pixel-
            // diff tests still see a meaningful colour.
            //
            // Issue 99 — resolve `currentColor` / `color-mix(...)`
            // sentinels against the cascaded `out.color` (already
            // resolved by the `Property::Color` arm above thanks to
            // cascade source order) before the registry-aware
            // named-profile walk.
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved: Color = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.background_color = Some(resolved);
            out.background_spot = match (color, spot_registry) {
                (Color::Spot { .. }, Some(reg)) => otisk_color::spot::build_spot_paint(color, reg),
                _ => None,
            };
        }
        Property::BackgroundColor(_) => {}

        // Issue 61 / Issue 407 — expand the `border` shorthand (CSS 2.1
        // §8.5.4 — "the same width, color, and style for all four
        // borders").
        Property::Border(short) => {
            // Resolve a `Color::Named` component against the registry
            // up front (mirrors the pre-407 compute-time re-tokeniser)
            // so the typed variant the four sides see is concrete.
            let resolved_named;
            let short = match (&short.color, registry) {
                (Some(c), Some(reg)) => {
                    resolved_named = BorderShorthand {
                        color: Some(c.clone().resolve_named_against(reg.profiles_view())),
                        ..short.clone()
                    };
                    &resolved_named
                }
                _ => short,
            };
            // Issue 98 — `out.color` and `BorderSide.color` both
            // typed `Color`. Pass the cascaded `color` through by
            // reference so `currentColor` on the border carries
            // CMYK / `color(--name …)` declarations end-to-end.
            let cur_color = out.color.clone();
            apply_border_side_shorthand(
                &mut out.border.top,
                short,
                &cur_color,
                out.font_size,
                root_font_size,
            );
            apply_border_side_shorthand(
                &mut out.border.right,
                short,
                &cur_color,
                out.font_size,
                root_font_size,
            );
            apply_border_side_shorthand(
                &mut out.border.bottom,
                short,
                &cur_color,
                out.font_size,
                root_font_size,
            );
            apply_border_side_shorthand(
                &mut out.border.left,
                short,
                &cur_color,
                out.font_size,
                root_font_size,
            );
        }
        // Issue 407 — the four-sided `border-width` / `border-color` /
        // `border-style` longhands carry pre-expanded
        // `[top, right, bottom, left]` edges (CSS 2.1 §8.5 1–4 value
        // grammar).
        Property::BorderWidthShorthand(edges) => {
            let [top, right, bottom, left] = **edges;
            if let Some(v) = resolve_length_pt(top, out.font_size, root_font_size) {
                out.border.top.width = v.max(0.0);
            }
            if let Some(v) = resolve_length_pt(right, out.font_size, root_font_size) {
                out.border.right.width = v.max(0.0);
            }
            if let Some(v) = resolve_length_pt(bottom, out.font_size, root_font_size) {
                out.border.bottom.width = v.max(0.0);
            }
            if let Some(v) = resolve_length_pt(left, out.font_size, root_font_size) {
                out.border.left.width = v.max(0.0);
            }
        }
        Property::BorderColorShorthand(edges) => {
            // Issue 98 — `BorderSide.color` widened to typed `Color`
            // (closes DEVIATIONS 73.C). Each declared `Color` flows
            // verbatim; `Color::Named` is resolved through the
            // registry's `resolve_named_against` so the typed variant
            // (Rgb / Cmyk) is concrete by the time the PDF emit pass
            // dispatches. Spot colours stay typed `Color::Spot`; the
            // PDF emit path recurses on the declared fallback.
            //
            // Issue 99 — resolve `currentColor` / `color-mix(...)`
            // sentinels against the cascaded `out.color` and mark the
            // sides as author-explicit so `fixup_border_color` won't
            // override.
            let cur_color = out.color.clone();
            let resolve = |c: &Color| {
                let resolved_sentinels = resolve_color_sentinels(c, &cur_color, registry);
                match registry {
                    Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                    None => resolved_sentinels,
                }
            };
            out.border.top.color = resolve(&edges[0]);
            out.border.top.color_explicit = true;
            out.border.right.color = resolve(&edges[1]);
            out.border.right.color_explicit = true;
            out.border.bottom.color = resolve(&edges[2]);
            out.border.bottom.color_explicit = true;
            out.border.left.color = resolve(&edges[3]);
            out.border.left.color_explicit = true;
        }
        Property::BorderStyleShorthand(edges) => {
            out.border.top.style = lower_border_style_value(edges[0]);
            out.border.right.style = lower_border_style_value(edges[1]);
            out.border.bottom.style = lower_border_style_value(edges[2]);
            out.border.left.style = lower_border_style_value(edges[3]);
        }

        // Issue 61 — per-side `border-*` shorthand. Resets the side
        // longhands then applies any author-supplied components. CSS
        // 2.1 §8.5: omitted components are reset to their initial
        // value (width = medium = 3pt, style = none, color =
        // currentColor). When `style = none` the width is forced to
        // 0 (CSS Backgrounds 3 §3.5).
        //
        // Issue 98 — the typed cascaded `color` flows through
        // verbatim (was previously collapsed to sRGB at this seam).
        Property::BorderTop(short) => {
            apply_border_side_shorthand(
                &mut out.border.top,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }
        Property::BorderRight(short) => {
            apply_border_side_shorthand(
                &mut out.border.right,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }
        Property::BorderBottom(short) => {
            apply_border_side_shorthand(
                &mut out.border.bottom,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }
        Property::BorderLeft(short) => {
            apply_border_side_shorthand(
                &mut out.border.left,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }

        // Issue 235 — `border-block` / `border-inline` 2-edge axis
        // shorthand (CSS Logical Properties 1 §4.3). v1 single-value
        // form: both covered edges receive the same `BorderShorthand`.
        // Cascade replays the per-edge apply twice so the existing
        // reset-to-initial + colour-sentinel resolution rules in
        // `apply_border_side_shorthand` hold uniformly.
        Property::BorderBlock(short) => {
            apply_border_side_shorthand(
                &mut out.border.top,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
            apply_border_side_shorthand(
                &mut out.border.bottom,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }
        Property::BorderInline(short) => {
            apply_border_side_shorthand(
                &mut out.border.left,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
            apply_border_side_shorthand(
                &mut out.border.right,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }

        // Issue 202 — per-edge `border-*-color` longhands (CSS Borders 4).
        // Mirrors the four-sided [`Property::BorderColor`] arm but writes
        // only the named edge; `currentColor` / `color-mix(...)` sentinels
        // resolve against the cascaded `out.color`, and `color_explicit`
        // is set so the post-cascade `fixup_border_color` pass keeps the
        // author-supplied value verbatim.
        Property::BorderTopColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.border.top.color = resolved;
            out.border.top.color_explicit = true;
        }
        Property::BorderTopColor(_) => {}
        Property::BorderRightColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.border.right.color = resolved;
            out.border.right.color_explicit = true;
        }
        Property::BorderRightColor(_) => {}
        Property::BorderBottomColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.border.bottom.color = resolved;
            out.border.bottom.color_explicit = true;
        }
        Property::BorderBottomColor(_) => {}
        Property::BorderLeftColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.border.left.color = resolved;
            out.border.left.color_explicit = true;
        }
        Property::BorderLeftColor(_) => {}

        // Issue 203 — per-edge `border-*-style` longhands (CSS Borders 4 §3.1).
        // Mirrors the four-sided [`Property::BorderStyle`] arm but writes
        // only the named edge. Unknown idents fall through to
        // `BorderStyle::None` via `parse_border_style`, matching the
        // shorthand's behaviour.
        Property::BorderTopStyle(CssValue::Ident(name)) => {
            out.border.top.style = parse_border_style(name.as_str());
        }
        Property::BorderTopStyle(_) => {}
        Property::BorderRightStyle(CssValue::Ident(name)) => {
            out.border.right.style = parse_border_style(name.as_str());
        }
        Property::BorderRightStyle(_) => {}
        Property::BorderBottomStyle(CssValue::Ident(name)) => {
            out.border.bottom.style = parse_border_style(name.as_str());
        }
        Property::BorderBottomStyle(_) => {}
        Property::BorderLeftStyle(CssValue::Ident(name)) => {
            out.border.left.style = parse_border_style(name.as_str());
        }
        Property::BorderLeftStyle(_) => {}

        // Issue 204 — per-edge `border-*-width` longhands (CSS Borders 4 §3.2).
        // Mirrors the four-sided [`Property::BorderWidth`] arm but
        // writes only the named edge. Unresolved lengths (e.g. CSS-wide
        // keywords routed through the classifier) leave the edge alone.
        Property::BorderTopWidth(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.border.top.width = v;
            }
        }
        Property::BorderRightWidth(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.border.right.width = v;
            }
        }
        Property::BorderBottomWidth(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.border.bottom.width = v;
            }
        }
        Property::BorderLeftWidth(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.border.left.width = v;
            }
        }

        // Issue 208 — `outline` shorthand (CSS UI 4 §3). Per CSS Cascade
        // 4 §3.4.3 a shorthand resets every longhand it covers; the
        // shorthand's value grammar excludes `outline-offset`, but the
        // spec still requires the shorthand to reset that longhand to
        // its initial `0`. Mirror the `border` shorthand shape: reset to
        // the `Default` outline first, then overlay any author-supplied
        // components. The cascaded `out.color` flows in as the
        // currentColor fallback when the source omitted the `<color>`
        // (or declared `invert`, which v1 collapses to currentColor).
        Property::Outline(short) => {
            apply_outline_shorthand(
                &mut out.outline,
                short,
                &out.color,
                out.font_size,
                root_font_size,
            );
        }

        // Issue 208 — `outline-color` longhand. `CssValue::Color` flows
        // verbatim (with `currentColor` / `color-mix(...)` sentinel
        // resolution); `CssValue::Keyword(None)` carries v1's collapse
        // of `invert` / `auto` to the cascaded `color`.
        Property::OutlineColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let resolved = match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            };
            out.outline.color = resolved;
        }
        Property::OutlineColor(CssValue::Keyword(KeywordValue::None)) => {
            // CSS UI 4 §3.1 — `invert` / `auto` collapse to the cascaded
            // `color` in v1. The canonical XOR-against-backdrop form
            // requires per-pixel sampling; deferred to a future phase.
            out.outline.color = out.color.clone();
        }
        Property::OutlineColor(_) => {}

        // Issue 208 — `outline-style` longhand. CssValue::Ident carries
        // the keyword (validated at parse time); v1 collapses `auto` to
        // `Solid` per the policy on [`ComputedOutline`].
        Property::OutlineStyle(CssValue::Ident(name)) => {
            out.outline.style = parse_outline_style(name.as_str());
        }
        Property::OutlineStyle(_) => {}

        // Issue 208 — `outline-width` longhand. Reuses
        // [`resolve_pt`] so `em` / `rem` resolve against the cascaded
        // font-size alongside every other length.
        Property::OutlineWidth(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.outline.width = v.max(0.0);
            }
        }

        // Issue 208 — `outline-offset` longhand. Signed lengths are
        // permitted (a negative offset draws the outline inside the
        // border-box per CSS UI 4 §3.4); we don't clamp.
        Property::OutlineOffset(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.outline.offset = v;
            }
        }

        // Issue 228 — `border-image` shorthand (CSS Backgrounds 4 §6).
        // Per CSS Cascade 4 §3.4.3 a shorthand resets every longhand
        // it covers. Apply the shorthand by overlaying each declared
        // sub-field onto the initial-init values; absent fields stay
        // at the initial. v1 ships parser + cascade only — the
        // 9-slice rasterising emit is deferred (see the issue commit
        // body).
        Property::BorderImage(short) => {
            apply_border_image_shorthand(out, short);
        }
        // Issue 228 — `border-image-source` longhand (§6.1).
        Property::BorderImageSource(value) => {
            out.border_image_source = value.clone();
        }
        // Issue 228 — `border-image-slice` longhand (§6.2). The raw
        // value + `is_percent` flag survive verbatim because the spec
        // defers resolution until the source image's dimensions are
        // known.
        Property::BorderImageSlice(value) => {
            out.border_image_slice = *value;
        }
        // Issue 228 — `border-image-width` longhand (§6.3). Per-edge
        // values flow through verbatim; lengths are resolved at the
        // (future) emit pass against the border-box dimensions
        // because percentages reference an axis-specific dimension
        // that varies by edge.
        Property::BorderImageWidth(value) => {
            out.border_image_width = *value;
        }
        // Issue 228 — `border-image-outset` longhand (§6.4).
        Property::BorderImageOutset(value) => {
            out.border_image_outset = *value;
        }
        // Issue 228 — `border-image-repeat` longhand (§6.5).
        Property::BorderImageRepeat(value) => {
            out.border_image_repeat = *value;
        }

        // Issue 218 — `list-style` shorthand (CSS Lists 3 §3.4). The
        // shorthand always resets every longhand it covers per CSS
        // Cascade 4 §3.4.3: reset all three to their initial values
        // first, then overlay any author-supplied sub-fields. v1 ships
        // parser + cascade only; the page-assembler marker-emit surface
        // is deferred so the wasm_parity `nested_list_counters` fixture
        // (which contains `<ol>` / `<li>`) stays byte-identical against
        // the pre-Issue-218 baseline.
        Property::ListStyle(short) => {
            out.list_style_type = short
                .list_type
                .clone()
                .unwrap_or(crate::css::property::ListStyleTypeValue::Disc);
            out.list_style_position = short
                .position
                .unwrap_or(crate::css::property::ListStylePositionValue::Outside);
            out.list_style_image = short
                .image
                .clone()
                .unwrap_or(crate::css::property::ListStyleImageValue::None_);
        }
        // Issue 218 — `list-style-type` longhand (CSS Lists 3 §3.3).
        Property::ListStyleType(value) => {
            out.list_style_type = value.clone();
        }
        // Issue 218 — `list-style-position` longhand (CSS Lists 3 §3.2).
        Property::ListStylePosition(value) => {
            out.list_style_position = *value;
        }
        // Issue 218 — `list-style-image` longhand (CSS Lists 3 §3.1).
        Property::ListStyleImage(value) => {
            out.list_style_image = value.clone();
        }

        // Issue 40 — `border-radius` shorthand and longhands.
        Property::BorderRadius(value) => {
            out.border_radii = resolve_border_radii(value, out.font_size, root_font_size);
        }
        Property::BorderTopLeftRadius(value) => {
            out.border_radii.top_left =
                resolve_corner_radius(*value, out.font_size, root_font_size);
        }
        Property::BorderTopRightRadius(value) => {
            out.border_radii.top_right =
                resolve_corner_radius(*value, out.font_size, root_font_size);
        }
        Property::BorderBottomRightRadius(value) => {
            out.border_radii.bottom_right =
                resolve_corner_radius(*value, out.font_size, root_font_size);
        }
        Property::BorderBottomLeftRadius(value) => {
            out.border_radii.bottom_left =
                resolve_corner_radius(*value, out.font_size, root_font_size);
        }

        // Issue 41 — `box-shadow` (CSS Backgrounds 3 §6.2). `None`
        // (the `box-shadow: none` keyword) resets to the initial
        // value; `Some(_)` resolves every length to points and folds
        // the cascaded `color` in when the declared value's `color`
        // is `None` (`currentColor` semantics).
        //
        // Issue 98 (closes DEVIATIONS 73.D) — `BoxShadow.color` and
        // `BoxShadowValue.color` widened to typed `Color`. The
        // currentColor fallback consumes the typed `out.color`
        // verbatim; `Color::Named` is resolved through the registry
        // so the typed variant (Rgb / Cmyk) is concrete by the time
        // the PDF emit pass dispatches.
        Property::BoxShadow(value) => {
            let cur_color = out.color.clone();
            out.box_shadow = value.as_ref().and_then(|v| {
                resolve_box_shadow(v, &cur_color, registry, out.font_size, root_font_size)
            });
        }

        // Issue 207 — `text-shadow` (CSS Text Decoration 4 §10).
        // Comma-separated list of shadows; each entry resolves its
        // lengths to points and folds the cascaded `color` in when
        // the source omitted the `<color>` token (currentColor
        // semantics per §10). An empty `Vec` is the `none` keyword
        // (initial value); the cascade write replaces the inherited
        // seed verbatim.
        Property::TextShadow(value) => {
            let cur_color = out.color.clone();
            out.text_shadow = value
                .iter()
                .map(|v| {
                    resolve_text_shadow(v, &cur_color, registry, out.font_size, root_font_size)
                })
                .collect();
        }

        // Issue 42 — `object-fit` is a plain keyword copy onto the
        // computed style. Layout consults the field only on image
        // boxes; elsewhere it carries the initial `Fill` and has no
        // effect.
        Property::ObjectFit(value) => {
            out.object_fit = *value;
        }

        // Issue 224 — `object-position` / `image-rendering` /
        // `image-orientation`. `object-position` lowers through the same
        // axis resolver as `background-position` so the paint-time
        // arithmetic ([`super::super::super::page::assemble::resolve_object_fit`]
        // + offset) is shared; the two keyword properties are plain
        // copies onto the resolved style.
        Property::ObjectPosition(value) => {
            out.object_position = resolve_background_position(value, out.font_size, root_font_size);
        }
        Property::ImageRendering(value) => {
            out.image_rendering = *value;
        }
        Property::ImageOrientation(value) => {
            out.image_orientation = *value;
        }

        // Issue 43 / 439 — background-image bundle. `Url` populates the
        // legacy `image` field (consumed by the box-tree image
        // registration), `Gradient` the Issue 439 `gradient` field;
        // either declaration clears the other so a later
        // `background-image` override fully replaces the layer.
        Property::BackgroundImage(list) => {
            use crate::css::property::BackgroundImageValue;
            // Issue 441 — record the declared per-layer image list. The
            // `assemble_background_layers` finalize step folds it into the
            // top scalar fields + `background.layers`. A single declared
            // value leaves a length-1 list → byte-identical top layer.
            out.background.decl_images = list
                .iter()
                .map(|value| match value {
                    BackgroundImageValue::None => (None, None),
                    BackgroundImageValue::Url(url) => (Some(url.clone()), None),
                    BackgroundImageValue::Gradient(g) => (
                        None,
                        Some(resolve_gradient(g, out.font_size, root_font_size)),
                    ),
                })
                .collect();
        }
        Property::BackgroundSize(list) => {
            out.background.decl_sizes = list
                .iter()
                .map(|value| resolve_background_size(value, out.font_size, root_font_size))
                .collect();
        }
        Property::BackgroundPosition(list) => {
            out.background.decl_positions = list
                .iter()
                .map(|value| resolve_background_position(value, out.font_size, root_font_size))
                .collect();
        }
        Property::BackgroundRepeat(list) => {
            out.background.decl_repeats = list.iter().map(resolve_background_repeat).collect();
        }
        // Issue 219 — `background-clip` / `background-origin` carry the
        // author-declared list verbatim (CSS Backgrounds 4 §3.3 / §3.4).
        // Per spec a stylesheet declaration always replaces the longhand
        // list (CSS Cascade 4 §6.1 — declared value), so an explicit
        // `background-clip: padding-box, border-box` overrides any prior
        // declaration on the same element.
        Property::BackgroundClip(list) => {
            out.background_clip = list.clone();
        }
        Property::BackgroundOrigin(list) => {
            out.background_origin = list.clone();
        }
        // Issue 234 — CSS Masking 1 §4 mask family. Per spec each longhand
        // is a comma-separated per-layer list; the cascade carries the
        // author-declared list verbatim. The `mask` shorthand resets every
        // longhand it touches (CSS Cascade 4 §3.4.3) — the
        // [`MaskShorthand`]'s `Default` impl already encodes the per-
        // longhand initials.
        Property::MaskImage(list) => out.mask_image = list.clone(),
        Property::MaskMode(list) => out.mask_mode = list.clone(),
        Property::MaskPosition(list) => out.mask_position = list.clone(),
        Property::MaskRepeat(list) => out.mask_repeat = list.clone(),
        Property::MaskClip(list) => out.mask_clip = list.clone(),
        Property::MaskOrigin(list) => out.mask_origin = list.clone(),
        Property::MaskSize(list) => out.mask_size = list.clone(),
        Property::MaskComposite(list) => out.mask_composite = list.clone(),
        Property::MaskType(v) => out.mask_type = *v,
        // Issue 241 — CSS Filter Effects 1 §4 `filter` / Filter Effects
        // 2 §6 `backdrop-filter`. v1 ships parser + cascade only; the
        // resolved function list rides the cascade for the future emit
        // pass.
        Property::Filter(v) => out.filter = v.clone(),
        Property::BackdropFilter(v) => out.backdrop_filter = v.clone(),
        Property::Mask(short) => {
            // The shorthand re-declares every longhand it touches (CSS
            // Cascade 4 §3.4.3) as a full per-layer list: the top layer
            // rides the shorthand's scalar fields, lower layers ride
            // `short.layers`. A single-layer `mask:` leaves `layers`
            // empty and so writes the same length-1 lists as before.
            //
            // Every list is the same length here by construction — the
            // shorthand gives each layer a complete component set — so
            // the CSS Masking 1 §3.10 shorter-list cycling the *longhand*
            // path needs cannot apply to a shorthand declaration.
            let count = 1 + short.layers.len();
            out.mask_image = Vec::with_capacity(count);
            out.mask_mode = Vec::with_capacity(count);
            out.mask_position = Vec::with_capacity(count);
            out.mask_size = Vec::with_capacity(count);
            out.mask_repeat = Vec::with_capacity(count);
            out.mask_clip = Vec::with_capacity(count);
            out.mask_origin = Vec::with_capacity(count);
            out.mask_composite = Vec::with_capacity(count);
            out.mask_image.push(short.image.clone());
            out.mask_mode.push(short.mode);
            out.mask_position.push(short.position);
            out.mask_size.push(short.size);
            out.mask_repeat.push(short.repeat);
            out.mask_clip.push(short.clip);
            out.mask_origin.push(short.origin);
            out.mask_composite.push(short.composite);
            for layer in &short.layers {
                out.mask_image.push(layer.image.clone());
                out.mask_mode.push(layer.mode);
                out.mask_position.push(layer.position);
                out.mask_size.push(layer.size);
                out.mask_repeat.push(layer.repeat);
                out.mask_clip.push(layer.clip);
                out.mask_origin.push(layer.origin);
                out.mask_composite.push(layer.composite);
            }
        }
        // `background` shorthand resets every longhand it touches
        // (CSS Cascade 4 §3.4.3) and writes whichever components the
        // parser populated. The shorthand always touches `background-
        // color` even when no explicit colour token appears — the
        // initial value of `background-color` is `transparent`
        // (`None`).
        Property::Background(short) => {
            // Issue 441 — the shorthand resets every background longhand
            // it touches (CSS Cascade 4 §3.4.3) and re-declares the full
            // per-layer lists. The top layer rides the shorthand's scalar
            // fields; lower layers ride `short.layers`. The declared lists
            // are recorded as cascade scratch and folded into the top
            // scalars + `background.layers` by `assemble_background_layers`
            // at finalize. A single-layer shorthand leaves length-1 lists
            // → byte-identical top layer.
            //
            // Issue 439 — the `background` shorthand resets the
            // `background-image` longhand it touches; the top layer's
            // gradient (Issue 441) flows through `short.gradient`.
            let mut images: Vec<(Option<String>, Option<crate::computed::style::Gradient>)> =
                Vec::with_capacity(1 + short.layers.len());
            let mut sizes: Vec<BackgroundSize> = Vec::with_capacity(1 + short.layers.len());
            let mut positions: Vec<BackgroundPosition> = Vec::with_capacity(1 + short.layers.len());
            let mut repeats: Vec<BackgroundRepeat> = Vec::with_capacity(1 + short.layers.len());
            let mut clips: Vec<crate::css::property::BackgroundClipValue> =
                Vec::with_capacity(1 + short.layers.len());
            let mut origins: Vec<crate::css::property::BackgroundBoxValue> =
                Vec::with_capacity(1 + short.layers.len());
            // The shorthand's gradients get their lengths resolved but,
            // unlike `background-image`, keep author-omitted stop
            // positions for the paint pass to place.
            let gradient = |g: &Option<crate::computed::style::Gradient>| {
                g.as_ref()
                    .map(|g| resolve_gradient_lengths(g.clone(), out.font_size, root_font_size))
            };
            images.push((short.image.clone(), gradient(&short.gradient)));
            sizes.push(resolve_background_size(
                &short.size,
                out.font_size,
                root_font_size,
            ));
            positions.push(resolve_background_position(
                &short.position,
                out.font_size,
                root_font_size,
            ));
            repeats.push(resolve_background_repeat(&short.repeat));
            clips.push(short.clip);
            origins.push(short.origin);
            for layer in &short.layers {
                images.push((layer.image.clone(), gradient(&layer.gradient)));
                sizes.push(resolve_background_size(
                    &layer.size,
                    out.font_size,
                    root_font_size,
                ));
                positions.push(resolve_background_position(
                    &layer.position,
                    out.font_size,
                    root_font_size,
                ));
                repeats.push(resolve_background_repeat(&layer.repeat));
                clips.push(layer.clip);
                origins.push(layer.origin);
            }
            out.background.decl_images = images;
            out.background.decl_sizes = sizes;
            out.background.decl_positions = positions;
            out.background.decl_repeats = repeats;
            // Byte-stability: pre-Issue-441 the `background` shorthand did
            // *not* reset `background-clip` / `background-origin` (a known
            // deviation from CSS Cascade 4 §3.4.3). Preserve that exactly
            // for the single-layer, no-`<box>`-keyword case — the only
            // shape any existing golden exercises — and only write the
            // shorthand-declared box lists when the shorthand actually
            // carries a `<box>` keyword or stacks multiple layers. This
            // keeps every 161-G / 439 / 440 single-layer fixture
            // byte-identical while still honouring per-layer box keywords
            // for multi-layer stacks.
            let box_declared = short.clip != crate::css::property::BackgroundClipValue::default()
                || short.origin != crate::css::property::BackgroundBoxValue::default()
                || !short.layers.is_empty();
            if box_declared {
                out.background_clip = clips;
                out.background_origin = origins;
            }
            // Issue 125 (Phase 6 follow-up to Issue 97) —
            // `BackgroundShorthand.color` is now typed `Option<Color>`,
            // so the shorthand surface matches the longhand form
            // (`background-color: <color>`) end-to-end. Authors
            // writing `background: cmyk(...)` / `device-cmyk(...)` /
            // `color(--name …)` survive into the cascade-apply seam
            // without an sRGB collapse. We mirror the longhand arm
            // above so the same `currentColor` / `color-mix(...)` /
            // `Color::Named` / `Color::Spot` resolution fires
            // (Issues 76 / 99): the value is sentinel-resolved against
            // the cascaded `out.color`, then registry-resolved for any
            // `Color::Named` against the document's `@color-profile`
            // table; finally, the spot-paint slot is populated when the
            // declared variant is a `Color::Spot` with a known ink.
            // sRGB authors (`background: #fff`, `background: rgb(...)`)
            // still land as `Color::Rgb(...)` — byte-for-byte identical
            // to the pre-Issue-125 shape — so existing fixtures stay
            // byte-identical through the WASM-parity / visual-
            // regression gates.
            if let Some(declared) = short.color.as_ref() {
                let resolved_sentinels = resolve_color_sentinels(declared, &out.color, registry);
                let resolved: Color = match registry {
                    Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                    None => resolved_sentinels,
                };
                out.background_color = Some(resolved);
                out.background_spot = match (declared, spot_registry) {
                    (Color::Spot { .. }, Some(reg)) => {
                        otisk_color::spot::build_spot_paint(declared, reg)
                    }
                    _ => None,
                };
            } else {
                out.background_color = None;
                out.background_spot = None;
            }
        }

        // Issue 44 — `hyphens` (CSS Text 3 §6.4). Plain keyword copy
        // onto the computed style; Issue 45 consumes the value in the
        // K-P pipeline. The cascade still records the value so a
        // late-cascaded `hyphens: auto` overrides an earlier `manual`
        // declaration as expected.
        Property::Hyphens(value) => {
            out.hyphens = *value;
        }

        // Issue 45 — `text-justify` (CSS Text 3 §7.3). Plain keyword
        // copy; the inline-layout pipeline reads the value at K-P
        // dispatch time.
        Property::TextJustify(value) => {
            out.text_justify = *value;
        }

        // Issue 210 — `word-break` / `overflow-wrap` (CSS Text 4 §5).
        // Plain keyword copy onto the computed style. The cascade
        // already seeded both fields from the parent in the inherited-
        // seed block above, so an absent declaration on a descendant
        // is the spec's "inherit" behaviour — these arms only fire
        // when an author writes the property explicitly.
        Property::WordBreak(value) => {
            out.word_break = *value;
        }
        Property::OverflowWrap(value) => {
            out.overflow_wrap = *value;
        }

        // Issue 165 — `text-align` (CSS Text 3 §7.1). Plain keyword
        // copy; the inline-layout pipeline reads the value at line-
        // placement time to gate glue stretch and apply line-start
        // offsets for centre / end alignment.
        Property::TextAlign(value) => {
            out.text_align = *value;
        }

        // Issue 215 — `text-align-last` (CSS Text 4 §7.2). Plain
        // keyword copy, except `match-parent` resolves at computed
        // value time to the parent's computed `text-align` per spec
        // ("match-parent computes to the computed value of
        // text-align of the parent element"). Folding here means the
        // inline-layout pipeline never needs to walk the box tree to
        // resolve `MatchParent`.
        Property::TextAlignLast(value) => {
            out.text_align_last = match value {
                TextAlignLastValue::MatchParent => match parent.text_align {
                    TextAlignValue::Start => TextAlignLastValue::Start,
                    TextAlignValue::End => TextAlignLastValue::End,
                    TextAlignValue::Left => TextAlignLastValue::Left,
                    TextAlignValue::Right => TextAlignLastValue::Right,
                    TextAlignValue::Center => TextAlignLastValue::Center,
                    TextAlignValue::Justify => TextAlignLastValue::Justify,
                },
                other => *other,
            };
        }

        // Issue 308 — `hanging-punctuation` (CSS Text 4 §9.2). Plain
        // copy of the parsed flag struct; no computed-value massaging.
        Property::HangingPunctuation(value) => {
            out.hanging_punctuation = *value;
        }

        // Issue 167 / 403 — `line-height` (CSS 2.1 §10.8.1). The
        // computed value is per-variant: `normal` and a bare
        // `<number>` stay symbolic (the number inherits as a factor
        // re-multiplied by each descendant's own `font-size`), but a
        // `<percentage>` or `<length>` (including `em`/`rem`) computes
        // to an **absolute length at the declaring element** — that
        // resolved length is what descendants inherit. `out.font_size`
        // is already the element's own resolved font-size (the
        // first pass in `compute` runs before any
        // `apply_one` call), so %/em resolve against the right base.
        // Pre-403 the typed value was copied verbatim and layout
        // re-resolved %/em against each run's own font-size, giving
        // wrong leading on nested font-size changes.
        Property::LineHeight(value) => {
            out.line_height = absolutize_line_height(*value, out.font_size, root_font_size);
        }

        // Issue 47 — `content` (CSS Generated Content 3 §2). The
        // declared value carries either `normal` / `none` / a vec of
        // items; on a regular element the field is inert (no rendered
        // effect), on a pseudo-element computed style the box-tree
        // builder consults the value at synthetic-box emission time.
        Property::Content(value) => {
            out.content = resolve_content_lengths(value, out.font_size, root_font_size);
        }

        // Issue 48 — `counter-reset` / `counter-increment` (CSS Lists
        // 3 §3.2). The declared list is non-inherited; the computed
        // value is the declared list verbatim. The counter resolver
        // walks `StyleMap` in document order and reads these fields.
        Property::CounterReset(entries) => {
            out.counter_reset = entries.clone();
        }
        Property::CounterIncrement(entries) => {
            out.counter_increment = entries.clone();
        }
        // Issue 232 — `counter-set` (CSS Counters 3 §3). The declared
        // list is the computed value verbatim; non-inherited; consumed
        // by the counter resolver after `counter-reset` and before
        // `counter-increment`.
        Property::CounterSet(entries) => {
            out.counter_set = entries.clone();
        }

        // Issue 52 — `string-set` (CSS GCPM 3 §6.1). Non-inherited, no
        // unit conversion; the declared list is the computed value
        // verbatim. The post-build pass in
        // [`crate::computed::running`] consults this field.
        Property::StringSet(entries) => {
            out.string_set = entries.clone();
        }
        // Issue 52 — `position` keyword. Non-inherited; the declared
        // value is the computed value verbatim. The box-tree builder
        // consults this field to skip body-flow emission for
        // `position: running(<name>)` elements.
        Property::Position(value) => {
            out.position = value.clone();
        }
        // Issue 56 — `float` keyword. Non-inherited; the declared
        // value is the computed value verbatim. The box-tree builder
        // consults this field: `float: footnote` removes the element
        // from inline flow and routes it to the footnote sidecar.
        Property::Float(value) => {
            out.float = *value;
        }
        // Issue 57 — `clear` keyword. Non-inherited; the declared value
        // is the computed value verbatim. The page assembler reads this
        // field on block boxes to enforce CSS 2.1 §9.5.2 clearance.
        Property::Clear(value) => {
            out.clear = *value;
        }
        // Issue 110 (closes 93.A) — `shape-outside`. Non-inherited per
        // CSS Shapes 1 §3; the declared value is the computed value
        // verbatim. The page assembler reads this on `float: left |
        // right` elements when narrowing inline lines that intersect
        // the float's vertical extent.
        Property::ShapeOutside(value) => {
            out.shape_outside = value.clone();
        }
        // Issue 109 — `flow-into` keyword. Non-inherited; the declared
        // value is the computed value verbatim. The box-tree builder
        // consults this field on every element: a value of
        // `FlowIntoValue::Endnotes` removes the element from normal
        // flow and routes it into the document-end endnotes section.
        Property::FlowInto(value) => {
            out.flow_into = *value;
        }

        // Issue 240 — CSS GCPM 4 §6 (PDF outline) + §8 (running header
        // /footer source). Every declaration lowers 1:1 from the parser
        // typed payload to the matching `ComputedStyle` field. Each
        // property is non-inherited per spec; the inherit / initial /
        // unset paths fall through to the keyword-only group below.
        // v1 lands parser + cascade only — outline-tree emission and
        // running-content margin-box wiring are deferred.
        Property::BookmarkLabel(items) => {
            out.bookmark_label = items.clone();
        }
        Property::BookmarkLevel(v) => out.bookmark_level = *v,
        Property::BookmarkState(v) => out.bookmark_state = *v,
        Property::Running(v) => out.running = v.clone(),

        // Issue 58 — `font-feature-settings` (CSS Fonts 4 §6.4).
        // Inherited; the declared list (already sorted + deduped by the
        // parser) is the computed value verbatim. Empty `entries`
        // represents the `normal` initial value, which collapses the
        // cascade back to "no feature overrides".
        Property::FontFeatureSettings(entries) => {
            out.font_feature_settings = entries.clone();
        }

        // Issue 83 — `font-variant-alternates` (CSS Fonts 4 §6.2).
        // Inherited; the declared list (already sorted + deduped by the
        // parser) is the computed value verbatim. Empty `entries`
        // represents the `normal` initial value, which collapses the
        // cascade back to "no alternate overrides".
        Property::FontVariantAlternates(entries) => {
            out.font_variant_alternates = entries.clone();
        }

        // Issue 221 — the four font-variant longhands (CSS Fonts 4 §4).
        // Inherited; the declared typed payload is the computed value
        // verbatim. The inline shaper consumes each field at shape
        // time, expanding the keyword set into OpenType feature toggles.
        Property::FontVariantCaps(value) => {
            out.font_variant_caps = *value;
        }
        Property::FontVariantLigatures(value) => {
            out.font_variant_ligatures = *value;
        }
        Property::FontVariantNumeric(value) => {
            out.font_variant_numeric = *value;
        }
        Property::FontVariantPosition(value) => {
            out.font_variant_position = *value;
        }
        // Issue 221 — `font-variant` shorthand (CSS Fonts 4 §4.1).
        // Applies all four longhands at once; each carried field is the
        // resolved typed payload of the matching longhand. The parser
        // collapses the top-level `normal` keyword to every-default
        // and `none` to `ligatures: { none: true, .. }` + everything
        // else at default, so the cascade pass is a straight copy.
        Property::FontVariant(shorthand) => {
            out.font_variant_caps = shorthand.caps;
            out.font_variant_ligatures = shorthand.ligatures;
            out.font_variant_numeric = shorthand.numeric;
            out.font_variant_position = shorthand.position;
        }

        // Issue 75 — `-gs-print-color-black-policy` (otisk extension).
        // Plain keyword copy onto the computed style; the PDF emit pass
        // reads the root element's resolved value when emitting against
        // a CMYK output intent. Non-inherited per otisk convention.
        Property::PrintColorBlackPolicy(value) => {
            out.print_color_black_policy = *value;
        }

        // Issue 77 — overprint state (otisk extension). All three
        // properties are *inherited* (the parent's value was already
        // seeded into `out` at the top of compute); an explicit
        // declaration overwrites that seed with the cascaded value.
        Property::OverprintFill(value) => {
            out.overprint_fill = *value;
        }
        Property::OverprintStroke(value) => {
            out.overprint_stroke = *value;
        }
        Property::OverprintMode(value) => {
            out.overprint_mode = *value;
        }
        Property::InlineDecorationLayer(value) => {
            out.inline_decoration_layer = *value;
        }
        Property::TextBoxTrim(value) => {
            out.text_box_trim = *value;
        }
        Property::TextBoxEdge(value) => {
            out.text_box_edge = *value;
        }
        Property::TextBox(trim, edge) => {
            out.text_box_trim = *trim;
            out.text_box_edge = *edge;
        }

        // Issue 80 — `mix-blend-mode` keyword. Non-inherited per CSS
        // Compositing 1 §2.1, so we don't seed from `parent` at the top
        // of compute — only an explicit declaration overrides the
        // initial value (`Normal`).
        Property::MixBlendMode(value) => {
            out.mix_blend_mode = *value;
        }

        // Issue 92 — `vertical-align` keyword | length | percentage.
        // Non-inherited per CSS 2.1 §10.8.1. The declared value flows
        // through verbatim; the inline-layout pass resolves the
        // baseline shift in points per glyph at placement time (so the
        // `em` / `rem` units carried in `Length(...)` are resolved
        // against the run's own `font-size`, not the cascade's).
        Property::VerticalAlign(value) => {
            out.vertical_align = *value;
        }

        // Issue 111 — `writing-mode` keyword. *Inherited* per CSS
        // Writing Modes 3 §3.1 ("Computed value: as specified"); the
        // seed in `ComputedStyle` already copies the parent's resolved
        // value (see [`compute`]), so this arm only
        // fires when the cascade carries an explicit declaration.
        Property::WritingMode(value) => {
            out.writing_mode = *value;
        }

        // Issue 112 — `direction` keyword. *Inherited* per CSS Writing
        // Modes 3 §2.1 (same shape as `writing-mode`); the seed in
        // `compute` already copies the parent's
        // resolved value, so this arm only fires when the cascade
        // carries an explicit declaration.
        Property::Direction(value) => {
            out.direction = *value;
        }

        Property::BreakBefore(value) => {
            out.break_before = *value;
        }
        Property::BreakAfter(value) => {
            out.break_after = *value;
        }
        Property::BreakInside(value) => {
            out.break_inside = *value;
        }

        // Issue 37 — multi-column properties.
        Property::ColumnCount(value) => {
            out.column_count = *value;
        }
        Property::ColumnWidth(_) => {
            // Phase 2 stores `column-count` as the authoritative
            // input to the multi-column layout; `column-width` is
            // parsed and recorded in the cascade for forward
            // compatibility, but the assembler does not consult it
            // yet (CSS Multi-column §3.3 says `column-count` wins
            // when both are set anyway).
        }

        Property::Display(value) => {
            // Issue 15 backfilled `display` as a typed `Property` variant
            // (was `Property::Unknown { name: "display", ... }` previously
            // — see DEVIATIONS.md). Phase 1 only honours the four values
            // the box-tree builder actually dispatches on; anything else
            // falls back to `Display::Block` so a future `display: flex`
            // author rule degrades to "block-like" rather than vanishing
            // into the inline default. Issue 26 will diagnose.
            out.display = match value {
                DisplayValue::Block => Display::Block,
                DisplayValue::Inline => Display::Inline,
                DisplayValue::InlineBlock => Display::InlineBlock,
                DisplayValue::None_ => Display::None,
                DisplayValue::Flex => Display::Flex,
                DisplayValue::InlineFlex => Display::InlineFlex,
                // Issue 438 — CSS Grid 2. The box-tree builder routes
                // `grid` / `inline-grid` through the grid constructor;
                // taffy's native CSS Grid algorithm runs in the bridge.
                DisplayValue::Grid => Display::Grid,
                DisplayValue::InlineGrid => Display::InlineGrid,
                // Issue 38 — CSS 2.1 §17.2.1 table values. The box-tree
                // builder routes any of these into a `Box::Table` node;
                // Issue 39 owns the layout consumption.
                DisplayValue::Table => Display::Table,
                DisplayValue::InlineTable => Display::InlineTable,
                DisplayValue::TableRowGroup => Display::TableRowGroup,
                DisplayValue::TableHeaderGroup => Display::TableHeaderGroup,
                DisplayValue::TableFooterGroup => Display::TableFooterGroup,
                DisplayValue::TableRow => Display::TableRow,
                DisplayValue::TableCell => Display::TableCell,
                DisplayValue::TableColumnGroup => Display::TableColumnGroup,
                DisplayValue::TableColumn => Display::TableColumn,
                DisplayValue::TableCaption => Display::TableCaption,
                DisplayValue::Other(_) => Display::Block,
            };
        }

        Property::WhiteSpace(v) => {
            // Issue 175 — CSS Text 3 §3 `white-space` keyword. 1:1
            // mapping from the parser's narrow `WhiteSpaceValueRaw`
            // onto the resolved `WhiteSpaceValue` carried on
            // `ComputedStyle`. The inline shaping pass dispatches on
            // the resolved enum to gate whitespace collapse, newline
            // forced breaks, and soft-wrap suppression.
            out.white_space = match v {
                crate::css::property::WhiteSpaceValueRaw::Normal => {
                    crate::computed::style::WhiteSpaceValue::Normal
                }
                crate::css::property::WhiteSpaceValueRaw::Pre => {
                    crate::computed::style::WhiteSpaceValue::Pre
                }
                crate::css::property::WhiteSpaceValueRaw::PreWrap => {
                    crate::computed::style::WhiteSpaceValue::PreWrap
                }
                crate::css::property::WhiteSpaceValueRaw::PreLine => {
                    crate::computed::style::WhiteSpaceValue::PreLine
                }
                crate::css::property::WhiteSpaceValueRaw::Nowrap => {
                    crate::computed::style::WhiteSpaceValue::Nowrap
                }
            };
        }

        Property::Top(v) => {
            // Issue 183 — `top` accepts `<length>` / `<percentage>` /
            // `auto`. Reuse the existing size resolver so `em` units
            // resolve against the element's own `font-size`.
            out.inset_top = resolve_size(v, out.font_size, root_font_size);
        }
        Property::Right(v) => {
            out.inset_right = resolve_size(v, out.font_size, root_font_size);
        }
        Property::Bottom(v) => {
            out.inset_bottom = resolve_size(v, out.font_size, root_font_size);
        }
        Property::Left(v) => {
            out.inset_left = resolve_size(v, out.font_size, root_font_size);
        }

        // Issue 184 — `min-*` / `max-*` sizing constraints.
        Property::MinWidth(v) => {
            out.min_width = resolve_size(v, out.font_size, root_font_size);
        }
        Property::MinHeight(v) => {
            out.min_height = resolve_size(v, out.font_size, root_font_size);
        }
        Property::MaxWidth(v) => {
            out.max_width = resolve_size(v, out.font_size, root_font_size);
        }
        Property::MaxHeight(v) => {
            out.max_height = resolve_size(v, out.font_size, root_font_size);
        }

        Property::TextIndent(v) => {
            // Issue 185 — `text-indent` (CSS 2.1 §16.1). Length /
            // percentage; the latter is resolved against the
            // containing block's width at layout time, so we keep
            // `SizeValue::Percent` symbolic here.
            out.text_indent = resolve_size(v, out.font_size, root_font_size);
        }

        Property::BoxSizing(v) => {
            // Issue 189 — `box-sizing` is a 1:1 lower from the parser's
            // keyword enum onto the resolved value carried on
            // `ComputedStyle`.
            out.box_sizing = *v;
        }

        Property::BoxDecorationBreak(v) => {
            // Issue 230 — 1:1 lower onto `ComputedStyle`. Emit honours
            // `Slice` (the pre-Issue-230 default); `Clone_` cascades
            // cleanly but the renderer treats it identically until a
            // follow-up wires per-fragment border + background repeat.
            out.box_decoration_break = *v;
        }

        Property::TextWrap(v) => {
            // Issue 243 — 1:1 keyword lower. `Wrap` / `NoWrap` are
            // the spec-functional axis; `Balance` / `Pretty` /
            // `Stable` cascade verbatim for a future best-fit cost
            // variant pass.
            out.text_wrap = *v;
        }

        Property::TextOrientation(v) => {
            // Issue 243 — 1:1 keyword lower. The inline shaper does
            // not yet rotate glyphs based on this property; the
            // value is recorded for a future vertical-typography
            // pass.
            out.text_orientation = *v;
        }

        Property::Quotes(v) => {
            // Issue 243 — clone the author-declared pair stack
            // verbatim. The `content: open-quote` substitution pass
            // that consults this value is a deferred follow-up.
            out.quotes = v.clone();
        }

        Property::PrintColorAdjust(v) => {
            // Issue 244 — 1:1 keyword lower. Emit treats `Economy`
            // identically to `Exact` in v1 (the engine has no
            // built-in background-suppression heuristic).
            out.print_color_adjust = *v;
        }

        Property::FontVariationSettings(list) => {
            // Issue 244 — clone the author-declared axis list
            // verbatim. The shaper integration that consumes the
            // resolved overrides is a deferred follow-up; the
            // cascade records the full list so a future shaper
            // change lights up without a stylesheet-side change.
            out.font_variation_settings = list.clone();
        }

        Property::Page(v) => {
            // Issue 244 — clone the author-declared identifier
            // verbatim. The paginator does not yet route fragments
            // to named `@page` contexts; the cascade carries the
            // value for a future @page-lookup pass.
            out.page = v.clone();
        }

        Property::ShapeMargin(v) => {
            // Issue 245 — clone the author-declared
            // `<length-percentage>` verbatim. The float-wrap geometry
            // pass that consumes the inflation is a deferred follow-
            // up; the cascade records the value for a future shape
            // boundary inflation pass.
            out.shape_margin = v.clone();
        }

        Property::ShapeImageThreshold(v) => {
            // Issue 245 — 1:1 lower onto `ComputedStyle`. Out-of-range
            // numbers are clamped at parse time so the cascade value
            // is always in `[0.0, 1.0]`.
            out.shape_image_threshold = *v;
        }

        Property::FontLanguageOverride(v) => {
            // Issue 245 — clone the author-declared override
            // verbatim. The rustybuzz / Skia shaper integration that
            // consumes the resolved OpenType language tag is a
            // deferred follow-up.
            out.font_language_override = v.clone();
        }

        Property::FontOpticalSizing(v) => {
            // Issue 245 — 1:1 keyword lower. The shaper integration
            // that threads `font-size` into the `opsz` axis is
            // deferred.
            out.font_optical_sizing = *v;
        }

        Property::FontPalette(v) => {
            // Issue 245 — clone the author-declared palette identifier
            // verbatim. The COLR/CPAL palette switch at emit time is
            // a deferred follow-up.
            out.font_palette = v.clone();
        }

        Property::FontVariantEmoji(v) => {
            // Issue 245 — 1:1 keyword lower. The shaper integration
            // that consumes the resolved keyword is deferred.
            out.font_variant_emoji = *v;
        }

        Property::TextSpacing(v) => {
            // Issue 245 — clone the resolved shorthand value. v1
            // carries the trim component only; the per-axis spacing
            // pass is deferred.
            out.text_spacing = v.clone();
        }

        Property::TextSpacingTrim(v) => {
            // Issue 245 — 1:1 keyword lower. The CJK punctuation
            // trimming pass is deferred.
            out.text_spacing_trim = *v;
        }

        Property::LineBreak(v) => {
            // Issue 245 — 1:1 keyword lower. The K-P line-breaker
            // does not yet branch on the resolved value.
            out.line_break = *v;
        }

        Property::TextCombineUpright(v) => {
            // Issue 245 — 1:1 lower (Copy-friendly: `Digits` carries
            // a `u8`). The vertical-shaper glyph-cluster combining
            // pass is deferred.
            out.text_combine_upright = *v;
        }

        // Issue 246 — final P2/P3 sweep. Each property lowers 1:1
        // from the declared payload onto the matching `ComputedStyle`
        // field. Inherited properties seeded from the parent above
        // are overridden here when an explicit declaration cascades.
        Property::BackgroundAttachment(list) => {
            out.background_attachment = list.clone();
        }
        Property::TextAlignAll(v) => out.text_align_all = *v,
        Property::WhiteSpaceCollapse(v) => out.white_space_collapse = *v,
        Property::BaselineShift(v) => out.baseline_shift = *v,
        Property::DominantBaseline(v) => out.dominant_baseline = *v,
        Property::InitialLetter(v) => out.initial_letter = *v,
        Property::InitialLetterAlign(v) => out.initial_letter_align = *v,
        Property::InitialLetterWrap(v) => out.initial_letter_wrap = *v,
        // Issue 313 — absolutize the step to `pt` here, exactly as the
        // Issue 403 `line-height` treatment does. The property is
        // INHERITED, so an `em`/`rem` step must resolve against the
        // *declaring* element's font context: leaving it symbolic would
        // give a `<small>` inside a grid-bearing paragraph a smaller
        // step than its parent and shear the grid apart. A percentage is
        // not valid for this property (the parser never produces one);
        // it collapses to `0`, i.e. "no grid", which is also the initial
        // value and therefore a strict no-op.
        Property::LineHeightStep(v) => {
            let pt = resolve_length_pt(v.0, out.font_size, root_font_size).unwrap_or(0.0);
            out.line_height_step = crate::css::property::LineHeightStepValue(LengthValue::new(
                pt.max(0.0),
                LengthUnit::Pt,
            ));
        }
        Property::FontSizeAdjust(v) => out.font_size_adjust = *v,
        Property::FontVariantEastAsian(v) => {
            out.font_variant_east_asian = v.clone();
        }
        Property::MarkerSide(v) => out.marker_side = *v,
        Property::FootnoteDisplay(v) => out.footnote_display = *v,
        Property::FootnotePolicy(v) => out.footnote_policy = *v,
        Property::Marks(v) => out.marks = *v,
        Property::Bleed(v) => out.bleed = *v,
        Property::TransformBox(v) => out.transform_box = *v,
        Property::TransformStyle(v) => out.transform_style = *v,
        Property::Perspective(v) => out.perspective = *v,
        Property::PerspectiveOrigin(v) => out.perspective_origin = *v,
        Property::BackfaceVisibility(v) => out.backface_visibility = *v,
        Property::OverflowClipMargin(v) => out.overflow_clip_margin = *v,
        // `all: revert | revert-layer` (CSS Cascade 5 §3.1) only records
        // the keyword: there is no user origin to roll back to. The other
        // CSS-wide keywords on `all` are `Property::CssWide`.
        Property::All(v) => out.all = *v,

        Property::Isolation(v) => {
            // Issue 231 — 1:1 lower onto `ComputedStyle`. Emit short-
            // circuits when the resolved value is `Auto`; `Isolate`
            // cascades cleanly but the renderer treats it identically
            // until a follow-up wires the Form XObject `/Group /S
            // /Transparency` envelope.
            out.isolation = *v;
        }

        Property::BackgroundBlendMode(list) => {
            // Issue 231 — clone the author-declared list verbatim. Per
            // CSS Cascade 4 §6.1 a stylesheet declaration always
            // replaces the longhand list, so a later declaration on
            // the same element overrides any prior one.
            out.background_blend_mode = list.clone();
        }

        Property::FontStyle(v) => {
            // Issue 194 — `font-style` is a 1:1 lower from the parser's
            // keyword enum onto the resolved value carried on
            // `ComputedStyle`. The text cache reads this alongside
            // `font-family` and `font-weight` to pick the matching
            // face from the registry.
            out.font_style = *v;
        }

        // Issue 226 — `font-stretch` percentage carried verbatim.
        // Inherited; the second-pass seed already copied the parent's
        // resolved value, so this arm only fires when the cascade
        // carries an explicit declaration.
        Property::FontStretch(v) => {
            out.font_stretch = *v;
        }

        // Issue 226 — `font-kerning` keyword carried verbatim. The
        // inline shaper consults the field to decide whether to push
        // a `kern=0` entry into the rustybuzz feature array.
        Property::FontKerning(v) => {
            out.font_kerning = *v;
        }

        // Issue 226 — `font-synthesis` shorthand applies all three
        // longhands at once. Each carried boolean is the resolved axis
        // value; the parser collapses `none` to "all off" and the
        // keyword set to "named axes on, rest off".
        Property::FontSynthesis(v) => {
            out.font_synthesis_weight = v.weight;
            out.font_synthesis_style = v.style;
            out.font_synthesis_small_caps = v.small_caps;
        }

        // Issue 226 — three `font-synthesis-*` longhands. Each
        // independent axis carries the resolved boolean.
        Property::FontSynthesisWeight(v) => {
            out.font_synthesis_weight = *v;
        }
        Property::FontSynthesisStyle(v) => {
            out.font_synthesis_style = *v;
        }
        Property::FontSynthesisSmallCaps(v) => {
            out.font_synthesis_small_caps = *v;
        }

        Property::Transform(v) => {
            // Issue 192 — `transform` list, translate lengths resolved to
            // `pt`. The page assembler reads `out.transform` and wraps
            // the box's fragments in a `q ... cm ... Q` envelope when the
            // list is non-empty.
            out.transform = TransformList(
                v.0.iter()
                    .map(|f| match *f {
                        TransformFunction::Translate(x, y) => TransformFunction::Translate(
                            resolve_length_percentage(x, out.font_size, root_font_size),
                            resolve_length_percentage(y, out.font_size, root_font_size),
                        ),
                        other => other,
                    })
                    .collect(),
            );
        }

        Property::TransformOrigin(v) => {
            // Issue 220: `transform-origin`, lengths resolved to `pt`;
            // the page assembler resolves a percentage against the box's
            // border-box rect at emit time.
            out.transform_origin = TransformOrigin {
                x: resolve_length_percentage(v.x, out.font_size, root_font_size),
                y: resolve_length_percentage(v.y, out.font_size, root_font_size),
            };
        }
        Property::Translate(v) => {
            // Issue 220 — individual `translate`, lengths resolved to
            // `pt`; folded into `out.transform` at the tail of
            // `compute_style` when the shorthand is identity.
            out.translate = match *v {
                TranslateValue::Values { x, y } => TranslateValue::Values {
                    x: resolve_length_percentage(x, out.font_size, root_font_size),
                    y: resolve_length_percentage(y, out.font_size, root_font_size),
                },
                TranslateValue::None_ => TranslateValue::None_,
            };
        }
        Property::Rotate(v) => {
            // Issue 220 — individual `rotate`; see `Translate` arm.
            out.rotate = *v;
        }
        Property::Scale(v) => {
            // Issue 220 — individual `scale`; see `Translate` arm.
            out.scale = *v;
        }

        Property::ColumnSpan(v) => {
            // Issue 191 — `column-span` is a 1:1 lower from the
            // parser's keyword enum onto the resolved value.
            out.column_span = *v;
        }

        Property::ColumnFill(v) => {
            // Issue 383 — `column-fill` is a 1:1 lower from the
            // parser's keyword enum onto the resolved value.
            out.column_fill = *v;
        }

        Property::Overflow(v) => {
            // Issue 196 — `overflow` is a 1:1 lower.
            out.overflow = *v;
        }

        Property::ClipPath(v) => {
            // Issue 229 — `clip-path` is a 1:1 lower. The parser
            // already resolved length units into points; reference-
            // box resolution happens at emit time when the box's
            // geometry is known.
            out.clip_path = v.clone();
        }

        Property::Visibility(v) => {
            // Issue 205 — `visibility` is a 1:1 lower from the parser
            // keyword to the resolved value. The first-pass inherit
            // seed has already copied parent.visibility onto `out`; an
            // explicit declaration here overrides it (this is exactly
            // what lets a descendant of a `Hidden` ancestor opt back
            // in to `Visible`).
            out.visibility = *v;
        }

        // Issue 237: `contain-intrinsic-size` splits into the two
        // physical-axis fields, with the logical aliases routing via the
        // horizontal-tb LTR mapping (matching the Issue 217 sizing
        // logical aliases).
        Property::ContainIntrinsicSize(v) => {
            out.contain_intrinsic_width = v.width;
            out.contain_intrinsic_height = v.height;
        }
        Property::ContainIntrinsicWidth(v) => out.contain_intrinsic_width = *v,
        Property::ContainIntrinsicHeight(v) => out.contain_intrinsic_height = *v,
        // horizontal-tb LTR maps inline-axis → physical width and
        // block-axis → physical height (mirror of the Issue 217
        // logical-sizing aliases). A dynamic per-element resolver
        // against the resolved writing-mode / direction is a future
        // follow-up.
        Property::ContainIntrinsicInlineSize(v) => out.contain_intrinsic_width = *v,
        Property::ContainIntrinsicBlockSize(v) => out.contain_intrinsic_height = *v,

        Property::AspectRatio(v) => {
            // Issue 209 — `aspect-ratio` is a 1:1 lower from the
            // parser's resolved value onto the computed style.
            out.aspect_ratio = *v;
        }

        Property::ZIndex(v) => {
            // Issue 211 — `z-index` is a 1:1 lower of the resolved
            // keyword/integer onto the computed style. The page
            // assembler does not yet consult this field; the cascade
            // still records it so a future Issue can light up
            // stacking-context paint ordering without a re-cascade.
            out.z_index = *v;
        }

        Property::Orphans(v) => {
            // Issue 213 — `orphans` is a 1:1 lower of the parser's
            // clamped `u8` onto the computed style. The page-flow
            // loop does not yet consult this field; the cascade
            // still records it so a future Issue can light up the
            // emit-side break-pulling without a re-cascade.
            out.orphans = *v;
        }
        Property::Widows(v) => {
            // Issue 213 — mirror of [`Property::Orphans`] for the
            // top-of-page constraint.
            out.widows = *v;
        }

        Property::LetterSpacing(v) => {
            // Issue 198 — `letter-spacing` resolved to pt at cascade
            // time using the element's own `font-size` for em-units.
            out.letter_spacing = resolve_pt(v, out.font_size, root_font_size).unwrap_or(0.0);
        }

        Property::Opacity(v) => {
            // Issue 199 — `opacity` is a 1:1 lower, already clamped at
            // parse time. The parser yields f32 in [0, 1].
            out.opacity = v.clamp(0.0, 1.0);
        }

        Property::TextTransform(v) => {
            // Issue 200 — `text-transform` is a 1:1 keyword lower.
            out.text_transform = *v;
        }

        Property::WordSpacing(v) => {
            // Issue 201 — resolved at cascade time using the element's
            // own `font-size` for em-units. Mirrors letter-spacing.
            out.word_spacing = resolve_pt(v, out.font_size, root_font_size).unwrap_or(0.0);
        }

        Property::TabSize(v) => {
            // Issue 214: a `<length>` resolves to `pt` here, so
            // descendants inherit the absolute width (CSS Text 4 §13:
            // the computed value is a number or an absolute length).
            // `Number(n)` stays a multiple of the space advance, which
            // only the inline shaper knows.
            out.tab_size = match *v {
                TabSizeValue::Length(l) => TabSizeValue::Length(resolve_length_percentage(
                    l,
                    out.font_size,
                    root_font_size,
                )),
                TabSizeValue::Number(n) => TabSizeValue::Number(n),
            };
        }

        Property::TextOverflow(v) => {
            // Issue 223 — CSS Overflow 3 §3.2. Carry the (start, end)
            // pair straight through; the emit-side substitution is
            // deferred but the computed value is observable today.
            out.text_overflow = v.clone();
        }

        Property::Font(shorthand) => {
            // A parsed shorthand always carries a size; the empty payload
            // is the CSS-wide fallback of a declaration outside the
            // cascade and sets nothing.
            if shorthand.font_size.is_none() {
                return;
            }
            // The shorthand resets every longhand it names to its initial
            // value (CSS Fonts 4 §2.8), then sets the ones the author
            // wrote. `font-size` is left alone: the first pass resolved
            // it from every declaration, so a later `font-size` longhand
            // keeps winning over this shorthand.
            apply_css_wide("font", CssWideKeyword::Initial, out, parent);
            if let Some(CssValue::Ident(raw)) = &shorthand.font_family {
                let parts: Vec<AtomString> = raw
                    .as_str()
                    .split(',')
                    .map(|s| AtomString::from(s.trim()))
                    .filter(|s| !s.as_str().is_empty())
                    .collect();
                if !parts.is_empty() {
                    out.font_family = std::sync::Arc::new(parts);
                }
            }
            // The shorthand carries the same typed `CssValue` the
            // `font-weight` longhand produces, so `bolder` / `lighter`
            // resolve against the inherited weight the same way.
            if let Some(v) = &shorthand.font_weight {
                if let Some(w) = resolve_font_weight(v, parent.font_weight) {
                    out.font_weight = w;
                }
            }
            // Applied like the `line-height` longhand: %/em/rem/calc
            // absolutize against this element's resolved font-size,
            // `normal` and `<number>` stay symbolic.
            if let Some(typed) = shorthand.line_height {
                out.line_height = absolutize_line_height(typed, out.font_size, root_font_size);
            }
            // The shorthand keeps only the lowered ident, so `oblique`
            // takes the default slope (no `oblique <angle>` here).
            if let Some(raw) = &shorthand.font_style {
                use crate::css::property::FontStyleValue;
                out.font_style = match raw.as_str() {
                    "italic" => FontStyleValue::Italic,
                    "oblique" => FontStyleValue::Oblique(None),
                    _ => FontStyleValue::Normal,
                };
            }
            if let Some(caps) = shorthand.font_variant_caps {
                out.font_variant_caps = caps;
            }
            if let Some(stretch) = shorthand.font_stretch {
                out.font_stretch = stretch;
            }
        }

        Property::TextDecoration(v) => {
            // Issue 182 — CSS Text Decoration 4 §2 `text-decoration-
            // line`. 1:1 lowering from the parser's
            // `TextDecorationLineRaw`. The inline shaper threads the
            // resolved value through `GlyphFragment::text_decoration`
            // so the PDF emitter knows whether each glyph run needs an
            // underline / line-through / overline stroke painted.
            out.text_decoration = lower_text_decoration_line_raw(*v);
        }

        // Issue 206 — CSS Text Decoration 4 §2.1 `text-decoration-line`
        // longhand. Writes the same `text_decoration` field as the
        // shorthand without touching the other sub-fields.
        Property::TextDecorationLine(v) => {
            out.text_decoration = lower_text_decoration_line_raw(*v);
        }
        // Issue 206 — §2.3 `text-decoration-color` longhand. `Color::
        // CurrentColor` collapses to the `None` sentinel so the PDF
        // emitter falls back to the run's fill colour (preserving the
        // pre-Issue-206 byte stream); any other colour is stored
        // verbatim, with named-colour profile resolution mirroring the
        // border-color arm.
        Property::TextDecorationColor(CssValue::Color(color)) => {
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            // `currentColor` resolved against `out.color` — when the
            // author wrote `currentColor`, fall back to the emit-time
            // default (None = run fill colour, identical bytes).
            let is_current_color = matches!(color, crate::css::value::Color::CurrentColor);
            if is_current_color {
                out.text_decoration_color = None;
            } else {
                let resolved = match registry {
                    Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                    None => resolved_sentinels,
                };
                out.text_decoration_color = Some(resolved);
            }
        }
        Property::TextDecorationColor(_) => {}
        // Issue 206 — §2.2 `text-decoration-style` longhand. 1:1 store.
        Property::TextDecorationStyle(v) => {
            out.text_decoration_style = *v;
        }
        // Issue 206 — §3 `text-decoration-thickness` longhand. `Auto`
        // and `from-font` both collapse to the `None` sentinel (UA
        // heuristic). A `<percentage>` resolves against the cascaded
        // `font-size`; lengths resolve via the shared `resolve_pt`
        // path.
        Property::TextDecorationThickness(v) => {
            out.text_decoration_thickness = match v {
                CssValue::Keyword(KeywordValue::Auto | KeywordValue::None) => None,
                CssValue::Length(l) if l.unit == crate::css::value::LengthUnit::Percent => {
                    Some(l.value / 100.0 * out.font_size)
                }
                _ => resolve_pt(v, out.font_size, root_font_size)
                    .map(Some)
                    .unwrap_or(None),
            };
        }

        // Issue 227 — CSS Text Decoration 4 §5.1 `text-underline-offset`.
        // `auto` (the spec initial) collapses to the `None` sentinel so
        // the emit pass falls back to the UA heuristic (`font-size ×
        // 0.1` below baseline); explicit lengths flow through
        // `resolve_pt`. A `<percentage>` resolves against `1em` (the
        // cascaded `font-size`) per the spec.
        Property::TextUnderlineOffset(v) => {
            out.text_underline_offset = match v {
                CssValue::Keyword(KeywordValue::Auto) => None,
                CssValue::Length(l) if l.unit == crate::css::value::LengthUnit::Percent => {
                    Some(l.value / 100.0 * out.font_size)
                }
                _ => resolve_pt(v, out.font_size, root_font_size)
                    .map(Some)
                    .unwrap_or(None),
            };
        }
        // Issue 227 — §5.2 `text-underline-position`. 1:1 keyword store.
        Property::TextUnderlinePosition(v) => {
            out.text_underline_position = *v;
        }
        // Issue 227 — §5.3 `text-decoration-skip-ink`. 1:1 keyword store.
        Property::TextDecorationSkipInk(v) => {
            out.text_decoration_skip_ink = *v;
        }

        // Issue 233 — CSS Text Decoration 4 §6 `text-emphasis*` family.
        // Parser + cascade only in v1; per-character mark placement +
        // font-metric integration are deferred.
        Property::TextEmphasisStyle(v) => {
            out.text_emphasis_style = v.clone();
        }
        Property::TextEmphasisColor(CssValue::Color(color)) => {
            // Mirrors the `text-decoration-color` arm above —
            // `currentColor` collapses to the `None` sentinel so the
            // emit pass falls back to the run's fill colour (matching
            // the spec initial value and the pre-Issue-233 byte
            // stream); any other colour stores the resolved value.
            let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
            let is_current_color = matches!(color, crate::css::value::Color::CurrentColor);
            if is_current_color {
                out.text_emphasis_color = None;
            } else {
                let resolved = match registry {
                    Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                    None => resolved_sentinels,
                };
                out.text_emphasis_color = Some(resolved);
            }
        }
        Property::TextEmphasisColor(_) => {}
        Property::TextEmphasisPosition(v) => {
            out.text_emphasis_position = *v;
        }
        Property::TextEmphasis(shorthand) => {
            // CSS Cascade 4 §3.4.3 — a shorthand resets each missing
            // longhand to its own initial value. The shorthand never
            // sets `text-emphasis-position` (§6).
            match &shorthand.style {
                Some(style) => out.text_emphasis_style = style.clone(),
                None => {
                    out.text_emphasis_style = crate::css::property::TextEmphasisStyleValue::None_
                }
            }
            match &shorthand.color {
                Some(CssValue::Color(color)) => {
                    let resolved_sentinels = resolve_color_sentinels(color, &out.color, registry);
                    let is_current_color = matches!(color, crate::css::value::Color::CurrentColor);
                    if is_current_color {
                        out.text_emphasis_color = None;
                    } else {
                        let resolved = match registry {
                            Some(reg) => {
                                resolved_sentinels.resolve_named_against(reg.profiles_view())
                            }
                            None => resolved_sentinels,
                        };
                        out.text_emphasis_color = Some(resolved);
                    }
                }
                _ => out.text_emphasis_color = None,
            }
        }

        // -------------------------------------------------------------
        // Issue 36 — flex container properties.
        // -------------------------------------------------------------
        Property::FlexDirection(v) => {
            out.flex.direction = *v;
        }
        Property::FlexWrap(v) => {
            out.flex.wrap = *v;
        }
        Property::JustifyContent(v) => {
            out.flex.justify_content = *v;
        }
        Property::AlignItems(v) => {
            // Per CSS Box Alignment 3 §5.5, `auto` is not legal on
            // `align-items`. The parser rejects it; defensive arm here
            // collapses to the initial value to keep the resolver
            // exhaustive without leaking the invariant violation.
            out.flex.align_items = if matches!(v, AlignItemsValue::Auto) {
                AlignItemsValue::Stretch
            } else {
                *v
            };
        }
        Property::AlignContent(v) => {
            out.flex.align_content = *v;
        }
        Property::Gap(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                let v = v.max(0.0);
                out.flex.row_gap = v;
                out.flex.column_gap = v;
                // Issue 37: `gap` writes the same value to the
                // multi-column `column-gap` because CSS Multi-column 1
                // §4.1 says `column-gap` shares the `gap` shorthand
                // surface. The multi-column assembler reads
                // `style.column_gap`; the flex pass reads
                // `style.flex.column_gap`. Keeping the two fields in
                // sync makes a `gap: 24px` author rule apply to both
                // surfaces without an explicit `column-gap` declaration.
                out.column_gap = v;
            }
        }
        Property::GapShorthand(pair) => {
            // GH #100: `gap: <row> <column>` writes each half exactly as
            // the matching longhand would, including the multi-column
            // `column_gap` mirror described on `Property::Gap`.
            let [row, column] = &**pair;
            if let Some(v) = resolve_pt(row, out.font_size, root_font_size) {
                out.flex.row_gap = v.max(0.0);
            }
            if let Some(v) = resolve_pt(column, out.font_size, root_font_size) {
                let v = v.max(0.0);
                out.flex.column_gap = v;
                out.column_gap = v;
            }
        }
        Property::RowGap(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                out.flex.row_gap = v.max(0.0);
            }
        }
        Property::ColumnGap(value) => {
            if let Some(v) = resolve_pt(value, out.font_size, root_font_size) {
                let v = v.max(0.0);
                out.flex.column_gap = v;
                out.column_gap = v;
            }
        }

        // -------------------------------------------------------------
        // Issue 36 — flex item properties.
        // -------------------------------------------------------------
        Property::Flex {
            grow,
            shrink,
            basis,
        } => {
            out.flex_item.grow = grow.max(0.0);
            out.flex_item.shrink = shrink.max(0.0);
            out.flex_item.basis = resolve_flex_basis(basis, out.font_size, root_font_size);
        }
        Property::FlexGrow(value) => {
            if let Some(n) = resolve_number(value) {
                out.flex_item.grow = n.max(0.0);
            }
        }
        Property::FlexShrink(value) => {
            if let Some(n) = resolve_number(value) {
                out.flex_item.shrink = n.max(0.0);
            }
        }
        Property::FlexBasis(value) => {
            out.flex_item.basis = resolve_flex_basis(value, out.font_size, root_font_size);
        }
        Property::AlignSelf(v) => {
            out.flex_item.align_self = *v;
        }
        Property::Order(n) => {
            out.flex_item.order = *n;
        }

        // -------------------------------------------------------------
        // Issue 242 — CSS Grid 2 family (parser + cascade only). The
        // declared values ride the cascade verbatim so a future taffy-
        // grid integration can light up without a stylesheet-side
        // change. Track-list properties carry [`GridTemplateValue`]
        // (typed enum, no [`CssValue`] payload).
        // -------------------------------------------------------------
        // The shorthands were expanded into their longhands at parse
        // time; each track list resolves like its longhand's.
        Property::Grid {
            rows,
            columns,
            areas,
            auto_rows,
            auto_columns,
            auto_flow,
        } => {
            out.grid.template_rows = resolve_grid_tracks(rows, out.font_size, root_font_size);
            out.grid.template_columns = resolve_grid_tracks(columns, out.font_size, root_font_size);
            out.grid.template_areas = areas.clone();
            out.grid.auto_rows = resolve_grid_tracks(auto_rows, out.font_size, root_font_size);
            out.grid.auto_columns =
                resolve_grid_tracks(auto_columns, out.font_size, root_font_size);
            out.grid.auto_flow = *auto_flow;
        }
        Property::GridTemplate {
            rows,
            columns,
            areas,
        } => {
            out.grid.template_rows = resolve_grid_tracks(rows, out.font_size, root_font_size);
            out.grid.template_columns = resolve_grid_tracks(columns, out.font_size, root_font_size);
            out.grid.template_areas = areas.clone();
        }
        Property::GridTemplateColumns(v) => {
            out.grid.template_columns = resolve_grid_tracks(v, out.font_size, root_font_size);
        }
        Property::GridTemplateRows(v) => {
            out.grid.template_rows = resolve_grid_tracks(v, out.font_size, root_font_size);
        }
        Property::GridTemplateAreas(v) => {
            out.grid.template_areas = v.clone();
        }
        Property::GridAutoRows(v) => {
            out.grid.auto_rows = resolve_grid_tracks(v, out.font_size, root_font_size);
        }
        Property::GridAutoColumns(v) => {
            out.grid.auto_columns = resolve_grid_tracks(v, out.font_size, root_font_size);
        }
        Property::GridAutoFlow(v) => {
            out.grid.auto_flow = *v;
        }
        Property::GridRow { start, end } => {
            out.grid_item.row_start = start.clone();
            out.grid_item.row_end = end.clone();
        }
        Property::GridRowStart(v) => {
            out.grid_item.row_start = v.clone();
        }
        Property::GridRowEnd(v) => {
            out.grid_item.row_end = v.clone();
        }
        Property::GridColumn { start, end } => {
            out.grid_item.column_start = start.clone();
            out.grid_item.column_end = end.clone();
        }
        Property::GridColumnStart(v) => {
            out.grid_item.column_start = v.clone();
        }
        Property::GridColumnEnd(v) => {
            out.grid_item.column_end = v.clone();
        }
        Property::GridArea {
            row_start,
            column_start,
            row_end,
            column_end,
        } => {
            out.grid_item.row_start = row_start.clone();
            out.grid_item.column_start = column_start.clone();
            out.grid_item.row_end = row_end.clone();
            out.grid_item.column_end = column_end.clone();
        }
        Property::JustifyItems(v) => {
            // `auto` is not legal on `justify-items` per CSS Box
            // Alignment 3 §6 (the parser collapses it to `Start` —
            // the v1 initial value — but the defensive arm keeps the
            // resolver exhaustive).
            out.grid.justify_items = if matches!(v, JustifyItemsValue::Auto) {
                JustifyItemsValue::Start
            } else {
                *v
            };
        }
        Property::JustifySelf(v) => {
            out.grid_item.justify_self = *v;
        }
        // CSS Box Alignment 3 §7 — place-* shorthand: apply both
        // axes at once. The block-axis half routes to the existing
        // `align-*` field; the inline-axis half routes to the
        // matching `justify-*` field. The shorthand parser pre-
        // resolved `auto` on each half against the property's own
        // legality rules (e.g. `align-items` rejects `auto`), so the
        // typed values arrive here ready to write.
        Property::PlaceItems { align, justify } => {
            out.flex.align_items = if matches!(align, AlignItemsValue::Auto) {
                AlignItemsValue::Stretch
            } else {
                *align
            };
            out.grid.justify_items = if matches!(justify, JustifyItemsValue::Auto) {
                JustifyItemsValue::Start
            } else {
                *justify
            };
        }
        Property::PlaceContent { align, justify } => {
            out.flex.align_content = *align;
            out.flex.justify_content = *justify;
        }
        Property::PlaceSelf { align, justify } => {
            out.flex_item.align_self = *align;
            out.grid_item.justify_self = *justify;
        }

        // -------------------------------------------------------------
        // Issue 38 — table properties (CSS 2.1 §17). Cascade-only in
        // Phase 2; Issue 39 owns the layout pass that consumes them.
        // -------------------------------------------------------------
        Property::BorderCollapse(v) => {
            out.table.border_collapse = *v;
        }
        Property::BorderSpacing(v) => {
            let h = resolve_border_spacing_axis(v.horizontal, out.font_size, root_font_size);
            let vert = resolve_border_spacing_axis(v.vertical, out.font_size, root_font_size);
            out.table.border_spacing_horizontal = h;
            out.table.border_spacing_vertical = vert;
        }
        Property::CaptionSide(v) => {
            out.table.caption_side = *v;
        }
        Property::EmptyCells(v) => {
            out.table.empty_cells = *v;
        }
        Property::TableLayout(v) => {
            out.table.table_layout = *v;
        }

        Property::Unknown { .. } => {
            // Issue 26 emits `E0003 UnknownProperty`. For now we silently
            // drop unknowns from the computed style.
            // TODO(Issue 26): surface as diagnostic.
        }
        // Issue 368 — a calc() on an out-of-scope property carries no
        // computed value (the declaration is dropped); the pipeline emits
        // the W0027 diagnostic from the parsed marker.
        Property::CalcUnsupported { .. } => {}
        // Issue 463 — neither carries a computed value of its own. A
        // custom property contributes to the element's variable map
        // (resolved in `resolve_custom_properties` before this pass
        // runs); a pending-substitution declaration is replaced by its
        // typed form there too, so one reaching here failed substitution
        // and is invalid at computed-value time — already handled by
        // dropping the whole property's earlier declarations.
        Property::CustomProperty { .. } | Property::PendingVar { .. } => {}
    }
}

/// The initial value of every property: the source
/// [`Property::copy_computed_fields`] reads for `initial` and `unset`. Built once, because a
/// `ComputedStyle` owns several `Vec`s.
static INITIAL_STYLE: LazyLock<ComputedStyle> = LazyLock::new(ComputedStyle::default);

// -----------------------------------------------------------------------------
// Length resolution
// -----------------------------------------------------------------------------

/// Resolve a `font-size` declared value to a `pt` value.
///
/// For `font-size: 1.5em` we multiply by the *parent's* font size, not
/// the current element's — `em` on `font-size` resolves against the
/// inherited font-size per CSS Values 3 §5.1.1. `rem` resolves against
/// the root font size. Percentages also use the parent's font-size.
fn resolve_font_size(value: &CssValue, parent_font_size: f32, root_font_size: f32) -> f32 {
    match value {
        CssValue::Length(l) => {
            let resolved = match l.unit {
                LengthUnit::Pt => l.value,
                LengthUnit::Px => l.value * PX_TO_PT,
                // Issue 33: absolute print units. All four resolve to
                // points via fixed ratios (CSS Values 3 §6.1):
                //   1 in = 72 pt, 1 mm = 72/25.4 pt, 1 cm = 10 mm,
                //   1 pc = 12 pt.
                LengthUnit::Mm => l.value * MM_TO_PT,
                LengthUnit::Cm => l.value * CM_TO_PT,
                LengthUnit::In => l.value * IN_TO_PT,
                LengthUnit::Pc => l.value * PC_TO_PT,
                LengthUnit::Em => l.value * parent_font_size,
                LengthUnit::Rem => l.value * root_font_size,
                LengthUnit::Percent => parent_font_size * l.value / 100.0,
            };
            // Issue 408 — defensive backstop mirroring the Calc arm
            // below. Negative `font-size` is rejected at parse time
            // (`parse_nonneg_length_value`), so a negative length can
            // only arrive here from a hand-built `CssValue`; preserve
            // the inherited value so `ComputedStyle.font_size` keeps
            // its documented always-positive invariant.
            if resolved >= 0.0 {
                resolved
            } else {
                debug_assert!(
                    false,
                    "negative font-size ({resolved}pt) reached resolve_font_size; \
                     the parser should have dropped the declaration"
                );
                parent_font_size
            }
        }
        // Issue 368 — `font-size: calc(...)`. `em` resolves against the
        // PARENT font-size (CSS Values 3 §5.1.1), `rem` against the root;
        // a percent term also keys off the parent font-size. The folded
        // result is the resolved font-size in points. Negative results
        // are invalid for font-size → preserve the inherited value.
        CssValue::Calc(c) => {
            let pct_pt = c.percent * parent_font_size / 100.0;
            let resolved = c.pt + c.em * parent_font_size + c.rem * root_font_size + pct_pt;
            if resolved >= 0.0 {
                resolved
            } else {
                parent_font_size
            }
        }
        CssValue::Number(n) if *n == 0.0 => 0.0,
        // Anything else is invalid for font-size; preserve the inherited
        // value the caller seeded.
        _ => parent_font_size,
    }
}

/// Resolve a generic length value to a `pt` value, returning `None` for
/// unparseable inputs (percents, idents, etc).
///
/// `current_font_size` is the **element's own** post-resolution
/// `font-size` (used for `em`). `root_font_size` is for `rem`.
/// Issue 301 — `true` when a `margin-*` declaration value is the `auto`
/// keyword. The numeric resolver ([`resolve_pt`]) collapses `auto` to
/// `0.0`, so the block horizontal-margin resolver needs this separate
/// signal to apply CSS 2.1 §10.3.3 centring / alignment.
fn css_value_is_auto(value: &CssValue) -> bool {
    matches!(value, CssValue::Keyword(KeywordValue::Auto))
}

fn resolve_pt(value: &CssValue, current_font_size: f32, root_font_size: f32) -> Option<f32> {
    match value {
        CssValue::Length(l) => Some(resolve_length_pt(*l, current_font_size, root_font_size)?),
        // Issue 368 — a percent-free calc folds to a flat pt here; a calc
        // that still carries a percent cannot resolve to a single pt
        // (the containing block is unknown), so it returns `None` — the
        // caller (a plain-pt property like `gap` / `letter-spacing`) then
        // keeps its prior value. Percent-capable edge / inset / sizing
        // properties take the symbolic `Calc` path elsewhere.
        CssValue::Calc(c) => {
            let folded = c.fold_font(current_font_size, root_font_size);
            if folded.has_percent() {
                None
            } else {
                Some(folded.pt)
            }
        }
        CssValue::Number(n) if *n == 0.0 => Some(0.0),
        CssValue::Keyword(KeywordValue::Auto | KeywordValue::None) => Some(0.0),
        _ => None,
    }
}

/// Issue 403 — compute-time `line-height` absolutization (CSS 2.1
/// §10.8.1).
///
/// Per spec only `normal` and a bare `<number>` keep a symbolic
/// computed value (the number inherits as a factor); `<percentage>`
/// and `<length>` (including `em`/`rem`) compute to an **absolute
/// length at the declaring element**, and that length is what
/// descendants inherit. `font_size` must be the element's **own**
/// already-resolved font-size (the first pass in
/// `compute` guarantees this before any `apply_one`
/// call); `root_font_size` resolves `rem`.
///
/// A [`LineHeightValue::Calc`] carrier folds the same way: `em`/`rem`
/// coefficients against the own/root font-size and the percent term
/// against the own font-size (line-height percentages key off
/// font-size, not a containing block), clamped to `>= 0` per CSS
/// Values 3 §10.4 (negative line-height is invalid; out-of-range calc
/// results clamp instead of invalidating the declaration).
fn absolutize_line_height(
    value: crate::css::property::LineHeightValue,
    font_size: f32,
    root_font_size: f32,
) -> crate::css::property::LineHeightValue {
    use crate::css::property::LineHeightValue;
    match value {
        // Symbolic per §10.8.1 — `normal` resolves from font metrics
        // at layout time; a bare number inherits as a factor and
        // re-multiplies each descendant's own font-size.
        LineHeightValue::Normal | LineHeightValue::Number(_) => value,
        LineHeightValue::Percent(p) => {
            LineHeightValue::Length(LengthValue::new(font_size * p / 100.0, LengthUnit::Pt))
        }
        LineHeightValue::Length(l) => match resolve_length_pt(l, font_size, root_font_size) {
            Some(pt) => LineHeightValue::Length(LengthValue::new(pt, LengthUnit::Pt)),
            // `LengthUnit::Percent` on the `Length` variant — both the
            // longhand parser and (since Issue 404) the `font`
            // shorthand route percentages to `Percent`, so this arm is
            // defensive for hand-built values; treat it as the
            // equivalent percentage of the own font-size.
            None => LineHeightValue::Length(LengthValue::new(
                font_size * l.value / 100.0,
                LengthUnit::Pt,
            )),
        },
        LineHeightValue::Calc(c) => {
            let folded = c.fold_font(font_size, root_font_size);
            let pt = folded.pt + folded.percent * font_size / 100.0;
            LineHeightValue::Length(LengthValue::new(pt.max(0.0), LengthUnit::Pt))
        }
    }
}

/// Resolve a [`LengthValue`] to `pt`, with `em` against
/// `current_font_size` and `rem` against `root_font_size` (both in
/// `pt`), and the absolute units through the ratios above. Returns
/// `None` for a percentage: callers that accept percentages must
/// resolve them against their own basis.
#[must_use]
pub fn resolve_length_pt(
    l: LengthValue,
    current_font_size: f32,
    root_font_size: f32,
) -> Option<f32> {
    match l.unit {
        LengthUnit::Pt => Some(l.value),
        LengthUnit::Px => Some(l.value * PX_TO_PT),
        // Issue 33: absolute print units share the same ratios as the
        // font-size path (CSS Values 3 §6.1).
        LengthUnit::Mm => Some(l.value * MM_TO_PT),
        LengthUnit::Cm => Some(l.value * CM_TO_PT),
        LengthUnit::In => Some(l.value * IN_TO_PT),
        LengthUnit::Pc => Some(l.value * PC_TO_PT),
        LengthUnit::Em => Some(l.value * current_font_size),
        LengthUnit::Rem => Some(l.value * root_font_size),
        LengthUnit::Percent => None,
    }
}

/// Resolve a `<length-percentage>` to `pt` (`em` against the element's
/// own font-size, `rem` against the root's). A percentage passes
/// through for the page assembler to resolve against its basis (the
/// border box for a translation or `transform-origin`, the painting
/// area for a gradient).
fn resolve_length_percentage(
    l: LengthValue,
    current_font_size: f32,
    root_font_size: f32,
) -> LengthValue {
    match resolve_length_pt(l, current_font_size, root_font_size) {
        Some(pt) => LengthValue::new(pt, LengthUnit::Pt),
        None => l,
    }
}

/// GH #103: resolve every length in a parsed grid track list to `pt`
/// (`em` against the element's own font-size, `rem` against the root's),
/// so layout reads absolute track sizes. Other shapes pass through.
fn resolve_grid_tracks(
    value: &GridTemplateValue,
    current_font_size: f32,
    root_font_size: f32,
) -> GridTemplateValue {
    let GridTemplateValue::Tracks(list) = value else {
        return value.clone();
    };
    let breadth = |b: &GridTrackBreadth| match b {
        GridTrackBreadth::Length(l) => {
            match resolve_length_pt(*l, current_font_size, root_font_size) {
                Some(pt) => GridTrackBreadth::Length(LengthValue::new(pt, LengthUnit::Pt)),
                // The parser routes percentages to `Percent`; defensive.
                None => GridTrackBreadth::Percent(l.value),
            }
        }
        other => other.clone(),
    };
    let size = |s: &GridTrackSize| match s {
        GridTrackSize::Breadth(b) => GridTrackSize::Breadth(breadth(b)),
        GridTrackSize::MinMax(min, max) => GridTrackSize::MinMax(breadth(min), breadth(max)),
        GridTrackSize::FitContent(b) => GridTrackSize::FitContent(breadth(b)),
    };
    GridTemplateValue::Tracks(
        list.iter()
            .map(|c| match c {
                GridTrackListComponent::Single(s) => GridTrackListComponent::Single(size(s)),
                GridTrackListComponent::Repeat { count, tracks } => {
                    GridTrackListComponent::Repeat {
                        count: *count,
                        tracks: tracks.iter().map(size).collect(),
                    }
                }
            })
            .collect(),
    )
}

/// Resolve a `width` / `height` declaration into a [`SizeValue`].
///
/// Percentages survive as [`SizeValue::Percent`] for layout to resolve
/// later (Issue 16). `auto` is the initial value; an unparseable input
/// preserves whatever was already in `out`.
fn resolve_size(value: &CssValue, current_font_size: f32, root_font_size: f32) -> SizeValue {
    match value {
        CssValue::Keyword(KeywordValue::Auto) => SizeValue::Auto,
        CssValue::Length(l) => match l.unit {
            LengthUnit::Percent => SizeValue::Percent(l.value),
            _ => match resolve_length_pt(*l, current_font_size, root_font_size) {
                Some(v) => SizeValue::Length(v),
                None => SizeValue::Auto,
            },
        },
        // Issue 368 — a `calc()` carrier. Fold em/rem against the font
        // context. A percent-free calc collapses to a plain length; a
        // calc with a percent term keeps a symbolic `Calc` size that
        // layout resolves against the containing block.
        CssValue::Calc(c) => {
            let folded = c.fold_font(current_font_size, root_font_size);
            if folded.has_percent() {
                SizeValue::Calc {
                    percent: folded.percent,
                    length: folded.pt,
                }
            } else {
                SizeValue::Length(folded.pt)
            }
        }
        CssValue::Number(n) if *n == 0.0 => SizeValue::Length(0.0),
        _ => SizeValue::Auto,
    }
}

/// Issue 357 — apply one `margin-*` / `padding-*` declared value onto
/// the computed `(length, percent)` carrier pair for that side.
///
/// * A `<percentage>` parks the raw percent in the sidecar (`pct`) and
///   zeroes the length slot — the containing block width needed to
///   resolve it (CSS 2.1 §8.3/§8.4: ALL margin/padding percentages,
///   vertical included, resolve against the CB **width**) is only
///   known at layout time.
/// * A resolvable `<length>` (or `auto` / `0`) sets the length slot
///   and **clears** the sidecar, so a later longhand overrides an
///   earlier percent in the cascade.
/// * An unresolvable value leaves both slots untouched (the
///   declaration is dropped, matching the pre-357 behaviour for
///   invalid inputs).
fn apply_edge(
    value: &CssValue,
    current_font_size: f32,
    root_font_size: f32,
    len: &mut f32,
    pct: &mut Option<f32>,
    offset: &mut f32,
) {
    if let CssValue::Length(l) = value {
        if l.unit == LengthUnit::Percent {
            *len = 0.0;
            *pct = Some(l.value);
            *offset = 0.0;
            return;
        }
    }
    // Issue 368 — a calc()-with-percent edge parks the percent in the
    // sidecar AND records the absolute offset (em/rem folded) so layout
    // resolves `cb_width × p/100 + offset`. A percent-free calc folds
    // through `resolve_pt` below like any plain length.
    if let CssValue::Calc(c) = value {
        let folded = c.fold_font(current_font_size, root_font_size);
        if folded.has_percent() {
            *len = 0.0;
            *pct = Some(folded.percent);
            *offset = folded.pt;
            return;
        }
    }
    if let Some(v) = resolve_pt(value, current_font_size, root_font_size) {
        *len = v;
        *pct = None;
        *offset = 0.0;
    }
}

/// Issue 357 — `true` when [`apply_edge`] would accept the value (so
/// side-channel state like the Issue 301 `margin-*-auto` flags only
/// updates for declarations that actually took effect, mirroring the
/// pre-357 `if let Some(v) = resolve_pt(..)` guards).
fn edge_applies(value: &CssValue) -> bool {
    match value {
        // Every length unit resolves: percents go to the sidecar, the
        // rest through `resolve_length_pt` (total for non-percent).
        CssValue::Length(_) => true,
        // Issue 368 — a calc edge always applies (percent → sidecar +
        // offset, percent-free → folded length).
        CssValue::Calc(_) => true,
        CssValue::Number(n) => *n == 0.0,
        CssValue::Keyword(KeywordValue::Auto | KeywordValue::None) => true,
        _ => false,
    }
}

// -----------------------------------------------------------------------------
// Issue 155 — variation-axis consolidation (CSS Fonts 4 §3.1–3.3 + §6.5)
// -----------------------------------------------------------------------------

/// Issue 155 — collapse the four CSS Fonts 4 surfaces that feed
/// OpenType variation axes into a single `BTreeMap` on the computed
/// style.
///
/// Pipeline (per CSS Fonts 4 §6.5 "the `font-variation-settings`
/// descriptors always win"):
///
/// 1. Seed from `font-weight` (numeric) → `wght`.
/// 2. Overlay `font-stretch` (percentage) → `wdth`.
/// 3. Overlay `font-style: oblique <angle>` → `slnt` (CSS sign-flips
///    so that CSS positive degrees correspond to a forward lean,
///    matching the OT `slnt` convention where positive = forward).
///    `oblique` without an explicit angle uses the spec default 14°.
/// 4. Overlay each `font-variation-settings` entry verbatim, LAST
///    WINS. Tags that are not exactly 4 ASCII bytes are dropped.
///
/// Determinism: every overlay is a single `BTreeMap::insert`; the
/// final map is iteration-stable and equal across runs for byte-equal
/// inputs. WASM-parity invariant: when no §3.1/3.2/3.3/6.5 surface
/// emits a value (the default for legacy fixtures), the map stays
/// empty and the shape / emit pipeline skips the variable-font code
/// path verbatim. The existing 67-fixture wasm-parity baseline
/// therefore does not shift.
fn finalize_font_variation_axes(out: &mut ComputedStyle) {
    use crate::css::property::FontStyleValue;

    let mut axes: std::collections::BTreeMap<[u8; 4], f32> = std::collections::BTreeMap::new();

    // CSS Fonts 4 §3.1 — `font-weight` numeric maps 1:1 onto the
    // `wght` axis. Only emit when the cascaded weight differs from
    // the OpenType default (400). The wasm-parity baseline keys off
    // this so any fixture that never declares numeric or non-default
    // weight stays bit-identical pre vs post Issue 155.
    if out.font_weight != 400 {
        axes.insert(*b"wght", f32::from(out.font_weight));
    }

    // CSS Fonts 4 §3.2 — `font-stretch` percentage maps 1:1 onto the
    // `wdth` axis. Only emit when non-default (100%) so wasm-parity
    // stays still for fixtures that don't touch the property.
    let wdth = out.font_stretch.percentage;
    if (wdth - 100.0).abs() > f32::EPSILON {
        axes.insert(*b"wdth", wdth);
    }

    // CSS Fonts 4 §3.3 — `font-style: oblique <angle>` maps onto the
    // `slnt` axis. CSS Fonts 4 §3.3 defines the slnt axis sign
    // convention: positive degrees correspond to a counter-clockwise
    // slant (forward lean for left-to-right scripts). The CSS angle
    // already follows this convention, so we forward it verbatim.
    // `oblique` without an explicit angle uses the spec default 14°.
    // Pure `italic` does NOT touch `slnt` — italic is a distinct face
    // selection (the `ital` axis) rather than a slope tweak.
    match out.font_style {
        FontStyleValue::Oblique(Some(deg)) => {
            // The CSS Fonts 4 spec defines slnt with the same sign as
            // the CSS angle, but per OpenType `slnt` is in
            // counter-clockwise degrees — for a typical italic face
            // the value is negative (e.g. -14). We follow the CSS
            // sign convention here: positive deg → forward lean.
            axes.insert(*b"slnt", -deg);
        }
        FontStyleValue::Oblique(None) => {
            // Spec default 14° per CSS Fonts 4 §3.3.
            axes.insert(*b"slnt", -14.0);
        }
        FontStyleValue::Italic | FontStyleValue::Normal => {}
    }

    // CSS Fonts 4 §6.5 — explicit `font-variation-settings` entries
    // win, LAST WINS within the declaration (already deduped at
    // parse time by `parse_font_variation_settings_value`).
    for axis in &out.font_variation_settings {
        let bytes = axis.tag.as_bytes();
        if bytes.len() != 4 {
            // Defensive: the parser rejects non-4-byte tags, but the
            // type still admits them. Drop silently — matches the
            // parser's behaviour for "invalid value".
            continue;
        }
        let mut tag = [0u8; 4];
        tag.copy_from_slice(bytes);
        axes.insert(tag, axis.value);
    }

    out.font_variation_axes = axes;
}

// -----------------------------------------------------------------------------
// Font-weight resolution
// -----------------------------------------------------------------------------

/// Map a declared `font-weight` value to its numeric form.
///
/// CSS Fonts 4 §2.3 defines `normal = 400`, `bold = 700`. Numeric values
/// outside 1..=1000 are rejected.
/// Resolve a `font-weight` value to an absolute computed weight.
///
/// Absolute forms (`normal`, `bold`, `<number>` in `[1, 1000]`) ignore
/// `inherited`. The relative keywords `bolder` / `lighter` map against
/// the inherited (parent's computed) weight per the CSS Fonts 4 §4.2
/// "bolder/lighter resolution" table (used verbatim):
///
/// | inherited     | bolder | lighter |
/// |---------------|--------|---------|
/// | [1, 100)      | 400    | 100     |
/// | [100, 350)    | 400    | 100     |
/// | [350, 550)    | 700    | 100     |
/// | [550, 750)    | 900    | 400     |
/// | [750, 900)    | 900    | 700     |
/// | [900, 1000]   | 900    | 700     |
///
/// `None` means the value is not a recognised `font-weight` and the
/// cascade leaves the property untouched.
fn resolve_font_weight(value: &CssValue, inherited: u16) -> Option<u16> {
    match value {
        CssValue::Number(n) => {
            let rounded = n.round();
            if (1.0..=1000.0).contains(&rounded) {
                Some(rounded as u16)
            } else {
                None
            }
        }
        CssValue::Ident(name) => match name.as_str() {
            "normal" => Some(400),
            "bold" => Some(700),
            "bolder" => Some(relative_font_weight(inherited, true)),
            "lighter" => Some(relative_font_weight(inherited, false)),
            _ => None,
        },
        _ => None,
    }
}

/// CSS Fonts 4 §4.2 relative-weight table. `bolder == true` selects the
/// "bolder" column, otherwise the "lighter" column. Keyed on the
/// inherited weight bracket (verbatim from the spec table).
fn relative_font_weight(inherited: u16, bolder: bool) -> u16 {
    // Brackets [1,100) and [100,350) share the {400,100} result, and
    // [750,900) and [900,1000] share {900,700} — merged here so the two
    // branch arms aren't byte-identical (the doc comment above carries
    // the §4.2 table verbatim, including the merged rows).
    if inherited < 350 {
        if bolder {
            400
        } else {
            100
        }
    } else if inherited < 550 {
        if bolder {
            700
        } else {
            100
        }
    } else if inherited < 750 {
        if bolder {
            900
        } else {
            400
        }
    } else if bolder {
        900
    } else {
        700
    }
}

// -----------------------------------------------------------------------------
// Border helpers
// -----------------------------------------------------------------------------

/// Lower a parser-side [`BorderStyleValue`] to the computed-style
/// [`BorderStyle`] (Issue 407 — shared by the `border-style` four-edge
/// apply arm, [`apply_border_side_shorthand`], and
/// [`apply_outline_shorthand`]).
fn lower_border_style_value(v: BorderStyleValue) -> BorderStyle {
    match v {
        BorderStyleValue::None => BorderStyle::None,
        BorderStyleValue::Solid => BorderStyle::Solid,
        BorderStyleValue::Dashed => BorderStyle::Dashed,
        BorderStyleValue::Dotted => BorderStyle::Dotted,
        BorderStyleValue::Hidden => BorderStyle::Hidden,
        BorderStyleValue::Double => BorderStyle::Double,
        BorderStyleValue::Groove => BorderStyle::Groove,
        BorderStyleValue::Ridge => BorderStyle::Ridge,
        BorderStyleValue::Inset => BorderStyle::Inset,
        BorderStyleValue::Outset => BorderStyle::Outset,
    }
}

/// Issue 61 — apply a per-side `border-*` shorthand to one
/// [`BorderSide`]. CSS 2.1 §8.5: omitted components are reset to their
/// initial value (width = medium = 3pt, style = none, color =
/// currentColor). The shorthand re-initialises the side before applying
/// the author's components — a `border-top: 2pt` declaration after
/// `border-top-style: solid` therefore resets the style to `none`.
///
/// Issue 98 — `current_color` and the resolved side both typed
/// [`Color`]. `BorderShorthand.color` is also typed `Color`
/// (post-Issue-98), so the shorthand's CMYK / `color(--name …)`
/// declaration survives end-to-end.
fn apply_border_side_shorthand(
    side: &mut BorderSide,
    short: &BorderShorthand,
    current_color: &Color,
    current_font_size: f32,
    root_font_size: f32,
) {
    // Reset to initial.
    //
    // Issue 99 — `color_explicit` defaults to `false`; the shorthand
    // re-sets it to `true` only when an explicit colour token appeared
    // in the source. The initial colour is `current_color` (per CSS
    // Backgrounds 3 §3.5), so the cascaded `color` flows through even
    // when no explicit colour token is present.
    *side = BorderSide {
        // CSS 2.1 §8.5.1: initial = `medium` = 3pt.
        width: 3.0,
        style: BorderStyle::None,
        color: current_color.clone(),
        color_explicit: false,
    };
    if let Some(s) = short.style {
        side.style = lower_border_style_value(s);
    }
    if let Some(w) = short.width {
        if let Some(pt) = resolve_length_pt(w, current_font_size, root_font_size) {
            side.width = pt.max(0.0);
        }
    }
    if let Some(c) = short.color.as_ref() {
        // Issue 99 — resolve any `currentColor` / `color-mix(...)`
        // sentinels carried by the shorthand against the cascaded
        // `color`. Mark the side as author-explicit so the post-cascade
        // `fixup_border_color` pass leaves the resolved value alone.
        side.color = resolve_color_sentinels(c, current_color, None);
        side.color_explicit = true;
    }
    // CSS Backgrounds 3 §3.5: `border-style: none` forces the painted
    // width to 0. `Hidden` keeps the declared width so the cascade
    // can still tell hidden-from-none in conflict resolution.
    if matches!(side.style, BorderStyle::None) {
        side.width = 0.0;
    }
}

/// Issue 208 — apply the `outline` shorthand to one [`ComputedOutline`].
/// Mirrors [`apply_border_side_shorthand`] for the per-side `border-*`
/// path: reset to initial first, then overlay any author-supplied
/// components. CSS Cascade 4 §3.4.3 requires the shorthand to reset
/// every longhand it covers — including `outline-offset`, which is NOT
/// part of the shorthand's value grammar but is still defined as
/// resetting to its initial `0`.
///
/// v1 collapses both `invert` (and the omitted-color case) to the
/// cascaded `color`. `auto` style folds to `Solid` at parse time
/// (see [`parse_outline_style_keyword`]).
fn apply_outline_shorthand(
    outline: &mut ComputedOutline,
    short: &OutlineShorthand,
    current_color: &Color,
    current_font_size: f32,
    root_font_size: f32,
) {
    // Reset to initial — CSS Cascade 4 §3.4.3. The initial `outline-color`
    // is `invert`, which v1 collapses to currentColor (= the cascaded
    // `color`).
    *outline = ComputedOutline {
        color: current_color.clone(),
        style: BorderStyle::None,
        // CSS 2.1 §8.5.1 initial width.
        width: 3.0,
        // Spec requires the shorthand to reset offset to 0 even though
        // the shorthand grammar excludes the offset.
        offset: 0.0,
    };
    if let Some(s) = short.style {
        outline.style = lower_border_style_value(s);
    }
    if let Some(w) = short.width {
        if let Some(pt) = resolve_length_pt(w, current_font_size, root_font_size) {
            outline.width = pt.max(0.0);
        }
    }
    if let Some(c) = short.color.as_ref() {
        // Resolve `currentColor` / `color-mix(...)` sentinels against
        // the cascaded `out.color` so a typed declaration survives.
        outline.color = resolve_color_sentinels(c, current_color, None);
    }
    // CSS UI 4 §3.2 — `outline-style: none` forces the painted width
    // to 0 (mirrors the `border-style: none` semantics in CSS
    // Backgrounds 3 §3.5). `Hidden` parses but isn't a legal outline
    // style per the spec; we still zero its width defensively.
    if matches!(outline.style, BorderStyle::None | BorderStyle::Hidden) {
        outline.width = 0.0;
    }
}

/// Issue 228 — apply the `border-image` shorthand (CSS Backgrounds 4
/// §6). CSS Cascade 4 §3.4.3 requires the shorthand to reset every
/// longhand it covers; we reset all five border-image longhands to
/// their initial values first, then overlay each declared sub-field.
/// v1 ships parser + cascade only — the 9-slice rasterising emit is
/// deferred so the WASM-parity baseline stays byte-identical (no
/// fixture declares a border-image, so the cascade writes the
/// resolved values but no emit-side consumer reads them).
fn apply_border_image_shorthand(out: &mut ComputedStyle, short: &BorderImageShorthand) {
    // Reset every longhand to its initial value per §3.4.3.
    out.border_image_source = BorderImageSourceValue::default();
    out.border_image_slice = BorderImageSliceValue::default();
    out.border_image_width = BorderImageWidthValue::default();
    out.border_image_outset = BorderImageOutsetValue::default();
    out.border_image_repeat = BorderImageRepeatValue::default();
    if let Some(s) = short.source.as_ref() {
        out.border_image_source = s.clone();
    }
    if let Some(s) = short.slice.as_ref() {
        out.border_image_slice = *s;
    }
    if let Some(w) = short.width.as_ref() {
        out.border_image_width = *w;
    }
    if let Some(o) = short.outset.as_ref() {
        out.border_image_outset = *o;
    }
    if let Some(r) = short.repeat.as_ref() {
        out.border_image_repeat = *r;
    }
}

/// Parse one outline-style keyword (CSS UI 4 §3.2). Same keyword set as
/// `border-style` plus `auto`; v1 collapses `auto` to `Solid`
/// (`auto` is documented as "UA-defined" in the spec — the print-
/// friendly choice is the most visible style, which is `Solid`).
fn parse_outline_style(name: &str) -> BorderStyle {
    match name {
        "none" => BorderStyle::None,
        "solid" | "auto" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "hidden" => BorderStyle::Hidden,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => BorderStyle::None,
    }
}

fn parse_border_style(name: &str) -> BorderStyle {
    // CSS Backgrounds 3 §3.5 — full keyword set. Phase 2 (Issue 40)
    // wires the additional styles (dashed/dotted/double/groove/outset)
    // through to the PDF emitter; `ridge` / `inset` parse but fall back
    // to a solid stroke in emit (logged in DEVIATIONS.md).
    match name {
        "none" => BorderStyle::None,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "hidden" => BorderStyle::Hidden,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => BorderStyle::None,
    }
}

/// Resolve a [`BorderRadiusValue`] to four computed [`CornerRadius`]
/// (in points).
fn resolve_border_radii(
    value: &BorderRadiusValue,
    current_font_size: f32,
    root_font_size: f32,
) -> BorderRadii {
    BorderRadii {
        top_left: resolve_corner_radius(value.top_left, current_font_size, root_font_size),
        top_right: resolve_corner_radius(value.top_right, current_font_size, root_font_size),
        bottom_right: resolve_corner_radius(value.bottom_right, current_font_size, root_font_size),
        bottom_left: resolve_corner_radius(value.bottom_left, current_font_size, root_font_size),
    }
}

/// Resolve a single [`BorderRadiusCorner`] declared value to a
/// computed [`CornerRadius`]. Pt/px/em/rem axes resolve to points here;
/// a `<percentage>` axis (CSS Backgrounds 3 §5.5) resolves against the
/// **border-box** dimensions — a layout-time quantity unavailable at
/// compute time — so Issue 394 stashes the raw percentage in
/// `rx_pct`/`ry_pct` and leaves the pt axis at `0.0`. The single
/// assembly-time chokepoint [`clamp_radii_to_box`] folds the percentage
/// into pt against the box `w`/`h` before clamping. A non-percent corner
/// keeps both percent fields `None`, so its emitted geometry is
/// byte-identical to the pre-Issue-394 baseline.
fn resolve_corner_radius(
    corner: BorderRadiusCorner,
    current_font_size: f32,
    root_font_size: f32,
) -> CornerRadius {
    // `resolve_length_pt` returns `None` for `LengthUnit::Percent`; in
    // that case carry the raw percentage forward instead of collapsing
    // it to `0.0`.
    let (rx, rx_pct) = match resolve_length_pt(corner.horizontal, current_font_size, root_font_size)
    {
        Some(pt) => (pt.max(0.0), None),
        None => (0.0, Some(corner.horizontal.value.max(0.0))),
    };
    let (ry, ry_pct) = match resolve_length_pt(corner.vertical, current_font_size, root_font_size) {
        Some(pt) => (pt.max(0.0), None),
        None => (0.0, Some(corner.vertical.value.max(0.0))),
    };
    CornerRadius {
        rx,
        ry,
        rx_pct,
        ry_pct,
    }
}

/// Inherit `currentColor` into border sides whose colour is still the
/// default black *and* whose style is not `None`. CSS Backgrounds 3 §3.5
/// initial border-color is `currentColor` (the cascaded `color`).
///
/// Issue 99 — `BorderSide.color_explicit` tracks whether the cascade
/// observed an author-provided colour for this side. The Issue 98
/// brittle `Color::Rgb(0,0,0)` sentinel is gone — `border-color:
/// rgb(0,0,0)` is now distinguishable from "still default" and the
/// `currentColor` propagation honours the full typed parent value
/// (Cmyk / Named / Spot) regardless of whether it happens to look
/// like sRGB black.
fn fixup_border_color(style: &mut ComputedStyle) {
    let cur_color = style.color.clone();
    fixup_one(&mut style.border.top, &cur_color);
    fixup_one(&mut style.border.right, &cur_color);
    fixup_one(&mut style.border.bottom, &cur_color);
    fixup_one(&mut style.border.left, &cur_color);
}

fn fixup_one(side: &mut BorderSide, current_color: &Color) {
    if matches!(side.style, BorderStyle::None | BorderStyle::Hidden) {
        // Per CSS Backgrounds 3 §3.5 `border-style: none` / `hidden`
        // forces width 0 (the paint surface is suppressed; the cascade
        // value is preserved on the [`BorderSide`] itself).
        side.width = 0.0;
    } else if !side.color_explicit {
        // Issue 99 — no author-supplied colour observed; the initial
        // value of `border-color` is `currentColor` (CSS Backgrounds 3
        // §3.5). Copy the full typed cascaded `color` verbatim so
        // CMYK / Named / Spot survive the propagation.
        side.color = current_color.clone();
    }
}

/// Issue 112 — collapse a cascaded logical-direction float
/// (`FloatValue::InlineStart` / `FloatValue::InlineEnd`) to its
/// physical equivalent (`FloatValue::Left` / `FloatValue::Right`) using
/// the element's *own* resolved `writing-mode` + `direction`. Runs once
/// per element at the tail of [`compute`] after both
/// properties have settled on `out`; layout / page-assemble see only
/// `None_` / `Left` / `Right` / `Footnote` (CSS Logical Properties 1
/// §3, closes DEVIATIONS 57.4).
///
/// ## Resolution table
///
/// | writing-mode      | direction | inline-start | inline-end |
/// |-------------------|-----------|--------------|------------|
/// | `horizontal-tb`   | `ltr`     | `Left`       | `Right`    |
/// | `horizontal-tb`   | `rtl`     | `Right`      | `Left`     |
/// | `vertical-rl`     | (any)     | `Left`       | `Right`    |
/// | `vertical-lr`     | (any)     | `Left`       | `Right`    |
///
/// The vertical-writing-mode rows are a Phase 5 placeholder mapping.
/// CSS Logical Properties 1 §3 strictly defines `inline-start` /
/// `inline-end` for vertical modes as the *top* / *bottom* of the
/// containing block (i.e. they should map to `top` / `bottom`, which
/// the physical-float surface doesn't carry today). The PDF emit pass
/// does not yet rotate sub-page regions for vertical writing modes
/// (DEVIATIONS 111.A), so the engine cannot honour the `top` / `bottom`
/// semantics at the layout boundary regardless. Until the emit-side
/// rotation lands, vertical writing modes resolve `inline-start` →
/// `Left` and `inline-end` → `Right` so the float lays out at the
/// *physical* left / right margin of its containing block (the same
/// behaviour an author would see on the pre-Issue-111 baseline). A
/// Phase 6 follow-up will widen [`FloatValue`] with `Top` / `Bottom`
/// variants and wire the vertical-mode rows accordingly.
fn fixup_logical_floats(style: &mut ComputedStyle) {
    use crate::css::property::FloatValue;
    style.float = match style.float {
        FloatValue::InlineStart => match (style.writing_mode, style.direction) {
            (WritingModeValue::HorizontalTb, DirectionValue::Ltr) => FloatValue::Left,
            (WritingModeValue::HorizontalTb, DirectionValue::Rtl) => FloatValue::Right,
            // DEVIATIONS 111.A — vertical writing modes resolve to the
            // physical left margin until the Phase 6 rotation transform
            // lands; see the rustdoc above for the rationale. Issue 130
            // widened the enum with `sideways-*` — same physical
            // resolution because the block-progression axis is identical.
            (
                WritingModeValue::VerticalRl
                | WritingModeValue::VerticalLr
                | WritingModeValue::SidewaysRl
                | WritingModeValue::SidewaysLr,
                _,
            ) => FloatValue::Left,
        },
        FloatValue::InlineEnd => match (style.writing_mode, style.direction) {
            (WritingModeValue::HorizontalTb, DirectionValue::Ltr) => FloatValue::Right,
            (WritingModeValue::HorizontalTb, DirectionValue::Rtl) => FloatValue::Left,
            (
                WritingModeValue::VerticalRl
                | WritingModeValue::VerticalLr
                | WritingModeValue::SidewaysRl
                | WritingModeValue::SidewaysLr,
                _,
            ) => FloatValue::Right,
        },
        // No-op for already-physical / none / footnote variants.
        other => other,
    };
}

/// Issue 137 — collapse a cascaded logical-direction clear
/// (`ClearValue::InlineStart` / `ClearValue::InlineEnd`) to its
/// physical equivalent (`ClearValue::Left` / `ClearValue::Right`)
/// using the element's *own* resolved `writing-mode` + `direction`.
/// Runs once per element at the tail of [`compute`]
/// after both properties have settled on `out`; the page assembler's
/// clear-zone matcher (in [`mod@otisk_geom::assemble`]) only knows
/// the four physical variants (`None_` / `Left` / `Right` / `Both`),
/// so logical clears must collapse before the computed style leaves
/// this boundary — same invariant `fixup_logical_floats` enforces for
/// the float surface.
///
/// ## Resolution table
///
/// Mirrors `fixup_logical_floats` row-for-row (Issue 112). The
/// vertical-writing-mode rows are the same DEVIATIONS 111.A
/// placeholder mapping — until the Phase 6 page-rotation transform
/// lands, vertical modes resolve `inline-start` → `Left` and
/// `inline-end` → `Right` so the clearance constraint targets the
/// *physical* left / right preceding floats (which is what the page
/// assembler can actually enforce today).
///
/// | writing-mode      | direction | inline-start | inline-end |
/// |-------------------|-----------|--------------|------------|
/// | `horizontal-tb`   | `ltr`     | `Left`       | `Right`    |
/// | `horizontal-tb`   | `rtl`     | `Right`      | `Left`     |
/// | `vertical-rl`     | (any)     | `Left`       | `Right`    |
/// | `vertical-lr`     | (any)     | `Left`       | `Right`    |
/// | `sideways-rl`     | (any)     | `Left`       | `Right`    |
/// | `sideways-lr`     | (any)     | `Left`       | `Right`    |
fn fixup_logical_clears(style: &mut ComputedStyle) {
    use crate::css::property::ClearValue;
    style.clear = match style.clear {
        ClearValue::InlineStart => match (style.writing_mode, style.direction) {
            (WritingModeValue::HorizontalTb, DirectionValue::Ltr) => ClearValue::Left,
            (WritingModeValue::HorizontalTb, DirectionValue::Rtl) => ClearValue::Right,
            // DEVIATIONS 111.A — vertical writing modes resolve to the
            // physical left margin until the Phase 6 rotation transform
            // lands; see [`fixup_logical_floats`] for the rationale.
            (
                WritingModeValue::VerticalRl
                | WritingModeValue::VerticalLr
                | WritingModeValue::SidewaysRl
                | WritingModeValue::SidewaysLr,
                _,
            ) => ClearValue::Left,
        },
        ClearValue::InlineEnd => match (style.writing_mode, style.direction) {
            (WritingModeValue::HorizontalTb, DirectionValue::Ltr) => ClearValue::Right,
            (WritingModeValue::HorizontalTb, DirectionValue::Rtl) => ClearValue::Left,
            (
                WritingModeValue::VerticalRl
                | WritingModeValue::VerticalLr
                | WritingModeValue::SidewaysRl
                | WritingModeValue::SidewaysLr,
                _,
            ) => ClearValue::Right,
        },
        // No-op for already-physical / none variants.
        other => other,
    };
}

/// Issue 99 — resolve any parse-time sentinels (`CurrentColor` / `Mix`)
/// against the inherited typed `color` and the document's ICC
/// registry. Idempotent on already-resolved variants (`Rgb` / `Cmyk` /
/// `Named` / `Spot`).
///
/// `current_color` should be the typed `color` property *as already
/// applied* on the element — i.e. `out.color` in the cascade pass.
/// `Color::Named` survives the resolution; the registry-aware
/// `resolve_named_against` walk runs on the caller's seam (every site
/// that consumes a `Color` from a parser surface already does this).
fn resolve_color_sentinels(
    color: &Color,
    current_color: &Color,
    registry: Option<&IccProfileRegistry>,
) -> Color {
    match color {
        Color::CurrentColor => current_color.clone(),
        Color::Mix {
            space,
            a,
            b,
            ratio_a,
            alpha_scale,
        } => {
            // Recurse on the args so nested `currentColor` / `color-mix`
            // inside a `color-mix(...)` argument resolves against the
            // same parent typed `color`.
            let a = resolve_color_sentinels(a, current_color, registry);
            let b = resolve_color_sentinels(b, current_color, registry);
            let space = otisk_color::InterpolationSpace::from_keyword(space)
                .unwrap_or(otisk_color::InterpolationSpace::Srgb);
            let owned_default;
            let reg = match registry {
                Some(reg) => reg,
                None => {
                    // The cascade is always called with a registry in
                    // pipeline render paths; the `None` branch is for
                    // unit-test seams. Fall back to the default
                    // (bundled) registry so the mix still runs.
                    owned_default = IccProfileRegistry::default();
                    &owned_default
                }
            };
            otisk_color::mix_colors(&a, &b, space, *ratio_a, *alpha_scale, reg)
        }
        other => other.clone(),
    }
}

// -----------------------------------------------------------------------------
// Flex helpers (Issue 36)
// -----------------------------------------------------------------------------

/// Resolve a `<number>` declared value, returning `None` for inputs the
/// parser shouldn't have emitted (defensive — we already type-narrow at
/// parse time but the cascade goes through `CssValue`).
fn resolve_number(value: &CssValue) -> Option<f32> {
    match value {
        CssValue::Number(n) => Some(*n),
        _ => None,
    }
}

/// Issue 38 — resolve one axis of a `border-spacing` value to points.
///
/// CSS 2.1 §17.6.1 — `border-spacing` takes non-negative lengths; the
/// parser already clamps via [`expect_length`](crate::css::parse).
/// Percentages are not legal; for any other input (including the
/// not-applicable percent unit) we return `0.0`.
fn resolve_border_spacing_axis(
    length: crate::css::value::LengthValue,
    current_font_size: f32,
    root_font_size: f32,
) -> f32 {
    resolve_length_pt(length, current_font_size, root_font_size)
        .unwrap_or(0.0)
        .max(0.0)
}

/// Issue 41 — resolve a declared `box-shadow` value into a [`BoxShadow`].
///
/// Length resolution mirrors the rest of the cascade (`pt` is the
/// canonical unit). Percentages are not legal in the shadow grammar
/// (CSS Backgrounds 3 §6.2 — `box-shadow` only accepts lengths); the
/// parser is what enforces that. Negative blur radii were clamped at
/// parse time; we re-clamp defensively in case the parser ever loosens
/// the check. `currentColor` semantics are honoured by folding the
/// cascaded `color` in when the declared value's `color` is `None`.
///
/// Issue 98 (closes DEVIATIONS 73.D) — colour carrier widened to typed
/// [`Color`]. When the declared `<color>` token is `Color::Named`, we
/// resolve it through the [`IccProfileRegistry`] up front so the
/// computed-style variant is concrete (Rgb / Cmyk / Spot). The
/// `currentColor` fallback inherits the cascaded typed [`Color`]
/// verbatim — no sRGB collapse at the cascade boundary anymore.
fn resolve_box_shadow(
    value: &BoxShadowValue,
    current_color: &Color,
    registry: Option<&IccProfileRegistry>,
    current_font_size: f32,
    root_font_size: f32,
) -> Option<BoxShadow> {
    // A non-finite length (an overflowing `calc()`, `1e39pt`) makes the
    // declaration invalid; a finite one is held to
    // `BOX_SHADOW_LENGTH_MAX`, so the shadow's geometry and the blur's
    // reach stay in range for every backend.
    let len = |l: Option<_>| -> Option<f32> {
        let v = l
            .and_then(|l| resolve_length_pt(l, current_font_size, root_font_size))
            .unwrap_or(0.0);
        v.is_finite()
            .then(|| v.clamp(-BOX_SHADOW_LENGTH_MAX, BOX_SHADOW_LENGTH_MAX))
    };
    let offset_x = len(Some(value.offset_x))?;
    let offset_y = len(Some(value.offset_y))?;
    let blur_radius = len(value.blur_radius)?.max(0.0);
    let spread_radius = len(value.spread_radius)?;
    let color = match value.color.as_ref() {
        Some(c) => {
            // Issue 99 — resolve `currentColor` / `color-mix(...)`
            // sentinels first, then resolve any `Color::Named` against
            // the registry so the typed variant is concrete by the
            // time the emit pass dispatches.
            let resolved_sentinels = resolve_color_sentinels(c, current_color, registry);
            match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            }
        }
        None => current_color.clone(),
    };
    Some(BoxShadow {
        offset_x,
        offset_y,
        blur_radius,
        spread_radius,
        color,
        inset: value.inset,
    })
}

/// Largest `box-shadow` offset, blur or spread magnitude, in points
/// (about 3.5 m): well past any page, small enough that a shadow's
/// bitmap size never overflows. Longer lengths are clamped to it.
const BOX_SHADOW_LENGTH_MAX: f32 = 10_000.0;

/// Issue 207 — resolve a declared [`TextShadowValue`] into a
/// [`TextShadow`].
///
/// Mirrors the [`resolve_box_shadow`] shape, minus the spread radius
/// and inset (neither is permitted by CSS Text Decoration 4 §10).
/// `currentColor` semantics are honoured by folding the cascaded
/// `color` in when the declared value's `color` is `None`.
fn resolve_text_shadow(
    value: &TextShadowValue,
    current_color: &Color,
    registry: Option<&IccProfileRegistry>,
    current_font_size: f32,
    root_font_size: f32,
) -> TextShadow {
    let offset_x =
        resolve_length_pt(value.offset_x, current_font_size, root_font_size).unwrap_or(0.0);
    let offset_y =
        resolve_length_pt(value.offset_y, current_font_size, root_font_size).unwrap_or(0.0);
    let blur_radius = value
        .blur_radius
        .and_then(|l| resolve_length_pt(l, current_font_size, root_font_size))
        .unwrap_or(0.0)
        .max(0.0);
    let color = match value.color.as_ref() {
        Some(c) => {
            let resolved_sentinels = resolve_color_sentinels(c, current_color, registry);
            match registry {
                Some(reg) => resolved_sentinels.resolve_named_against(reg.profiles_view()),
                None => resolved_sentinels,
            }
        }
        None => current_color.clone(),
    };
    TextShadow {
        offset_x,
        offset_y,
        blur_radius,
        color,
    }
}

/// Issue 439 — resolve a parsed [`Gradient`] into its computed form by
/// filling in author-omitted stop positions per CSS Images 3 §3.4.3:
///
/// 1. The first stop defaults to `0` and the last to `1` when their
///    positions are omitted.
/// 2. A stop's position is clamped to be ≥ the largest position so far
///    (positions are monotonically non-decreasing — CSS Images 3
///    §3.4.3 step 2).
/// 3. Runs of omitted positions are distributed evenly between the
///    nearest defined neighbours.
///
/// The angle and `repeating` flag pass through unchanged; the radial
/// and conic lengths resolve through [`resolve_gradient_lengths`].
fn resolve_gradient(
    g: &crate::computed::style::Gradient,
    current_font_size: f32,
    root_font_size: f32,
) -> crate::computed::style::Gradient {
    use crate::computed::style::{Gradient, GradientStop};
    let g = match g {
        Gradient::Linear {
            angle,
            stops,
            repeating,
        } => {
            let resolved = resolve_gradient_stop_positions(stops);
            Gradient::Linear {
                angle: *angle,
                stops: resolved
                    .into_iter()
                    .zip(stops.iter())
                    .map(|(pos, s)| GradientStop {
                        color: s.color.clone(),
                        position: Some(pos),
                    })
                    .collect(),
                repeating: *repeating,
            }
        }
        // Issue 440 — radial reuses the shared stop-position
        // distribution verbatim; only the geometry (`shape` / `center`)
        // is radial-specific. Its lengths resolve below; keywords and
        // percentages resolve against the painting area at paint time.
        Gradient::Radial {
            shape,
            center,
            stops,
            repeating,
        } => {
            let resolved = resolve_gradient_stop_positions(stops);
            Gradient::Radial {
                shape: *shape,
                center: *center,
                stops: resolved
                    .into_iter()
                    .zip(stops.iter())
                    .map(|(pos, s)| GradientStop {
                        color: s.color.clone(),
                        position: Some(pos),
                    })
                    .collect(),
                repeating: *repeating,
            }
        }
        // Issue 446 — conic reuses the shared stop-position distribution
        // verbatim; `from_angle` is already in radians. The `center`
        // lengths resolve below; a percentage resolves against the
        // painting area at paint time.
        Gradient::Conic {
            from_angle,
            center,
            stops,
            repeating,
        } => {
            let resolved = resolve_gradient_stop_positions(stops);
            Gradient::Conic {
                from_angle: *from_angle,
                center: *center,
                stops: resolved
                    .into_iter()
                    .zip(stops.iter())
                    .map(|(pos, s)| GradientStop {
                        color: s.color.clone(),
                        position: Some(pos),
                    })
                    .collect(),
                repeating: *repeating,
            }
        }
    };
    resolve_gradient_lengths(g, current_font_size, root_font_size)
}

/// Resolve the lengths in a radial gradient's size and centre and a
/// conic gradient's centre to `pt` (`em` against the element's own
/// font-size, `rem` against the root's). Percentages stay percentages
/// for the paint pass to resolve against the painting area.
fn resolve_gradient_lengths(
    mut g: crate::computed::style::Gradient,
    current_font_size: f32,
    root_font_size: f32,
) -> crate::computed::style::Gradient {
    use crate::computed::style::{Gradient, RadialPosition, RadialShape};
    let len = |l: LengthValue| resolve_length_percentage(l, current_font_size, root_font_size);
    let position = |p: &mut RadialPosition| {
        p.x = len(p.x);
        p.y = len(p.y);
    };
    match &mut g {
        Gradient::Linear { .. } => {}
        Gradient::Radial { shape, center, .. } => {
            match shape {
                RadialShape::CircleLength(r) => *r = len(*r),
                RadialShape::EllipseLengths { x, y } => {
                    *x = len(*x);
                    *y = len(*y);
                }
                RadialShape::Extent { .. } => {}
            }
            position(center);
        }
        Gradient::Conic { center, .. } => position(center),
    }
    g
}

/// Resolve `leader()`'s minimum width in a `content` list to `pt` (`em`
/// against the element's own font-size, `rem` against the root's).
/// Every other item passes through.
fn resolve_content_lengths(
    value: &ContentValue,
    current_font_size: f32,
    root_font_size: f32,
) -> ContentValue {
    let ContentValue::Items(items) = value else {
        return value.clone();
    };
    ContentValue::Items(
        items
            .iter()
            .map(|item| match item {
                ContentItem::Leader { pattern, min_width } => ContentItem::Leader {
                    pattern: pattern.clone(),
                    min_width: min_width
                        .map(|l| resolve_length_percentage(l, current_font_size, root_font_size)),
                },
                other => other.clone(),
            })
            .collect(),
    )
}

/// Distribute author-omitted gradient stop positions into a dense
/// `[0, 1]` fraction list (CSS Images 3 §3.4.3). Separated from
/// [`resolve_gradient`] so it is unit-testable in isolation and reused
/// by Issue 440's radial path.
fn resolve_gradient_stop_positions(stops: &[crate::computed::style::GradientStop]) -> Vec<f32> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops.iter().map(|s| s.position).collect();
    if n == 0 {
        return Vec::new();
    }
    // Step 1: first stop → 0, last stop → 1 when omitted.
    if pos[0].is_none() {
        pos[0] = Some(0.0);
    }
    if pos[n - 1].is_none() {
        pos[n - 1] = Some(1.0);
    }
    // Step 2: clamp each defined position to be ≥ the previous defined
    // one (monotonic non-decreasing).
    let mut max_so_far = 0.0_f32;
    for p in pos.iter_mut().flatten() {
        if *p < max_so_far {
            *p = max_so_far;
        } else {
            max_so_far = *p;
        }
    }
    // Step 3: distribute runs of omitted positions evenly between the
    // nearest defined neighbours.
    let mut out: Vec<f32> = vec![0.0; n];
    let mut i = 0;
    while i < n {
        if let Some(p) = pos[i] {
            out[i] = p;
            i += 1;
            continue;
        }
        // Find the run of None spanning (i, j) bounded by defined
        // neighbours at i-1 and j.
        let start = i - 1; // always defined (index 0 was filled above)
        let mut j = i;
        while j < n && pos[j].is_none() {
            j += 1;
        }
        // j now indexes the next defined position (≤ n-1, filled above).
        let lo = out[start];
        let hi = pos[j].unwrap_or(1.0);
        let gap_count = (j - start) as f32;
        for (k, slot) in (i..j).enumerate() {
            let frac = (k as f32 + 1.0) / gap_count;
            out[slot] = lo + (hi - lo) * frac;
        }
        i = j;
    }
    out
}

/// Issue 43 — resolve a declared [`BackgroundSizeValue`] into a
/// [`BackgroundSize`].
///
/// Percentages survive as [`BackgroundLength::Percent`] because the
/// background painting area (the box's padding box — CSS Backgrounds 3
/// §3.9) is not available at compute time; the page assembler resolves
/// them.
fn resolve_background_size(
    value: &BackgroundSizeValue,
    current_font_size: f32,
    root_font_size: f32,
) -> BackgroundSize {
    match value {
        BackgroundSizeValue::Auto => BackgroundSize::Auto,
        BackgroundSizeValue::Cover => BackgroundSize::Cover,
        BackgroundSizeValue::Contain => BackgroundSize::Contain,
        BackgroundSizeValue::Lengths { width, height } => BackgroundSize::Lengths {
            width: resolve_background_length(*width, current_font_size, root_font_size),
            height: resolve_background_length(*height, current_font_size, root_font_size),
        },
    }
}

/// Resolve one component of a [`BackgroundSizeValue::Lengths`] /
/// [`BackgroundPositionValue`]. `None` (declared `auto`) maps to
/// [`BackgroundLength::Auto`]; percentages survive verbatim;
/// everything else resolves to points.
fn resolve_background_length(
    value: Option<LengthValue>,
    current_font_size: f32,
    root_font_size: f32,
) -> BackgroundLength {
    match value {
        None => BackgroundLength::Auto,
        Some(l) if l.unit == LengthUnit::Percent => BackgroundLength::Percent(l.value),
        Some(l) => match resolve_length_pt(l, current_font_size, root_font_size) {
            Some(v) => BackgroundLength::Length(v),
            None => BackgroundLength::Auto,
        },
    }
}

/// Resolve a declared [`BackgroundPositionValue`] into a
/// [`BackgroundPosition`]. The two axes carry independent
/// [`BackgroundLength`]s; the page assembler resolves percentages
/// against the painting area at paint time.
fn resolve_background_position(
    value: &BackgroundPositionValue,
    current_font_size: f32,
    root_font_size: f32,
) -> BackgroundPosition {
    let resolve_axis = |a: BackgroundPositionAxis| -> BackgroundLength {
        match a {
            BackgroundPositionAxis::Length(l) => {
                resolve_background_length(Some(l), current_font_size, root_font_size)
            }
            // Issue 387 — far-edge offset (`right 10pt` / `bottom 5pt`).
            // Near-edge keywords with an offset never reach here: the
            // parser folds `left 10pt` to a plain `Length` (start-edge
            // measure), so only the far-edge variant carries the
            // `from_far_edge` flag. Percent offsets keep their raw
            // percentage so the assembler can take it against the slack.
            BackgroundPositionAxis::Edge {
                from_far_edge,
                offset,
            } => {
                if !from_far_edge {
                    // Defensive: a near-edge `Edge` is identical to a
                    // bare length from the start edge.
                    resolve_background_length(Some(offset), current_font_size, root_font_size)
                } else if offset.unit == LengthUnit::Percent {
                    BackgroundLength::FarPercent(offset.value)
                } else {
                    match resolve_length_pt(offset, current_font_size, root_font_size) {
                        Some(v) => BackgroundLength::FarLength(v),
                        None => BackgroundLength::FarLength(0.0),
                    }
                }
            }
        }
    };
    BackgroundPosition {
        x: resolve_axis(value.horizontal),
        y: resolve_axis(value.vertical),
    }
}

/// Lower a declared [`BackgroundRepeatValue`] onto the computed
/// [`BackgroundRepeat`] (Issue 43, extended by Issue 387). The four
/// legacy variants map identity-to-identity so the paint / emit paths
/// stay byte-identical; `round` / `space` / mixed 2-value forms lower to
/// their matching computed carriers.
fn resolve_background_repeat(value: &BackgroundRepeatValue) -> BackgroundRepeat {
    let axis = |k: BackgroundRepeatKeyword| match k {
        BackgroundRepeatKeyword::Repeat => BackgroundRepeatAxis::Repeat,
        BackgroundRepeatKeyword::NoRepeat => BackgroundRepeatAxis::NoRepeat,
        BackgroundRepeatKeyword::Round => BackgroundRepeatAxis::Round,
        BackgroundRepeatKeyword::Space => BackgroundRepeatAxis::Space,
    };
    match value {
        BackgroundRepeatValue::Repeat => BackgroundRepeat::Repeat,
        BackgroundRepeatValue::NoRepeat => BackgroundRepeat::NoRepeat,
        BackgroundRepeatValue::RepeatX => BackgroundRepeat::RepeatX,
        BackgroundRepeatValue::RepeatY => BackgroundRepeat::RepeatY,
        BackgroundRepeatValue::Round => BackgroundRepeat::Round,
        BackgroundRepeatValue::Space => BackgroundRepeat::Space,
        BackgroundRepeatValue::Axes { x, y } => BackgroundRepeat::Axes {
            x: axis(*x),
            y: axis(*y),
        },
    }
}

/// Resolve a `flex-basis` declared value into a [`FlexBasis`].
///
/// Phase 2 mirrors the parser's grammar: `auto` becomes
/// [`FlexBasis::Auto`]; an absolute length becomes [`FlexBasis::Length`]
/// (in points); a percentage becomes [`FlexBasis::Percent`] preserving
/// the raw percent value so taffy can use it directly.
fn resolve_flex_basis(value: &CssValue, current_font_size: f32, root_font_size: f32) -> FlexBasis {
    match value {
        CssValue::Keyword(KeywordValue::Auto) => FlexBasis::Auto,
        CssValue::Length(l) => match l.unit {
            LengthUnit::Percent => FlexBasis::Percent(l.value),
            _ => match resolve_length_pt(*l, current_font_size, root_font_size) {
                Some(v) => FlexBasis::Length(v.max(0.0)),
                None => FlexBasis::Auto,
            },
        },
        CssValue::Number(n) if *n == 0.0 => FlexBasis::Length(0.0),
        _ => FlexBasis::Auto,
    }
}

#[cfg(test)]
mod guard_tests {
    //! Guard tests for what the compiler cannot check about the property
    //! table in `crate::property_table`:
    //!
    //! a. The parser's name dispatch, a hand-written string match, drifting
    //!    from the table: every name with an arm must be a table name or
    //!    alias, so a CSS-wide keyword on it reaches the compute pass
    //!    ([`every_parsable_property_carries_css_wide_keywords`]), and every
    //!    name must parse to a variant whose row is the one the name sits
    //!    in ([`every_name_parses_to_its_own_row`]).
    //! b. The `inherited` column drifting from the default inheritance the
    //!    compute pass seeds from the parent
    //!    ([`inherited_column_matches_default_inheritance`]).
    //! c. A row whose fields do not round-trip through `compute`
    //!    ([`css_wide_keywords_round_trip_through_compute`]).
    //!
    //! The parser's names are scraped from `css/parse.rs` itself (via
    //! `include_str!`), so a new `"name" =>` arm joins the checks below.

    use super::*;
    use crate::css::cascade::{MatchKey, MatchedDeclaration, Origin, Specificity};
    use crate::css::parse::{parse_inline_style, parse_with_property_grammar};
    use crate::css::property::Property;
    use crate::property_table::{canonical_name, TABLE_ROWS};

    /// Every property name `parse_property` dispatches on, scraped from the
    /// match arms in `css/parse.rs` at test time. Top-level arms sit at exactly
    /// eight spaces of indent and open with a string literal
    /// (`        "name" => …` or an or-group `        "a" | "b" => …`); nested
    /// sub-match arms are more deeply indented and comment / guard / `_` arms
    /// don't open with a quote at column eight — so this captures property-name
    /// literals and nothing else. Names that intentionally resolve to
    /// [`Property::Unknown`] (the `_ =>` fallback and the
    /// `is_print_ignored_property` guard arm) are not string-literal arms and are
    /// therefore excluded automatically.
    fn parsable_property_names() -> Vec<String> {
        const SRC: &str = include_str!("../css/parse.rs");
        let start = SRC
            .find("\nfn parse_property")
            .expect("parse_property must exist in css/parse.rs");
        let rest = &SRC[start..];
        // The fn is closed by the first column-0 brace after its start
        // (everything inside is indented).
        let end = rest
            .find("\n}\n")
            .expect("parse_property must be closed by a column-0 brace");
        let body = &rest[..end];

        let mut names = Vec::new();
        for line in body.lines() {
            if !line.starts_with("        ") || line.as_bytes().get(8) != Some(&b'"') {
                continue;
            }
            // Only the text left of `=>` carries the name literal(s); the arm
            // body on the right never holds a bare property-name string.
            let head = line.split("=>").next().unwrap_or("");
            let mut cursor = head;
            while let Some(open) = cursor.find('"') {
                let after = &cursor[open + 1..];
                let Some(close) = after.find('"') else { break };
                names.push(after[..close].to_owned());
                cursor = &after[close + 1..];
            }
        }
        names.sort();
        names.dedup();
        assert!(
            names.len() >= 300,
            "expected the full parse_property name set (~316 arms); extracted \
             only {}; the include_str scraper probably drifted from the source",
            names.len()
        );
        names
    }

    /// Parse a single `"{name}: {value}"` declaration and return its property.
    fn parse_single(name: &str, value: &str) -> Option<Property> {
        parse_inline_style(&format!("{name}: {value}"))
            .into_iter()
            .next()
            .map(|d| d.property)
    }

    /// Wrap a property as a lone author declaration for `compute`.
    fn matched(property: Property, order: u32) -> MatchedDeclaration {
        MatchedDeclaration {
            key: MatchKey {
                origin: Origin::Author,
                important: false,
                specificity: Specificity(0),
                source_order: order,
                decl_index: order,
            },
            property,
            source_offset: 0,
        }
    }

    /// (risk a) Every name with a `parse_property` arm is in the table, so
    /// each CSS-wide keyword on it parses to [`Property::CssWide`] under the
    /// row's name instead of going through the property's own grammar.
    #[test]
    fn every_parsable_property_carries_css_wide_keywords() {
        for name in &parsable_property_names() {
            let canonical = canonical_name(name)
                .unwrap_or_else(|| panic!("`{name}` has a parser arm but no table row"));
            for (text, keyword) in [
                ("inherit", CssWideKeyword::Inherit),
                ("initial", CssWideKeyword::Initial),
                ("unset", CssWideKeyword::Unset),
                ("INHERIT !important", CssWideKeyword::Inherit),
            ] {
                assert_eq!(
                    parse_single(name, text),
                    Some(Property::CssWide {
                        name: canonical,
                        keyword
                    }),
                    "`{name}: {text}`"
                );
            }
        }
    }

    /// (risk a) Every name in the table, aliases included, has a
    /// `parse_property` arm, and the variant that arm produces belongs to
    /// the row the name sits in. Most property grammars still accept a
    /// CSS-wide keyword (the `@page` margin boxes use them directly), which
    /// gives nearly every name a value to probe with; the rest take one of
    /// the fallbacks.
    #[test]
    fn every_name_parses_to_its_own_row() {
        let parsable = parsable_property_names();
        let mut table_names: Vec<String> = TABLE_ROWS
            .iter()
            .flat_map(|(name, aliases, _, _)| std::iter::once(name).chain(aliases.iter()))
            .map(|name| (*name).to_owned())
            .collect();
        table_names.sort();
        let count = table_names.len();
        table_names.dedup();
        assert_eq!(count, table_names.len(), "a name is in two table rows");
        assert_eq!(table_names, parsable, "table names and parser arms differ");

        for name in &parsable {
            let property = ["initial", "1pt", "solid", "red"]
                .into_iter()
                .find_map(|value| parse_with_property_grammar(name, value))
                .unwrap_or_else(|| panic!("`{name}` parses none of the probe values"));
            assert_eq!(
                Some(property.name()),
                canonical_name(name),
                "`{name}` parses to a variant of another table row"
            );
        }
    }

    /// The top-level field a row's field path starts with (`padding . top`
    /// is `padding`).
    fn top_level_field(path: &str) -> String {
        path.split('.').next().unwrap_or("").trim().to_owned()
    }

    /// (risk b) The `inherited` column, which `unset` and `all: unset` go
    /// by, matches the fields `compute` seeds from the parent when nothing
    /// is declared, except for the listed differences.
    #[test]
    fn inherited_column_matches_default_inheritance() {
        // Seeded from the parent but not inherited: CSS Text Decoration 3 §2
        // propagates a decoration to in-flow inline descendants, which the
        // seed models.
        const SEEDED_NOT_INHERITED: &[&str] = &[
            "text_decoration",
            "text_decoration_color",
            "text_decoration_style",
            "text_decoration_thickness",
        ];

        const SRC: &str = include_str!("compute.rs");
        let start = SRC
            .find("let mut out = ComputedStyle {")
            .expect("the seed struct literal in compute");
        let end = start
            + SRC[start..]
                .find("\n        ..ComputedStyle::default()")
                .expect("the seed ends with ..ComputedStyle::default()");
        let mut seeded: Vec<String> = SRC[start..end]
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                // A nested struct literal (`table: Table { table_layout:
                // .., ..parent.table }`) seeds the field from the parent
                // and resets only what it lists; the behavioural tests
                // check which sub-fields those are.
                if let Some(field) = line.strip_prefix("..parent.") {
                    return Some(field.trim_end_matches(',').to_owned());
                }
                let (field, value) = line.split_once(": parent.")?;
                (value.starts_with(field)).then(|| field.to_owned())
            })
            .filter(|field| {
                // Not CSS properties: the variable map, and the font axes
                // re-derived after the cascade.
                !matches!(field.as_str(), "custom_properties" | "font_variation_axes")
            })
            .filter(|field| !SEEDED_NOT_INHERITED.contains(&field.as_str()))
            .collect();
        seeded.sort();
        seeded.dedup();

        let mut inherited: Vec<String> = TABLE_ROWS
            .iter()
            .filter(|(_, _, inherited, _)| *inherited)
            .flat_map(|(_, _, _, fields)| fields.iter().map(|f| top_level_field(f)))
            .collect();
        inherited.sort();
        inherited.dedup();
        assert_eq!(inherited, seeded);

        // No field belongs to both an inherited and a non-inherited row,
        // or `all: unset` would depend on row order.
        for (name, _, is_inherited, fields) in TABLE_ROWS {
            for field in *fields {
                for (other, _, other_inherited, other_fields) in TABLE_ROWS {
                    if is_inherited != other_inherited
                        && other_fields.iter().any(|f| f.trim() == field.trim())
                    {
                        panic!("`{field}` is in `{name}` and `{other}`, inherited differently");
                    }
                }
            }
        }
    }

    /// (risk c, end-to-end through the public `compute` API) For a curated
    /// set of properties that each set one independent region of
    /// [`ComputedStyle`], every CSS-wide keyword resolves to the parent's or
    /// the initial value, overriding an earlier declaration on the same
    /// element.
    #[test]
    fn css_wide_keywords_round_trip_through_compute() {
        // (name, inherited, the parent's value, an earlier value on the
        // child). Both values are non-initial.
        let cases = [
            ("width", false, "50pt", "20pt"),
            ("height", false, "60pt", "20pt"),
            ("min-width", false, "10pt", "20pt"),
            ("max-width", false, "200pt", "20pt"),
            ("margin-top", false, "5pt", "20pt"),
            ("margin-bottom", false, "7%", "20pt"),
            ("padding-left", false, "10%", "20pt"),
            ("box-shadow", false, "2pt 2pt red", "1pt 1pt blue"),
            ("order", false, "3", "4"),
            ("orphans", true, "3", "5"),
            ("widows", true, "4", "5"),
            ("text-shadow", true, "1pt 1pt blue", "2pt 2pt red"),
            ("letter-spacing", true, "2pt", "3pt"),
            ("word-spacing", true, "2pt", "3pt"),
            ("text-indent", true, "10pt", "20pt"),
            ("text-transform", true, "uppercase", "lowercase"),
            ("list-style-type", true, "square", "circle"),
        ];
        let base = ComputedStyle::default();
        for (name, inherited, value, earlier) in cases {
            let decl = |v: &str| {
                parse_single(name, v).unwrap_or_else(|| panic!("`{name}: {v}` must parse"))
            };
            let parent = compute(&[matched(decl(value), 0)], &base, 12.0, None, None);
            assert_ne!(
                parent, base,
                "`{name}: {value}` must be a non-initial value"
            );

            let child = |keyword: &str| {
                compute(
                    &[matched(decl(earlier), 0), matched(decl(keyword), 1)],
                    &parent,
                    12.0,
                    None,
                    None,
                )
            };
            // The parent's own non-inherited fields are not part of the
            // child's default, so compare against what an empty child gets.
            let empty_child = compute(&[], &parent, 12.0, None, None);
            assert_eq!(
                child("inherit"),
                parent,
                "`{name}: inherit` must take the parent's value"
            );
            let initial = child("initial");
            let mut expected_initial = empty_child.clone();
            crate::property_table::copy_css_wide(
                canonical_name(name).unwrap(),
                CssWideKeyword::Initial,
                &mut expected_initial,
                &parent,
                &base,
            );
            assert_eq!(initial, expected_initial, "`{name}: initial`");
            assert_ne!(
                initial, parent,
                "`{name}: initial` must not take the parent's value"
            );
            let unset = child("unset");
            if inherited {
                assert_eq!(unset, parent, "`{name}: unset` must inherit");
            } else {
                assert_eq!(unset, initial, "`{name}: unset` must be `initial`");
            }
        }
    }
}
