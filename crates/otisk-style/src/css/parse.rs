//! CSS stylesheet parser for the Phase 1 property subset.
//!
//! Grammar surface, in order:
//!
//! 1. [`parse_stylesheet`] runs `cssparser::StyleSheetParser` over the
//!    input. Errors at the rule level (unknown at-rule, unparseable
//!    selector) cause the offending rule to be skipped — CSS error
//!    recovery — and the iterator moves on.
//! 2. Each qualified rule's prelude is parsed as a
//!    `SelectorList<GsSelectorImpl>` via `selectors::parser::SelectorList::parse`
//!    so we share the matcher from Issue 12.
//! 3. The block body is parsed with `RuleBodyParser`. Every `name:
//!    value` declaration is fed to a per-property value parser keyed
//!    on the (lower-cased) property name. An unknown name yields
//!    [`Property::Unknown`] — see `style::css::property` for the
//!    whitelist policy.
//!
//! `@font-face` and `@page` are the at-rules recognised so far. Both are
//! collected into dedicated `Stylesheet` vectors (`font_face_rules` /
//! `page_rules`); the cascade ignores them — the font loader reads
//! `@font-face`, and the pipeline walks `page_rules` per-page applying
//! the cascade order (Issue 50) for page-geometry overrides. Other
//! at-rules (`@media`, `@supports`, `@keyframes`) are dropped without
//! producing a rule; Issue 26 (diagnostics) will surface them as warnings.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use cssparser::color::{parse_hash_color, parse_named_color};
use cssparser::{
    AtRuleParser, BasicParseErrorKind, CowRcStr, DeclarationParser, Delimiter, ParseError, Parser,
    ParserInput, ParserState, QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser,
    SourcePosition, StyleSheetParser, Token,
};
use selectors::parser::{ParseRelative, SelectorList};

use crate::atom::AtomString;
use crate::css::nesting::{has_too_many_combinators, nests_too_deep};
use crate::css::property::{
    AlignItemsValue,
    // Issue 246
    AllValue,
    AspectRatioValue,
    BackfaceVisibilityValue,
    BackgroundAttachmentValue,
    BackgroundBoxValue,
    BackgroundClipValue,
    BackgroundImageValue,
    BackgroundPositionAxis,
    BackgroundPositionValue,
    BackgroundRepeatKeyword,
    BackgroundRepeatValue,
    BackgroundSizeValue,
    BaselineShiftValue,
    BasicShape,
    BlackPolicyValue,
    BleedPropertyValue,
    BleedValue,
    BlendMode,
    BookmarkLevelValue,
    BookmarkStateValue,
    BorderCollapseValue,
    BorderImageEdge,
    BorderImageEdgeOutset,
    BorderImageOutsetValue,
    BorderImageRepeatMode,
    BorderImageRepeatValue,
    BorderImageShorthand,
    BorderImageSliceValue,
    BorderImageSourceValue,
    BorderImageWidthValue,
    BorderRadiusCorner,
    BorderRadiusValue,
    BorderShorthand,
    BorderSpacingValue,
    BorderStyleValue,
    BoxDecorationBreakValue,
    BoxShadowValue,
    BoxSizingValue,
    BreakValue,
    CaptionSideValue,
    ClearValue,
    ClipPathBorderRadii,
    ClipPathLengthOrPercent,
    ClipPathValue,
    ColumnCountValue,
    ColumnFillValue,
    ColumnSpanValue,
    ContainIntrinsicAxis,
    ContainIntrinsicSizeValue,
    ContentItem,
    ContentValue,
    CounterDecl,
    CounterStyle,
    DirectionValue,
    DisplayValue,
    DominantBaselineValue,
    EmptyCellsValue,
    FillRule,
    FilterFunction,
    FilterValue,
    FlexDirectionValue,
    FlexWrapValue,
    FloatValue,
    FlowIntoValue,
    FontFeatureSetting,
    FontKerningValue,
    FontLanguageOverrideValue,
    FontOpticalSizingValue,
    FontPaletteValue,
    FontShorthand,
    FontSizeAdjustMetric,
    FontSizeAdjustValue,
    FontStretchValue,
    FontStyleValue,
    FontSynthesisValue,
    FontVariantCapsValue,
    FontVariantEastAsianValue,
    FontVariantEmojiValue,
    FontVariantLigatures,
    FontVariantNumeric,
    FontVariantPositionValue,
    FontVariantShorthand,
    FontVariationAxis,
    FootnoteDisplayValue,
    FootnotePolicyValue,
    GeometryBox,
    GridAutoFlowValue,
    GridLineValue,
    GridTemplateValue,
    GridTrackBreadth,
    GridTrackListComponent,
    GridTrackSize,
    HangingPunctuationEnd,
    HangingPunctuationValue,
    HyphensValue,
    ImageOrientationRotation,
    ImageOrientationValue,
    ImageRenderingValue,
    InitialLetterAlignValue,
    InitialLetterValue,
    InitialLetterWrapValue,
    InlineDecorationLayerValue,
    InsetShorthand,
    IsolationValue,
    JustifyContentValue,
    JustifyItemsValue,
    LigatureFlag,
    LineBreakValue,
    LineHeightStepValue,
    LineHeightValue,
    ListStyleImageValue,
    ListStylePositionValue,
    ListStyleShorthand,
    ListStyleTypeValue,
    LogicalPair,
    MarkerSideValue,
    MarksPropertyValue,
    MaskClipValue,
    MaskCompositeValue,
    MaskImageValue,
    MaskModeValue,
    MaskOriginValue,
    MaskShorthand,
    MaskTypeValue,
    NumericFigure,
    NumericFraction,
    NumericSpacing,
    ObjectFitValue,
    OutlineShorthand,
    OverflowClipMarginRef,
    OverflowClipMarginValue,
    OverflowValue,
    OverflowWrapValue,
    OverprintModeValue,
    OverprintPolicyValue,
    PageValue,
    PerspectiveOriginValue,
    PerspectiveValue,
    PositionValue,
    PrintColorAdjustValue,
    Property,
    QuotesValue,
    RotateValue,
    RunningValue,
    ScaleValue,
    ShapeImageThresholdValue,
    ShapeOutside,
    ShapeRadius,
    StringSetDecl,
    TabSizeValue,
    TableLayoutValue,
    TargetCounter,
    TargetSpec,
    TextAlignLastValue,
    TextAlignValue,
    TextBoxEdgeValue,
    TextBoxOverEdge,
    TextBoxTrimValue,
    TextBoxUnderEdge,
    TextCombineUprightValue,
    TextDecorationLineRaw,
    TextDecorationSkipInkValue,
    TextDecorationStyleValue,
    TextEmphasisFill,
    TextEmphasisPositionValue,
    TextEmphasisShape,
    TextEmphasisShorthand,
    TextEmphasisStyleValue,
    TextJustifyValue,
    TextOrientationValue,
    TextOverflowSide,
    TextOverflowValue,
    TextShadowValue,
    TextSpacingTrimValue,
    TextSpacingValue,
    TextTransformValue,
    TextUnderlinePositionValue,
    TextWrapValue,
    TransformBoxValue,
    TransformFunction,
    TransformList,
    TransformOrigin,
    TransformStyleValue,
    TranslateValue,
    VerticalAlignValue,
    VisibilityValue,
    WhiteSpaceCollapseValue,
    WhiteSpaceValueRaw,
    WordBreakValue,
    WritingModeValue,
    ZIndexValue,
};
use crate::css::value::{
    CalcLength, CmykMode, Color, CssValue, CssWideKeyword, KeywordValue, LengthUnit, LengthValue,
    Rgb,
};
use crate::font::FontStyle;
use crate::selectors::{GsParser, GsSelectorImpl};
use otisk_asset::AssetResolver;
use otisk_color::icc::RenderingIntent;
use otisk_color::unit_to_byte;
use otisk_geom::{Margins, MarksSpec, Orientation, PageSize};

/// A single declaration as it appears inside `{ … }`.
///
/// `source_offset` is the byte position of the declaration's first
/// token within the original stylesheet text — useful for diagnostics
/// (Issue 26) and stable sort tie-breaking inside a rule (`later wins`
/// for same property name, same specificity, same `!important` bucket).
#[derive(Clone, Debug)]
pub struct ParsedDeclaration {
    pub property: Property,
    pub important: bool,
    pub source_offset: u32,
}

/// One qualified rule: `selectors { declarations }`.
///
/// `source_order` is the rule's index within the stylesheet (0-based).
/// CSS Cascade Level 4 §6.4.4 uses this as the final tie-breaker; we
/// assign it as we iterate so it is monotonically increasing.
#[derive(Debug)]
pub struct Rule {
    pub selectors: SelectorList<GsSelectorImpl>,
    pub declarations: Vec<ParsedDeclaration>,
    pub source_order: u32,
}

/// One source for a font face: either a fetchable `url(...)` or a
/// system-font `local(...)` reference.
///
/// Phase 1 cannot resolve `local(...)` (no system-font scanning — spec
/// §10.1) but the parser still preserves the value so the font loader
/// can record a `NotPermitted` diagnostic per source and fall through
/// to the next `url(...)`.
#[derive(Clone, Debug, PartialEq)]
pub enum FontSrc {
    /// `url("…")` — an asset-resolver-fetchable URL.
    Url(String),
    /// `local("…")` — a system-font identifier (rejected in Phase 1).
    Local(String),
}

/// One parsed `@font-face` rule.
///
/// The cascade does not see this — it is consumed by the font loader
/// (Issue 18). Defaults match the CSS Fonts 4 initial values: weight 400,
/// style normal. The font family is recorded as a stripped
/// [`AtomString`]; missing `font-family` makes the whole rule invalid
/// (the parser skips it).
#[derive(Clone, Debug, PartialEq)]
pub struct FontFaceRule {
    pub family: AtomString,
    pub src: Vec<FontSrc>,
    pub weight: u16,
    pub style: FontStyle,
}

/// `@page` pseudo-class selector (Issue 50).
///
/// CSS Paged Media 3 §3.4 — the page-context selector dispatches a rule
/// to a subset of the pages in the document. Phase 3 ships the three
/// parity / position selectors; named pages (`@page chapter`) and
/// `:blank` are Phase 4.
///
/// `Default` is the bare `@page { ... }` form — it applies to every
/// page and has the lowest specificity. The three pseudo-class variants
/// override `Default` per the CSS Paged Media 3 §3.4 cascade order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PageSelector {
    /// Bare `@page { ... }` — applies to every page in the document.
    /// Lowest specificity in the per-page cascade; any matching `:first`
    /// / `:left` / `:right` rule overrides it.
    #[default]
    Default,
    /// `@page :first { ... }` — applies to page 1 only. Highest
    /// specificity in the per-page cascade per CSS Paged Media 3 §3.4.
    First,
    /// `@page :left { ... }` — applies to even-numbered pages (2, 4,
    /// 6, …) per CSS Paged Media 3 §3.4 (the "left page" of a
    /// double-sided print layout). The page parity in CSS is based on
    /// the 1-based page index; page 2 is `:left`, page 1 is `:right`.
    Left,
    /// `@page :right { ... }` — applies to odd-numbered pages (1, 3,
    /// 5, …). On page 1 both `:right` and `:first` match; `:first` wins
    /// because it is later in the cascade order (§3.4).
    Right,
}

impl PageSelector {
    /// `true` if a page-1-based index matches this selector. Pure
    /// arithmetic — no floating-point, no time / random input — so the
    /// per-page resolution is byte-deterministic across renders.
    #[must_use]
    pub fn matches(self, page_index_1_based: u32) -> bool {
        match self {
            // `Default` applies to every page; an empty document never
            // calls this function so `page_index_1_based >= 1` is a
            // precondition.
            PageSelector::Default => true,
            PageSelector::First => page_index_1_based == 1,
            // Page 1 is `:right`, page 2 is `:left`, … — CSS Paged
            // Media 3 §3.4 ("recto" / "verso" map onto the same
            // parity).
            PageSelector::Left => page_index_1_based.is_multiple_of(2),
            PageSelector::Right => !page_index_1_based.is_multiple_of(2),
        }
    }
}

/// Margin-box slot inside an `@page` rule (Issue 51).
///
/// CSS Paged Media 3 §5 defines 16 margin boxes — four corners + six
/// edges + six side-middles. Issue 51 ships the **six most-used**
/// edge boxes (top + bottom × left/center/right); the four corners and
/// the six side-middles are filed as Issue 51.1 follow-up.
///
/// Each slot has a deterministic default text alignment driven by its
/// position name (`*-left` → left-aligned, `*-center` → centered,
/// `*-right` → right-aligned). When the author writes `text-align`
/// explicitly inside a margin box the default is overridden, but Phase 3
/// has no `text-align` parser yet (Issue 51 brief) so every margin box
/// uses its slot's default alignment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MarginBoxSlot {
    /// `@top-left { ... }` — left-aligned text in the top margin strip.
    #[default]
    TopLeft,
    /// `@top-center { ... }` — centered text in the top margin strip.
    TopCenter,
    /// `@top-right { ... }` — right-aligned text in the top margin strip.
    TopRight,
    /// `@bottom-left { ... }` — left-aligned text in the bottom margin strip.
    BottomLeft,
    /// `@bottom-center { ... }` — centered text in the bottom margin strip.
    BottomCenter,
    /// `@bottom-right { ... }` — right-aligned text in the bottom margin strip.
    BottomRight,
}

impl MarginBoxSlot {
    /// Recognise one of the six Issue-51 margin-box at-rule names. The
    /// name is matched case-insensitively per CSS Syntax §4.2. Returns
    /// `None` for any of the 10 deferred slots (Issue 51.1) and for
    /// anything else.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = ascii_lower(name);
        match lower.as_str() {
            "top-left" => Some(Self::TopLeft),
            "top-center" => Some(Self::TopCenter),
            "top-right" => Some(Self::TopRight),
            "bottom-left" => Some(Self::BottomLeft),
            "bottom-center" => Some(Self::BottomCenter),
            "bottom-right" => Some(Self::BottomRight),
            _ => None,
        }
    }

    /// `true` when the slot sits in the top margin strip (top-* boxes).
    #[must_use]
    pub fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopCenter | Self::TopRight)
    }

    /// `true` when the slot sits in the bottom margin strip.
    #[must_use]
    pub fn is_bottom(self) -> bool {
        matches!(
            self,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight
        )
    }

    /// Horizontal third of the top / bottom strip the slot occupies:
    /// `0` for *-left, `1` for *-center, `2` for *-right. The page
    /// assembler maps this to the slot rectangle's `x` coordinate.
    #[must_use]
    pub fn horizontal_third(self) -> u8 {
        match self {
            Self::TopLeft | Self::BottomLeft => 0,
            Self::TopCenter | Self::BottomCenter => 1,
            Self::TopRight | Self::BottomRight => 2,
        }
    }
}

/// One margin-box at-rule inside `@page { ... }` (Issue 51).
///
/// Each margin box accepts a narrow property surface in Phase 3:
/// `content` (with `counter(page)` / `counter(pages)` substitution from
/// Issues 47–49) and a handful of typography knobs (`color`,
/// `font-size`, `font-family`). The full set per CSS Paged Media 3 §5
/// (`width`, `height`, `vertical-align`, `margin-*`, `padding-*`,
/// `background-*`, …) parses cleanly but the layout pass currently
/// honours only the four fields above; the rest are accepted for
/// forward compatibility and silently ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedMarginBox {
    /// Which of the 6 supported slots this margin box targets.
    pub slot: MarginBoxSlot,
    /// `content` declaration — drives the rendered text. `None` means
    /// the box has no `content` declaration (it computes to `normal` /
    /// `none` and the layout pass emits nothing).
    pub content: Option<ContentValue>,
    /// Resolved `color` as a typed [`crate::css::value::Color`].
    /// `None` falls back to the page body's cascaded `color`.
    ///
    /// Issue 98 (closes DEVIATIONS 73.E) — widened from `Option<Rgb>`
    /// so margin-box text (page numbers, headers, footers) inherits
    /// CMYK / `color(--name …)` declarations verbatim. The margin-box
    /// glyph emit dispatches through the same
    /// `set_fill_for_intent_color` helper as the body's glyph runs.
    pub color: Option<crate::css::value::Color>,
    /// Resolved `font-size` in points. `None` falls back to the
    /// document body's default (`crate::computed::DEFAULT_FONT_SIZE_PT`).
    pub font_size: Option<f32>,
    /// `font-family` declared value — the raw single
    /// [`AtomString`] the parser emits today (Phase 1 keeps the family
    /// list as a single string). `None` when the author didn't write
    /// the property; the layout pass then resolves through the bundled
    /// fallback face. Issue 18+'s tokenised fallback chain is folded
    /// into a single chain by the same Issue 18 splitter consumers use.
    pub font_family: Option<AtomString>,
    /// Count of declarations inside this margin box that the parser
    /// rejected. The pipeline pumps one `DiagCode::ParseCss` warning per
    /// count.
    pub invalid_declarations: u32,
}

/// Parsed `@page { ... }` rule (Issue 34 + Issue 50 + Issue 51).
///
/// Issue 50 added the per-page selector ([`PageSelector`]). The body's
/// `size` and `margin` declarations are extracted into the three
/// optional fields here; an unset field means the author didn't write
/// that declaration and the pipeline keeps whatever a lower-priority
/// rule (or the builder / default) produced.
///
/// Issue 51 adds `margin_boxes`, the source-order list of nested
/// `@top-*` / `@bottom-*` at-rules.
///
/// We carry [`Orientation`] separately from [`PageSize`] because `size`
/// declarations may mix a named size with an orientation keyword
/// (`size: A4 landscape;`), and the orientation half is independent from
/// the size half. The pipeline composes them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedPageRule {
    /// Which pages the rule applies to. Bare `@page { ... }` rules
    /// carry [`PageSelector::Default`]; recognised pseudo-class
    /// selectors (`:first`, `:left`, `:right`) carry their typed
    /// variant. Other selectors (named pages, `:blank`,
    /// `:nth-child(...)`, …) cause the whole rule to be dropped at
    /// parse time and counted into
    /// [`Stylesheet::invalid_page_preludes`] instead.
    pub selector: PageSelector,
    /// Named page (CSS Paged Media 3 §3.3): `@page cover { ... }` applies
    /// only to pages whose `page` property resolves to `cover`; `None`
    /// is the unnamed form that applies to every page. Combines with
    /// [`Self::selector`] (`@page cover:first`). A named rule outranks
    /// every unnamed one in the per-page cascade (§3.4 specificity: the
    /// page type selector counts before the pseudo-classes).
    pub name: Option<String>,
    /// `size: <named-size> | <named-size> <orientation> | <orientation>
    /// <named-size> | <length> <length>` — the named or custom page size.
    pub size: Option<PageSize>,
    /// `size: portrait | landscape | <named-size> <orientation>` — the
    /// orientation half of the `size` declaration. Independent of
    /// [`Self::size`] so `size: landscape` (with no named size) still
    /// works.
    pub orientation: Option<Orientation>,
    /// `margin` shorthand or `margin-top` / `margin-right` /
    /// `margin-bottom` / `margin-left` longhands — each side is
    /// pre-resolved into points using CSS Values 3 §6.1 ratios so the
    /// pipeline doesn't have to re-parse them.
    ///
    /// Issue 415 — per-side `Option<f32>` (was an atomic
    /// `Option<Margins>` whose unset sides were filled from
    /// `Margins::DEFAULT` at parse time). `None` means this rule did
    /// not declare the side; the per-page resolver inherits the value
    /// from a lower-specificity rule and only falls back to the UA
    /// default (`Margins::DEFAULT`) as the final base. The `margin`
    /// shorthand sets all four sides; a longhand sets only its own.
    pub margin_top: Option<f32>,
    /// See [`Self::margin_top`].
    pub margin_right: Option<f32>,
    /// See [`Self::margin_top`].
    pub margin_bottom: Option<f32>,
    /// See [`Self::margin_top`].
    pub margin_left: Option<f32>,
    /// Count of declarations inside the `@page` body that the parser
    /// rejected (bad `size` value, unknown descriptor, malformed
    /// `margin` shorthand, …). The pipeline pumps one `DiagCode::ParseCss`
    /// per bad declaration into the diagnostics output. Public so
    /// downstream pipelines can probe the count without re-parsing.
    pub invalid_declarations: u32,
    /// Issue 51 — source-order list of margin-box at-rules nested
    /// inside this `@page` block. Empty for documents that don't use
    /// any of the six supported margin-box at-rules; the page assembler
    /// short-circuits the margin-box emit pass when this vec is empty
    /// across every rule (the WASM-parity baseline keys off that
    /// short-circuit — the 5 baseline fixtures emit no margin boxes).
    pub margin_boxes: Vec<ParsedMarginBox>,
    /// Issue 55 — `marks: crop | cross | crop cross | none` declaration.
    /// `None` means the rule did not declare the descriptor and the
    /// pipeline inherits whatever a lower-priority rule (or
    /// [`MarksSpec::NONE`]) produced. `Some(MarksSpec::NONE)` is the
    /// explicit `marks: none` keyword and is treated as a deliberate
    /// "no marks" override of a lower-specificity declaration.
    pub marks: Option<MarksSpec>,
    /// Issue 55 / Issue 90 — per-side `bleed` declarations. The
    /// `bleed: <value>` shorthand pre-expands to all four sides at
    /// parse time; per-side longhands (`bleed-top` / `bleed-right` /
    /// `bleed-bottom` / `bleed-left`) write only their own side. Each
    /// side is `Option<BleedValue>` so the resolver can detect "not
    /// declared by this rule" and inherit from a lower-priority bucket;
    /// `BleedValue::Auto` per-side resolves at per-page time to either
    /// `6 mm` (when the effective `marks` is non-`none`) or zero.
    pub bleed_top: Option<BleedValue>,
    /// See [`Self::bleed_top`].
    pub bleed_right: Option<BleedValue>,
    /// See [`Self::bleed_top`].
    pub bleed_bottom: Option<BleedValue>,
    /// See [`Self::bleed_top`].
    pub bleed_left: Option<BleedValue>,
    /// Issue 90 (55.2) — `background-color` declared on `@page`. The
    /// PDF emit pass paints this colour over the MediaBox (TrimBox +
    /// bleed) so a page background extends through the bleed area
    /// rather than being clipped to the trim. `None` means the rule
    /// did not declare a page-level background colour; the WASM-parity
    /// baseline fixtures all hit this branch.
    ///
    /// Issue 124 — widened from `Rgb` to typed [`Color`] so
    /// `@page { background-color: cmyk(...) }` lands verbatim under
    /// a CMYK output intent. The emit pass keys off the variant: the
    /// `Color::Rgb` arm preserves the legacy `r g b rg` byte sequence
    /// (the `bleed_per_side` WASM-parity fixture relies on this), and
    /// the `Color::Cmyk` / `Color::Named` / `Color::Spot` arms route
    /// through the Issue 97 rect-fill dispatcher
    /// (`set_fill_for_intent_color`) so the four declared components
    /// land verbatim as `c m y k k` in the content stream.
    pub background_color: Option<crate::css::value::Color>,
    /// Issue 91 (56.4) — `@footnote { … }` nested at-rule declared
    /// inside the `@page` body. `None` means the rule did not declare
    /// a `@footnote` block; the footnote-area emit pass falls back to
    /// the Phase 3 default (no border-top, default font size). When
    /// `Some`, the carried style overrides the defaults on every
    /// page targeted by this `@page` rule.
    pub footnote_at_rule: Option<ParsedFootnoteAtRule>,
    /// Issue 100 / 126 — per-side `art-box-*` insets (in points)
    /// shrinking the ArtBox inward from the TrimBox. PDF/X-4 §6.3
    /// requires `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`. The
    /// `art-box: <length>` shorthand pre-expands to all four sides
    /// at parse time; per-side longhands (`art-box-top` /
    /// `art-box-right` / `art-box-bottom` / `art-box-left`) write
    /// only their own side. Each slot is `Option<f32>` so the
    /// resolver can detect "not declared by this rule" and inherit
    /// from a lower-priority bucket; the initial value (all four
    /// `None`) resolves to zero, which keeps the WASM-parity
    /// baseline byte-identical (no `@page` declares `art-box`).
    pub art_inset_top: Option<f32>,
    /// See [`Self::art_inset_top`].
    pub art_inset_right: Option<f32>,
    /// See [`Self::art_inset_top`].
    pub art_inset_bottom: Option<f32>,
    /// See [`Self::art_inset_top`].
    pub art_inset_left: Option<f32>,
    /// Issue 127 / 284 — per-side `crop-box-*` insets (in points)
    /// shrinking the CropBox inward from the MediaBox. PDF 32000-1
    /// §14.11.2 requires `MediaBox ⊇ CropBox`; PDF/X-4 §6.3 allows
    /// the `/CropBox` dict entry to be omitted, in which case
    /// readers default it to MediaBox.
    ///
    /// The `crop-box: <length>` shorthand pre-expands to all four
    /// sides at parse time; per-side longhands (`crop-box-top` /
    /// `crop-box-right` / `crop-box-bottom` / `crop-box-left`) write
    /// only their own side. Each slot is `Option<f32>` so the
    /// resolver can detect "not declared by this rule" and inherit
    /// from a lower-priority bucket; when every bucket leaves every
    /// slot `None`, the resolver returns `None` and the PDF emit pass
    /// skips the `/CropBox` write entirely — preserving the
    /// WASM-parity baseline byte-identical (no `@page` in any of the
    /// 52 fixtures declares `crop-box`).
    pub crop_inset_top: Option<f32>,
    /// See [`Self::crop_inset_top`].
    pub crop_inset_right: Option<f32>,
    /// See [`Self::crop_inset_top`].
    pub crop_inset_bottom: Option<f32>,
    /// See [`Self::crop_inset_top`].
    pub crop_inset_left: Option<f32>,
}

impl ParsedPageRule {
    /// Issue 415 — `true` when this rule declares at least one of the
    /// four `margin-*` sides (shorthand or longhand).
    #[must_use]
    pub fn declares_any_margin(&self) -> bool {
        self.margin_top.is_some()
            || self.margin_right.is_some()
            || self.margin_bottom.is_some()
            || self.margin_left.is_some()
    }
}

/// Issue 415 — fold every bare (`PageSelector::Default`) `@page` rule
/// in source order into the `(size, orientation, margins)` triple the
/// pipeline seeds its base geometry from.
///
/// CSS Cascade requires the cascade to operate per *declaration*, not
/// per rule: `@page { size: A5 } @page { margin: 10mm }` must produce
/// A5 **and** 10 mm margins. Each descriptor independently takes the
/// last declared value across the Default bucket; margin sides fold
/// per side, with undeclared sides filled from [`Margins::DEFAULT`]
/// (the UA default is the final base — there is no lower-specificity
/// rule below the bare bucket). A component stays `None` when no bare
/// rule declares it, so the caller's builder/default precedence can
/// fall through.
#[must_use]
pub fn fold_bare_page_geometry(
    page_rules: &[ParsedPageRule],
) -> (Option<PageSize>, Option<Orientation>, Option<Margins>) {
    let mut size: Option<PageSize> = None;
    let mut orientation: Option<Orientation> = None;
    let mut m_top: Option<f32> = None;
    let mut m_right: Option<f32> = None;
    let mut m_bottom: Option<f32> = None;
    let mut m_left: Option<f32> = None;
    for rule in page_rules {
        // A named rule (`@page cover { ... }`) is not bare: it applies
        // only to the pages of its name, per page.
        if !matches!(rule.selector, PageSelector::Default) || rule.name.is_some() {
            continue;
        }
        if rule.size.is_some() {
            size = rule.size;
        }
        if rule.orientation.is_some() {
            orientation = rule.orientation;
        }
        if rule.margin_top.is_some() {
            m_top = rule.margin_top;
        }
        if rule.margin_right.is_some() {
            m_right = rule.margin_right;
        }
        if rule.margin_bottom.is_some() {
            m_bottom = rule.margin_bottom;
        }
        if rule.margin_left.is_some() {
            m_left = rule.margin_left;
        }
    }
    let margins = if m_top.is_some() || m_right.is_some() || m_bottom.is_some() || m_left.is_some()
    {
        Some(Margins::new(
            m_top.unwrap_or(Margins::DEFAULT.top),
            m_right.unwrap_or(Margins::DEFAULT.right),
            m_bottom.unwrap_or(Margins::DEFAULT.bottom),
            m_left.unwrap_or(Margins::DEFAULT.left),
        ))
    } else {
        None
    };
    (size, orientation, margins)
}

/// Issue 109 — one parsed top-level `@endnotes { … }` at-rule.
///
/// Mirrors [`ParsedFootnoteAtRule`] for the document-end endnotes
/// section. Accepts the five-descriptor styling surface:
///
///   * `border-top` — paints a rule above the endnotes section.
///   * `padding-top` — space between the rule and the first endnote.
///   * `font-size` — declared font size for endnote bodies.
///   * `color` — declared text colour for the section.
///   * `background-color` — section background, painted before the
///     rule + bodies.
///
/// Issue 135 (closes Phase 6 deviation 109.D) — additionally accepts
/// the `range: document | section` descriptor (CSS GCPM 3 §6 — endnote
/// scoping). `range: document` (the default) keeps the Issue 109 behaviour:
/// one endnotes block at the document end. `range: section` groups
/// endnotes by their nearest `<section>` ancestor and emits one block
/// per group (per-section endnotes).
///
/// The cascade ignores this; the page-flow loop reads the last
/// `@endnotes` block in source order (later overrides earlier — CSS
/// cascade tie-break) and applies it when laying out the endnotes
/// section(s).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedEndnotesAtRule {
    /// `border-top` shorthand. `None` means the author did not declare
    /// a `border-top`; the section paints no rule above it.
    pub border_top: Option<crate::css::property::BorderShorthand>,
    /// `padding-top: <length>` in points. `None` falls back to zero.
    pub padding_top: Option<f32>,
    /// `font-size: <length>` in points. `None` falls back to the
    /// document body default (no override).
    pub font_size: Option<f32>,
    /// `color: <color>` resolved to sRGB. `None` falls back to black.
    pub color: Option<crate::css::value::Rgb>,
    /// `background-color: <color>` resolved to sRGB. `None` means the
    /// section paints no background fill.
    pub background_color: Option<crate::css::value::Rgb>,
    /// Issue 135 (closes 109.D) — `range: document | section`. The
    /// default (`Document`) keeps Issue 109's "one block at document
    /// end" behaviour. `Section` partitions endnotes by their nearest
    /// `<section>` ancestor and emits one block per group.
    pub range: EndnotesRange,
    /// Count of declarations inside this `@endnotes` block that parsed
    /// outside the recognised descriptor surface. The pipeline pumps
    /// one `DiagCode::ParseCss` warning per count.
    pub invalid_declarations: u32,
}

/// Issue 135 — `@endnotes { range: <ident> }` value. CSS GCPM 3 §6
/// describes a `range` descriptor that scopes endnote collection to a
/// region rather than the whole document; the engine accepts
/// `document` (default) and `section` (group by `<section>` ancestor).
/// Other values (e.g. `page`, named-flow regions) are not yet
/// implemented and fall through to the parser's invalid-declaration
/// tally.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EndnotesRange {
    /// Initial value — one endnotes block at document end.
    #[default]
    Document,
    /// Issue 135 — group endnotes by nearest `<section>` ancestor and
    /// emit one block per group.
    Section,
}

/// Issue 91 (56.4) — one parsed `@footnote { … }` nested at-rule
/// inside an `@page` body.
///
/// The five accepted descriptors map to the footnote-area paint
/// pass:
///
///   * `border-top: <width> <style> <color>` — paints a rule above
///     the footnote area. `width` of zero or `style: none` suppresses
///     the rule even if a colour is declared.
///   * `padding-top: <length>` — additional space between the rule and
///     the first footnote body line. Stacks on the engine's existing
///     6pt `FOOTNOTE_AREA_GAP_PT` default.
///   * `font-size: <length>` — declared font size for the footnote
///     bodies. Layout still respects per-body cascade (Issue 56's
///     `::footnote-marker` font size), but this is the area's intrinsic
///     line height for the continuation-marker text and any unstyled
///     body.
///   * `color: <color>` — declared text colour for the area.
///   * `background-color: <color>` — area background, painted before
///     the rule + bodies.
///
/// Any other property parses but is recorded into
/// [`Self::invalid_declarations`] so the pipeline can emit one
/// `DiagCode::ParseCss` warning per ignored declaration. The five
/// descriptors above are the Phase 4 surface; widening to padding-
/// `*`, margin-*, etc is filed as a Phase 5 follow-up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedFootnoteAtRule {
    /// `border-top` shorthand. `None` means the author did not declare
    /// a `border-top`; the area paints no rule above it.
    pub border_top: Option<crate::css::property::BorderShorthand>,
    /// `padding-top: <length>` in points. `None` falls back to zero
    /// (the engine's 6pt area gap is unchanged).
    pub padding_top: Option<f32>,
    /// `font-size: <length>` in points. `None` falls back to the
    /// document body's default (no override).
    pub font_size: Option<f32>,
    /// `color: <color>` resolved to sRGB. `None` falls back to black.
    pub color: Option<crate::css::value::Rgb>,
    /// `background-color: <color>` resolved to sRGB. `None` means
    /// the area paints no background fill.
    pub background_color: Option<crate::css::value::Rgb>,
    /// Count of declarations inside this `@footnote` block that parsed
    /// outside the five-descriptor Phase 4 surface. The pipeline pumps
    /// one `DiagCode::ParseCss` warning per count.
    pub invalid_declarations: u32,
}

/// Parsed stylesheet.
///
/// We deliberately keep `rules` as a plain `Vec<Rule>` rather than
/// pre-indexing by simple-selector key: Phase 1 stylesheets are tiny
/// (the Issue 24 hello-world deliverable is ~10 declarations) so a
/// linear walk per element costs nothing, and the rule-index field can
/// land in a later phase without changing the public type.
///
/// `font_face_rules` is the source-order list of every `@font-face` rule
/// the parser saw. The cascade ignores it; the font loader consumes it
/// (see [`crate::text::FontCache::build_from_stylesheet`]).
///
/// `page_rules` is the source-order list of every `@page` rule that
/// parsed. The cascade ignores it; the pipeline walks every entry
/// per-page applying the cascade order in CSS Paged Media 3 §3.4
/// (Issue 50). Source order is preserved across the parse so the
/// cascade tie-break ("later wins among equal-specificity rules")
/// is deterministic.
///
/// `invalid_page_preludes` is the count of `@page` rules whose prelude
/// (the part before `{`) the parser refused — named pages, unsupported
/// pseudo-classes (`:nth-child(2)`, `:blank`), or generally any
/// selector that isn't a recognised pseudo-class. The pipeline pumps
/// one `DiagCode::ParseCss` warning per count; the rule itself is
/// dropped (so its body declarations don't apply).
///
/// `color_profile_rules` (Issue 72) is the source-order list of every
/// `@color-profile <name> { … }` registration the parser saw. The
/// cascade ignores it; the pipeline walks the list per render to build
/// an `IccProfile` registry keyed on the bare profile name (sans the
/// CSS custom-ident `--` prefix).
#[derive(Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub font_face_rules: Vec<FontFaceRule>,
    pub page_rules: Vec<ParsedPageRule>,
    pub invalid_page_preludes: u32,
    pub color_profile_rules: Vec<ParsedColorProfile>,
    /// Issue 76 — every `@spot-color <name> { … }` rule the parser
    /// accepted, in source order. The pipeline walks the list to build
    /// the spot-color registry (mirrors `color_profile_rules` for the
    /// ICC pass). Empty for documents that declare no spot inks — the
    /// 5 WASM-parity baseline fixtures hit this branch.
    pub spot_color_rules: Vec<ParsedSpotColor>,
    /// Issue 109 — the last `@endnotes { … }` top-level at-rule the
    /// parser accepted, or `None` when the stylesheet declared none.
    /// CSS cascade tie-break: later source order wins, so the parser
    /// overwrites this slot on every accepted `@endnotes` rule (a
    /// stylesheet with `@endnotes { font-size: 9pt } … @endnotes {
    /// font-size: 10pt }` keeps the 10pt one). The WASM-parity
    /// baseline fixtures all hit the `None` branch.
    pub endnotes_at_rule: Option<ParsedEndnotesAtRule>,
    /// Issue 239 / 463 — author-declared CSS custom properties
    /// (`--name: value;`) harvested at parse time, as a
    /// stylesheet-global union across `@import`ed sheets.
    ///
    /// Since Issue 463 this map is **not** what element declarations
    /// resolve against — those cascade and inherit per element (see
    /// [`Property::CustomProperty`] and
    /// `computed::compute::resolve_custom_properties`). It remains the
    /// resolution map for contexts that have no element: `@page` and its
    /// margin boxes, `@font-face`, `@color-profile`, `@spot-color`,
    /// `@endnotes`, and at-rule preludes. It is also exposed for
    /// diagnostics.
    pub custom_properties: std::collections::BTreeMap<String, String>,
    /// Whether a sheet, imported ones included, nests deeper than
    /// [`MAX_CSS_NESTING`](crate::css::nesting::MAX_CSS_NESTING). Such a
    /// sheet is not parsed and contributes nothing here, so a caller that
    /// renders must refuse the document rather than render it unstyled.
    pub nests_too_deep: bool,
    /// A selector had more combinators than
    /// [`MAX_SELECTOR_COMBINATORS`](crate::css::nesting::MAX_SELECTOR_COMBINATORS).
    /// Its rule was dropped, so this stylesheet is incomplete.
    pub selector_too_long: bool,
}

/// One parsed `@color-profile <name> { … }` rule (Issue 72 — CSS Color 5
/// §10.1).
///
/// The cascade ignores this; the pipeline walks
/// [`Stylesheet::color_profile_rules`] in source order and feeds each
/// `src` URL into the configured asset resolver, validating the bytes
/// via [`otisk_color::icc::IccProfile::load`]. Successful loads
/// register into a `BTreeMap<String, IccProfile>` keyed on
/// [`Self::name`]; the resulting registry is what
/// `color(<name> …)` references resolve against at emit time.
///
/// Determinism: every field is value-typed; the parser preserves source
/// order; the asset resolver is the only nondeterminism boundary
/// (callers supply a deterministic resolver per
/// `SPECIFICATION.md` §3.7).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedColorProfile {
    /// The bare profile name — the CSS source spelling minus the leading
    /// `--` of the custom-ident. `@color-profile --press` becomes
    /// `name = "press"`.
    pub name: String,
    /// Asset URL of the `.icc` blob. Resolved at registry-build time by
    /// the asset resolver; the parser does not fetch.
    pub src: String,
    /// Rendering intent declared via the `rendering-intent` descriptor.
    /// Defaults to [`RenderingIntent::RelativeColorimetric`] when the
    /// author omitted it (CSS Color 5 §10.1).
    pub intent: RenderingIntent,
}

/// One parsed `@spot-color <name> { … }` rule (Issue 76).
///
/// `@spot-color` is a otisk extension modelled after the
/// `@color-profile` shape. Each rule registers one PDF `/Separation`
/// colour space with a deterministic name, default tint, and CMYK
/// fallback. The pipeline walks
/// [`Stylesheet::spot_color_rules`] in source order to build a
/// `BTreeMap<String, ParsedSpotColor>` (mirrors the ICC profile
/// registry); the bare CSS custom-ident (sans `--` prefix) is the
/// registry key.
///
/// Determinism: every field is value-typed; the parser preserves source
/// order; no nondeterminism is introduced.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSpotColor {
    /// The bare spot name — the CSS source spelling minus the leading
    /// `--` of the custom-ident. `@spot-color --pantone-185` becomes
    /// `name = "pantone-185"`. This is the key that
    /// `spot-color(<name>)` references look up.
    pub name: String,
    /// The PDF `/Separation` ink name. Author-supplied as a quoted
    /// string (e.g. `"PANTONE 185 C"`, `"Silver"`, `"Varnish"`); the
    /// raw byte sequence is what the PDF emitter writes into the
    /// `/Separation /<ink-name>` slot (escaping per PDF 1.7 §7.3.5 is
    /// `pdf_writer::Name`'s job).
    pub ink_name: String,
    /// Default tint, in `[0, 1]`. Applies when `spot-color(<name>)` is
    /// used without a tint argument. Authors may write `100%` /
    /// `50%` / etc; the parser normalises to a `f32`.
    pub tint: f32,
    /// Fallback colour for the preview (when the printer doesn't ship
    /// the spot ink). Recorded verbatim from the `fallback: <color>;`
    /// descriptor; the pipeline collapses to RGB for the cascade /
    /// rasteriser pass and to CMYK for the `/Separation` tint
    /// transform.
    pub fallback: crate::css::value::Color,
}

impl Stylesheet {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Intermediate enum produced by the cssparser iterator. Required because
/// [`StyleSheetParser`] forces `AtRule == QualifiedRule`; we split this
/// back into [`Stylesheet::rules`], [`Stylesheet::font_face_rules`], and
/// [`Stylesheet::page_rules`] inside [`parse_stylesheet`].
enum TopLevelRule {
    Qualified(Rule),
    FontFace(FontFaceRule),
    /// Issue 127 — boxed because `ParsedPageRule` grew past clippy's
    /// `large_enum_variant` threshold (≥ 200 bytes) when the four
    /// `crop_inset_*` slots were added. Boxing keeps the other
    /// variants stack-cheap; the heap allocation lives only for the
    /// duration of the parse and is moved into
    /// `Stylesheet::page_rules` by the dispatch site.
    Page(Box<ParsedPageRule>),
    /// `@page` rule whose prelude (the part before `{`) couldn't be
    /// classified into a recognised [`PageSelector`] — Issue 50. The
    /// body is parsed and discarded (CSS error recovery); the rule
    /// itself contributes nothing and the count is folded into
    /// [`Stylesheet::invalid_page_preludes`] so the pipeline can emit
    /// one `DiagCode::ParseCss` warning per occurrence.
    PageWithInvalidPrelude,
    /// Issue 72 — `@color-profile <name> { … }`.
    ColorProfile(ParsedColorProfile),
    /// Issue 76 — `@spot-color <name> { … }`.
    SpotColor(ParsedSpotColor),
    /// Issue 109 — top-level `@endnotes { … }` at-rule. The carried
    /// payload is the parsed descriptor block; the stylesheet's
    /// `endnotes_at_rule` slot is overwritten in source order so the
    /// last `@endnotes` rule wins (CSS cascade tie-break).
    Endnotes(ParsedEndnotesAtRule),
    /// Issue 197 — `@media <query>` block. The carried `nested` vec
    /// holds the inner rules parsed in-place. The
    /// [`parse_stylesheet`] dispatch site flattens these into the
    /// outer rule lists when `apply` is `true` (a print-matching
    /// query) and drops them when `false`.
    Media {
        apply: bool,
        nested: Vec<TopLevelRule>,
    },
    /// `@import` rule (CSS Cascade 5 §6). The carried `nested` vec is
    /// the fetched + recursively-parsed top-level rules of the imported
    /// stylesheet, in source order. The dispatch site in
    /// [`parse_stylesheet_with_resolver`] inlines them at the `@import`
    /// rule's textual position so cascade specificity / source-order
    /// honours "as if inlined" semantics.
    ///
    /// `apply` reflects the optional media-query list on the `@import`
    /// directive: same `print` / `all` filter as `@media`. When `false`
    /// the nested rules are dropped at flatten time, mirroring
    /// `TopLevelRule::Media`.
    Import {
        apply: bool,
        nested: Vec<TopLevelRule>,
    },
}

/// Whether a media query list applies to this (print) engine, for a list
/// given as text, such as a `<style media="…">` value. The same evaluation
/// `@media` and `@import` use; an empty list applies.
#[must_use]
pub fn media_list_applies(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    let mut input = ParserInput::new(text);
    let mut parser = Parser::new(&mut input);
    parse_media_query_apply(&mut parser)
}

/// Parse `input` into a [`Stylesheet`].
///
/// CSS error recovery: invalid rules (bad selectors, malformed blocks)
/// are skipped silently. The cascade is the next layer up; if a whole
/// rule fails to parse it simply contributes no declarations.
///
/// Determinism: byte-equal `input` always produces a byte-equal
/// [`Stylesheet`] — `cssparser` is itself deterministic, we use no
/// hashing of source positions, and the rule / declaration vectors
/// preserve source order.
#[must_use]
/// Issue 197 — evaluate an `@media` query prelude. Returns `true` if
/// any keyword in the query is `print` or `all` (the engine is a
/// print-only target); returns `false` for `screen` / `speech` /
/// unknown. The full Media Queries 5 grammar is not implemented;
/// every Prince sample uses the simple-keyword form.
fn parse_media_query_apply(input: &mut Parser<'_, '_>) -> bool {
    let mut saw_print_or_all = false;
    let mut saw_screen_or_speech = false;
    while let Ok(tok) = input.next() {
        if let cssparser::Token::Ident(name) = tok {
            let lower = ascii_lower(name.as_ref());
            match lower.as_str() {
                "print" | "all" => saw_print_or_all = true,
                "screen" | "speech" | "tty" | "tv" | "projection" | "handheld" | "braille"
                | "embossed" | "aural" => {
                    saw_screen_or_speech = true;
                }
                "not" => {
                    // `not screen` → matches print; `not print` → drop.
                    // Approximate: just toggle the saw_* flags. The
                    // expected next ident handles the rest.
                    if let Ok(cssparser::Token::Ident(n)) = input.next() {
                        let nl = ascii_lower(n.as_ref());
                        match nl.as_str() {
                            "print" | "all" => saw_screen_or_speech = true,
                            _ => saw_print_or_all = true,
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Default to `apply` when neither keyword appears (e.g. an empty
    // query, which CSS Media Queries 5 §3 treats as `all`).
    if saw_print_or_all {
        true
    } else {
        !saw_screen_or_speech
    }
}

/// Parse the prelude of an `@import` rule and (best-effort) fetch +
/// recursively parse the referenced stylesheet.
///
/// CSS Cascade 5 §6 grammar:
///
/// ```text
/// @import <url> [<layer-name> | layer]? [<supports-condition>]? <media-query-list>? ;
/// ```
///
/// v1 honours the URL plus the optional `<media-query-list>` (filtered
/// against the engine's print-only media model via
/// [`parse_media_query_apply`]). `layer(...)` and `supports(...)`
/// preludes are consumed and ignored — the import still applies which
/// matches the browser-fallback behaviour when those features are
/// missing.
///
/// Returns `(apply, nested)`:
///
/// * `apply` is `true` when the media-query list is empty / a print
///   query / `all`; `false` when it's `screen` / `speech` /
///   `not print`. The dispatch site honours this same way it honours
///   `@media`.
/// * `nested` is the imported stylesheet's parsed top-level rules. On
///   any failure (no resolver, fetch error, UTF-8 decode error, cycle,
///   depth overflow) we return an empty vec — no diagnostic, no
///   surfaced error. Per CSS error recovery the rest of the parent
///   stylesheet keeps parsing.
fn parse_import_prelude<'i, 't>(
    input: &mut Parser<'i, 't>,
    state: &ImportState<'_>,
) -> (bool, Vec<TopLevelRule>) {
    // 1. URL: either `url(...)` (cssparser handles all three quote
    //    styles) or a bare `<string>`.
    let url = match input.try_parse(parse_url_token) {
        Ok(u) => u,
        Err(_) => match input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
            Ok(u) => u,
            Err(_) => {
                // Drain the remaining prelude so cssparser doesn't
                // choke on the trailing `;`.
                while input.next().is_ok() {}
                return (false, Vec::new());
            }
        },
    };

    // 2. Optional `layer` / `layer(name)` token — consumed and ignored
    //    in v1. Identified by the bare ident `layer` or by the function
    //    `layer(...)`.
    let _ = input.try_parse(|p| {
        let next = p.next()?.clone();
        match next {
            Token::Ident(ref ident) if ident.eq_ignore_ascii_case("layer") => Ok(()),
            Token::Function(ref name) if name.eq_ignore_ascii_case("layer") => p
                .parse_nested_block(|nested| {
                    while nested.next().is_ok() {}
                    Ok::<(), ParseError<'i, ()>>(())
                }),
            other => Err(p.new_unexpected_token_error::<()>(other)),
        }
    });

    // 3. Optional `supports(...)` — same treatment.
    let _ = input.try_parse(|p| {
        let next = p.next()?.clone();
        match next {
            Token::Function(ref name) if name.eq_ignore_ascii_case("supports") => p
                .parse_nested_block(|nested| {
                    while nested.next().is_ok() {}
                    Ok::<(), ParseError<'i, ()>>(())
                }),
            other => Err(p.new_unexpected_token_error::<()>(other)),
        }
    });

    // 4. Optional media-query list — feed the remaining tokens into
    //    the simple-keyword matcher. If the prelude is exhausted the
    //    matcher returns `true` (an empty media list applies
    //    unconditionally per CSS Media Queries 5 §3).
    let apply = if input.is_exhausted() {
        true
    } else {
        parse_media_query_apply(input)
    };

    // 5. Drain anything leftover so cssparser cleanly consumes the
    //    terminating `;`.
    while input.next().is_ok() {}

    // 6. Resolve + recursively parse. Every failure path returns an
    //    empty `nested` vec — no error propagates to the parent
    //    stylesheet.
    let Some(resolver) = state.resolver else {
        return (apply, Vec::new());
    };
    if state.depth >= MAX_IMPORT_DEPTH {
        return (apply, Vec::new());
    }
    // Cycle check: if `url` is already on the path from the root,
    // skip per browser behaviour (CSS Cascade 5 §6 talks about
    // "transitive import" without mandating an error).
    {
        let mut visited = state.visited.borrow_mut();
        if !visited.insert(url.clone()) {
            return (apply, Vec::new());
        }
    }
    // Issue 372 — `resolve` intercepts `@import url(data:text/css;…)`
    // inline stylesheets before resolver dispatch.
    // Issue 392 — route through the shared cache so the body fetched by
    // the harvest pre-pass is reused here instead of re-resolving (a
    // synchronous network round-trip under `HttpResolver`). The cache also
    // unifies the UTF-8 decode; `None` means fetch- or decode-failure.
    let Some(imported_css) = resolve_cached(&state.cache, resolver, &url) else {
        // Pop the URL out so a sibling `@import` of the same URL
        // (legal — browsers re-include the rules) still gets a chance.
        state.visited.borrow_mut().remove(&url);
        return (apply, Vec::new());
    };
    let child_state = state.child();
    // Issue 392 — substitute `var()` in the imported text against the
    // stylesheet-GLOBAL custom-property map (harvested across all sheets
    // up front in `parse_stylesheet_with_resolver`). Previously the
    // imported text was parsed RAW, so a `var()` here — whether it
    // referenced a property defined top-level or even in this same import
    // — was never substituted. The global map lets a top-level `--x`
    // reach an imported `var(--x)` and vice-versa, with later definitions
    // winning per document order.
    let substituted_css = substitute_var_calls_outside_rule_bodies(
        &imported_css,
        &PreprocessState {
            custom_properties: (*state.global_custom_properties).clone(),
        },
    );
    // Recurse via the same `parse_top_level_rules` entry the top-level
    // parser uses. This pulls in nested `@import`, `@font-face`, `@page`,
    // … so an imported sheet can declare a font face just like a
    // top-level one. Nested `@import`s inside this sheet inherit the same
    // `global_custom_properties` via `child_state`.
    let mut nested = parse_top_level_rules(&substituted_css, child_state);
    // Recompute monotonic source_order across the nested vec so the
    // cascade tie-break stays deterministic when these rules are
    // flattened into the parent.
    for (i, rule) in nested.iter_mut().enumerate() {
        if let TopLevelRule::Qualified(r) = rule {
            r.source_order = i as u32;
        }
    }
    // Leave the URL in `visited` so transitive cycles further down
    // still trip — visited is per-chain, popped only on fetch error.
    (apply, nested)
}

/// Run the cssparser `StyleSheetParser` over `input` with the given
/// [`ImportState`] and collect the raw `TopLevelRule`s in source order.
/// Caller flattens them into the final [`Stylesheet`].
///
/// A sheet that nests too deep to recurse over yields no rules and is
/// recorded in [`ImportState::nests_too_deep`].
fn parse_top_level_rules(input: &str, state: ImportState<'_>) -> Vec<TopLevelRule> {
    if nests_too_deep(input) {
        state.nests_too_deep.set(true);
        return Vec::new();
    }
    let mut parser_input = ParserInput::new(input);
    let mut parser = Parser::new(&mut parser_input);
    let mut handler = RuleHandler::new(state);
    let iter = StyleSheetParser::new(&mut parser, &mut handler);
    iter.flatten().collect()
}

// -----------------------------------------------------------------------------
// Issue 239 — CSS Custom Properties + var() (CSS Cascade 5 §3.4)
// Issue 463 — resolution moved from parse time to computed-value time
// -----------------------------------------------------------------------------
//
// Where `var()` resolves depends on whether there is an element to resolve
// *against*:
//
// * **Qualified rules and inline `style=`** — the declaration survives
//   parsing as [`Property::CustomProperty`] / [`Property::PendingVar`] and
//   resolves in `computed::compute::resolve_custom_properties`, per
//   element, against that element's cascaded and inherited map. This is
//   what CSS Variables 1 §2/§3 actually specify, and it is what makes
//   `.a{--c:red} .b{--c:green}` scope correctly. Issue 239 shipped a
//   textual approximation of it; Issue 463 replaced that approximation
//   because the approximation silently painted the whole document with
//   whichever declaration came last in source order.
//
// * **Everything else** — `@page` and its margin boxes, `@font-face`,
//   `@color-profile`, `@spot-color`, `@endnotes`, at-rule preludes — has
//   no element, so it keeps resolving textually against the
//   stylesheet-global harvested map, below. See [`SubstScope`].
//
// The harvest + substitution machinery in this section serves the second
// bullet, and is *also* what the per-element pass calls to expand a single
// value (via `substitute_vars_in_value`), so fallbacks, `var()` chains and
// cycle-breaking behave identically in both places.

/// Sentinel used for unresolvable `var()` references.
///
/// In the at-rule path the downstream typed per-property parsers reject
/// this ident and the declaration drops. In the per-element path
/// [`value_is_var_invalid`] detects it before re-parsing, so the property
/// is treated as invalid at computed-value time (CSS Variables 1 §3.2) and
/// falls back to inherited/initial instead of to an earlier declaration.
const VAR_INVALID_SENTINEL: &str = "__gs_var_invalid";

/// Hard cap on nested `var()` resolution to break cycles
/// (`--a: var(--b); --b: var(--a)`).
const VAR_RECURSION_LIMIT: u32 = 16;

#[derive(Default)]
struct PreprocessState {
    /// Harvested `--name → raw-token-text` (value as it appeared in the source,
    /// pre-substitution — substitution is applied lazily on lookup so a custom
    /// property defined in terms of another resolves against the latest map).
    custom_properties: std::collections::BTreeMap<String, String>,
}

/// Walk `src` character-by-character with comment / string / brace / paren
/// awareness; populate [`PreprocessState::custom_properties`].
fn harvest_custom_properties(src: &str, state: &mut PreprocessState) {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut brace_depth: u32 = 0;
    // Position at the start of the current declaration (the byte after the
    // previous `;` or `{`, with leading whitespace skipped). `None` means we
    // are not at a declaration boundary (e.g. mid-value).
    let mut decl_start_ready = true;
    while i < bytes.len() {
        let b = bytes[i];
        // Block comment.
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Strings.
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                decl_start_ready = true;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                decl_start_ready = true;
                i += 1;
            }
            b';' => {
                decl_start_ready = true;
                i += 1;
            }
            b if b.is_ascii_whitespace() => {
                i += 1;
            }
            _ => {
                // At declaration start inside a rule body, recognise `--<ident>:`.
                if brace_depth >= 1
                    && decl_start_ready
                    && b == b'-'
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'-'
                {
                    let ident_start = i + 2;
                    let mut j = ident_start;
                    while j < bytes.len() && is_ident_continue(bytes[j]) {
                        j += 1;
                    }
                    if j > ident_start {
                        let name = std::str::from_utf8(&bytes[i..j]).unwrap_or("").to_owned();
                        // Skip whitespace.
                        let mut k = j;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < bytes.len() && bytes[k] == b':' {
                            // Consume value up to next top-level `;` or `}`,
                            // respecting nested `(`/`[`/`{` so a value like
                            // `rgb(0, 0, 0)` survives.
                            let value_start = k + 1;
                            let (value_end, terminator) =
                                scan_declaration_value(bytes, value_start);
                            let raw = std::str::from_utf8(&bytes[value_start..value_end])
                                .unwrap_or("")
                                .trim()
                                .to_owned();
                            state.custom_properties.insert(name, raw);
                            i = value_end;
                            if terminator == DeclTerminator::Semicolon {
                                // Move past the `;`.
                                i += 1;
                                decl_start_ready = true;
                            } else {
                                // `}` — let outer loop handle the brace.
                                decl_start_ready = true;
                            }
                            continue;
                        }
                    }
                }
                decl_start_ready = false;
                i += 1;
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum DeclTerminator {
    Semicolon,
    CloseBrace,
    Eof,
}

/// Scan from `start` to the byte before the terminating `;` or `}` (at the
/// outermost level — `(` / `[` / `{` pairs are honoured so a value containing
/// a nested block doesn't terminate the declaration prematurely). Returns the
/// end index and which terminator was hit. Strings and block comments are
/// skipped.
fn scan_declaration_value(bytes: &[u8], start: usize) -> (usize, DeclTerminator) {
    let mut i = start;
    let mut paren_depth: u32 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => {
                paren_depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if paren_depth == 0 {
                    // Outer `}` closes the enclosing rule body.
                    return (i, DeclTerminator::CloseBrace);
                }
                paren_depth -= 1;
                i += 1;
            }
            b';' if paren_depth == 0 => {
                return (i, DeclTerminator::Semicolon);
            }
            _ => i += 1,
        }
    }
    (bytes.len(), DeclTerminator::Eof)
}

/// CSS-ident continuation byte (a-z A-Z 0-9 `-` `_` plus any non-ASCII).
/// The leading `-` and digit-handling for the first byte are caller's job.
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

// -----------------------------------------------------------------------------
// Issue 392 — stylesheet-GLOBAL custom-property harvesting across @import
// -----------------------------------------------------------------------------

/// One `@import` occurrence found by [`scan_import_urls`]: the referenced
/// `url`, plus the byte range `[start, end)` the at-rule's URL token spans
/// (used by the harvest pass to interleave imported declarations into the
/// document at their textual position).
struct ImportRef {
    url: String,
    /// Byte offset of the `@` of `@import`.
    at_start: usize,
    /// Byte offset just past the URL token (before any media-query list /
    /// trailing `;`).
    url_end: usize,
}

/// Textually scan `src` for `@import` rules and return them in document
/// (textual) order. Only the URL is extracted — `layer(...)`,
/// `supports(...)`, and the media-query list are irrelevant to harvesting
/// because custom-property *definitions* are media-agnostic in the
/// Issue 239 textual model (the textual pass is context-blind). Block
/// comments and strings are skipped so an `@import` mention inside a
/// comment or string literal is never picked up. URLs accept the same
/// three forms `parse_url_token` / the bare-string grammar accept:
/// `url(foo)`, `url("foo")`, `url('foo')`, and a bare `"foo"` / `'foo'`.
///
/// Only top-level `@import`s (outside any `{ … }` block) are returned —
/// a stray `@import` nested inside a rule body is invalid CSS and the real
/// parser drops it; harvesting it would be a false positive.
fn scan_import_urls(src: &str) -> Vec<ImportRef> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut brace_depth: u32 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Block comment.
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // String literal — skip wholesale (an `@import` token inside a
        // string is not an at-rule).
        if b == b'"' || b == b'\'' {
            i = skip_string(bytes, i);
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        // `@import` — case-insensitive, with `@` and a word boundary so
        // `@imports` / `foo@import` don't match. Only at top level.
        if brace_depth == 0
            && b == b'@'
            && i + 7 <= bytes.len()
            && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"import")
            && (i + 7 == bytes.len() || !is_ident_continue(bytes[i + 7]))
        {
            let at_start = i;
            let mut j = i + 7;
            // Skip whitespace between `@import` and the URL.
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if let Some((url, next)) = scan_import_url_token(bytes, j) {
                out.push(ImportRef {
                    url,
                    at_start,
                    url_end: next,
                });
                i = next;
                continue;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// Skip from the opening quote at `start` to one byte past the closing
/// quote (or EOF). Backslash escapes are honoured.
fn skip_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != quote {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    (i + 1).min(bytes.len())
}

/// Parse the URL token of an `@import` starting at `start` (already past
/// any leading whitespace). Returns `(url, index-after-token)` for the
/// `url(...)` / bare-string forms, or `None` if no recognizable URL token
/// is present.
fn scan_import_url_token(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    // Bare-string form: `@import "foo.css";`
    if start < bytes.len() && (bytes[start] == b'"' || bytes[start] == b'\'') {
        let end = skip_string(bytes, start);
        // Inner content is [start+1, end-1) modulo the closing quote /
        // EOF; strip one quote off each side.
        let inner_end = end.saturating_sub(1).max(start + 1);
        let raw = &bytes[start + 1..inner_end.min(bytes.len())];
        return Some((unescape_simple(raw), end));
    }
    // `url(` form (case-insensitive).
    if start + 4 <= bytes.len() && bytes[start..start + 3].eq_ignore_ascii_case(b"url") {
        let mut k = start + 3;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k < bytes.len() && bytes[k] == b'(' {
            k += 1;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            // Quoted inside the parens.
            if k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
                let str_end = skip_string(bytes, k);
                let inner_end = str_end.saturating_sub(1).max(k + 1);
                let raw = &bytes[k + 1..inner_end.min(bytes.len())];
                let url = unescape_simple(raw);
                // Advance past the closing `)`.
                let mut m = str_end;
                while m < bytes.len() && bytes[m] != b')' {
                    m += 1;
                }
                return Some((url, (m + 1).min(bytes.len())));
            }
            // Unquoted URL: read up to `)` / whitespace.
            let url_start = k;
            while k < bytes.len() && bytes[k] != b')' && !bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            let url = unescape_simple(&bytes[url_start..k]);
            while k < bytes.len() && bytes[k] != b')' {
                k += 1;
            }
            return Some((url, (k + 1).min(bytes.len())));
        }
    }
    None
}

/// Minimal CSS string unescape for harvested URLs: drop a backslash that
/// precedes any byte (the byte itself is kept). Sufficient for the file
/// paths / URLs the import resolver sees; full CSS escape grammar is not
/// needed here because the URL is only used as a resolver key + cycle key.
fn unescape_simple(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' && i + 1 < raw.len() {
            i += 1;
        }
        // `raw` is a slice of a valid &str, but a backslash-skip could in
        // principle land mid-codepoint; push the byte through a lossy
        // single-byte decode guard. In practice URLs are ASCII.
        out.push(raw[i] as char);
        i += 1;
    }
    out
}

/// Shared cache of resolved `@import` bodies. Issue 392's harvest pre-pass
/// fetches every imported sheet to harvest its custom properties; without a
/// cache the subsequent parse pass would fetch every sheet a SECOND time,
/// doubling the synchronous network round-trips an `HttpResolver` incurs.
/// The cache (URL → decoded UTF-8 body, or `None` for a fetch / decode
/// failure) is shared between both passes so each URL is resolved at most
/// once. `Rc<RefCell<…>>` because the parse pass threads it through the
/// recursive `RuleHandler` tree the same way `visited` is threaded.
type ImportCache = Rc<RefCell<std::collections::HashMap<String, Option<String>>>>;

/// Resolve an `@import` URL through the shared [`ImportCache`]: a hit
/// returns the cached body (cloned); a miss fetches via the resolver,
/// decodes UTF-8, stores the result, and returns it. A failed fetch /
/// decode is cached as `None` so a re-import of the same URL doesn't retry
/// the network. Returns `None` on failure.
fn resolve_cached(cache: &ImportCache, resolver: &dyn AssetResolver, url: &str) -> Option<String> {
    if let Some(hit) = cache.borrow().get(url) {
        return hit.clone();
    }
    let decoded = resolver
        .resolve(url)
        .ok()
        .and_then(|bytes| std::str::from_utf8(&bytes).ok().map(str::to_owned));
    cache.borrow_mut().insert(url.to_owned(), decoded.clone());
    decoded
}

/// Issue 392 — recursively harvest custom-property definitions from the
/// top-level sheet AND every transitively imported sheet into one shared
/// [`PreprocessState`], in document (depth-first, textual) order so that a
/// later `--x: …` overwrites an earlier one — consistent with the
/// single-sheet last-wins behaviour of [`harvest_custom_properties`].
///
/// "Document order" means the flattened-document order: the current sheet
/// is walked left-to-right, and at each top-level `@import` the imported
/// sheet is harvested *in place* (its declarations would inline at that
/// textual position) before harvesting continues past the import. So a
/// `--x` is harvested at exactly the position its rule lands in the
/// flattened cascade. `BTreeMap::insert` overwrites, making the definition
/// that appears *latest in the flattened document* win — e.g. a top-level
/// `--x` declared after an `@import` overrides the same name from that
/// import, and vice-versa.
///
/// The same depth cap ([`MAX_IMPORT_DEPTH`]) and cycle detection (a
/// per-recursion `visited` set) guard against runaway / cyclic imports —
/// an `@import` loop terminates here exactly as it does in the real parse.
/// This harvest pass uses its OWN `visited`/`depth` (passed explicitly) so
/// it never disturbs the parse pass's [`ImportState`] guards; fetched
/// bodies are shared with the parse pass via `cache`.
fn harvest_custom_properties_recursive(
    src: &str,
    resolver: Option<&dyn AssetResolver>,
    cache: &ImportCache,
    state: &mut PreprocessState,
    visited: &mut HashSet<String>,
    depth: u32,
) {
    let imports = match resolver {
        // No resolver, or out of depth budget: harvest this sheet only and
        // don't descend. (We still must harvest the whole `src` — drop the
        // import refs.)
        Some(_) if depth < MAX_IMPORT_DEPTH => scan_import_urls(src),
        _ => Vec::new(),
    };
    if imports.is_empty() {
        harvest_custom_properties(src, state);
        return;
    }
    let resolver = resolver.expect("imports non-empty implies a resolver");
    // Walk the sheet in textual order: harvest the slice before each
    // import, then recurse into the import, then continue.
    let mut cursor = 0usize;
    for imp in imports {
        // Harvest declarations textually before this `@import`.
        harvest_custom_properties(&src[cursor..imp.at_start], state);
        cursor = imp.url_end;
        // Cycle guard: skip a URL already on this harvest path.
        if !visited.insert(imp.url.clone()) {
            continue;
        }
        if let Some(text) = resolve_cached(cache, resolver, &imp.url) {
            harvest_custom_properties_recursive(
                &text,
                Some(resolver),
                cache,
                state,
                visited,
                depth + 1,
            );
        } else {
            // Failed fetch/decode: pop so a legal sibling re-import of the
            // same URL still gets a chance (mirrors the parse-pass policy).
            visited.remove(&imp.url);
        }
        // Leave the URL in `visited` on success so a transitive cycle
        // further down still trips (matches the parse pass semantics).
    }
    // Harvest the trailing slice after the last import.
    harvest_custom_properties(&src[cursor..], state);
}

/// Rewrite every `var(...)` call in `src` against
/// [`PreprocessState::custom_properties`]. Comments + strings are passed
/// through verbatim; identifier matching of `var` is case-insensitive per
/// CSS Syntax §4.2.
fn substitute_var_calls(src: &str, state: &PreprocessState) -> String {
    let mut out = String::with_capacity(src.len());
    substitute_into(
        src,
        state,
        &mut out,
        0,
        &mut Vec::new(),
        SubstScope::Everywhere,
    );
    out
}

/// Issue 463 — the stylesheet-level pre-pass. Identical to
/// [`substitute_var_calls`] except that `var()` inside a qualified rule's
/// declaration block is left verbatim for the cascade to resolve per
/// element. See [`SubstScope`].
fn substitute_var_calls_outside_rule_bodies(src: &str, state: &PreprocessState) -> String {
    let mut out = String::with_capacity(src.len());
    substitute_into(
        src,
        state,
        &mut out,
        0,
        &mut Vec::new(),
        SubstScope::OutsideQualifiedRuleBodies,
    );
    out
}

/// Issue 463 — resolve every `var()` in one declaration value against an
/// element's cascaded custom-property map.
///
/// This is the computed-value-time entry point: the same substitution
/// machinery the stylesheet pre-pass uses (fallbacks, `var()` chains,
/// [`VAR_RECURSION_LIMIT`] cycle break, [`VAR_INVALID_SENTINEL`] for an
/// unresolvable reference), pointed at a per-element map instead of a
/// stylesheet-global one.
#[must_use]
pub(crate) fn substitute_vars_in_value(
    value: &str,
    custom_properties: &std::collections::BTreeMap<String, String>,
) -> String {
    // The map is cloned into the state carrier rather than borrowed
    // because `PreprocessState` owns its map (it is built incrementally by
    // the harvest pass). Values are small and this runs once per pending
    // declaration, not once per property.
    let state = PreprocessState {
        custom_properties: custom_properties.clone(),
    };
    substitute_var_calls(value, &state)
}

/// Issue 463 — `true` when `text` contains at least one `var()` function
/// call, honouring comments and strings (so `content: "var(--x)"` is
/// **not** a reference).
///
/// The parser uses this to decide whether a declaration must be held as a
/// [`Property::PendingVar`] instead of being typed immediately.
#[must_use]
pub(crate) fn value_contains_var_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        if (b == b'v' || b == b'V')
            && i + 4 <= bytes.len()
            && bytes[i..i + 3].eq_ignore_ascii_case(b"var")
            && bytes[i + 3] == b'('
            && (i == 0 || !is_ident_continue(bytes[i - 1]))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Issue 463 — `true` when substitution left an unresolvable-reference
/// sentinel in the text, i.e. the declaration is **invalid at
/// computed-value time** (CSS Variables 1 §3.2) and the property must fall
/// back to inherited/initial rather than to an earlier declaration.
#[must_use]
pub(crate) fn value_is_var_invalid(text: &str) -> bool {
    text.contains(VAR_INVALID_SENTINEL)
}

/// Issue 463 — parse one already-substituted declaration value into a
/// typed [`Property`], as the qualified-rule declaration parser would
/// have done at parse time.
///
/// Returns `None` when the substituted value does not parse, which per CSS
/// Variables 1 §3.2 is also invalid-at-computed-value-time (the
/// substitution produced something the property's grammar rejects).
#[must_use]
pub(crate) fn reparse_declaration_value(name: &str, value: &str) -> Option<Property> {
    // Each text was within the limit when it was parsed, but substitution
    // may have nested one in another.
    if nests_too_deep(value) {
        return None;
    }
    let mut parser_input = ParserInput::new(value);
    let mut parser = Parser::new(&mut parser_input);
    let name = CowRcStr::from(name.to_owned());
    let property = parse_declaration_value(&name, &mut parser).ok()?;
    parser.expect_exhausted().ok()?;
    Some(property)
}

/// Issue 463 — which parts of a stylesheet the textual `var()` pre-pass is
/// allowed to rewrite.
///
/// Declarations inside a **qualified** rule (`.a { color: var(--c) }`) are
/// no longer substituted here: they survive parsing as
/// [`Property::PendingVar`] and resolve per element at computed-value
/// time, against that element's cascaded custom-property map. Substituting
/// them textually is exactly the bug — one stylesheet-global map means the
/// last `--c` in source order wins for every element in the document.
///
/// Everything **outside** a qualified rule body keeps the pre-463
/// behaviour byte-for-byte, because it has no element to resolve against:
/// `@page` and its margin boxes, `@font-face`, `@color-profile`,
/// `@spot-color`, `@endnotes`, and at-rule preludes. Those resolve against
/// the stylesheet-global harvested map, which for a document that declares
/// its variables once on `:root` — the overwhelmingly common shape — is
/// the same answer per-element resolution would give.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SubstScope {
    /// Rewrite every `var()` encountered. Used when substituting a single
    /// value (the recursive arm, and the computed-value-time entry point).
    Everywhere,
    /// Skip `var()` inside a qualified rule's declaration block; rewrite
    /// everywhere else.
    OutsideQualifiedRuleBodies,
}

/// One open `{ … }` block, tracked by [`SubstScope::OutsideQualifiedRuleBodies`]
/// so the scanner knows whether the declarations it is walking belong to an
/// at-rule (substitute) or a qualified rule (leave for the cascade).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BlockKind {
    /// Body of an at-rule — the prelude started with `@`.
    AtRule,
    /// Body of a qualified rule — a selector prelude.
    QualifiedRule,
}

/// Recursive worker. `seen` is the chain of custom-property names currently
/// mid-substitution — guards against `--a: var(--b); --b: var(--a)`.
fn substitute_into(
    src: &str,
    state: &PreprocessState,
    out: &mut String,
    depth: u32,
    seen: &mut Vec<String>,
    scope: SubstScope,
) {
    if depth >= VAR_RECURSION_LIMIT {
        out.push_str(VAR_INVALID_SENTINEL);
        return;
    }
    let bytes = src.as_bytes();
    let mut i = 0usize;
    // `verbatim_start` tracks the start of an unflushed verbatim run so we
    // can push UTF-8 slices instead of single bytes (the input is &str and
    // therefore valid UTF-8 — byte-by-byte copy would split multi-byte
    // characters and panic when out.push_str is finally called with the
    // joined buffer).
    let mut verbatim_start = 0usize;
    let flush = |out: &mut String, src: &str, start: usize, end: usize| {
        if end > start {
            out.push_str(&src[start..end]);
        }
    };
    // Issue 463 — block stack for `OutsideQualifiedRuleBodies`. `stmt_start`
    // is the byte index where the current prelude began, so an opening `{`
    // can classify the block by looking at the text in front of it.
    let mut blocks: Vec<BlockKind> = Vec::new();
    let mut stmt_start = 0usize;
    let track_blocks = scope == SubstScope::OutsideQualifiedRuleBodies;
    while i < bytes.len() {
        let b = bytes[i];
        if track_blocks {
            match b {
                b'{' => {
                    let prelude = src[stmt_start..i].trim_start();
                    blocks.push(if prelude.starts_with('@') {
                        BlockKind::AtRule
                    } else {
                        BlockKind::QualifiedRule
                    });
                    stmt_start = i + 1;
                    i += 1;
                    continue;
                }
                b'}' => {
                    blocks.pop();
                    stmt_start = i + 1;
                    i += 1;
                    continue;
                }
                b';' => {
                    stmt_start = i + 1;
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }
        // Block comments — copy verbatim.
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        // `var(` — case-insensitive function name.
        if (b == b'v' || b == b'V')
            && i + 4 <= bytes.len()
            && bytes[i..i + 3].eq_ignore_ascii_case(b"var")
            && bytes[i + 3] == b'('
            && (i == 0 || !is_ident_continue(bytes[i - 1]))
        {
            // Issue 463 — inside a qualified rule's body the declaration
            // is left intact for the cascade to resolve per element. Skip
            // past the call verbatim (the whole `var(...)` stays in the
            // output) rather than resolving it here.
            if track_blocks && blocks.last() == Some(&BlockKind::QualifiedRule) {
                let (args_end, _term) = scan_balanced_paren(bytes, i + 4);
                i = (args_end + 1).min(bytes.len());
                continue;
            }
            // Emit the verbatim run up to this `var`.
            flush(out, src, verbatim_start, i);
            let args_start = i + 4;
            let (args_end, _term) = scan_balanced_paren(bytes, args_start);
            let args_slice = &src[args_start..args_end];
            let resolved = resolve_var_args(args_slice, state, depth, seen);
            out.push_str(&resolved);
            i = (args_end + 1).min(bytes.len());
            verbatim_start = i;
            continue;
        }
        i += 1;
    }
    flush(out, src, verbatim_start, bytes.len());
}

/// Scan from `start` until the matching `)` at the same nesting level.
/// Strings / comments are honoured; nested `(`/`[`/`{` are paired.
fn scan_balanced_paren(bytes: &[u8], start: usize) -> (usize, DeclTerminator) {
    let mut i = start;
    let mut depth: u32 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return (i, DeclTerminator::CloseBrace);
                }
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (bytes.len(), DeclTerminator::Eof)
}

/// Split `args` at the first top-level `,` (the comma separating the
/// custom-property name from the fallback). Resolve the lookup; on miss,
/// recurse into the fallback; on miss with no fallback, emit the invalid
/// sentinel so the typed parser drops the declaration.
fn resolve_var_args(
    args: &str,
    state: &PreprocessState,
    depth: u32,
    seen: &mut Vec<String>,
) -> String {
    let bytes = args.as_bytes();
    let mut i = 0usize;
    // Skip leading whitespace.
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    // Read `--ident`.
    let name_start = i;
    if !(i + 2 <= bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-') {
        return VAR_INVALID_SENTINEL.to_owned();
    }
    i += 2;
    while i < bytes.len() && is_ident_continue(bytes[i]) {
        i += 1;
    }
    let name_end = i;
    let name = std::str::from_utf8(&bytes[name_start..name_end])
        .unwrap_or("")
        .to_owned();
    // Skip whitespace.
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let fallback = if i < bytes.len() && bytes[i] == b',' {
        let f_start = i + 1;
        let (f_end, _) = scan_balanced_paren(bytes, f_start);
        Some(args[f_start..f_end].trim().to_owned())
    } else {
        None
    };
    // Lookup. If the chain already contains `name`, treat as cycle → invalid.
    if seen.iter().any(|n| n == &name) {
        return match fallback {
            Some(f) => {
                seen.push(name);
                let mut buf = String::new();
                substitute_into(&f, state, &mut buf, depth + 1, seen, SubstScope::Everywhere);
                seen.pop();
                buf
            }
            None => VAR_INVALID_SENTINEL.to_owned(),
        };
    }
    if let Some(raw) = state.custom_properties.get(&name) {
        // Recurse into the raw value to expand nested var() refs.
        seen.push(name);
        let mut buf = String::new();
        substitute_into(
            raw,
            state,
            &mut buf,
            depth + 1,
            seen,
            SubstScope::Everywhere,
        );
        seen.pop();
        buf
    } else {
        match fallback {
            Some(f) => {
                seen.push(name);
                let mut buf = String::new();
                substitute_into(&f, state, &mut buf, depth + 1, seen, SubstScope::Everywhere);
                seen.pop();
                buf
            }
            None => VAR_INVALID_SENTINEL.to_owned(),
        }
    }
}

/// Issue 180 — parse the value of an HTML `style="..."` attribute as a
/// CSS declaration block. The returned vector is in source order; the
/// caller (cascade pass) stamps the `Origin::Author` + max-specificity
/// keys so inline declarations win over selector-matched author rules
/// per CSS Cascade Level 4 §6.4.2.
///
/// Malformed declarations are dropped (cssparser's per-declaration
/// error recovery); the rest of the block survives. A block that nests
/// deeper than [`MAX_CSS_NESTING`](crate::css::nesting::MAX_CSS_NESTING) is
/// not parsed and yields nothing.
#[must_use]
pub fn parse_inline_style(input: &str) -> Vec<ParsedDeclaration> {
    if nests_too_deep(input) {
        return Vec::new();
    }
    // Issue 463 — no `var()` pre-pass here any more. Inline declarations
    // parse into `Property::PendingVar` / `Property::CustomProperty` and
    // resolve at computed-value time against the element's own cascaded
    // map, exactly like stylesheet declarations. That is what makes
    // `style="color: var(--c)"` see a `--c` inherited from `:root` — the
    // pre-463 pass harvested only the attribute's own text, so an
    // attribute-level `var()` could only ever see a variable declared in
    // the same attribute.
    let mut parser_input = cssparser::ParserInput::new(input);
    let mut parser = cssparser::Parser::new(&mut parser_input);
    let mut decl_handler = DeclHandler;
    let mut out = Vec::new();
    let body =
        cssparser::RuleBodyParser::<_, ParsedDeclaration, ()>::new(&mut parser, &mut decl_handler);
    for decl in body.flatten() {
        out.push(decl);
    }
    out
}

#[must_use]
pub fn parse_stylesheet(input: &str) -> Stylesheet {
    parse_stylesheet_with_resolver(input, None)
}

/// Like [`parse_stylesheet`] but threads an optional
/// [`AssetResolver`] through the parser so `@import` rules can fetch
/// referenced stylesheets and inline them at the import's textual
/// position (CSS Cascade 5 §6).
///
/// Pass `None` to keep the offline-default behaviour: every `@import`
/// is dropped silently. Pass `Some(resolver)` to opt into resolution;
/// per-rule failures (fetch error, UTF-8 decode error, cycle, depth
/// overflow) still drop only the offending import, never the whole
/// stylesheet.
#[must_use]
pub fn parse_stylesheet_with_resolver(
    input: &str,
    resolver: Option<&dyn AssetResolver>,
) -> Stylesheet {
    parse_stylesheets_with_resolver(&[input], resolver)
}

/// Parse several stylesheets that apply together, in order: a document's
/// `<style>` elements and then the caller's sheet. The result is the
/// one [`Stylesheet`] they make: rules concatenated in sheet order, so a
/// later sheet wins a tie, and one custom-property map harvested across
/// all of them, so `var()` in any sheet sees `--x` from any other.
///
/// Each sheet is a top-level sheet of its own, but `@import` bookkeeping
/// spans all of them: one fetch cache and one set of URLs already
/// imported. A URL is therefore included once per call, at its first
/// position, however many sheets import it, exactly as repeated imports
/// within one sheet are. That keeps the parse work bounded by the
/// distinct files, not by the number of sheets that import them. One
/// sheet is exactly [`parse_stylesheet_with_resolver`].
#[must_use]
pub fn parse_stylesheets_with_resolver(
    sheets: &[&str],
    resolver: Option<&dyn AssetResolver>,
) -> Stylesheet {
    // Issue 239 + Issue 392 — substitute `var()` references before
    // cssparser runs. Custom-property *definitions* are stylesheet-GLOBAL
    // (CSS Cascade 5 §3.4): a `--x` declared in any sheet — top-level or
    // any transitively `@import`ed sheet — is visible to `var()` in every
    // sheet. So we harvest the union across ALL sheets FIRST, in document
    // (depth-first, textual) order so the latest definition wins, THEN
    // substitute each sheet against that union. The top-level sheet is
    // substituted here; each imported sheet is substituted inside
    // `parse_import_prelude` against the same `global` map (threaded via
    // `ImportState`). Without this global harvest, var() in an imported
    // sheet would only see that import's own declarations (and a top-level
    // `--x` used in an import would silently fail) — the bug Issue 392 fixes.
    let cache: ImportCache = Rc::new(RefCell::new(std::collections::HashMap::new()));
    let mut global_state = PreprocessState::default();
    let mut harvested = HashSet::new();
    for input in sheets {
        harvest_custom_properties_recursive(
            input,
            resolver,
            &cache,
            &mut global_state,
            &mut harvested,
            0,
        );
    }
    let mut rules = Vec::new();
    let mut font_face_rules = Vec::new();
    let mut page_rules = Vec::new();
    let mut invalid_page_preludes: u32 = 0;
    let mut color_profile_rules = Vec::new();
    let mut spot_color_rules = Vec::new();
    // Issue 109 — last-wins slot for `@endnotes` at-rule.
    let mut endnotes_at_rule: Option<ParsedEndnotesAtRule> = None;
    // Recursive flatten — `@media` (Issue 197) and `@import` both
    // produce nested vectors that must be inlined into the outer rule
    // lists at the rule's textual position. `Qualified` source_order
    // is re-stamped here so the cascade tie-break stays monotonic
    // across the (flattened) whole stylesheet — without this, imported
    // rules would share source_order = 0 and the cascade would be
    // non-deterministic for equal-specificity matches.
    #[allow(clippy::too_many_arguments)]
    fn flatten(
        nested: Vec<TopLevelRule>,
        rules: &mut Vec<Rule>,
        font_face_rules: &mut Vec<FontFaceRule>,
        page_rules: &mut Vec<ParsedPageRule>,
        invalid_page_preludes: &mut u32,
        color_profile_rules: &mut Vec<ParsedColorProfile>,
        spot_color_rules: &mut Vec<ParsedSpotColor>,
        endnotes_at_rule: &mut Option<ParsedEndnotesAtRule>,
    ) {
        for inner in nested {
            match inner {
                TopLevelRule::Qualified(mut rule) => {
                    rule.source_order = rules.len() as u32;
                    rules.push(rule);
                }
                TopLevelRule::FontFace(rule) => font_face_rules.push(rule),
                TopLevelRule::Page(rule) => page_rules.push(*rule),
                TopLevelRule::PageWithInvalidPrelude => {
                    *invalid_page_preludes = invalid_page_preludes.saturating_add(1);
                }
                TopLevelRule::ColorProfile(rule) => color_profile_rules.push(rule),
                TopLevelRule::SpotColor(rule) => spot_color_rules.push(rule),
                TopLevelRule::Endnotes(rule) => *endnotes_at_rule = Some(rule),
                TopLevelRule::Media {
                    apply: inner_apply,
                    nested: inner_nested,
                } => {
                    if inner_apply {
                        flatten(
                            inner_nested,
                            rules,
                            font_face_rules,
                            page_rules,
                            invalid_page_preludes,
                            color_profile_rules,
                            spot_color_rules,
                            endnotes_at_rule,
                        );
                    }
                }
                TopLevelRule::Import {
                    apply: inner_apply,
                    nested: inner_nested,
                } => {
                    if inner_apply {
                        flatten(
                            inner_nested,
                            rules,
                            font_face_rules,
                            page_rules,
                            invalid_page_preludes,
                            color_profile_rules,
                            spot_color_rules,
                            endnotes_at_rule,
                        );
                    }
                }
            }
        }
    }
    // Substitute each sheet against the global union; imported sheets are
    // substituted against the same union inside `parse_import_prelude`.
    // The harvested map is also returned on the `Stylesheet` (the
    // cross-sheet union) for diagnostics + forward-compat. Every sheet's
    // `ImportState` shares the fetch cache and the set of imported URLs.
    let global_custom_properties = Rc::new(global_state.custom_properties.clone());
    let visited = Rc::new(RefCell::new(HashSet::new()));
    let nests_too_deep = Rc::new(Cell::new(false));
    let selector_too_long = Rc::new(Cell::new(false));
    for input in sheets {
        let preprocessed = substitute_var_calls_outside_rule_bodies(input, &global_state);
        let mut state = ImportState::new(resolver);
        state.global_custom_properties = Rc::clone(&global_custom_properties);
        state.cache = Rc::clone(&cache);
        state.visited = Rc::clone(&visited);
        state.nests_too_deep = Rc::clone(&nests_too_deep);
        state.selector_too_long = Rc::clone(&selector_too_long);
        let top_level = parse_top_level_rules(&preprocessed, state);
        flatten(
            top_level,
            &mut rules,
            &mut font_face_rules,
            &mut page_rules,
            &mut invalid_page_preludes,
            &mut color_profile_rules,
            &mut spot_color_rules,
            &mut endnotes_at_rule,
        );
    }
    let custom_properties = global_state.custom_properties;
    Stylesheet {
        rules,
        font_face_rules,
        page_rules,
        invalid_page_preludes,
        color_profile_rules,
        spot_color_rules,
        endnotes_at_rule,
        custom_properties,
        nests_too_deep: nests_too_deep.get(),
        selector_too_long: selector_too_long.get(),
    }
}

// -----------------------------------------------------------------------------
// cssparser parser glue
// -----------------------------------------------------------------------------

/// Maximum `@import` chain depth. Browsers cap at 32–256; we pick a
/// conservative 16 since (a) print stylesheets that legitimately import
/// more than two hops are vanishingly rare and (b) every hop is a
/// synchronous network round trip when the resolver is
/// [`otisk_asset::HttpResolver`]. A `ParseError` is not surfaced — the
/// overflowing import is dropped silently per CSS error-recovery
/// discipline.
const MAX_IMPORT_DEPTH: u32 = 16;

/// Shared parse-time state for `@import` cycle / depth tracking.
///
/// One [`ImportState`] is created per top-level call to
/// [`parse_stylesheet_with_resolver`] and threaded through every nested
/// [`RuleHandler`] (inside `@media`, inside imported stylesheets, …)
/// via `Rc<RefCell<…>>` because `cssparser`'s `StyleSheetParser` borrows
/// the handler mutably and `&mut` would not chain through the
/// recursive parse-call tree.
///
/// `visited` is the per-chain HashSet of URLs already imported on the
/// path from the root stylesheet to here. Per CSS Cascade 5 §6, a
/// cyclic `@import` is a no-op (drop) — we do not surface it as a parse
/// error.
///
/// `resolver` is the asset resolver the caller supplied. `None` means
/// the caller did not opt into resolution; every `@import` URL is
/// dropped silently (matching the default offline behaviour).
struct ImportState<'r> {
    resolver: Option<&'r dyn AssetResolver>,
    visited: Rc<RefCell<HashSet<String>>>,
    depth: u32,
    /// Issue 392 — the stylesheet-GLOBAL custom-property map, harvested
    /// from the top-level sheet PLUS every transitively imported sheet
    /// before any substitution runs (see
    /// [`harvest_custom_properties_recursive`]). `var()` in an imported
    /// sheet resolves against this union, not against the import's own
    /// declarations only. Shared via `Rc` so it threads cheaply through
    /// the recursive parse-call tree.
    global_custom_properties: Rc<std::collections::BTreeMap<String, String>>,
    /// Issue 392 — shared cache of resolved `@import` bodies, populated by
    /// the harvest pre-pass so the parse pass reuses each fetch instead of
    /// hitting the resolver a second time (every hop is a synchronous
    /// network round trip under [`otisk_asset::HttpResolver`]).
    cache: ImportCache,
    /// Set when any sheet of the call nests too deep to parse. Shared by
    /// every state of the call; see [`Stylesheet::nests_too_deep`].
    nests_too_deep: Rc<Cell<bool>>,
    /// The same for [`Stylesheet::selector_too_long`].
    selector_too_long: Rc<Cell<bool>>,
}

impl<'r> ImportState<'r> {
    fn new(resolver: Option<&'r dyn AssetResolver>) -> Self {
        Self {
            resolver,
            visited: Rc::new(RefCell::new(HashSet::new())),
            depth: 0,
            global_custom_properties: Rc::new(std::collections::BTreeMap::new()),
            cache: Rc::new(RefCell::new(std::collections::HashMap::new())),
            nests_too_deep: Rc::new(Cell::new(false)),
            selector_too_long: Rc::new(Cell::new(false)),
        }
    }

    /// Child state for parsing an imported stylesheet: same resolver,
    /// same visited set (shared via `Rc::clone`), `depth + 1`. The
    /// global custom-property map + fetch cache are shared unchanged —
    /// both were already populated across all sheets before parsing began.
    fn child(&self) -> Self {
        Self {
            resolver: self.resolver,
            visited: Rc::clone(&self.visited),
            depth: self.depth + 1,
            global_custom_properties: Rc::clone(&self.global_custom_properties),
            cache: Rc::clone(&self.cache),
            nests_too_deep: Rc::clone(&self.nests_too_deep),
            selector_too_long: Rc::clone(&self.selector_too_long),
        }
    }
}

/// `RuleHandler` is the `QualifiedRuleParser` + `AtRuleParser` impl that
/// `StyleSheetParser` drives. It carries the [`ImportState`] so the
/// `@import` branch can fetch + recursively parse referenced
/// stylesheets without losing cycle / depth tracking across nested
/// `@media` blocks and imported sheets.
struct RuleHandler<'r> {
    imports: ImportState<'r>,
}

impl<'r> RuleHandler<'r> {
    fn new(imports: ImportState<'r>) -> Self {
        Self { imports }
    }
}

/// Marker carried from `parse_prelude` to `parse_block` so the at-rule
/// handler knows which at-rule it is processing. Issue 34 added the
/// `Page` variant; Issue 50 promoted it to carry the parsed
/// [`PageSelector`] (or an invalid-prelude marker).
enum AtRuleKind {
    FontFace,
    /// `@page <selector>?` — Issue 34 + Issue 50. The carried
    /// [`PageSelector`] tells `parse_block` which page subset the
    /// rule's body applies to; the body parser is the same regardless.
    Page(Option<String>, PageSelector),
    /// `@page` with a prelude the parser couldn't classify into a
    /// supported selector (named pages, `:blank`, `:nth-child(...)`,
    /// arbitrary tokens). `parse_block` still consumes the body so the
    /// outer `cssparser` iterator doesn't fall off the rails, but the
    /// rule is dropped and counted into
    /// [`Stylesheet::invalid_page_preludes`].
    PageInvalidPrelude,
    /// Issue 72 — `@color-profile <name>`. The carried `name` is the
    /// bare custom-ident (with the leading `--` stripped); body parsing
    /// resumes inside [`parse_color_profile_block`].
    ColorProfile(String),
    /// Issue 72 — `@color-profile` whose prelude (the part before `{`)
    /// the parser refused (missing name, wrong shape, …). `parse_block`
    /// still drains the body so the outer iterator doesn't desync, but
    /// nothing is registered.
    ColorProfileInvalid,
    /// Issue 76 — `@spot-color <name>`. The carried `name` is the bare
    /// custom-ident (with the leading `--` stripped); body parsing
    /// resumes inside [`parse_spot_color_block`].
    SpotColor(String),
    /// Issue 76 — `@spot-color` whose prelude the parser refused.
    SpotColorInvalid,
    /// Issue 109 — top-level `@endnotes { … }`. Prelude is empty
    /// (no selectors); body parsing resumes inside
    /// [`parse_endnotes_at_rule_block`].
    Endnotes,
    /// Issue 197 — `@media <query> { … }`. The carried `apply` flag
    /// is `true` for `print` / `all` queries (and any query
    /// containing the `print` keyword) and `false` for `screen` /
    /// `speech` / unrecognised. When `true`, the nested rules cascade
    /// alongside top-level rules; when `false`, the entire body is
    /// dropped.
    Media {
        apply: bool,
    },
    /// `@import <url> [<media-query-list>]?;`. The fetched + parsed
    /// rules live in `nested`; `apply` mirrors `Media.apply` for the
    /// optional media-query list. `@import` carries no `{ … }` block,
    /// so cssparser will route this to `rule_without_block` rather than
    /// `parse_block`.
    Import {
        apply: bool,
        nested: Vec<TopLevelRule>,
    },
}

impl<'i, 'r> QualifiedRuleParser<'i> for RuleHandler<'r> {
    type Prelude = SelectorList<GsSelectorImpl>;
    type QualifiedRule = TopLevelRule;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        // Lift the selectors error into the same `ParseError<(), ()>`
        // surface cssparser expects. Detail is dropped because Issue
        // 26 owns diagnostics; here we just need to refuse the rule.
        let invalid = |location| ParseError {
            kind: cssparser::ParseErrorKind::Basic(BasicParseErrorKind::QualifiedRuleInvalid),
            location,
        };
        let selectors = SelectorList::parse(&GsParser, input, ParseRelative::No)
            .map_err(|e| invalid(e.location))?;
        if has_too_many_combinators(&selectors) {
            self.imports.selector_too_long.set(true);
            return Err(invalid(input.current_source_location()));
        }
        Ok(selectors)
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::QualifiedRule, ParseError<'i, Self::Error>> {
        let mut decl_handler = DeclHandler;
        let mut decls = Vec::new();
        let parser_body = RuleBodyParser::<_, ParsedDeclaration, ()>::new(input, &mut decl_handler);
        for decl in parser_body.flatten() {
            // Malformed declarations are dropped by `flatten()` — same
            // CSS error-recovery policy as the rule layer above.
            decls.push(decl);
        }
        Ok(TopLevelRule::Qualified(Rule {
            selectors: prelude,
            declarations: decls,
            source_order: 0, // stamped by `parse_stylesheet`
        }))
    }
}

impl<'i, 'r> AtRuleParser<'i> for RuleHandler<'r> {
    type Prelude = AtRuleKind;
    type AtRule = TopLevelRule;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        if name.eq_ignore_ascii_case("import") {
            // CSS Cascade 5 §6 — `@import <url> [<layer-name> | layer]?
            // [<supports-condition>]? [<media-query-list>]? ;`. v1
            // recognises the URL + optional media list; `layer(...)`
            // and `supports(...)` preludes are accepted then ignored
            // (the import still applies unconditionally, which is the
            // browser fallback when those features are absent).
            //
            // Errors at any layer (URL parse, fetch, recursive parse,
            // depth overflow, cycle) are not surfaced: per CSS error
            // recovery the offending import is dropped silently and
            // the rest of the stylesheet parses normally. Concretely,
            // we still return `Ok(AtRuleKind::Import { ... })` so
            // cssparser's `rule_without_block` fires and the outer
            // iterator doesn't desync — we just hand back an empty
            // `nested` vec.
            let (apply, nested) = parse_import_prelude(input, &self.imports);
            Ok(AtRuleKind::Import { apply, nested })
        } else if name.eq_ignore_ascii_case("font-face") {
            // `@font-face` takes no prelude — anything before `{` is
            // a parse error per CSS Fonts 4 §4.
            input.expect_exhausted()?;
            Ok(AtRuleKind::FontFace)
        } else if name.eq_ignore_ascii_case("color-profile") {
            // Issue 72 — `@color-profile <name>` takes a single
            // custom-ident prelude. Per CSS Color 5 §10.1 the name is
            // either a `<dashed-ident>` (recommended; `--press`) or one
            // of the spec-defined keywords (`device-cmyk` reserves
            // sRGB/etc. in the spec, but we accept any plain ident too
            // for forward compatibility). The bare name (sans the
            // leading `--`) is what `color(…)` references key on.
            let kind = parse_color_profile_prelude(input);
            while input.next().is_ok() {}
            Ok(kind)
        } else if name.eq_ignore_ascii_case("spot-color") {
            // Issue 76 — `@spot-color <name>` mirrors `@color-profile`
            // shape: one custom-ident prelude, body of descriptors.
            let kind = parse_spot_color_prelude(input);
            while input.next().is_ok() {}
            Ok(kind)
        } else if name.eq_ignore_ascii_case("media") {
            // Issue 197 — `@media <query> { … }`. We're a print
            // engine, so `print` and `all` queries apply; everything
            // else (`screen`, `speech`, …) drops. The query grammar
            // is more complex (`@media print and (color)`), but the
            // simple-keyword form covers every Prince sample.
            let apply = parse_media_query_apply(input);
            // Consume any remaining prelude tokens so cssparser
            // doesn't choke on the body.
            while input.next().is_ok() {}
            Ok(AtRuleKind::Media { apply })
        } else if name.eq_ignore_ascii_case("endnotes") {
            // Issue 109 — `@endnotes { … }` takes no prelude. Anything
            // before `{` is a parse error per CSS GCPM 3 §6; drain the
            // tokens and accept the bare form only.
            input.expect_exhausted()?;
            Ok(AtRuleKind::Endnotes)
        } else if name.eq_ignore_ascii_case("page") {
            // `@page` allows an optional page-selector list. Issue 50
            // honours the three pseudo-class selectors per CSS Paged
            // Media 3 §3.4:
            //
            //   `@page { ... }`        → PageSelector::Default
            //   `@page :first { ... }` → PageSelector::First
            //   `@page :left { ... }`  → PageSelector::Left
            //   `@page :right { ... }` → PageSelector::Right
            //
            // Everything else — named pages, `:blank`, `:nth-child(...)`,
            // arbitrary tokens — is unsupported in Phase 3 (named
            // pages + `:blank` are Phase 4). For those we still consume
            // the remaining tokens so cssparser doesn't choke on the
            // body, but we hand back `PageInvalidPrelude` so the rule
            // is dropped and the diagnostic surface fires.
            let kind = parse_page_prelude(input);
            // Drain anything we didn't consume — multi-token preludes
            // we recognised already consumed their tokens individually,
            // but the parser shouldn't trip if we leave the input
            // pointer mid-stream.
            while input.next().is_ok() {}
            Ok(kind)
        } else {
            // Unrecognised at-rule — let cssparser skip it.
            Err(input.new_error(BasicParseErrorKind::AtRuleInvalid(name)))
        }
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        match prelude {
            AtRuleKind::FontFace => parse_font_face_block(input)
                .map(TopLevelRule::FontFace)
                .map_err(|()| input.new_error(BasicParseErrorKind::AtRuleBodyInvalid)),
            AtRuleKind::Page(name, selector) => {
                let mut rule = parse_page_block(input);
                rule.selector = selector;
                rule.name = name;
                Ok(TopLevelRule::Page(Box::new(rule)))
            }
            AtRuleKind::PageInvalidPrelude => {
                // Still parse + drop the body so the outer iterator
                // doesn't fall off the rails — same CSS error-recovery
                // discipline as a malformed `@font-face`. The diagnostic
                // surface fires from the `invalid_page_preludes`
                // counter on the stylesheet.
                let _ = parse_page_block(input);
                Ok(TopLevelRule::PageWithInvalidPrelude)
            }
            AtRuleKind::ColorProfile(name) => parse_color_profile_block(input, name)
                .map(TopLevelRule::ColorProfile)
                .map_err(|()| input.new_error(BasicParseErrorKind::AtRuleBodyInvalid)),
            AtRuleKind::ColorProfileInvalid => {
                // Drain the body and drop the rule. The cssparser
                // iterator only forwards `Result::Ok` items to
                // [`parse_stylesheet`], so producing an `Err` here is
                // the cleanest way to suppress the rule entirely.
                let _ = parse_color_profile_block(input, String::new());
                Err(input.new_error(BasicParseErrorKind::AtRuleBodyInvalid))
            }
            AtRuleKind::SpotColor(name) => parse_spot_color_block(input, name)
                .map(TopLevelRule::SpotColor)
                .map_err(|()| input.new_error(BasicParseErrorKind::AtRuleBodyInvalid)),
            AtRuleKind::SpotColorInvalid => {
                let _ = parse_spot_color_block(input, String::new());
                Err(input.new_error(BasicParseErrorKind::AtRuleBodyInvalid))
            }
            AtRuleKind::Endnotes => Ok(TopLevelRule::Endnotes(parse_endnotes_at_rule_block(input))),
            AtRuleKind::Media { apply } => {
                // Issue 197 — parse the body as a nested stylesheet
                // block. Whether `apply` is true or false, we still
                // consume the body so the outer iterator doesn't
                // desync; the dispatch site below drops the nested
                // rules when `apply` is false.
                let child_state = ImportState {
                    resolver: self.imports.resolver,
                    visited: Rc::clone(&self.imports.visited),
                    depth: self.imports.depth,
                    global_custom_properties: Rc::clone(&self.imports.global_custom_properties),
                    cache: Rc::clone(&self.imports.cache),
                    nests_too_deep: Rc::clone(&self.imports.nests_too_deep),
                    selector_too_long: Rc::clone(&self.imports.selector_too_long),
                };
                let mut handler = RuleHandler::new(child_state);
                let parser_body = StyleSheetParser::new(input, &mut handler);
                let nested: Vec<TopLevelRule> = parser_body.flatten().collect();
                Ok(TopLevelRule::Media { apply, nested })
            }
            AtRuleKind::Import { .. } => {
                // `@import` is a block-less at-rule; cssparser routes
                // it through `rule_without_block` instead. If we end
                // up here something inside the stylesheet wrote
                // `@import url(...) { ... }` which is an author bug:
                // CSS error recovery says drop the rule.
                Err(input.new_error(BasicParseErrorKind::AtRuleBodyInvalid))
            }
        }
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        match prelude {
            AtRuleKind::Import { apply, nested } => Ok(TopLevelRule::Import { apply, nested }),
            // No other at-rule we recognise is block-less. cssparser
            // only invokes this when the input ended with `;` after
            // the prelude; for the rest (font-face, page, media, …)
            // that is a syntax error per the corresponding spec, so
            // signal "ignore the rule" via `Err(())`.
            _ => Err(()),
        }
    }
}

/// `DeclarationParser` for property declarations inside a qualified rule.
struct DeclHandler;

impl<'i> DeclarationParser<'i> for DeclHandler {
    type Declaration = ParsedDeclaration;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        // Issue 463 — the declaration's value text is captured alongside
        // the typed parse so a `var()`-carrying value can be held for
        // computed-value time. `parse_until_before` consumes up to the
        // `!important` bang whatever the closure does, so `slice_from` is
        // a complete O(1) view of the value afterwards; the typed parse
        // still runs exactly once, on the same tokens as before.
        let value_start = input.position();
        let typed = input.parse_until_before(Delimiter::Bang, |value| {
            let property = parse_declaration_value(&name, value)?;
            // Trailing junk after the value makes the whole declaration
            // invalid per CSS Syntax §5.4.5.
            value.expect_exhausted()?;
            Ok::<_, ParseError<'i, ()>>(property)
        });
        let raw = input.slice_from(value_start);
        let important = input.try_parse(cssparser::parse_important).is_ok();
        input.expect_exhausted()?;

        let property = if is_custom_property_name(&name) {
            // Custom properties accept essentially any token sequence
            // (CSS Variables 1 §2) — there is no typed grammar to fail,
            // and the value is kept verbatim for substitution.
            Property::CustomProperty {
                name: AtomString::from(name.as_ref()),
                value: raw.trim().to_owned(),
            }
        } else if value_contains_var_call(raw) {
            // Pending-substitution value: the typed parse above is
            // meaningless (it saw an unresolved `var()`), so discard it
            // and re-parse per element once the variables are known.
            Property::PendingVar {
                name: AtomString::from(ascii_lower(&name).as_str()),
                value: raw.trim().to_owned(),
            }
        } else {
            typed?
        };

        Ok(ParsedDeclaration {
            property,
            important,
            source_offset: start.position().byte_index() as u32,
        })
    }
}

impl<'i> AtRuleParser<'i> for DeclHandler {
    type Prelude = ();
    type AtRule = ParsedDeclaration;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for DeclHandler {
    type Prelude = ();
    type QualifiedRule = ParsedDeclaration;
    type Error = ();
    // Nested qualified rules (CSS Nesting) are not Phase 1.
}

impl<'i> RuleBodyItemParser<'i, ParsedDeclaration, ()> for DeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

// -----------------------------------------------------------------------------
// Property dispatch
// -----------------------------------------------------------------------------

/// The value of a declaration in a style rule. A CSS-wide keyword
/// (`inherit` / `initial` / `unset`) as the whole value of a property the
/// engine models becomes [`Property::CssWide`], resolved per element in
/// the compute pass; every other value goes through the property's own
/// grammar in [`parse_property`].
fn parse_declaration_value<'i, 't>(
    name: &CowRcStr<'i>,
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    let css_wide = input.try_parse(|i| {
        let keyword = parse_css_wide_ident(i)?;
        i.expect_exhausted()?;
        match crate::property_table::canonical_name(ascii_lower(name).as_str()) {
            Some(name) => Ok(Property::CssWide { name, keyword }),
            None => Err(i.new_custom_error::<_, ()>(())),
        }
    });
    match css_wide {
        Ok(property) => Ok(property),
        Err(_) => parse_property(name, input),
    }
}

/// [`parse_property`] on its own, without the CSS-wide keyword check in
/// [`parse_declaration_value`], so the guard tests can see which variant a
/// property name's own grammar produces.
#[cfg(test)]
pub(crate) fn parse_with_property_grammar(name: &str, value: &str) -> Option<Property> {
    let mut parser_input = ParserInput::new(value);
    let mut parser = Parser::new(&mut parser_input);
    let name = CowRcStr::from(name.to_owned());
    let property = parse_property(&name, &mut parser).ok()?;
    parser.expect_exhausted().ok()?;
    Some(property)
}

/// Dispatch on the property name (case-insensitive ASCII per CSS Syntax
/// §4.2). Each branch consumes the value tokens and returns the
/// appropriate [`Property`] variant. An unknown name falls through to
/// [`Property::Unknown`] which records the raw text via
/// [`read_raw_value`].
fn parse_property<'i, 't>(
    name: &CowRcStr<'i>,
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    let lower = ascii_lower(name);
    // Issue 368 — calc() on an out-of-scope property. The length-shaped
    // properties resolve calc through `parse_length_value`; any *other*
    // property whose value is a bare `calc(...)` would otherwise either
    // fail its typed parser and drop silently, or land as
    // `Property::Unknown`. Detect that case up front and record a
    // `CalcUnsupported` marker so the pipeline can warn (W0027) instead
    // of dropping in silence. The probe is a non-consuming `try_parse`,
    // so in-scope properties fall straight through to their own parser.
    if !calc_in_scope(lower.as_str()) && value_is_bare_calc(input) {
        return Ok(Property::CalcUnsupported {
            name: AtomString::from(lower.as_str()),
        });
    }
    Ok(match lower.as_str() {
        "color" => Property::Color(parse_color_value(input)?),
        "background-color" => Property::BackgroundColor(parse_color_value(input)?),
        // Issue 407 — see the `border-width` / `border-style` arms.
        "border-color" => parse_border_color_four_sided(input)?,

        // Issue 408 — `font-size` accepts only a non-negative
        // `<length-percentage>` (CSS Fonts 4 §3.5); a negative
        // declaration is a parse error that drops, so the cascade falls
        // through to the prior valid value (Issue-364 pattern).
        "font-size" => Property::FontSize(parse_nonneg_length_value(input, true)?),
        "font-family" => Property::FontFamily(parse_font_family_value(input)?),
        "font-weight" => Property::FontWeight(parse_font_weight_value(input)?),
        // Issue 186 — `font` shorthand (CSS Fonts 4 §3.2). Parses left
        // to right: optional style / variant / weight / stretch idents,
        // required size with optional /line-height, required family.
        "font" => Property::Font(parse_font_shorthand(input)?),

        "padding" => parse_padding_shorthand(input)?,
        "padding-top" => Property::PaddingTop(parse_nonneg_length_value(input, true)?),
        "padding-right" => Property::PaddingRight(parse_nonneg_length_value(input, true)?),
        "padding-bottom" => Property::PaddingBottom(parse_nonneg_length_value(input, true)?),
        "padding-left" => Property::PaddingLeft(parse_nonneg_length_value(input, true)?),

        "margin" => parse_margin_shorthand(input)?,
        "margin-top" => Property::MarginTop(parse_length_or_auto_value(input)?),
        "margin-right" => Property::MarginRight(parse_length_or_auto_value(input)?),
        "margin-bottom" => Property::MarginBottom(parse_length_or_auto_value(input)?),
        "margin-left" => Property::MarginLeft(parse_length_or_auto_value(input)?),

        // Issue 216 — CSS Logical Properties 1 §4 singular logical
        // longhands for `margin` / `padding`. v1 hardcodes the
        // `writing-mode: horizontal-tb; direction: ltr` mapping per the
        // simplification documented in the issue: `block-start → top`,
        // `block-end → bottom`, `inline-start → left`,
        // `inline-end → right`. Source declarations targeting any
        // other writing mode / direction land on the wrong physical
        // edge until a dynamic per-element resolver lands; tracking
        // the limitation here keeps the parser dispatch a single key
        // (no new Property variants for the longhands) and the
        // cascade / compute pass unchanged.
        "margin-block-start" => Property::MarginTop(parse_length_or_auto_value(input)?),
        "margin-block-end" => Property::MarginBottom(parse_length_or_auto_value(input)?),
        "margin-inline-start" => Property::MarginLeft(parse_length_or_auto_value(input)?),
        "margin-inline-end" => Property::MarginRight(parse_length_or_auto_value(input)?),
        "padding-block-start" => Property::PaddingTop(parse_nonneg_length_value(input, true)?),
        "padding-block-end" => Property::PaddingBottom(parse_nonneg_length_value(input, true)?),
        "padding-inline-start" => Property::PaddingLeft(parse_nonneg_length_value(input, true)?),
        "padding-inline-end" => Property::PaddingRight(parse_nonneg_length_value(input, true)?),

        // Issue 216 — 2-value logical shorthands. Per CSS Logical
        // Properties 1 §4, `margin-block: 1pt 2pt` is shorthand for
        // `margin-block-start: 1pt; margin-block-end: 2pt`; a single
        // value applies to both edges. The cascade carries the pair
        // through and writes both physical edges at compute time.
        "margin-block" => Property::MarginBlock(parse_logical_pair_length_or_auto(input)?),
        "margin-inline" => Property::MarginInline(parse_logical_pair_length_or_auto(input)?),
        "padding-block" => Property::PaddingBlock(parse_logical_pair_length(input)?),
        "padding-inline" => Property::PaddingInline(parse_logical_pair_length(input)?),

        "width" => Property::Width(parse_nonneg_length_or_auto_value(input)?),
        "height" => Property::Height(parse_nonneg_length_or_auto_value(input)?),

        // Issue 217 — CSS Sizing 4 logical sizing aliases. Same v1
        // simplification as Issue 216's `margin-block-*` / `inset-*`:
        // hardcode `writing-mode: horizontal-tb; direction: ltr` so
        // `block-size` resolves to `height` and `inline-size` resolves
        // to `width`. Authors targeting `writing-mode: vertical-rl`
        // (etc.) would expect `block-size` to drive the physical
        // *width* — but no Prince sample / visual regression fixture
        // exercises vertical writing modes for sized boxes, so the
        // axes are fixed at parse time (no new Property variant)
        // until a per-element writing-mode resolver lands.
        "block-size" => Property::Height(parse_nonneg_length_or_auto_value(input)?),
        "inline-size" => Property::Width(parse_nonneg_length_or_auto_value(input)?),

        // Issue 407 — `border` parses as a typed shorthand at parse time
        // (same `<line-width> || <line-style> || <color>` grammar as
        // `border-top`). The pre-407 raw-string capture consumed the
        // `!important` tokens into the string (the cascade never saw
        // the priority) and broke `border: inherit`.
        "border" => Property::Border(parse_border_side_shorthand(input)?),
        // Issue 407 — `border-width` / `border-style` (and
        // `border-color` below) accept the full CSS 2.1 §8.5 1–4 value
        // grammar, expanded to `[top, right, bottom, left]` via
        // `expand_four_sides`. `border-width` components also accept
        // the named widths `thin` / `medium` / `thick` (pre-407 the
        // four-sided form rejected keywords and any 2–4 value list).
        "border-width" => parse_border_width_four_sided(input)?,
        "border-style" => parse_border_style_four_sided(input)?,
        // Issue 61 — per-side `border-*` shorthand. Order is
        // unconstrained per CSS 2.1 §8.5: `border-top: 1pt solid red`
        // and `border-top: red solid 1pt` both parse identically.
        "border-top" => Property::BorderTop(parse_border_side_shorthand(input)?),
        "border-right" => Property::BorderRight(parse_border_side_shorthand(input)?),
        "border-bottom" => Property::BorderBottom(parse_border_side_shorthand(input)?),
        "border-left" => Property::BorderLeft(parse_border_side_shorthand(input)?),

        // Issue 202 — `border-{top,right,bottom,left}-color` longhands
        // (CSS Borders 4). Each accepts the same `<color>` grammar as
        // `border-color` but writes only the named edge.
        "border-top-color" => Property::BorderTopColor(parse_color_value(input)?),
        "border-right-color" => Property::BorderRightColor(parse_color_value(input)?),
        "border-bottom-color" => Property::BorderBottomColor(parse_color_value(input)?),
        "border-left-color" => Property::BorderLeftColor(parse_color_value(input)?),

        // Issue 203 — `border-{top,right,bottom,left}-style` longhands
        // (CSS Borders 4 §3.1). `parse_ident_or_keyword` carries the
        // keyword as a `CssValue::Ident` so the compute pass can reuse
        // `parse_border_style(name)` and CSS-wide keywords route
        // through the shared classifier. (The four-sided `border-style`
        // moved to the typed 1–4 value grammar in Issue 407.)
        "border-top-style" => Property::BorderTopStyle(parse_ident_or_keyword(input)?),
        "border-right-style" => Property::BorderRightStyle(parse_ident_or_keyword(input)?),
        "border-bottom-style" => Property::BorderBottomStyle(parse_ident_or_keyword(input)?),
        "border-left-style" => Property::BorderLeftStyle(parse_ident_or_keyword(input)?),

        // Issue 204 — `border-{top,right,bottom,left}-width` longhands
        // (CSS Borders 4 §3.2). Accepts `<length>` or the named widths
        // `thin` / `medium` / `thick`; the compute pass resolves the
        // [`LengthValue`] to points via `resolve_pt` alongside the
        // four-sided `border-width` longhand.
        "border-top-width" => Property::BorderTopWidth(parse_border_width_value(input)?),
        "border-right-width" => Property::BorderRightWidth(parse_border_width_value(input)?),
        "border-bottom-width" => Property::BorderBottomWidth(parse_border_width_value(input)?),
        "border-left-width" => Property::BorderLeftWidth(parse_border_width_value(input)?),

        // Issue 235 — CSS Logical Properties 1 §4.3 — per-edge
        // `border-{block,inline}-{start,end}` shorthands route DIRECTLY
        // to their physical-side `Property::Border{Top,Bottom,Left,Right}`
        // equivalent at parse time. Same v1 hardcoded
        // `horizontal-tb` + `ltr` mapping as Issue 216:
        // `block-start → top`, `block-end → bottom`,
        // `inline-start → left`, `inline-end → right`. Source
        // declarations targeting another writing mode / direction land
        // on the wrong physical edge until per-element resolution lands.
        "border-block-start" => Property::BorderTop(parse_border_side_shorthand(input)?),
        "border-block-end" => Property::BorderBottom(parse_border_side_shorthand(input)?),
        "border-inline-start" => Property::BorderLeft(parse_border_side_shorthand(input)?),
        "border-inline-end" => Property::BorderRight(parse_border_side_shorthand(input)?),

        // Issue 235 — per-edge color / style / width longhands for the
        // logical sides (CSS Logical Properties 1 §4.2). All twelve
        // alias to existing physical Property variants under the v1
        // mapping documented above.
        "border-block-start-color" => Property::BorderTopColor(parse_color_value(input)?),
        "border-block-end-color" => Property::BorderBottomColor(parse_color_value(input)?),
        "border-inline-start-color" => Property::BorderLeftColor(parse_color_value(input)?),
        "border-inline-end-color" => Property::BorderRightColor(parse_color_value(input)?),
        "border-block-start-style" => Property::BorderTopStyle(parse_ident_or_keyword(input)?),
        "border-block-end-style" => Property::BorderBottomStyle(parse_ident_or_keyword(input)?),
        "border-inline-start-style" => Property::BorderLeftStyle(parse_ident_or_keyword(input)?),
        "border-inline-end-style" => Property::BorderRightStyle(parse_ident_or_keyword(input)?),
        "border-block-start-width" => Property::BorderTopWidth(parse_border_width_value(input)?),
        "border-block-end-width" => Property::BorderBottomWidth(parse_border_width_value(input)?),
        "border-inline-start-width" => Property::BorderLeftWidth(parse_border_width_value(input)?),
        "border-inline-end-width" => Property::BorderRightWidth(parse_border_width_value(input)?),

        // Issue 235 — 2-edge axis shorthand (CSS Logical Properties 1
        // §4.3). v1 single-value form: the parsed `BorderShorthand`
        // applies uniformly to both covered physical edges (block →
        // top + bottom, inline → left + right under the v1
        // horizontal-tb + ltr mapping). The optional per-edge two-value
        // form is a follow-up; the parser still accepts the existing
        // value grammar so a single declaration's tokens flow as one
        // shorthand without splitting.
        "border-block" => Property::BorderBlock(parse_border_side_shorthand(input)?),
        "border-inline" => Property::BorderInline(parse_border_side_shorthand(input)?),

        // Issue 208 — `outline` shorthand + four longhands (CSS UI 4 §3).
        // The shorthand grammar mirrors `border-*` per-side shorthand
        // (`<color> || <style> || <width>` in any order); the apply pass
        // also resets `outline-offset` to its initial `0` per CSS Cascade
        // 4 §3.4.3.
        "outline" => Property::Outline(parse_outline_shorthand(input)?),
        "outline-color" => Property::OutlineColor(parse_outline_color_value(input)?),
        "outline-style" => Property::OutlineStyle(parse_outline_style_value(input)?),
        "outline-width" => Property::OutlineWidth(parse_border_width_value(input)?),
        "outline-offset" => Property::OutlineOffset(parse_outline_offset_value(input)?),

        // Issue 228 — `border-image` shorthand + five longhands (CSS
        // Backgrounds 4 §6). v1 ships parser + cascade only; the
        // 9-slice rasterising emit (load source, slice into 9 regions,
        // tile / stretch / round / space each edge, optional centre
        // fill) is deferred — see the issue commit body.
        "border-image" => Property::BorderImage(parse_border_image_shorthand(input)?),
        "border-image-source" => {
            Property::BorderImageSource(parse_border_image_source_value(input)?)
        }
        "border-image-slice" => Property::BorderImageSlice(parse_border_image_slice_value(input)?),
        "border-image-width" => Property::BorderImageWidth(parse_border_image_width_value(input)?),
        "border-image-outset" => {
            Property::BorderImageOutset(parse_border_image_outset_value(input)?)
        }
        "border-image-repeat" => {
            Property::BorderImageRepeat(parse_border_image_repeat_value(input)?)
        }

        // Issue 218 — `list-style` shorthand + three longhands (CSS
        // Lists 3 §3). v1 ships parser + cascade only; marker emit is
        // deferred so the wasm_parity `nested_list_counters` fixture
        // (which contains `<ol>` / `<li>`) stays byte-identical against
        // the pre-Issue-218 baseline.
        "list-style" => Property::ListStyle(parse_list_style_shorthand(input)?),
        "list-style-type" => Property::ListStyleType(parse_list_style_type_value(input)?),
        "list-style-position" => {
            Property::ListStylePosition(parse_list_style_position_value(input)?)
        }
        "list-style-image" => Property::ListStyleImage(parse_list_style_image_value(input)?),

        "display" => Property::Display(parse_display_value(input)?),
        "white-space" => Property::WhiteSpace(parse_white_space_value(input)?),
        // Issue 182 — `text-decoration` shorthand keeps the legacy
        // single-`Property` lowering (the cascade arm writes the line
        // bitfield directly). The Issue 206 longhands sit alongside it
        // as distinct `Property` variants so a per-longhand declaration
        // never silently overwrites the other sub-fields the shorthand
        // also touches.
        "text-decoration" => Property::TextDecoration(parse_text_decoration_line_value(input)?),
        // Issue 206 — `text-decoration-line` longhand (CSS Text
        // Decoration 4 §2.1). Distinct from the shorthand so a sole
        // line declaration doesn't reset colour/style/thickness.
        "text-decoration-line" => {
            Property::TextDecorationLine(parse_text_decoration_line_value(input)?)
        }
        // Issue 206 — `text-decoration-color` longhand (§2.3). `<color>`;
        // initial value `currentColor` resolves against the cascaded
        // `color` at apply time.
        "text-decoration-color" => Property::TextDecorationColor(parse_color_value(input)?),
        // Issue 206 — `text-decoration-style` longhand (§2.2). Keyword
        // value; `wavy` parses but the PDF emit pass collapses it to
        // `solid` (see [`TextDecorationStyleValue::Wavy`]).
        "text-decoration-style" => {
            Property::TextDecorationStyle(parse_text_decoration_style_value(input)?)
        }
        // Issue 206 — `text-decoration-thickness` longhand (§3).
        // `auto | from-font | <length> | <percentage>`. Carried as a
        // `CssValue` so the compute pass resolves `em` / `%` against
        // the cascaded `font-size` alongside every other length on
        // the cascade.
        "text-decoration-thickness" => {
            Property::TextDecorationThickness(parse_text_decoration_thickness_value(input)?)
        }

        // Issue 227 — `text-underline-offset` (CSS Text Decoration 4
        // §5.1). `auto | <length> | <percentage>`. Stored as a
        // [`CssValue`] so the compute pass resolves `em` / `%` against
        // the cascaded `font-size` alongside every other length
        // property; `auto` collapses to the `KeywordValue::Auto`
        // sentinel.
        "text-underline-offset" => {
            Property::TextUnderlineOffset(parse_text_underline_offset_value(input)?)
        }
        // Issue 227 — `text-underline-position` (§5.2). Keyword-only.
        // The grammar admits `under` combined with `left | right`; v1
        // accepts the keyword sequence but stores only the first
        // recognised keyword (a future emit pass can widen the
        // representation without a parser break).
        "text-underline-position" => {
            Property::TextUnderlinePosition(parse_text_underline_position_value(input)?)
        }
        // Issue 227 — `text-decoration-skip-ink` (§5.3). `auto | all |
        // none` keyword grammar.
        "text-decoration-skip-ink" => {
            Property::TextDecorationSkipInk(parse_text_decoration_skip_ink_value(input)?)
        }

        // Issue 233 — CSS Text Decoration 4 §6 `text-emphasis` family.
        // Parser + cascade only; per-character mark placement +
        // font-metric integration are a deferred follow-up.
        "text-emphasis" => Property::TextEmphasis(parse_text_emphasis_shorthand(input)?),
        "text-emphasis-style" => {
            Property::TextEmphasisStyle(parse_text_emphasis_style_value(input)?)
        }
        "text-emphasis-color" => Property::TextEmphasisColor(parse_color_value(input)?),
        "text-emphasis-position" => {
            Property::TextEmphasisPosition(parse_text_emphasis_position_value(input)?)
        }

        // Issue 207 — `text-shadow` (CSS Text Decoration 4 §10).
        // Comma-separated list of shadows; the `none` keyword + the
        // CSS-wide-keyword fast path both collapse to an empty list.
        "text-shadow" => Property::TextShadow(parse_text_shadow_value(input)?),

        // CSS Fragmentation 3 §3 — Issue 35 multi-page flow consumes
        // `break-before` / `break-after`. Phase 2 only honours `auto`
        // and `page`; the parser still accepts every keyword the spec
        // lists so a designer's `break-before: avoid` doesn't trip
        // `Property::Unknown` and the diagnostic flood that comes with
        // it.
        "break-before" => Property::BreakBefore(parse_break_value(input)?),
        "break-after" => Property::BreakAfter(parse_break_value(input)?),
        // Issue 37: `break-inside` (CSS Fragmentation 3 §3). Accepts the
        // full keyword set but the page/column flow loop only honours
        // `auto` and `avoid` today.
        "break-inside" => Property::BreakInside(parse_break_value(input)?),

        // Issue 37 multi-column properties.
        "column-count" => Property::ColumnCount(parse_column_count_value(input)?),
        "column-width" => Property::ColumnWidth(parse_length_or_auto_value(input)?),
        // Issue 176 — `columns` shorthand per CSS Multi-column 1 §6.2.
        // Grammar: `<'column-width'> || <'column-count'>`. v1
        // recognises the count-only form (e.g. `columns: 2`); the
        // width-only and combined forms parse but only the count side
        // wires into the cascade (the engine's column splitter keys
        // off `column_count`). A length-only declaration falls back
        // to `auto`.
        "columns" => Property::ColumnCount(parse_columns_shorthand_count(input)?),

        // Issue 36 flex container properties.
        "flex-direction" => Property::FlexDirection(parse_flex_direction_value(input)?),
        "flex-wrap" => Property::FlexWrap(parse_flex_wrap_value(input)?),
        "justify-content" => Property::JustifyContent(parse_justify_content_value(input)?),
        "align-items" => Property::AlignItems(parse_align_items_value(
            input, /* allow_auto = */ false,
        )?),
        "align-content" => Property::AlignContent(parse_justify_content_value(input)?),

        // Gaps share the same length grammar; the parser doesn't know
        // about main/cross axis (taffy maps `row-gap`/`column-gap` to its
        // own `Size` field). `gap` is the shorthand that fills both.
        "gap" => parse_gap_shorthand(input)?,
        "row-gap" => Property::RowGap(parse_length_value(input, true)?),
        "column-gap" => Property::ColumnGap(parse_length_value(input, true)?),

        // Issue 36 flex item properties.
        "flex" => parse_flex_shorthand(input)?,
        "flex-grow" => Property::FlexGrow(parse_number_value(input)?),
        "flex-shrink" => Property::FlexShrink(parse_number_value(input)?),
        "flex-basis" => Property::FlexBasis(parse_flex_basis_value(input)?),
        "align-self" => Property::AlignSelf(parse_align_items_value(
            input, /* allow_auto = */ true,
        )?),
        "order" => Property::Order(parse_order_value(input)?),

        // Issue 38: table properties (CSS 2.1 §17). Cascade-only in
        // Phase 2; Issue 39 owns the layout pass that consults them.
        "border-collapse" => Property::BorderCollapse(parse_border_collapse_value(input)?),
        "border-spacing" => Property::BorderSpacing(parse_border_spacing_value(input)?),
        "caption-side" => Property::CaptionSide(parse_caption_side_value(input)?),
        "empty-cells" => Property::EmptyCells(parse_empty_cells_value(input)?),
        "table-layout" => Property::TableLayout(parse_table_layout_value(input)?),

        // Issue 40 — `border-radius` shorthand + four longhands.
        "border-radius" => Property::BorderRadius(parse_border_radius_shorthand(input)?),
        "border-top-left-radius" => {
            Property::BorderTopLeftRadius(parse_border_radius_corner(input)?)
        }
        "border-top-right-radius" => {
            Property::BorderTopRightRadius(parse_border_radius_corner(input)?)
        }
        "border-bottom-right-radius" => {
            Property::BorderBottomRightRadius(parse_border_radius_corner(input)?)
        }
        "border-bottom-left-radius" => {
            Property::BorderBottomLeftRadius(parse_border_radius_corner(input)?)
        }

        // Issue 235 — logical border-radius corner aliases (CSS Logical
        // Properties 1 §4.4). Same v1 horizontal-tb + ltr hardcoded
        // mapping: `start-start → top-left`, `start-end → top-right`,
        // `end-start → bottom-left`, `end-end → bottom-right`.
        "border-start-start-radius" => {
            Property::BorderTopLeftRadius(parse_border_radius_corner(input)?)
        }
        "border-start-end-radius" => {
            Property::BorderTopRightRadius(parse_border_radius_corner(input)?)
        }
        "border-end-start-radius" => {
            Property::BorderBottomLeftRadius(parse_border_radius_corner(input)?)
        }
        "border-end-end-radius" => {
            Property::BorderBottomRightRadius(parse_border_radius_corner(input)?)
        }

        // Issue 41 — `box-shadow` (CSS Backgrounds 3 §6.2). Phase 2 scope:
        // non-inset, single shadow.
        "box-shadow" => Property::BoxShadow(parse_box_shadow_value(input)?),

        // Issue 42 — `object-fit` (CSS Images 3 §5.4). Replaced-element
        // sizing fit modes; currently consumed only by `<img>`.
        "object-fit" => Property::ObjectFit(parse_object_fit_value(input)?),

        // Issue 224 — `object-position` (CSS Images 3 §5.6). Same
        // `<position>` grammar as `background-position`; the same parser
        // serves both so an author's `center top` lowers to the
        // identical [`BackgroundPositionAxis`] pair on either property.
        "object-position" => Property::ObjectPosition(parse_background_position_value(input)?),
        // Issue 224 — `image-rendering` (CSS Images 3 §5.5).
        "image-rendering" => Property::ImageRendering(parse_image_rendering_value(input)?),
        // Issue 224 — `image-orientation` (CSS Images 3 §6). `from-image
        // | none | <angle> [flip]?` per §6.
        "image-orientation" => Property::ImageOrientation(parse_image_orientation_value(input)?),

        // Issue 43 — background-image bundle (CSS Backgrounds 3 §3).
        // Issue 441 — each of these longhands is a top-level comma list,
        // one entry per background layer (CSS Backgrounds 3 §3.10). The
        // gradient / `url()` functions hold their own commas inside a
        // nested block, so `parse_comma_separated` (which only splits on
        // top-level commas) preserves them. A single-value declaration
        // yields a length-1 list — byte-identical downstream.
        "background-image" => Property::BackgroundImage(parse_background_image_list(input)?),
        "background-size" => Property::BackgroundSize(parse_background_size_list(input)?),
        "background-position" => {
            Property::BackgroundPosition(parse_background_position_list(input)?)
        }
        "background-repeat" => Property::BackgroundRepeat(parse_background_repeat_list(input)?),
        // Issue 219 — `background-clip` / `background-origin` per CSS
        // Backgrounds 4 §3.3 / §3.4. Comma-separated list, one entry per
        // background layer.
        "background-clip" => Property::BackgroundClip(parse_background_clip_list(input)?),
        "background-origin" => Property::BackgroundOrigin(parse_background_origin_list(input)?),
        // `background` shorthand — Phase 2 supports the four Issue-43
        // longhands + the existing `background-color`. See
        // `parse_background_shorthand` for the grammar.
        "background" => Property::Background(parse_background_shorthand(input)?),

        // Issue 44 — `hyphens` (CSS Text 3 §6.4). Parsed + recorded now;
        // Issue 45 consumes the value in the K-P pipeline.
        "hyphens" => Property::Hyphens(parse_hyphens_value(input)?),

        // Issue 45 — `text-justify` (CSS Text 3 §7.3). Gates the K-P
        // pipeline's tolerance: `none` falls back to greedy, `auto` /
        // `inter-word` use the per-script tolerance heuristic.
        "text-justify" => Property::TextJustify(parse_text_justify_value(input)?),

        // Issue 210 — `word-break` / `overflow-wrap` / `word-wrap`
        // (CSS Text 4 §5). Per CSS Text 4 §5.2 `word-wrap` is a legacy
        // alias for `overflow-wrap`; we collapse the alias at parse
        // time so the cascade carries a single dispatch key.
        "word-break" => Property::WordBreak(parse_word_break_value(input)?),
        "overflow-wrap" | "word-wrap" => Property::OverflowWrap(parse_overflow_wrap_value(input)?),

        // Issue 212 — CSS 2.1 §13.3.1 legacy `page-break-{before,after,inside}`.
        // Per CSS Fragmentation 3 Appendix A these are aliases for the
        // modern `break-{before,after,inside}`; the parser routes them
        // straight to the modern `Property::Break*` variants so the
        // cascade carries a single dispatch key. The legacy grammar is
        // narrower (`auto | always | avoid | left | right` for
        // before/after, `auto | avoid` for inside), and `always` maps to
        // `break-*: page` per Appendix A.
        "page-break-before" => Property::BreakBefore(parse_page_break_keyword_to_break(input)?),
        "page-break-after" => Property::BreakAfter(parse_page_break_keyword_to_break(input)?),
        "page-break-inside" => {
            Property::BreakInside(parse_page_break_inside_keyword_to_break(input)?)
        }

        // Issue 165 — `text-align` (CSS Text 3 §7.1). Inherited
        // keyword that controls inline-axis alignment within a block.
        // Initial value `start` (matches Chrome's default — left-
        // aligned ragged-right in LTR). Pre-Issue-165 the engine had
        // no `text-align` property and implicitly stretched glue (i.e.
        // `justify`); the parser now records the value so the layout
        // pipeline can branch on it.
        "text-align" => Property::TextAlign(parse_text_align_value(input)?),

        // Issue 215 — `text-align-last` (CSS Text 4 §7.2). Inherited
        // keyword that overrides the LAST line's alignment (the only
        // line, too, when `text-align: justify`). Initial value
        // `auto`: defers to the CSS Text 3 §7.2 fallback (justify →
        // start; else paragraph's `text-align`). `match-parent`
        // resolves at cascade time to the parent's computed
        // `text-align` so the line-emit path branches on one of the
        // six concrete variants only.
        "text-align-last" => Property::TextAlignLast(parse_text_align_last_value(input)?),

        // Issue 308 — `hanging-punctuation` (CSS Text 4 §9.2). Inherited
        // set-of-flags property; `none` is the initial value. CSS-wide
        // keywords collapse to `none` (the all-false struct).
        "hanging-punctuation" => {
            Property::HangingPunctuation(parse_hanging_punctuation_value(input)?)
        }

        // Issue 167 — `line-height` (CSS 2.1 §10.8). Inherited
        // property; accepts `normal`, a bare number, a length, or a
        // percentage. CSS-wide keywords collapse to the initial value
        // `normal`. Pre-Issue-167 the engine hard-coded the line-box
        // height at `font-size * 1.25` and parsed `line-height`
        // declarations as `Property::Unknown`; Issue 167 wires the
        // typed value end-to-end + flips the default multiplier from
        // `1.25` to `1.2` (matching CSS 2.1 §10.8.1 reference).
        "line-height" => Property::LineHeight(parse_line_height_value(input)?),

        // Issue 47 — `content` (CSS Generated Content 3 §2). Drives
        // synthetic `::before` / `::after` text boxes. Phase 3 emits
        // string fragments + `counter()` (Issue 48); other functional
        // items (`attr()`, `url()`, `counters()`) are parsed-and-recorded
        // so the cascade is stable and Phase 4 can light them up
        // without re-parsing.
        "content" => Property::Content(parse_content_value(input)?),

        // Issue 48 — `counter-reset` / `counter-increment` (CSS Lists 3
        // §3.2). Each declared value is a list of `<name> <integer>?`
        // pairs with per-property integer defaults (0 for reset, 1 for
        // increment) baked in by the parser.
        "counter-reset" => {
            Property::CounterReset(parse_counter_list_value(input, /* default = */ 0)?)
        }
        "counter-increment" => {
            Property::CounterIncrement(parse_counter_list_value(input, /* default = */ 1)?)
        }
        // Issue 232 — `counter-set` (CSS Counters 3 §3). Same grammar
        // as `counter-reset`; the per-entry integer defaults to `0`.
        // The resolver, not the parser, draws the spec distinction
        // between "set existing" and "create new scope".
        "counter-set" => {
            Property::CounterSet(parse_counter_list_value(input, /* default = */ 0)?)
        }

        // Issue 52 — `string-set` (CSS GCPM 3 §6.1). Phase 3 only
        // accepts the bare `content()` source form; `attr()`, function
        // chains, and multi-string-set lists are Phase 4 follow-ups.
        "string-set" => Property::StringSet(parse_string_set_value(input)?),

        // Issue 240 — CSS GCPM 4 §6 PDF-outline properties +
        // §8 `running` element. Parser + cascade only in v1:
        // outline emission is a post-layout pass over the box tree and
        // `running` already has a sibling `position: running(<name>)`
        // surface; both emit paths are deferred. `bookmark-label`
        // accepts a `<content-list>` and rides the existing
        // [`ContentItem`] grammar so the future resolver shares one
        // pipeline with `content:`.
        "bookmark-label" => Property::BookmarkLabel(parse_bookmark_label_value(input)?),
        "bookmark-level" => Property::BookmarkLevel(parse_bookmark_level_value(input)?),
        "bookmark-state" => Property::BookmarkState(parse_bookmark_state_value(input)?),
        "running" => Property::Running(parse_running_value(input)?),

        // Issue 52 — `position` (CSS Positioned Layout 3 §2 + CSS GCPM 3
        // §3.2). Phase 3 only honours `static` (the initial value) and
        // `running(<name>)`. `absolute` / `relative` / `fixed` / `sticky`
        // parse-and-collapse to `Static` — recorded for the cascade so
        // the diagnostic surface can echo them back without tripping
        // `Property::Unknown`.
        "position" => Property::Position(parse_position_value(input)?),
        // Issue 183 — `top` / `right` / `bottom` / `left` insets
        // (CSS Positioned Layout 3 §3). Honoured only when
        // `position != static`. Re-use the existing length-or-auto
        // parser; `Percent(...)` resolves against the matching axis
        // of the containing block at layout time.
        "top" => Property::Top(parse_length_or_auto_value(input)?),
        "right" => Property::Right(parse_length_or_auto_value(input)?),
        "bottom" => Property::Bottom(parse_length_or_auto_value(input)?),
        "left" => Property::Left(parse_length_or_auto_value(input)?),

        // Issue 216 — CSS Logical Properties 1 §6 — singular logical
        // inset longhands. v1 hardcoded `horizontal-tb` + `ltr`
        // mapping; see `margin-block-start` above for the limitation.
        "inset-block-start" => Property::Top(parse_length_or_auto_value(input)?),
        "inset-block-end" => Property::Bottom(parse_length_or_auto_value(input)?),
        "inset-inline-start" => Property::Left(parse_length_or_auto_value(input)?),
        "inset-inline-end" => Property::Right(parse_length_or_auto_value(input)?),
        "inset-block" => Property::InsetBlock(parse_logical_pair_length_or_auto(input)?),
        "inset-inline" => Property::InsetInline(parse_logical_pair_length_or_auto(input)?),
        // Issue 216 — `inset` 1/2/3/4-value shorthand (CSS Logical
        // Properties 1 §6.2). Same expansion rule as `margin`:
        // 1 → all four, 2 → top=bottom, right=left, 3 → top,
        // right=left, bottom, 4 → top, right, bottom, left.
        "inset" => Property::Inset(parse_inset_shorthand(input)?),

        // Issue 184 — `min-*` / `max-*` sizing constraints (CSS 2.1
        // §10.4 / §10.7). Taffy honours them via `min_size` /
        // `max_size` on the node style.
        "min-width" => Property::MinWidth(parse_nonneg_length_or_auto_value(input)?),
        "min-height" => Property::MinHeight(parse_nonneg_length_or_auto_value(input)?),
        "max-width" => Property::MaxWidth(parse_nonneg_length_or_auto_value(input)?),
        "max-height" => Property::MaxHeight(parse_nonneg_length_or_auto_value(input)?),
        // Issue 217 — CSS Sizing 4 logical min/max aliases. Same v1
        // `horizontal-tb LTR` mapping as `block-size` / `inline-size`
        // above: `min-block-size` → `min-height`, `min-inline-size` →
        // `min-width`, and likewise for `max-*`.
        "min-block-size" => Property::MinHeight(parse_nonneg_length_or_auto_value(input)?),
        "min-inline-size" => Property::MinWidth(parse_nonneg_length_or_auto_value(input)?),
        "max-block-size" => Property::MaxHeight(parse_nonneg_length_or_auto_value(input)?),
        "max-inline-size" => Property::MaxWidth(parse_nonneg_length_or_auto_value(input)?),
        // Issue 185 — `text-indent` (CSS 2.1 §16.1). `<length>` /
        // `<percentage>`; the latter resolves against the containing
        // block's width at layout time.
        "text-indent" => Property::TextIndent(parse_length_or_auto_value(input)?),
        // Issue 189 — `box-sizing` (CSS Basic UI 3 §6.1). Default is
        // `content-box`; authors typically opt-in to `border-box` so
        // padding/border don't enlarge declared sizes.
        "box-sizing" => Property::BoxSizing(parse_box_sizing_value(input)?),
        // Issue 230 — `box-decoration-break` (CSS Fragmentation 3
        // §6.2). Non-inherited; initial `slice`. Parser + cascade
        // only in v1 — emit divergence between `slice` and `clone`
        // is a follow-up; the engine already paints `slice`.
        "box-decoration-break" => {
            Property::BoxDecorationBreak(parse_box_decoration_break_value(input)?)
        }
        // Issue 243 — `text-wrap` (CSS Text 4 §10). Inherited;
        // initial `wrap`. v1 lowers `wrap` / `nowrap` onto the K-P
        // line-breaker; `balance` / `pretty` / `stable` cascade
        // verbatim for a future best-fit cost variant pass.
        "text-wrap" => Property::TextWrap(parse_text_wrap_value(input)?),
        // Issue 243 — `text-orientation` (CSS Writing Modes 4 §5.1).
        // Inherited; initial `mixed`. v1 records the declared value
        // for a future vertical-typography per-glyph rotation pass.
        "text-orientation" => Property::TextOrientation(parse_text_orientation_value(input)?),
        // Issue 243 — `quotes` (CSS Generated Content 3 §3).
        // Inherited; initial `auto`. v1 records the declared pair
        // stack for a future `content: open-quote` / `close-quote`
        // substitution pass.
        "quotes" => Property::Quotes(parse_quotes_value(input)?),
        // Issue 244 — `print-color-adjust` (CSS Color 5 §6).
        // Inherited; initial `economy`. Parser + cascade only — the
        // PDF emit path already paints every declared colour
        // byte-for-byte; the cascade records the keyword for a
        // future background-suppression pass.
        "print-color-adjust" => Property::PrintColorAdjust(parse_print_color_adjust_value(input)?),
        // Issue 244 — `font-variation-settings` (CSS Fonts 4 §6.5).
        // Inherited; initial `normal` (empty list). Parser + cascade
        // only — the rustybuzz / Skia shaper integration that
        // consumes the resolved axis list is a deferred follow-up.
        "font-variation-settings" => {
            Property::FontVariationSettings(parse_font_variation_settings_value(input)?)
        }
        // Issue 244 — `page` (CSS Paged Media 3 §3.4). Non-inherited;
        // initial `auto`. Parser + cascade only — the paginator does
        // not yet route fragments to named `@page` contexts; the
        // cascade carries the resolved identifier.
        "page" => Property::Page(parse_page_value(input)?),
        // Issue 245 — `shape-margin` (CSS Shapes 2 §3.1).
        // Non-inherited; initial `0`. `<length-percentage>` payload.
        // Parser + cascade only — the float-wrap geometry pass that
        // consumes the inflation is deferred.
        "shape-margin" => Property::ShapeMargin(parse_length_value(input, true)?),
        // Issue 245 — `shape-image-threshold` (CSS Shapes 2 §3.2).
        // Non-inherited; initial `0`. `<number>` clamped to `[0, 1]`.
        // Parser + cascade only — image-derived `shape-outside`
        // rasterisation is deferred.
        "shape-image-threshold" => {
            Property::ShapeImageThreshold(parse_shape_image_threshold_value(input)?)
        }
        // Issue 245 — `font-language-override` (CSS Fonts 4 §6.6).
        // Inherited; initial `normal`. Parser + cascade only — the
        // shaper integration is deferred.
        "font-language-override" => {
            Property::FontLanguageOverride(parse_font_language_override_value(input)?)
        }
        // Issue 245 — `font-optical-sizing` (CSS Fonts 4 §6.7).
        // Inherited; initial `auto`. Parser + cascade only.
        "font-optical-sizing" => {
            Property::FontOpticalSizing(parse_font_optical_sizing_value(input)?)
        }
        // Issue 245 — `font-palette` (CSS Fonts 4 §11.4). Inherited;
        // initial `normal`. Parser + cascade only.
        "font-palette" => Property::FontPalette(parse_font_palette_value(input)?),
        // Issue 245 — `font-variant-emoji` (CSS Fonts 4 §6.4).
        // Inherited; initial `auto`. Parser + cascade only.
        "font-variant-emoji" => Property::FontVariantEmoji(parse_font_variant_emoji_value(input)?),
        // Issue 245 — `text-spacing` (CSS Text 4 draft). Inherited;
        // initial `normal`. Shorthand surface; v1 retains the trim
        // half only.
        "text-spacing" => Property::TextSpacing(parse_text_spacing_value(input)?),
        // Issue 245 — `text-spacing-trim` (CSS Text 4 draft).
        // Inherited; initial `space-all`. Parser + cascade only.
        "text-spacing-trim" => Property::TextSpacingTrim(parse_text_spacing_trim_value(input)?),
        // Issue 245 — `line-break` (CSS Text 4 §6). Inherited; initial
        // `auto`. Parser + cascade only — the K-P line-breaker does
        // not yet branch on the resolved value.
        "line-break" => Property::LineBreak(parse_line_break_value(input)?),
        // Issue 245 — `text-combine-upright` (CSS Writing Modes 4
        // §9.1). Inherited; initial `none`. Parser + cascade only.
        "text-combine-upright" => {
            Property::TextCombineUpright(parse_text_combine_upright_value(input)?)
        }
        // Issue 246 — final P2/P3 properties sweep (27 properties).
        // Each property is parser + cascade only; emit divergence is
        // a deferred follow-up. Refer to the typed payload enums in
        // `style/css/property.rs` for the per-property emit-side
        // status.
        "background-attachment" => {
            Property::BackgroundAttachment(parse_background_attachment_value(input)?)
        }
        "text-align-all" => Property::TextAlignAll(parse_text_align_value(input)?),
        "white-space-collapse" => {
            Property::WhiteSpaceCollapse(parse_white_space_collapse_value(input)?)
        }
        "baseline-shift" => Property::BaselineShift(parse_baseline_shift_value(input)?),
        "dominant-baseline" => Property::DominantBaseline(parse_dominant_baseline_value(input)?),
        "initial-letter" => Property::InitialLetter(parse_initial_letter_value(input)?),
        "initial-letter-align" => {
            Property::InitialLetterAlign(parse_initial_letter_align_value(input)?)
        }
        "initial-letter-wrap" => {
            Property::InitialLetterWrap(parse_initial_letter_wrap_value(input)?)
        }
        "line-height-step" => Property::LineHeightStep(parse_line_height_step_value(input)?),
        "font-size-adjust" => Property::FontSizeAdjust(parse_font_size_adjust_value(input)?),
        "font-variant-east-asian" => {
            Property::FontVariantEastAsian(parse_font_variant_east_asian_value(input)?)
        }
        "marker-side" => Property::MarkerSide(parse_marker_side_value(input)?),
        "footnote-display" => Property::FootnoteDisplay(parse_footnote_display_value(input)?),
        "footnote-policy" => Property::FootnotePolicy(parse_footnote_policy_value(input)?),
        "marks" => Property::Marks(parse_marks_property_value(input)?),
        "bleed" => Property::Bleed(parse_bleed_property_value(input)?),
        "transform-box" => Property::TransformBox(parse_transform_box_value(input)?),
        "transform-style" => Property::TransformStyle(parse_transform_style_value(input)?),
        "perspective" => Property::Perspective(parse_perspective_value(input)?),
        "perspective-origin" => Property::PerspectiveOrigin(parse_perspective_origin_value(input)?),
        "backface-visibility" => {
            Property::BackfaceVisibility(parse_backface_visibility_value(input)?)
        }
        "overflow-clip-margin" => {
            Property::OverflowClipMargin(parse_overflow_clip_margin_value(input)?)
        }
        // Issue 246 — `all` (CSS Cascade 5 §3.1). v1 records the
        // declared CSS-wide keyword onto `ComputedStyle::all`; the
        // cascade does not yet reset every property in the pass.
        "all" => Property::All(parse_all_value(input)?),
        // Issue 231 — `isolation` (CSS Compositing 1 §2.2). Non-
        // inherited; initial `auto`. Parser + cascade only — the
        // Form XObject `/Group /S /Transparency` envelope that lifts
        // `isolate` into an actual transparency group is deferred.
        "isolation" => Property::Isolation(parse_isolation_value(input)?),
        // Issue 231 — `background-blend-mode` (CSS Compositing 1
        // §3.2). Comma-separated list of `<blend-mode>` keywords,
        // one per background layer. Non-inherited; initial value is
        // a single-entry `[normal]`. Parser + cascade only — the
        // per-layer paint pass is a different code path from the
        // whole-element `mix-blend-mode` envelope (Issue 80) and is
        // a deferred follow-up.
        "background-blend-mode" => {
            Property::BackgroundBlendMode(parse_background_blend_mode_list(input)?)
        }
        // Issue 194 — `font-style: normal | italic | oblique`. The
        // `oblique <angle>` form is a Phase-6 follow-up; the discrete
        // keyword form lands here.
        "font-style" => Property::FontStyle(parse_font_style_value(input)?),

        // Issue 226 — `font-stretch` (CSS Fonts 4 §1.5). Inherited;
        // grammar covers the nine spec keywords (each mapped to a
        // fixed percentage per the §1.5 table) plus an arbitrary
        // `<percentage>`. CSS-wide keywords collapse to the initial
        // value (`normal` = 100%).
        "font-stretch" => Property::FontStretch(parse_font_stretch_value(input)?),

        // Issue 226 — `font-kerning: auto | normal | none` (CSS Fonts
        // 4 §6.5). Inherited; `auto` / `normal` keep the engine's
        // default kerning behaviour (rustybuzz's `kern` script
        // default), `none` lowers to `kern=0` at shape time.
        "font-kerning" => Property::FontKerning(parse_font_kerning_value(input)?),

        // Issue 226 — `font-synthesis` shorthand (CSS Fonts 4 §6.6).
        // Inherited; `none` disables every synthesis axis, otherwise
        // the keyword set selects which axes are enabled. Initial
        // value enables all three.
        "font-synthesis" => Property::FontSynthesis(parse_font_synthesis_shorthand_value(input)?),

        // Issue 226 — `font-synthesis-weight: auto | none` longhand
        // (CSS Fonts 4 §6.6). Inherited; `auto` (initial) enables
        // weight synthesis.
        "font-synthesis-weight" => {
            Property::FontSynthesisWeight(parse_font_synthesis_axis_value(input)?)
        }

        // Issue 226 — `font-synthesis-style: auto | none` longhand
        // (CSS Fonts 4 §6.6). Inherited; `auto` (initial) enables
        // style synthesis.
        "font-synthesis-style" => {
            Property::FontSynthesisStyle(parse_font_synthesis_axis_value(input)?)
        }

        // Issue 226 — `font-synthesis-small-caps: auto | none`
        // longhand (CSS Fonts 4 §6.6). Inherited; `auto` (initial)
        // enables small-caps synthesis.
        "font-synthesis-small-caps" => {
            Property::FontSynthesisSmallCaps(parse_font_synthesis_axis_value(input)?)
        }
        // Issue 192 — CSS Transforms 1 `transform` list. Recognises
        // rotate / translate / scale / matrix; other functions parse
        // as identity so the cascade doesn't choke on unknown
        // `skew()` / `rotateX()` etc.
        "transform" => Property::Transform(parse_transform_list(input)?),
        // Issue 220 — CSS Transforms 1 `transform-origin` (1-3 values).
        "transform-origin" => Property::TransformOrigin(parse_transform_origin_value(input)?),
        // Issue 220 — CSS Transforms 2 §3.1 individual `translate`.
        "translate" => Property::Translate(parse_translate_value(input)?),
        // Issue 220 — CSS Transforms 2 §3.2 individual `rotate`.
        "rotate" => Property::Rotate(parse_rotate_value(input)?),
        // Issue 220 — CSS Transforms 2 §3.3 individual `scale`.
        "scale" => Property::Scale(parse_scale_value(input)?),
        // Issue 191 — `column-span: none | all` (CSS Multi-column 1 §6).
        "column-span" => Property::ColumnSpan(parse_column_span_value(input)?),
        // Issue 383 — `column-fill: auto | balance | balance-all`
        // (CSS Multi-column 1 §3.2).
        "column-fill" => Property::ColumnFill(parse_column_fill_value(input)?),
        // Issue 196 — `overflow: visible | hidden | scroll | auto |
        // clip`. v1 collapses non-visible variants to `Hidden` —
        // none produce scrollbars in paginated PDF.
        "overflow" | "overflow-x" | "overflow-y" => {
            Property::Overflow(parse_overflow_value(input)?)
        }
        // Issue 229 — `clip-path: none | <basic-shape> | <geometry-box>
        // | <url> | <basic-shape> <geometry-box>` (CSS Masking 1 §3).
        "clip-path" => Property::ClipPath(parse_clip_path_value(input)?),
        // Issue 234 — CSS Masking 1 §4 mask family. Parser + cascade
        // only; PDF SMask emit is deferred. Each longhand is a comma-
        // separated per-layer list (§4); the shorthand pre-expands
        // into the eight longhand components.
        "mask-image" => Property::MaskImage(parse_mask_image_list(input)?),
        "mask-mode" => Property::MaskMode(parse_mask_mode_list(input)?),
        "mask-position" => Property::MaskPosition(parse_mask_position_list(input)?),
        "mask-repeat" => Property::MaskRepeat(parse_mask_repeat_list(input)?),
        "mask-clip" => Property::MaskClip(parse_mask_clip_list(input)?),
        "mask-origin" => Property::MaskOrigin(parse_mask_origin_list(input)?),
        "mask-size" => Property::MaskSize(parse_mask_size_list(input)?),
        "mask-composite" => Property::MaskComposite(parse_mask_composite_list(input)?),
        "mask" => Property::Mask(parse_mask_shorthand(input)?),
        "mask-type" => Property::MaskType(parse_mask_type_value(input)?),
        // Issue 241 — CSS Filter Effects 1 §4 `filter` /
        // Filter Effects 2 §6 `backdrop-filter`. Parser + cascade only;
        // the pixel-level filter functions need a rasteriser-side image
        // pipeline that is out of scope for v1. Same grammar
        // (`none | <filter-function-list>`) on both properties.
        "filter" => Property::Filter(parse_filter_value(input)?),
        "backdrop-filter" => Property::BackdropFilter(parse_filter_value(input)?),
        // Issue 242: CSS Grid 2 family. The track-sizing longhands
        // parse into typed track lists, and the `grid` / `grid-template`
        // shorthands expand into those same longhands.
        // `grid-template-areas` keeps its strings verbatim.
        "grid" => parse_grid_shorthand(input)?,
        "grid-template" => {
            let (rows, columns, areas) = parse_grid_template_shorthand(input)?;
            Property::GridTemplate {
                rows,
                columns,
                areas,
            }
        }
        "grid-template-columns" => {
            Property::GridTemplateColumns(parse_grid_track_list_value(input)?)
        }
        "grid-template-rows" => Property::GridTemplateRows(parse_grid_track_list_value(input)?),
        "grid-template-areas" => {
            Property::GridTemplateAreas(parse_grid_template_areas_value(input)?)
        }
        "grid-auto-rows" => Property::GridAutoRows(parse_grid_track_list_value(input)?),
        "grid-auto-columns" => Property::GridAutoColumns(parse_grid_track_list_value(input)?),
        "grid-auto-flow" => Property::GridAutoFlow(parse_grid_auto_flow_value(input)?),
        "grid-row" => parse_grid_row_or_column_shorthand(input, true)?,
        "grid-row-start" => Property::GridRowStart(parse_grid_line_value(input)?),
        "grid-row-end" => Property::GridRowEnd(parse_grid_line_value(input)?),
        "grid-column" => parse_grid_row_or_column_shorthand(input, false)?,
        "grid-column-start" => Property::GridColumnStart(parse_grid_line_value(input)?),
        "grid-column-end" => Property::GridColumnEnd(parse_grid_line_value(input)?),
        "grid-area" => parse_grid_area_shorthand(input)?,
        "justify-items" => Property::JustifyItems(parse_justify_items_value(input, false)?),
        "justify-self" => Property::JustifySelf(parse_justify_items_value(input, true)?),
        // CSS Box Alignment 3 §7 — `place-items` / `place-content` /
        // `place-self` are shorthand for the matching block-axis +
        // inline-axis pair. v1 packs both halves into a single typed
        // `Property::PlaceItems` / `Property::PlaceContent` /
        // `Property::PlaceSelf` variant; the cascade applies both
        // halves at once so the existing align-* / justify-* longhands
        // can still override one axis without losing the other.
        "place-items" => parse_place_items_shorthand(input)?,
        "place-content" => parse_place_content_shorthand(input)?,
        "place-self" => parse_place_self_shorthand(input)?,
        // Issue 205 — `visibility: visible | hidden | collapse` (CSS Box
        // 3 / CSS Display 3 §11). CSS-wide keywords + unknown idents
        // collapse to `Visible` (the spec initial value).
        "visibility" => Property::Visibility(parse_visibility_value(input)?),
        // Issue 237: `contain-intrinsic-*`. Parser + cascade only (no
        // PDF emit). The `contain-intrinsic-{inline,block}-size` aliases
        // route to the matching physical longhand under horizontal-tb
        // LTR (same mapping Issue 217 uses).
        "contain-intrinsic-size" => {
            Property::ContainIntrinsicSize(parse_contain_intrinsic_size_value(input)?)
        }
        "contain-intrinsic-width" => {
            Property::ContainIntrinsicWidth(parse_contain_intrinsic_axis(input)?)
        }
        "contain-intrinsic-height" => {
            Property::ContainIntrinsicHeight(parse_contain_intrinsic_axis(input)?)
        }
        "contain-intrinsic-inline-size" => {
            Property::ContainIntrinsicInlineSize(parse_contain_intrinsic_axis(input)?)
        }
        "contain-intrinsic-block-size" => {
            Property::ContainIntrinsicBlockSize(parse_contain_intrinsic_axis(input)?)
        }
        // Screen-only properties (animation, transition, scroll snap,
        // pointer / caret / form-control UI, containment, container
        // queries). A static PDF has no timeline, scroll surface,
        // pointer or incremental rendering, so these declarations exist
        // in author CSS shared between screen + print purely for the
        // screen path. We recognise the names so the fallthrough arm's
        // `W0003` diagnostic doesn't fire, then drop the value: no
        // Property variant, no ComputedStyle field, no cascade arm.
        // [`is_print_ignored_property`] keeps the diagnostic-skip list
        // in sync with the parser arm.
        name if is_print_ignored_property(name) => {
            while input.next().is_ok() {}
            Property::Unknown {
                name: AtomString::from(lower.as_str()),
                raw: String::new(),
            }
        }
        // Issue 209 — `aspect-ratio: auto | <ratio> | auto && <ratio>`
        // (CSS Sizing 4 §5). The parser pre-divides the ratio
        // numerator / denominator so the cascade carries a single f32.
        "aspect-ratio" => Property::AspectRatio(parse_aspect_ratio_value(input)?),
        // Issue 211 — `z-index: auto | <integer>` (CSS Position 3 §6.4).
        // CSS-wide keywords + unknown idents collapse to `Auto` (the
        // spec initial value).
        "z-index" => Property::ZIndex(parse_z_index_value(input)?),
        // Issue 213 — `orphans` / `widows: <integer>` (CSS Fragmentation
        // 3 §6.3-6.4). Both clamp to `1..=255` and fall back to the
        // initial value `2` for CSS-wide keywords / unrecognised idents.
        // The "< 1 ⇒ use 1" rule comes straight from CSS Fragmentation
        // 3 §6.3 ("User agents may choose to use 1 if the value is
        // less than 1").
        "orphans" => Property::Orphans(parse_orphans_widows_value(input)?),
        "widows" => Property::Widows(parse_orphans_widows_value(input)?),
        // Issue 198 — `letter-spacing: <length> | normal`. `normal`
        // collapses to 0pt.
        "letter-spacing" => {
            if input
                .try_parse(|p| p.expect_ident_matching("normal"))
                .is_ok()
                || input.try_parse(parse_css_wide_keyword).is_ok()
            {
                Property::LetterSpacing(CssValue::Length(LengthValue::new(0.0, LengthUnit::Pt)))
            } else {
                Property::LetterSpacing(parse_length_value(input, false)?)
            }
        }
        // Issue 201 — `word-spacing: <length> | normal`. `normal`
        // collapses to `0pt`. Mirrors letter-spacing parser (Issue
        // 198).
        "word-spacing" => {
            if input
                .try_parse(|p| p.expect_ident_matching("normal"))
                .is_ok()
                || input.try_parse(parse_css_wide_keyword).is_ok()
            {
                Property::WordSpacing(CssValue::Length(LengthValue::new(0.0, LengthUnit::Pt)))
            } else {
                Property::WordSpacing(parse_length_value(input, false)?)
            }
        }
        // Issue 214 — `tab-size: <number> | <length>` (CSS Text 4 §13).
        // CSS-wide keywords collapse to the initial value (8). A bare
        // number is `n × space-advance`; a `<length>` is a literal
        // width. The spec requires non-negative values, so we clamp
        // here rather than emitting a malformed declaration.
        "tab-size" => {
            if input.try_parse(parse_css_wide_keyword).is_ok() {
                Property::TabSize(TabSizeValue::default())
            } else if let Ok(n) = input.try_parse(|p| p.expect_number()) {
                Property::TabSize(TabSizeValue::Number(n.max(0.0)))
            } else {
                match parse_length_value(input, false)? {
                    CssValue::Length(len) => Property::TabSize(TabSizeValue::Length(len)),
                    // `parse_length_value` only returns Length or Keyword;
                    // the keyword form was already consumed above, so any
                    // remaining keyword means a malformed `tab-size: auto`
                    // — collapse to the initial value defensively.
                    _ => Property::TabSize(TabSizeValue::default()),
                }
            }
        }
        // Issue 223 — `text-overflow: [clip | ellipsis | <string>]{1,2}`
        // (CSS Overflow 3 §3.2). One value applies to the line's end
        // edge; two values map (start, end). CSS-wide keywords collapse
        // to the initial value (`clip clip`).
        "text-overflow" => {
            if input.try_parse(parse_css_wide_keyword).is_ok() {
                Property::TextOverflow(TextOverflowValue::default())
            } else {
                let first = parse_text_overflow_side(input)?;
                let second = input.try_parse(parse_text_overflow_side).ok();
                let (start, end) = match second {
                    // Two-value form: (start, end) per §3.2.
                    Some(snd) => (first, snd),
                    // One-value form: applies to the END edge; the
                    // START edge stays at the initial `clip`.
                    None => (TextOverflowSide::Clip, first),
                };
                Property::TextOverflow(TextOverflowValue { start, end })
            }
        }
        // Issue 200 — `text-transform: none | uppercase | lowercase
        // | capitalize`. CSS-wide keywords + unknown idents collapse
        // to `None_`.
        "text-transform" => {
            if input.try_parse(parse_css_wide_keyword).is_ok() {
                Property::TextTransform(TextTransformValue::None_)
            } else {
                let ident = input.expect_ident()?.clone();
                let v = match ascii_lower(&ident).as_str() {
                    "none" => TextTransformValue::None_,
                    "uppercase" => TextTransformValue::Uppercase,
                    "lowercase" => TextTransformValue::Lowercase,
                    "capitalize" => TextTransformValue::Capitalize,
                    // Issue 386 — drop on an unrecognised keyword.
                    _ => {
                        return Err(input
                            .current_source_location()
                            .new_unexpected_token_error(Token::Ident(ident)))
                    }
                };
                Property::TextTransform(v)
            }
        }
        // Issue 199 — `opacity: <number 0..1> | <percentage>`. CSS-
        // wide keywords collapse to the initial value (`1.0`).
        "opacity" => {
            if input.try_parse(parse_css_wide_keyword).is_ok() {
                Property::Opacity(1.0)
            } else {
                use cssparser::Token;
                let tok = input.next()?.clone();
                let val = match tok {
                    Token::Number { value, .. } => value,
                    Token::Percentage { unit_value, .. } => unit_value,
                    _ => {
                        return Err(input
                            .current_source_location()
                            .new_unexpected_token_error(tok))
                    }
                };
                Property::Opacity(val.clamp(0.0, 1.0))
            }
        }

        // Issue 56 + Issue 57 — `float: none | left | right | footnote`
        // (CSS 2.1 §9.5 + CSS GCPM 3 §3). The classic `left` / `right`
        // figure floats parse to typed values now; `inline-start` /
        // `inline-end` still collapse to `None_` pending the Phase 4
        // `writing-mode` surface (57.4).
        "float" => Property::Float(parse_float_value(input)?),

        // Issue 57 — `clear: none | left | right | both` (CSS 2.1
        // §9.5.2). Drives the block-level "start below the active
        // float" advance in the page assembler.
        "clear" => Property::Clear(parse_clear_value(input)?),

        // Issue 110 (closes 93.A) — `shape-outside: none | inset() |
        // circle() | polygon()` (CSS Shapes 1 §3). Drives the per-line
        // wrap geometry when an inline line intersects a float's
        // vertical extent. Phase 5 ships basic shapes only;
        // `shape-outside: <image>` parses-and-collapses to `None`
        // pending Phase 6.
        "shape-outside" => Property::ShapeOutside(parse_shape_outside_value(input)?),

        // Issue 109 — `flow-into: none | endnotes` (CSS GCPM 3 §6).
        // Reroutes an element from normal flow into the document-end
        // endnotes section. Other named-flow targets (any ident other
        // than `endnotes`) parse-and-collapse to `None_` so a future
        // GCPM 3 `flow-into: <region>` surface lights up without
        // re-parsing.
        "flow-into" => Property::FlowInto(parse_flow_into_value(input)?),

        // Issue 58 — `font-feature-settings: normal | <feature-tag-value>#`
        // (CSS Fonts 4 §6.4). Parses into a list of `(tag, u32)`
        // pairs; the inline-layout pipeline (Issue 17) translates these
        // into rustybuzz `Feature` entries at shaping time. `normal`
        // collapses to the empty list (initial value).
        "font-feature-settings" => {
            Property::FontFeatureSettings(parse_font_feature_settings_value(input)?)
        }

        // Issue 83 — `font-variant-alternates` (CSS Fonts 4 §6.2). The
        // grammar wraps a set of named-alternate functions; this parser
        // unwinds the numeric form into a flat list of `(tag, value)`
        // pairs that flow through the same shape-time path as
        // `font-feature-settings`. Phase 4 ships `historical-forms` plus
        // numeric `stylistic()` / `styleset()` / `character-variant()`;
        // `swash` / `ornaments` / `annotation` parse but no-op.
        // `@font-feature-values` named values are DEVIATIONS 83.X.
        "font-variant-alternates" => {
            Property::FontVariantAlternates(parse_font_variant_alternates_value(input)?)
        }

        // Issue 221 — `font-variant-caps` (CSS Fonts 4 §4.4). Inherited
        // keyword that activates small-caps / petite-caps / unicase /
        // titling-caps OpenType features. CSS-wide keywords collapse to
        // `Normal` at parse time.
        "font-variant-caps" => Property::FontVariantCaps(parse_font_variant_caps_value(input)?),

        // Issue 221 — `font-variant-ligatures` (CSS Fonts 4 §4.5).
        // Inherited tri-state-per-axis grammar; `normal` = every flag
        // unspecified, `none` = force every ligature feature off.
        "font-variant-ligatures" => {
            Property::FontVariantLigatures(parse_font_variant_ligatures_value(input)?)
        }

        // Issue 221 — `font-variant-numeric` (CSS Fonts 4 §4.7).
        // Inherited; combines figure / spacing / fraction / ordinal /
        // slashed-zero flags in any order. `normal` = every flag at
        // its initial value.
        "font-variant-numeric" => {
            Property::FontVariantNumeric(parse_font_variant_numeric_value(input)?)
        }

        // Issue 221 — `font-variant-position` (CSS Fonts 4 §4.3).
        // Inherited; three-keyword grammar mapping to OT `subs` / `sups`.
        "font-variant-position" => {
            Property::FontVariantPosition(parse_font_variant_position_value(input)?)
        }

        // Issue 221 — `font-variant` shorthand (CSS Fonts 4 §4.1).
        // Combines the four longhands; tokens may appear in any order.
        // `normal` resets every longhand to its initial value; `none`
        // forces `font-variant-ligatures: none` and leaves the rest at
        // their initial value.
        "font-variant" => Property::FontVariant(parse_font_variant_shorthand_value(input)?),

        // Issue 75 — `-gs-print-color-black-policy: true | rich`. otisk
        // namespaced extension that controls the pure-black-bypass
        // behaviour for the CMYK output intent paths. CSS-wide keywords
        // collapse to the initial value (`true`).
        "-gs-print-color-black-policy" => {
            Property::PrintColorBlackPolicy(parse_print_color_black_policy_value(input)?)
        }

        // Issue 77 — overprint state (PDF 1.7 §8.6.7 — `/op`, `/OP`,
        // `/OPM`). otisk namespaced extensions; not in CSS
        // standards. `auto` (the initial value) routes through the
        // engine's auto-policy heuristic at emit time; `overprint` /
        // `knockout` force the corresponding ExtGState entry.
        "-gs-overprint-fill" => Property::OverprintFill(parse_overprint_policy_value(input)?),
        "-gs-overprint-stroke" => Property::OverprintStroke(parse_overprint_policy_value(input)?),
        "-gs-overprint-mode" => Property::OverprintMode(parse_overprint_mode_value(input)?),
        "-gs-inline-decoration-layer" => {
            Property::InlineDecorationLayer(parse_inline_decoration_layer_value(input)?)
        }
        // CSS Inline 3 §5 — trim a block's first / last line to its cap
        // height, x-height, ascent, descent or alphabetic baseline.
        "text-box-trim" => Property::TextBoxTrim(parse_text_box_trim_value(input)?),
        "text-box-edge" => Property::TextBoxEdge(parse_text_box_edge_value(input)?),
        "text-box" => {
            let (trim, edge) = parse_text_box_shorthand(input)?;
            Property::TextBox(trim, edge)
        }

        // Issue 80 — `mix-blend-mode: <16 keywords>` (CSS Compositing &
        // Blending Level 1 §2.1). Non-inherited; CSS-wide keywords
        // collapse to the initial value (`normal`). The PDF emit pass
        // lowers any non-`normal` value into an isolated transparency
        // group + ExtGState `/BM` entry.
        "mix-blend-mode" => Property::MixBlendMode(parse_mix_blend_mode_value(input)?),

        // Issue 92 — `vertical-align: sub | super | <length> |
        // <percentage> | <keyword>` (CSS 2.1 §10.8.1). Issue 338 added
        // typed `middle` / `text-top` / `text-bottom` variants
        // (parent-font-metric alignment in the inline pass; the Issue
        // 370 table-cell consumer reads the same variants). `top` /
        // `bottom` parse but collapse to `baseline` (line-box-relative
        // — deferred). CSS-wide keywords collapse to `baseline` at
        // parse time.
        "vertical-align" => Property::VerticalAlign(parse_vertical_align_value(input)?),

        // Issue 111 — `writing-mode: horizontal-tb | vertical-rl |
        // vertical-lr` (CSS Writing Modes 3 §3.1). **Inherited** per
        // spec; CSS-wide keywords collapse to the initial value
        // (`horizontal-tb`). Unrecognised values (e.g. `sideways-rl` —
        // Phase 6) fail at parse time so the declaration drops to
        // `Property::Unknown` and the diagnostic surface fires; that's
        // the same shape every other typed-keyword parser uses.
        "writing-mode" => Property::WritingMode(parse_writing_mode_value(input)?),

        // Issue 112 — `direction: ltr | rtl` (CSS Writing Modes 3 §2.1).
        // **Inherited** per spec; CSS-wide keywords collapse to the
        // initial value (`ltr`). Consumed at compute time by the
        // logical-direction-float resolver.
        "direction" => Property::Direction(parse_direction_value(input)?),

        _ => Property::Unknown {
            name: AtomString::from(lower.as_str()),
            raw: read_raw_value(input),
        },
    })
}

/// Issue 368 — `true` for the length-shaped properties whose value
/// parsers resolve `calc()` (via `parse_length_value`). Anything not in
/// this set keeps the drop behaviour but warns (W0027). The list mirrors
/// the issue's pragmatic scope; the deferred math functions
/// (`min()`/`max()`/`clamp()`/…) are not calc and are unaffected.
fn calc_in_scope(name: &str) -> bool {
    matches!(
        name,
        // sizing
        "width"
            | "height"
            | "inline-size"
            | "block-size"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            // box edges (shorthands + longhands + logical)
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block"
            | "margin-inline"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block"
            | "padding-inline"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end"
            // insets
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
            | "inset-block"
            | "inset-inline"
            | "inset-block-start"
            | "inset-block-end"
            | "inset-inline-start"
            | "inset-inline-end"
            // typography
            | "font-size"
            | "line-height"
            | "text-indent"
            | "letter-spacing"
            | "word-spacing"
            // borders / gaps
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-width"
            | "outline-width"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "column-width"
    )
    // NOTE — `border-radius` (+ per-corner longhands) and
    // `background-position` / `background-size` are listed in the issue's
    // scope, but their values use dedicated `LengthValue`-only parsers
    // (elliptical radii pairs, position keyword grammar) that cannot
    // carry the percent+length linear form. calc() on those properties is
    // therefore NOT resolved here: it stays out of scope and fires W0027
    // (a deliberate, documented deferral — the carrier composes for them
    // once their parsers are widened). See Issue 368 ledger.
}

/// Issue 368 — non-consuming probe: `true` when the declaration's value
/// is a single `calc(...)` function (optionally surrounded by
/// whitespace). Uses `try_parse` so the parser position is restored for
/// the real value parser regardless of the result.
fn value_is_bare_calc<'i, 't>(input: &mut Parser<'i, 't>) -> bool {
    input
        .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
            let name = p.expect_function()?.clone();
            if !name.eq_ignore_ascii_case("calc") {
                return Err(p.new_custom_error(()));
            }
            // Consume the nested block so a trailing-token check is valid.
            p.parse_nested_block(|nested| {
                while nested.next().is_ok() {}
                Ok::<(), ParseError<'i, ()>>(())
            })?;
            // Must be the entire value.
            p.expect_exhausted()?;
            Ok(())
        })
        .is_ok()
}

fn ascii_lower(name: &str) -> String {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

/// Names the parser recognises but intentionally drops on the floor:
/// properties that only mean something on an interactive screen
/// (pointer, caret, form controls, scrolling, animation, incremental
/// rendering, container queries) and so can never change a printed
/// page. The declaration lands as [`Property::Unknown`] with its value
/// discarded, so it has no `Property` variant, no `ComputedStyle` field
/// and no cascade arm; the `W0003 UnknownProperty` diagnostic skips
/// this set so a screen+print shared stylesheet doesn't drown the user
/// in warnings the print engine can never act on.
#[must_use]
pub fn is_print_ignored_property(name: &str) -> bool {
    matches!(
        name,
        // CSS UI 4, CSS Pointer Events 2, CSS Color 5 `accent-color`,
        // CSSOM View 1 `scroll-behavior`.
        "cursor"
            | "pointer-events"
            | "user-select"
            | "touch-action"
            | "caret-color"
            | "accent-color"
            | "appearance"
            | "resize"
            | "scroll-behavior"
            // CSS Color Adjustment 1.
            | "color-scheme"
            | "forced-color-adjust"
            // CSS Scroll Anchoring 1.
            | "overflow-anchor"
            // CSS Containment 2 + 3, CSS Will-Change 1.
            | "contain"
            | "content-visibility"
            | "container"
            | "container-type"
            | "container-name"
            | "will-change"
            // CSS Animations, Transitions, View Transitions, Scroll Snap,
            // Overscroll Behavior.
            | "animation"
            | "animation-name"
            | "animation-duration"
            | "animation-timing-function"
            | "animation-delay"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "animation-composition"
            | "animation-timeline"
            | "animation-range"
            | "animation-range-start"
            | "animation-range-end"
            | "transition"
            | "transition-property"
            | "transition-duration"
            | "transition-timing-function"
            | "transition-delay"
            | "transition-behavior"
            | "view-transition-name"
            | "view-transition-class"
            | "view-transition-group"
            | "scroll-snap-type"
            | "scroll-snap-align"
            | "scroll-snap-stop"
            | "scroll-snap-coordinate"
            | "scroll-margin"
            | "scroll-margin-block"
            | "scroll-margin-block-start"
            | "scroll-margin-block-end"
            | "scroll-margin-inline"
            | "scroll-margin-inline-start"
            | "scroll-margin-inline-end"
            | "scroll-margin-top"
            | "scroll-margin-right"
            | "scroll-margin-bottom"
            | "scroll-margin-left"
            | "scroll-padding"
            | "scroll-padding-block"
            | "scroll-padding-block-start"
            | "scroll-padding-block-end"
            | "scroll-padding-inline"
            | "scroll-padding-inline-start"
            | "scroll-padding-inline-end"
            | "scroll-padding-top"
            | "scroll-padding-right"
            | "scroll-padding-bottom"
            | "scroll-padding-left"
            | "overscroll-behavior"
            | "overscroll-behavior-x"
            | "overscroll-behavior-y"
            | "overscroll-behavior-block"
            | "overscroll-behavior-inline"
    )
}

/// Issue 373 — a CSS custom property (`--<ident>`, CSS Variables 1 §2)
/// is a *valid* declaration: Issue 239's [`harvest_custom_properties`]
/// already records its value into the stylesheet-level `var()` map.
/// The cascade still lands the bare declaration as [`Property::Unknown`]
/// (the engine has no per-element resolved custom-property table yet), so
/// the diagnostic collector would otherwise emit a false
/// `E0003 UnknownProperty "--w" — declaration ignored` — noise for any
/// real stylesheet using variables, and wrong (the value is *not*
/// ignored; `var(--w)` resolves it).
///
/// A valid custom property name is exactly `--` followed by at least one
/// identifier code point (anything past the two leading dashes counts —
/// CSS Variables 1 §2). A bare `--` (no ident) is **not** a custom
/// property, and single-dash vendor prefixes (`-webkit-foo`) / typos must
/// keep warning, so those return `false` and stay in the `E0003` stream.
#[must_use]
pub fn is_custom_property_name(name: &str) -> bool {
    name.len() > 2 && name.starts_with("--")
}

/// Issue 234 — the legacy `-webkit-` spellings of the CSS Masking 1
/// family. These are names the engine **knows**: every one of them is
/// the WebKit-era alias of a standard `mask-*` longhand the parser
/// already recognises (or, for `-webkit-mask-box-image*`, of the
/// abandoned `mask-border` draft, which is the same feature reached by a
/// different road). None of them is implemented, and neither is the
/// standard property they alias.
///
/// They are listed here so the diagnostic collector can keep them out of
/// the `W0003 UnknownProperty` stream and route them to `W0037
/// MaskDeclarationIgnored` instead. That is the whole point: the
/// pre-Issue-234 output said `Unknown CSS property "-webkit-mask-image"
/// — declaration ignored` and *nothing at all* about the standard
/// `mask-image` beside it, which an author correctly reads as "the
/// standard property was honoured and the prefixed one was redundant".
/// They then delete the prefixed line and ship an unmasked banner. Two
/// warnings that contradict each other are worse than one silence.
///
/// The values are deliberately **not** parsed. `-webkit-mask-composite`
/// takes WebKit's `source-over` / `xor` keywords rather than CSS Masking
/// 1's `add` / `subtract` / `intersect` / `exclude`, and
/// `-webkit-mask-box-image` is a `border-image`-shaped grammar
/// altogether; aliasing either onto the standard value parser would
/// mis-read it. Recognising the *name* is all the diagnostic needs, and
/// it leaves the cascade and every computed style byte-identical —
/// these declarations stay [`Property::Unknown`].
#[must_use]
pub fn is_legacy_mask_alias(name: &str) -> bool {
    matches!(
        name,
        "-webkit-mask"
            | "-webkit-mask-image"
            | "-webkit-mask-mode"
            | "-webkit-mask-position"
            | "-webkit-mask-position-x"
            | "-webkit-mask-position-y"
            | "-webkit-mask-repeat"
            | "-webkit-mask-repeat-x"
            | "-webkit-mask-repeat-y"
            | "-webkit-mask-clip"
            | "-webkit-mask-origin"
            | "-webkit-mask-size"
            | "-webkit-mask-composite"
            | "-webkit-mask-box-image"
            | "-webkit-mask-box-image-source"
            | "-webkit-mask-box-image-slice"
            | "-webkit-mask-box-image-width"
            | "-webkit-mask-box-image-outset"
            | "-webkit-mask-box-image-repeat"
    )
}

/// Issue 234 — of the names [`is_legacy_mask_alias`] covers, the ones
/// that carry the **mask reference** itself: a non-`none` value on one of
/// these is what makes an element actually masked, exactly as
/// `mask-image` does on the standard road. The rest (`-webkit-mask-mode`,
/// `-webkit-mask-repeat`, …) modify a reference and paint identically to
/// no declaration at all when there is none, so they never trigger
/// `W0037` on their own — they are only *named* by a warning some
/// reference already triggered.
#[must_use]
pub fn is_legacy_mask_reference_alias(name: &str) -> bool {
    matches!(
        name,
        "-webkit-mask"
            | "-webkit-mask-image"
            | "-webkit-mask-box-image"
            | "-webkit-mask-box-image-source"
    )
}

// -----------------------------------------------------------------------------
// Per-grammar value parsers
// -----------------------------------------------------------------------------

/// Issue 262 (Phase 9) — parse a free-standing colour string into a
/// [`crate::css::value::Color`].
///
/// Convenience wrapper around [`parse_color_value`] for callers
/// outside the CSS rule-body parser. The parallel-XML CMYK recovery
/// pass in [`crate::svg::cmyk_recovery`] uses it to evaluate `fill` /
/// `stroke` attribute values lifted off raw SVG bytes — those values
/// are syntactically CSS-compatible colours but arrive as bare strings
/// (no surrounding declaration) so the existing `parse_color_value`
/// surface (which requires a `cssparser::Parser` already positioned at
/// a value token) is awkward to call directly.
///
/// Returns `None` for any input the colour parser rejects (malformed
/// function call, unknown identifier, etc.) — matching the silent
/// per-declaration drop semantics the engine uses elsewhere.
///
/// Pure: no side effects, no registry consultation. The returned
/// [`Color::Spot`] / [`Color::Named`] / [`Color::Mix`] variants carry
/// placeholder fallbacks that the cascade / emit-time resolvers patch
/// up against the document-scope registries.
#[must_use]
pub fn parse_color_string(input: &str) -> Option<crate::css::value::Color> {
    if nests_too_deep(input) {
        return None;
    }
    let mut parser_input = cssparser::ParserInput::new(input);
    let mut parser = cssparser::Parser::new(&mut parser_input);
    let value = parse_color_value(&mut parser).ok()?;
    // Reject any tokens after the colour value — strict mode avoids
    // accidentally accepting `red junk` as a colour.
    if !parser.is_exhausted() {
        return None;
    }
    if let CssValue::Color(c) = value {
        Some(c)
    } else {
        None
    }
}

pub(crate) fn parse_color_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    // CSS-wide keyword fast-path.
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Hash(s) | Token::IDHash(s) => parse_hex(&s)
            .map(|rgb| CssValue::Color(Color::Rgb(rgb)))
            .ok_or_else(|| location.new_unexpected_token_error(Token::Hash(s.clone()))),
        Token::Ident(s) => {
            // Issue 99 — `currentcolor` ident is a typed [`Color`]
            // parse-time sentinel. The cascade resolves it to the
            // inherited cascaded `color` at apply time so the full
            // typed parent variant (Rgb / Cmyk / Spot / Named)
            // survives end-to-end. Case-insensitive per CSS Color 5
            // §19.
            if s.eq_ignore_ascii_case("currentcolor") {
                return Ok(CssValue::Color(Color::CurrentColor));
            }
            if let Ok((r, g, b)) = parse_named_color(&s) {
                Ok(CssValue::Color(Color::Rgb(Rgb::new(r, g, b))))
            } else {
                // Unknown identifier in colour position is a parse error
                // — the declaration as a whole is invalid (CSS-wide
                // keywords were tried above).
                Err(location.new_unexpected_token_error(Token::Ident(s)))
            }
        }
        Token::Function(ref name) => {
            let name = name.clone();
            input.parse_nested_block(|nested| parse_color_function(&name, nested))
        }
        other => Err(location.new_unexpected_token_error(other)),
    }
}

fn parse_hex(s: &str) -> Option<Rgb> {
    // Issue 275 — `cssparser::parse_hash_color` returns alpha as f32 in
    // 0.0..=1.0. Quantize back to a u8 so `#rrggbbaa` / `#rgba` honour
    // their alpha channel through the cascade and into the PDF emit
    // pass. Fully-opaque hex (`#rrggbb` / `#rgb`) returns `a = 1.0`,
    // which round-trips to `255` — byte-identical to the pre-Issue-275
    // baseline.
    let (r, g, b, a) = parse_hash_color(s.as_bytes()).ok()?;
    Some(Rgb::new_rgba(r, g, b, unit_to_byte(a)))
}

fn parse_color_function<'i, 't>(
    name: &CowRcStr<'i>,
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    let lower = ascii_lower(name);
    match lower.as_str() {
        "rgb" | "rgba" => {
            // Issue 275 — capture the alpha channel end-to-end. Both the
            // legacy comma-separated form (`rgb(R, G, B[, A])` and
            // `rgba(R, G, B[, A])`, CSS Color 4 §4.1) and the modern
            // whitespace form with the `/` alpha separator
            // (`rgb(R G B[ / A])`, CSS Color 4 §4.1 modern syntax) are
            // accepted. Alpha is parsed as either a number in 0..=1 or
            // a percentage; both quantize to a u8 0..=255 stored on
            // `Rgb.a`. Missing alpha defaults to fully opaque (255) —
            // byte-identical to the pre-Issue-275 emit path.
            let r = parse_byte_component(input)?;
            // The presence of a comma after the first component decides
            // between the legacy comma-separated grammar and the modern
            // whitespace-separated grammar (CSS Color 4 §4.1 forbids
            // mixing the two).
            let legacy = input.try_parse(|p| p.expect_comma()).is_ok();
            let g = parse_byte_component(input)?;
            if legacy {
                input.expect_comma()?;
            }
            let b = parse_byte_component(input)?;
            let alpha = if legacy {
                // Optional comma + alpha in the legacy syntax.
                if input.try_parse(|p| p.expect_comma()).is_ok() {
                    Some(parse_alpha_component(input)?)
                } else {
                    None
                }
            } else {
                // Modern syntax — alpha is preceded by a `/`.
                if input.try_parse(|p| p.expect_delim('/')).is_ok() {
                    Some(parse_alpha_component(input)?)
                } else {
                    None
                }
            };
            let a_u8 = alpha.unwrap_or(255);
            Ok(CssValue::Color(Color::Rgb(Rgb::new_rgba(r, g, b, a_u8))))
        }
        "cmyk" => parse_cmyk_function(input, CmykMode::Managed),
        "device-cmyk" => parse_cmyk_function(input, CmykMode::Device),
        "color" => parse_named_color_function(input),
        // Issue 76 — `spot-color(<name>)` or `spot-color(<name>, <tint>)`.
        // The fallback for the cascade is sRGB black; the pipeline
        // overwrites it with the matching `@spot-color` rule's declared
        // fallback before computing the style map.
        "spot-color" => parse_spot_color_function(input),
        // Issue 99 — `color-mix(in <space>, <color> [<pct>], <color> [<pct>])`
        // per CSS Color 5 §17. Mix runs at cascade-apply time
        // (`otisk_color::mix::mix_colors`) so the args' `Color::Named`
        // / `Color::CurrentColor` resolve against the document's
        // registry / cascaded `color` instead of a parse-time
        // placeholder.
        "color-mix" => parse_color_mix_function(input),
        _ => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Function(name.clone())))
        }
    }
}

/// Parse the inside of a `spot-color(<name>)` / `spot-color(<name>, <tint>)`
/// call (Issue 76).
///
/// Grammar:
///
/// ```text
/// spot-color() = spot-color( <custom-ident> [, <number-or-percentage>]? )
/// ```
///
/// The fallback colour is **not** declared at the use site; it lives on
/// the matching `@spot-color` rule. The cascade carries a placeholder
/// (`Color::Rgb(0, 0, 0)`) until the pipeline patches it via a post-
/// parse pass that walks every `Color::Spot` and looks the registered
/// fallback up by name. The placeholder ensures the parser is byte-
/// deterministic and doesn't need to thread the spot registry into
/// every value parse.
fn parse_spot_color_function<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let raw = ident.as_ref();
    let bare = raw.strip_prefix("--").unwrap_or(raw).to_owned();
    if bare.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    let tint = if input.try_parse(|p| p.expect_comma()).is_ok() {
        let raw_tint = if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
            pct
        } else {
            input.expect_number()?
        };
        Some(raw_tint.clamp(0.0, 1.0))
    } else {
        None
    };
    Ok(CssValue::Color(Color::Spot {
        name: bare,
        tint,
        // Placeholder fallback — the pipeline patches with the
        // `@spot-color` rule's `fallback` descriptor after parse.
        fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
    }))
}

/// Parse the inside of a `color-mix(in <space> [<hue-policy>], <color>
/// [<pct>], <color> [<pct>])` call (Issue 99 + Issue 132 + Issue 133 —
/// CSS Color 5 §17 / CSS Color 4 §12).
///
/// Grammar (Phase 5 + Phase 6 + Issue 133):
///
/// ```text
/// color-mix() = color-mix( in <interpolation-space> <hue-policy>?,
///                          <color> <percentage>?,
///                          <color> <percentage>? )
/// <interpolation-space> = srgb | srgb-linear | cmyk | device-cmyk
///                       | display-p3                              -- Issue 132
///                       | oklab | oklch                           -- Issue 132
///                       | xyz | xyz-d50 | xyz-d65                 -- Issue 132 (xyz aliases xyz-d65)
/// <hue-policy>          = [ shorter | longer | increasing | decreasing ] hue
///                                                                 -- Issue 133
/// ```
///
/// **Issue 133** — the optional `<hue-policy>` trailer is meaningful
/// only for polar spaces (`oklch` today). For rectangular spaces the
/// policy is silently accepted and ignored, matching CSS Color 4 §13.
///
/// Percentage policy per CSS Color 5 §17 (mirrored by the cascade-time
/// mixer in [`otisk_color::mix`]):
///
/// * Both percentages omitted: each is 50%.
/// * One percentage present: the other is `100% - <present>`.
/// * Both present and summing to **exactly 100%** (the common case):
///   each component is interpolated at the declared ratio.
/// * Both present but summing to **< 100%**: Issue 133 honours CSS
///   Color 5 §17 alpha-multiplication — the component mix uses
///   `t = pct_b / (pct_a + pct_b)` and the result's alpha is scaled by
///   `sum/100`. Issue 427 — the alpha scale computed by
///   [`otisk_color::mix::compute_color_mix_weight`] is stored on the
///   [`Color::Mix`] sentinel and applied by the cascade-time mixer.
/// * Both present and summing to **> 100%**: clamped — the alpha scale
///   saturates at `1.0` and the parser surfaces a one-shot warning.
///
/// The result is a [`Color::Mix`] sentinel; the cascade resolves it at
/// apply time so the registry-aware path is reused. Unknown `<space>`
/// keywords surface a parse error and the declaration drops via the
/// usual CSS error-recovery path.
fn parse_color_mix_function<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    // 1. `in <space>`.
    input.expect_ident_matching("in")?;
    let space_ident = input.expect_ident()?.clone();
    let space_lower = ascii_lower(&space_ident);

    // 1a. Optional Issue 133 `<hue-policy>` trailer:
    //     [ shorter | longer | increasing | decreasing ] hue
    //
    // Accepted for any space; only consumed by polar working spaces
    // (`oklch` today). For rectangular spaces it is silently dropped
    // per CSS Color 4 §13. The canonical space string is built as
    // `"<space> <policy> hue"` so [`InterpolationSpace::from_keyword`]
    // round-trips.
    let hue_policy = input.try_parse(|p| -> Result<String, ParseError<'i, ()>> {
        let policy_ident = p.expect_ident()?.clone();
        let policy_lower = ascii_lower(&policy_ident);
        if !matches!(
            policy_lower.as_str(),
            "shorter" | "longer" | "increasing" | "decreasing"
        ) {
            return Err(p.new_error_for_next_token());
        }
        p.expect_ident_matching("hue")?;
        Ok(policy_lower)
    });

    // Build the canonical space string the cascade carries on
    // `Color::Mix.space`. For polar spaces with an explicit policy,
    // the canonical form is `"<space> <policy> hue"`; bare `oklch`
    // round-trips to the default `Shorter` policy.
    let space = match (space_lower.as_str(), hue_policy.as_ref()) {
        ("oklch", Ok(policy)) => format!("oklch {policy} hue"),
        _ => space_lower.clone(),
    };

    if otisk_color::InterpolationSpace::from_keyword(&space).is_none() {
        // Unknown interpolation space — surface a parse error so the
        // declaration drops via normal cascade error recovery.
        return Err(input.new_error_for_next_token());
    }

    input.expect_comma()?;

    // 2. First colour + optional percentage.
    let (a, pct_a) = parse_color_mix_arg(input)?;
    input.expect_comma()?;
    let (b, pct_b) = parse_color_mix_arg(input)?;

    // 3. Resolve the ratio per the §17 percentage policy. Issue 133
    // moves the math into the shared [`compute_color_mix_weight`]
    // helper so the alpha-multiplication semantics live next to the
    // mixer and stay unit-testable.
    let (ratio_a, alpha_scale) = otisk_color::mix::compute_color_mix_weight(pct_a, pct_b);
    if let (Some(pa), Some(pb)) = (pct_a, pct_b) {
        let sum = pa + pb;
        if (sum - 100.0).abs() > 0.01 {
            otisk_color::warn_percentage_sum_once(sum);
        }
    }

    Ok(CssValue::Color(Color::Mix {
        space,
        a: Box::new(a),
        b: Box::new(b),
        ratio_a,
        alpha_scale,
    }))
}

/// Parse one `<color> <percentage>?` argument to `color-mix()`.
///
/// The colour parser is the same [`parse_color_value`] used by every
/// other typed-Color surface, so `currentColor` / `color(--name …)` /
/// `cmyk(...)` / `device-cmyk(...)` / nested `color-mix(...)` are all
/// accepted as args. The percentage is optional and clamped to
/// `[0, 100]`.
fn parse_color_mix_arg<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(Color, Option<f32>), ParseError<'i, ()>> {
    // Phase 5 accepts the percentage either before *or* after the
    // colour token — CSS Color 5 §17 lets the author write
    // `<percentage> <color>` or `<color> <percentage>`. We try both
    // orderings to maximise compatibility with hand-authored CSS.
    let pct_first = input.try_parse(|p| p.expect_percentage()).ok();
    // `transparent` (transparent black, CSS Color 4 §6.4) is the usual
    // way to fade a colour with `color-mix()`.
    if input
        .try_parse(|p| p.expect_ident_matching("transparent"))
        .is_ok()
    {
        let pct = pct_first.or_else(|| input.try_parse(|p| p.expect_percentage()).ok());
        return Ok((
            Color::Rgb(Rgb::new_rgba(0, 0, 0, 0)),
            pct.map(|raw| (raw * 100.0).clamp(0.0, 100.0)),
        ));
    }
    let color_val = parse_color_value(input)?;
    let color = match color_val {
        CssValue::Color(c) => c,
        _ => return Err(input.new_error_for_next_token()),
    };
    let pct = if pct_first.is_some() {
        pct_first
    } else {
        input.try_parse(|p| p.expect_percentage()).ok()
    };
    let pct = pct.map(|raw| (raw * 100.0).clamp(0.0, 100.0));
    Ok((color, pct))
}

/// Parse the inside of a `color(<name> <components> [/ <fallback>])`
/// call.
///
/// Issue 72 + CSS Color 5 §6.2. The first token is the profile name,
/// matched as a custom-ident: a `--`-prefixed dashed-ident is the
/// recommended form, plain idents are accepted too. Then comes one or
/// more `<number> | <percentage>` components (the count depends on the
/// profile's data colour space — RGB takes 3, CMYK takes 4, GRAY takes
/// 1 — but the parser is space-blind here; it just collects whatever
/// the author wrote, clamped to `[0, 1]`, and the registry-aware
/// resolution at emit time decides what to do with mismatches).
/// Finally an optional `/ <fallback-color>` clause that the cascade
/// uses verbatim when the named profile is missing or the emit path
/// can't honour it.
fn parse_named_color_function<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    // 1. Profile name (custom-ident). Strip the leading `--` so the
    //    registry key matches the parsed `@color-profile` rule.
    let ident = input.expect_ident()?.clone();
    let raw = ident.as_ref();
    let bare = raw.strip_prefix("--").unwrap_or(raw).to_owned();
    if bare.is_empty() {
        return Err(input.new_error_for_next_token());
    }

    // 2. Components. Loop until we hit `/` or end of args.
    let mut components: Vec<f32> = Vec::new();
    loop {
        // Don't consume the `/` separator — the alpha / fallback clause
        // owns it.
        if input.try_parse(|p| p.expect_delim('/')).is_ok() {
            // We just consumed the slash; rewind by re-trying a parse —
            // cssparser doesn't expose `rewind`, so instead we go
            // straight to the fallback parse below and skip the second
            // expect_delim call.
            return finish_named_color_with_fallback(input, bare, components);
        }
        if input.is_exhausted() {
            break;
        }
        let raw_value = if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
            pct
        } else if let Ok(n) = input.try_parse(|p| p.expect_number()) {
            n
        } else {
            return Err(input.new_error_for_next_token());
        };
        components.push(clamp_cmyk_component(raw_value));
    }
    Ok(CssValue::Color(Color::Named {
        name: bare,
        components,
        fallback: Box::new(Color::Rgb(Rgb::new(0, 0, 0))),
    }))
}

/// Finish a `color(--name … / <fallback>)` parse — invoked once the
/// slash has been consumed in [`parse_named_color_function`]. The
/// fallback is parsed via the regular [`parse_color_value`] entry
/// point so every existing colour grammar (`#rgb`, `rgb()`, named,
/// `cmyk()`, …) round-trips. When the fallback parse fails, the rule
/// as a whole is invalid per CSS error-recovery — we surface the error
/// rather than silently sticking sRGB black.
fn finish_named_color_with_fallback<'i, 't>(
    input: &mut Parser<'i, 't>,
    name: String,
    components: Vec<f32>,
) -> Result<CssValue, ParseError<'i, ()>> {
    let fallback = match parse_color_value(input)? {
        CssValue::Color(c) => c,
        _ => return Err(input.new_error_for_next_token()),
    };
    Ok(CssValue::Color(Color::Named {
        name,
        components,
        fallback: Box::new(fallback),
    }))
}

/// Parse the inside of a `cmyk(...)` or `device-cmyk(...)` call.
///
/// CSS Color 5 §6.6 / §6.7 grammar (simplified for Phase 4 Issue 70):
///
/// ```text
/// cmyk()        = cmyk(        <component>{4} )
/// device-cmyk() = device-cmyk( <component>{4} )
/// <component>   = <number> | <percentage>
/// ```
///
/// Both comma-separated (`cmyk(c, m, y, k)`) and space-separated
/// (`cmyk(c m y k)`) forms are accepted; mixing the two — e.g. a single
/// comma followed by three space-separated values — is rejected.
/// Numbers are interpreted as already-normalised `[0, 1]` ink
/// coverages; percentages map `0%..100%` to `0.0..1.0`. Out-of-range
/// components are clamped and the first such clamp logs an
/// `eprintln!` (one-shot — see [`Color::to_rgb_fallback`]).
///
/// Alpha (`/ <alpha>`) is **not** parsed: the Phase 1 pipeline is
/// opaque-only and Phase 4 keeps it that way until Issue 76 (spot /
/// transparency).
fn parse_cmyk_function<'i, 't>(
    input: &mut Parser<'i, 't>,
    mode: CmykMode,
) -> Result<CssValue, ParseError<'i, ()>> {
    let c = parse_cmyk_component(input)?;
    let comma_form = input.try_parse(|p| p.expect_comma()).is_ok();
    let m = parse_cmyk_component(input)?;
    if comma_form {
        input.expect_comma()?;
    }
    let y = parse_cmyk_component(input)?;
    if comma_form {
        input.expect_comma()?;
    }
    let k = parse_cmyk_component(input)?;
    Ok(CssValue::Color(Color::Cmyk { c, m, y, k, mode }))
}

/// One CMYK component. Returns the clamped `[0, 1]` value and logs a
/// one-shot warning the first time clamping actually fires.
fn parse_cmyk_component<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let raw = if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        // `expect_percentage` already divides by 100 — `50%` arrives as `0.5`.
        pct
    } else {
        input.expect_number()?
    };
    Ok(clamp_cmyk_component(raw))
}

/// Clamp a raw CMYK component to `[0, 1]`. The first out-of-range
/// value across the process emits a single `eprintln!`.
fn clamp_cmyk_component(raw: f32) -> f32 {
    if !(0.0..=1.0).contains(&raw)
        && !CMYK_CLAMP_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        eprintln!(
            "otisk: cmyk() component out of range ({}); clamped to [0, 1]",
            raw
        );
    }
    raw.clamp(0.0, 1.0)
}

/// One-shot guard for the clamp warning. Mirrors `CMYK_FALLBACK_WARNED`
/// in `value.rs` — same rationale (loud in dev, quiet under load).
static CMYK_CLAMP_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn parse_byte_component<'i, 't>(input: &mut Parser<'i, 't>) -> Result<u8, ParseError<'i, ()>> {
    if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        // expect_percentage returns the 0..1 nominal value.
        return Ok(unit_to_byte(pct));
    }
    let n = input.expect_number()?;
    Ok(n.round().clamp(0.0, 255.0) as u8)
}

/// Issue 275 — parse a CSS Color 4 §4.1 alpha component for the
/// `rgb()` / `rgba()` functions. Accepts either a bare number in
/// 0.0..=1.0 (clamped) or a percentage in 0%..=100% (also clamped).
/// Quantised to a u8 0..=255 so the alpha rides on [`Rgb::a`] through
/// the cascade and into the PDF emit pass.
///
/// Percent and number forms round to the same `u8` for the same
/// fractional value (e.g. `0.5` and `50%` both round to `128`).
fn parse_alpha_component<'i, 't>(input: &mut Parser<'i, 't>) -> Result<u8, ParseError<'i, ()>> {
    if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        return Ok(unit_to_byte(pct));
    }
    let n = input.expect_number()?;
    Ok(unit_to_byte(n))
}

fn parse_length_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    // Issue 368 — `calc(<expr>)`. Attempt the function first; on success
    // canonicalize to a linear form. A percent term is only valid when
    // the property accepts percents (`allow_percent`).
    if let Ok(calc) = input.try_parse(|p| parse_calc_function(p, allow_percent)) {
        return Ok(calc_to_css_value(calc));
    }
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let Some(unit) = length_unit(unit) else {
                return Err(location.new_unexpected_token_error(Token::Dimension {
                    has_sign: false,
                    value,
                    int_value: None,
                    unit: unit.clone(),
                }));
            };
            Ok(CssValue::Length(LengthValue::new(value, unit)))
        }
        Token::Percentage { unit_value, .. } if allow_percent => Ok(CssValue::Length(
            LengthValue::new(unit_value * 100.0, LengthUnit::Percent),
        )),
        Token::Number { value: 0.0, .. } => {
            // Bare `0` is a valid length per CSS Values 3 §5.3.
            Ok(CssValue::Length(LengthValue::new(0.0, LengthUnit::Px)))
        }
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// `gap: <'row-gap'> <'column-gap'>?` (CSS Box Alignment 3 §8.3). One
/// value sets both axes and stays [`Property::Gap`]; two values become
/// [`Property::GapShorthand`] as `[row, column]` (GH #100). Each half uses
/// the longhands' grammar, so percentages and `calc()` behave the same. A
/// CSS-wide keyword is only valid alone, and a third value is rejected by
/// the caller's `expect_exhausted`.
fn parse_gap_shorthand<'i, 't>(input: &mut Parser<'i, 't>) -> Result<Property, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(Property::Gap(CssValue::Keyword(kw)));
    }
    let gap_half = |p: &mut Parser<'i, '_>| -> Result<CssValue, ParseError<'i, ()>> {
        match parse_length_value(p, true)? {
            CssValue::Keyword(_) => Err(p.new_custom_error(())),
            v => Ok(v),
        }
    };
    let row = gap_half(input)?;
    if input.is_exhausted() {
        return Ok(Property::Gap(row));
    }
    let column = gap_half(input)?;
    Ok(Property::GapShorthand(Box::new([row, column])))
}

fn parse_length_or_auto_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(CssValue::Keyword(KeywordValue::Auto));
    }
    parse_length_value(input, true)
}

// -----------------------------------------------------------------------------
// Issue 368 — calc() expression parser
// -----------------------------------------------------------------------------

/// Intermediate value during calc() evaluation: a node is either a pure
/// dimensionless number or a dimensioned linear form ([`CalcLength`]).
///
/// The split is what enforces CSS Values 3 §10's type rules: `+` / `-`
/// require both operands the same kind; `*` requires at least one side a
/// number; `/` requires the divisor a number. Mixing length and percent
/// is allowed (both live inside one [`CalcLength`]) because the linear
/// form keeps them as separate coefficients — that is the whole point of
/// the carrier.
///
/// All accumulation is `f64` for determinism; the final narrow to `f32`
/// happens once in [`calc_to_css_value`].
#[derive(Clone, Copy, Debug)]
enum CalcVal {
    /// A dimensionless number (`2`, `0.5`, `3 * 4`).
    Number(f64),
    /// A dimensioned sum: `pt·1 + percent·% + em·em + rem·rem`.
    Length {
        pt: f64,
        percent: f64,
        em: f64,
        rem: f64,
    },
}

impl CalcVal {
    fn zero_length() -> Self {
        CalcVal::Length {
            pt: 0.0,
            percent: 0.0,
            em: 0.0,
            rem: 0.0,
        }
    }

    /// Scale every component by `k` (used for `*` / `/` and unary `-`).
    fn scale(self, k: f64) -> Self {
        match self {
            CalcVal::Number(n) => CalcVal::Number(n * k),
            CalcVal::Length {
                pt,
                percent,
                em,
                rem,
            } => CalcVal::Length {
                pt: pt * k,
                percent: percent * k,
                em: em * k,
                rem: rem * k,
            },
        }
    }
}

/// Combine two calc values with `+` (or `-` after negating the rhs).
/// Per CSS Values 3 §10.2 both operands must be the same kind. Returns
/// `None` on a type mismatch (number ± length) — the declaration is then
/// dropped at parse, per spec.
fn calc_add(a: CalcVal, b: CalcVal) -> Option<CalcVal> {
    match (a, b) {
        (CalcVal::Number(x), CalcVal::Number(y)) => Some(CalcVal::Number(x + y)),
        (
            CalcVal::Length {
                pt: p0,
                percent: q0,
                em: e0,
                rem: r0,
            },
            CalcVal::Length {
                pt: p1,
                percent: q1,
                em: e1,
                rem: r1,
            },
        ) => Some(CalcVal::Length {
            pt: p0 + p1,
            percent: q0 + q1,
            em: e0 + e1,
            rem: r0 + r1,
        }),
        // number ± length is a type error.
        _ => None,
    }
}

/// Combine with `*`: at least one side must be a number (CSS Values 3
/// §10.3). `length * length` is invalid → `None`.
fn calc_mul(a: CalcVal, b: CalcVal) -> Option<CalcVal> {
    match (a, b) {
        (CalcVal::Number(x), CalcVal::Number(y)) => Some(CalcVal::Number(x * y)),
        (CalcVal::Number(k), other) | (other, CalcVal::Number(k)) => Some(other.scale(k)),
        // length * length is dimensionally invalid (CSS Values 3 §10.3).
        (CalcVal::Length { .. }, CalcVal::Length { .. }) => None,
    }
}

/// Combine with `/`: the divisor must be a number and non-zero (CSS
/// Values 3 §10.3; division-by-zero is invalid at parse). `length /
/// length` is invalid → `None`.
fn calc_div(a: CalcVal, b: CalcVal) -> Option<CalcVal> {
    match b {
        CalcVal::Number(0.0) => None,
        CalcVal::Number(k) => Some(a.scale(1.0 / k)),
        CalcVal::Length { .. } => None,
    }
}

/// Convert the parsed top-level calc value into a [`CssValue`]. A
/// pure-absolute result (no percent / em / rem) collapses to a plain
/// [`CssValue::Length`] in points so the rest of the pipeline never sees
/// a `Calc` carrier for it; otherwise a [`CssValue::Calc`] is emitted.
///
/// A bare number at the top level (e.g. `calc(2 * 3)`) is invalid for a
/// `<length>` context — but `parse_calc_function` already rejects that by
/// requiring a `Length` result.
fn calc_to_css_value(calc: CalcLength) -> CssValue {
    if calc.is_absolute() {
        CssValue::Length(LengthValue::new(calc.pt, LengthUnit::Pt))
    } else {
        CssValue::Calc(calc)
    }
}

/// Parse `calc( <calc-sum> )` and return the canonicalized linear form,
/// or `Err` (declaration dropped) on a syntax / type error. The top
/// level must evaluate to a length (a bare number is rejected for a
/// `<length>` context). `allow_percent` mirrors the property's grammar —
/// a percent term in a property that does not accept percentages is a
/// type error.
fn parse_calc_function<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CalcLength, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let name = input.expect_function()?.clone();
    if !name.eq_ignore_ascii_case("calc") {
        return Err(location.new_unexpected_token_error(Token::Function(name)));
    }
    let val = input.parse_nested_block(|p| parse_calc_sum(p, allow_percent))?;
    match val {
        CalcVal::Length {
            pt,
            percent,
            em,
            rem,
        } => Ok(CalcLength {
            // Single narrow to f32, fixed order: the f64 sums above are
            // associativity-fixed (strict left-to-right in the grammar),
            // so this is byte-deterministic native↔WASM.
            pt: pt as f32,
            percent: percent as f32,
            em: em as f32,
            rem: rem as f32,
        }),
        // A top-level bare number is not a valid `<length>`.
        CalcVal::Number(_) => Err(location.new_custom_error(())),
    }
}

/// `<calc-sum> = <calc-product> [ [ '+' | '-' ] <calc-product> ]*`
///
/// Whitespace is **required** around `+` and `-` (CSS Values 3 §10.1):
/// `1px+2px` is invalid, `1px + 2px` is valid. cssparser tokenizes
/// `+`/`-` adjacent to a number as part of the number's sign, so we read
/// the operator via [`Parser::next_including_whitespace`] and require a
/// surrounding whitespace token — matching the spec's grammar.
fn parse_calc_sum<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CalcVal, ParseError<'i, ()>> {
    let mut acc = parse_calc_product(input, allow_percent)?;
    loop {
        // A `+` / `-` operator must be preceded by whitespace. Peek the
        // next significant token: if it is a Delim('+'/'-') the required
        // leading whitespace was already consumed by `parse_calc_product`
        // returning at a token boundary; we additionally require trailing
        // whitespace before the operand.
        let op = {
            let state = input.state();
            match input.next_including_whitespace() {
                // Leading whitespace before the operator.
                Ok(Token::WhiteSpace(_)) => match input.next() {
                    Ok(Token::Delim('+')) => Some(true),
                    Ok(Token::Delim('-')) => Some(false),
                    _ => {
                        input.reset(&state);
                        None
                    }
                },
                _ => {
                    input.reset(&state);
                    None
                }
            }
        };
        let Some(is_plus) = op else { break };
        // Trailing whitespace after the operator is required too.
        match input.next_including_whitespace() {
            Ok(Token::WhiteSpace(_)) => {}
            _ => return Err(input.new_custom_error(())),
        }
        let rhs = parse_calc_product(input, allow_percent)?;
        let rhs = if is_plus { rhs } else { rhs.scale(-1.0) };
        acc = calc_add(acc, rhs).ok_or_else(|| input.new_custom_error(()))?;
    }
    Ok(acc)
}

/// `<calc-product> = <calc-value> [ [ '*' | '/' ] <calc-value> ]*`
///
/// `*` and `/` do **not** require surrounding whitespace (CSS Values 3
/// §10.1). Multiplication / division bind tighter than `+` / `-`.
fn parse_calc_product<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CalcVal, ParseError<'i, ()>> {
    let mut acc = parse_calc_value(input, allow_percent)?;
    loop {
        let op = input.try_parse(|p| -> Result<char, ParseError<'i, ()>> {
            match p.next()? {
                Token::Delim('*') => Ok('*'),
                Token::Delim('/') => Ok('/'),
                _ => Err(p.new_custom_error(())),
            }
        });
        let Ok(op) = op else { break };
        let rhs = parse_calc_value(input, allow_percent)?;
        acc = match op {
            '*' => calc_mul(acc, rhs),
            _ => calc_div(acc, rhs),
        }
        .ok_or_else(|| input.new_custom_error(()))?;
    }
    Ok(acc)
}

/// `<calc-value> = <number> | <length> | <percentage> | ( <calc-sum> )
///              | calc( <calc-sum> )`
///
/// Nested parentheses and nested `calc()` recurse. A leading `-` / `+`
/// delim is handled by cssparser as part of the number / dimension sign.
fn parse_calc_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CalcVal, ParseError<'i, ()>> {
    // Parenthesised sub-expression or nested calc().
    if let Ok(v) = input.try_parse(|p| {
        p.expect_parenthesis_block()?;
        p.parse_nested_block(|pp| parse_calc_sum(pp, allow_percent))
    }) {
        return Ok(v);
    }
    if let Ok(v) = input.try_parse(|p| {
        let loc = p.current_source_location();
        let name = p.expect_function()?.clone();
        if !name.eq_ignore_ascii_case("calc") {
            return Err(loc.new_unexpected_token_error(Token::Function(name)));
        }
        p.parse_nested_block(|pp| parse_calc_sum(pp, allow_percent))
    }) {
        return Ok(v);
    }
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Number { value, .. } => Ok(CalcVal::Number(value as f64)),
        Token::Percentage { unit_value, .. } if allow_percent => Ok(CalcVal::Length {
            pt: 0.0,
            percent: (unit_value as f64) * 100.0,
            em: 0.0,
            rem: 0.0,
        }),
        Token::Dimension {
            value, ref unit, ..
        } => {
            let v = value as f64;
            let unit_lower = ascii_lower(unit);
            let mut out = CalcVal::zero_length();
            match unit_lower.as_str() {
                // Absolute units fold to points at parse time
                // (CSS Values 3 §6.1 ratios).
                "px" => set_calc_pt(&mut out, v * 72.0 / 96.0),
                "pt" => set_calc_pt(&mut out, v),
                "mm" => set_calc_pt(&mut out, v * 72.0 / 25.4),
                "cm" => set_calc_pt(&mut out, v * 72.0 / 2.54),
                "in" => set_calc_pt(&mut out, v * 72.0),
                "pc" => set_calc_pt(&mut out, v * 12.0),
                // Font-relative units stay symbolic until compute.
                "em" => set_calc_em(&mut out, v),
                "rem" => set_calc_rem(&mut out, v),
                _ => {
                    return Err(location.new_unexpected_token_error(Token::Dimension {
                        has_sign: false,
                        value,
                        int_value: None,
                        unit: unit.clone(),
                    }))
                }
            }
            Ok(out)
        }
        other => Err(location.new_unexpected_token_error(other)),
    }
}

fn set_calc_pt(v: &mut CalcVal, pt: f64) {
    if let CalcVal::Length { pt: p, .. } = v {
        *p = pt;
    }
}
fn set_calc_em(v: &mut CalcVal, em: f64) {
    if let CalcVal::Length { em: e, .. } = v {
        *e = em;
    }
}
fn set_calc_rem(v: &mut CalcVal, rem: f64) {
    if let CalcVal::Length { rem: r, .. } = v {
        *r = rem;
    }
}

/// Issue 364 — non-negative variant of [`parse_length_value`].
///
/// Parses the same grammar but returns `Err` when the resolved
/// `<length>` / `<percentage>` is negative. The error triggers
/// cssparser's standard declaration-drop recovery, so the cascade
/// keeps the previously-declared (valid) value rather than letting a
/// negative win and flow into layout. Per CSS 2.1 §10.2 / §8.4 a
/// negative width / height / min / max / padding is a parse error, not
/// a clamp-to-zero; per CSS Fonts 4 §3.5 the same holds for
/// `font-size` (Issue 408). CSS-wide keywords and bare `0` pass
/// through.
///
/// Signed properties (margins, insets, `text-indent`, `letter-spacing`,
/// `word-spacing`, `vertical-align`) keep the unguarded
/// [`parse_length_value`].
fn parse_nonneg_length_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_percent: bool,
) -> Result<CssValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let value = parse_length_value(input, allow_percent)?;
    if let CssValue::Length(ref l) = value {
        if l.value < 0.0 {
            return Err(location.new_custom_error(()));
        }
    }
    Ok(value)
}

/// Issue 364 — non-negative `<length> | auto` (width / height / min-*
/// / max-*). Mirrors [`parse_length_or_auto_value`] but rejects a
/// negative length / percentage via [`parse_nonneg_length_value`].
fn parse_nonneg_length_or_auto_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(CssValue::Keyword(KeywordValue::Auto));
    }
    parse_nonneg_length_value(input, true)
}

/// `padding` shorthand parser (CSS 2.1 §8.5.4). Accepts 1-4
/// `<length | percentage>` values plus CSS-wide keywords (`inherit` /
/// `initial` / `unset`). Per CSS Cascade 4 §3.4.3, CSS-wide keywords
/// only appear in the 1-value form — `padding: inherit 1em` is invalid.
///
/// Emits [`Property::Padding`] for the 1-value form (uniform fill, and
/// the carrier of a CSS-wide keyword) and [`Property::PaddingShorthand`]
/// for 2-4 values. The computed-style
/// apply pass resolves each side against the box's own font-size for
/// `em` and against the containing block for `%`.
///
/// Expansion follows CSS 2.1 §8.5.4:
///   2 values → `[v0, v1, v0, v1]`
///   3 values → `[v0, v1, v2, v1]`
///   4 values → `[v0, v1, v2, v3]`
fn parse_padding_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(Property::Padding(CssValue::Keyword(kw)));
    }
    Ok(
        match parse_edges_shorthand_values(input, |p| parse_nonneg_length_value(p, true))? {
            EdgesShorthand::Single(v) => Property::Padding(v),
            EdgesShorthand::Four(b) => Property::PaddingShorthand(b),
        },
    )
}

/// `margin` shorthand parser (CSS 2.1 §8.3). Same grammar as
/// [`parse_padding_shorthand`] except each value may also be the `auto`
/// keyword (margins can collapse / centre with `auto`; paddings cannot).
fn parse_margin_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(Property::Margin(CssValue::Keyword(kw)));
    }
    Ok(
        match parse_edges_shorthand_values(input, parse_length_or_auto_value)? {
            EdgesShorthand::Single(v) => Property::Margin(v),
            EdgesShorthand::Four(b) => Property::MarginShorthand(b),
        },
    )
}

/// Either a single declared edge value (caller emits a single-value
/// `Property::Padding` / `Property::Margin`) or a fully-expanded
/// `[top, right, bottom, left]` array (2-4 declared values).
enum EdgesShorthand {
    Single(CssValue),
    Four(Box<[CssValue; 4]>),
}

/// Read 1-4 edge values via `value_parser`, then expand per CSS 2.1
/// §8.5.4 / §8.3 into either a single value (1 declared) or a 4-element
/// `[top, right, bottom, left]` array.
fn parse_edges_shorthand_values<'i, 't, F>(
    input: &mut Parser<'i, 't>,
    mut value_parser: F,
) -> Result<EdgesShorthand, ParseError<'i, ()>>
where
    F: for<'a> FnMut(&mut Parser<'i, 'a>) -> Result<CssValue, ParseError<'i, ()>>,
{
    let mut values: Vec<CssValue> = Vec::with_capacity(4);
    while values.len() < 4 {
        match input.try_parse(&mut value_parser) {
            Ok(v) => values.push(v),
            Err(_) => break,
        }
    }
    match values.len() {
        0 => Err(input.new_error_for_next_token()),
        1 => Ok(EdgesShorthand::Single(values.pop().expect("len() == 1"))),
        2 => {
            let v1 = values.pop().expect("len() == 2");
            let v0 = values.pop().expect("len() == 1");
            Ok(EdgesShorthand::Four(Box::new([
                v0.clone(),
                v1.clone(),
                v0,
                v1,
            ])))
        }
        3 => {
            let b = values.pop().expect("len() == 3");
            let rl = values.pop().expect("len() == 2");
            let t = values.pop().expect("len() == 1");
            Ok(EdgesShorthand::Four(Box::new([t, rl.clone(), b, rl])))
        }
        _ => {
            // 4 — `while` caps at 4.
            let l = values.pop().expect("len() == 4");
            let b = values.pop().expect("len() == 3");
            let r = values.pop().expect("len() == 2");
            let t = values.pop().expect("len() == 1");
            Ok(EdgesShorthand::Four(Box::new([t, r, b, l])))
        }
    }
}

/// Parse a CSS Logical Properties 1 §4 2-value shorthand into a
/// [`LogicalPair`] using the `<length | percentage | auto>` grammar
/// (Issue 216). 1 value duplicates into both edges; 2 values map
/// `start → end`. CSS-wide keywords (`inherit` / `initial` / `unset`)
/// only parse in the 1-value form per CSS Cascade 4 §3.4.3 — every
/// longhand a shorthand covers receives the same CSS-wide keyword.
fn parse_logical_pair_length_or_auto<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LogicalPair, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        let v = CssValue::Keyword(kw);
        return Ok(LogicalPair {
            start: v.clone(),
            end: v,
        });
    }
    let first = parse_length_or_auto_value(input)?;
    match input.try_parse(parse_length_or_auto_value) {
        Ok(second) => Ok(LogicalPair {
            start: first,
            end: second,
        }),
        Err(_) => Ok(LogicalPair {
            start: first.clone(),
            end: first,
        }),
    }
}

/// Same shape as [`parse_logical_pair_length_or_auto`] but rejects
/// `auto` — used by `padding-block` / `padding-inline` whose grammar
/// per CSS Logical Properties 1 §5 is `<length | percentage>{1,2}`,
/// matching the physical `padding` longhands.
fn parse_logical_pair_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LogicalPair, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        let v = CssValue::Keyword(kw);
        return Ok(LogicalPair {
            start: v.clone(),
            end: v,
        });
    }
    let first = parse_nonneg_length_value(input, true)?;
    match input.try_parse(|p| parse_nonneg_length_value(p, true)) {
        Ok(second) => Ok(LogicalPair {
            start: first,
            end: second,
        }),
        Err(_) => Ok(LogicalPair {
            start: first.clone(),
            end: first,
        }),
    }
}

/// Parse the CSS Logical Properties 1 §6.2 `inset` shorthand:
/// 1 / 2 / 3 / 4 `<length | percentage | auto>` values applied to
/// `top` / `right` / `bottom` / `left` under the same expansion as
/// `margin` / `padding` (Issue 216).
fn parse_inset_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<InsetShorthand, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        let v = CssValue::Keyword(kw);
        return Ok(InsetShorthand {
            top: v.clone(),
            right: v.clone(),
            bottom: v.clone(),
            left: v,
        });
    }
    let mut values: Vec<CssValue> = Vec::with_capacity(4);
    while let Ok(v) = input.try_parse(parse_length_or_auto_value) {
        values.push(v);
        if values.len() == 4 {
            break;
        }
    }
    let (top, right, bottom, left) = match values.as_slice() {
        [v] => (v.clone(), v.clone(), v.clone(), v.clone()),
        [t, rl] => (t.clone(), rl.clone(), t.clone(), rl.clone()),
        [t, rl, b] => (t.clone(), rl.clone(), b.clone(), rl.clone()),
        [t, r, b, l] => (t.clone(), r.clone(), b.clone(), l.clone()),
        _ => return Err(input.new_error_for_next_token()),
    };
    Ok(InsetShorthand {
        top,
        right,
        bottom,
        left,
    })
}

/// Issue 186 — parse the CSS Fonts 4 §3.2 `font` shorthand.
///
/// Grammar (simplified):
///   `font: [ style? variant? weight? stretch? ] size [ / line-height ]? family`
///
/// All four optional ident prefixes are mutually distinguished by
/// keyword set:
///   - `font-style`: italic | oblique | normal
///   - `font-variant` (CSS2): small-caps | normal
///   - `font-weight`: bold | bolder | lighter | normal | <number>
///   - `font-stretch`: ultra-condensed … ultra-expanded | normal
///
/// We consume up to four ident tokens, classify each, then parse the
/// size + optional /line-height + family. Unknown idents bubble out as
/// `Err` so a malformed declaration fails to match (the cascade then
/// drops it cleanly).
fn parse_font_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        // `font: inherit | initial | unset` — return an empty shorthand;
        // the cascade then leaves each longhand at its default.
        return Ok(FontShorthand::default());
    }
    let mut style: Option<AtomString> = None;
    let mut weight: Option<CssValue> = None;
    let mut variant_caps: Option<FontVariantCapsValue> = None;
    let mut stretch: Option<FontStretchValue> = None;

    // Up to four leading idents (style / variant / weight / stretch).
    // We classify each by its keyword set; numbers go to `weight`.
    for _ in 0..4 {
        // Try to parse a numeric font-weight first (100..900).
        let saved = input.state();
        if let Ok(n) = input.try_parse(|p| p.expect_integer()) {
            if (100..=1000).contains(&n) {
                // Issue 390 — store the same typed `CssValue` the
                // `font-weight` longhand yields (a `<number>`) so both
                // routes funnel through `resolve_font_weight`.
                weight = Some(CssValue::Number(n as f32));
                continue;
            }
            // Not a weight value — rewind so the size parser can pick
            // up the number as a length.
            input.reset(&saved);
            break;
        }
        let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) else {
            break;
        };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "italic" | "oblique" => {
                style = Some(AtomString::from(lower.as_str()));
            }
            // Issue 390 — store the weight keyword verbatim as a typed
            // ident (matching the `font-weight` longhand parser) so the
            // compute pass resolves `bolder` / `lighter` relative to the
            // inherited weight (CSS Fonts 4 §4.2) through the SAME
            // `resolve_font_weight` path — no more hardcoded 700 / 300.
            "bold" | "bolder" | "lighter" => {
                weight = Some(CssValue::Ident(AtomString::from(lower.as_str())));
            }
            "normal" => {
                // Could be style/variant/weight/stretch normal, all of
                // which the shorthand resets to `normal` anyway.
            }
            "small-caps" => variant_caps = Some(FontVariantCapsValue::SmallCaps),
            other => match font_stretch_keyword(other) {
                Some(value) => stretch = Some(value),
                None => {
                    input.reset(&saved);
                    break;
                }
            },
        }
    }

    // Required: font-size (length or percentage). Issue 408 — the size
    // component shares the longhand's non-negative grammar (CSS Fonts 4
    // §3.5), so `font: -5pt serif` errors here and drops the whole
    // shorthand declaration.
    let font_size_val = parse_nonneg_length_value(input, true)?;

    // Optional: `/line-height`. Issue 404 — delegate to the longhand
    // grammar (`parse_line_height_value`), which tries `normal`, then a
    // bare `<number>` (BEFORE the length branch so `1.5` is consumed as
    // a unitless multiplier rather than failing as a dimension — the
    // pre-404 code only called `parse_length_value` here, so the single
    // most common spelling `font: italic 12pt/1.5 Georgia, serif`
    // errored out and dropped the ENTIRE declaration), then
    // length / percentage / calc. The typed `LineHeightValue` keeps the
    // number/percent/length distinction for the apply site.
    let line_height_val = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        Some(parse_line_height_value(input)?)
    } else {
        None
    };

    // Required: font-family list.
    let family_val = parse_font_family_value(input)?;

    Ok(FontShorthand {
        font_size: Some(font_size_val),
        line_height: line_height_val,
        font_family: Some(family_val),
        font_weight: weight,
        font_style: style,
        font_variant_caps: variant_caps,
        font_stretch: stretch,
    })
}

/// Issue 196 — parse `overflow: visible | hidden | scroll | auto |
/// clip`. CSS-wide keywords collapse to `Visible`; non-`visible`
/// idents collapse to `Hidden` (paginated PDF has no scrollbars).
fn parse_overflow_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OverflowValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OverflowValue::Visible);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "visible" => OverflowValue::Visible,
        "hidden" | "scroll" | "auto" | "clip" => OverflowValue::Hidden,
        // Issue 386 — an unrecognised keyword makes the declaration
        // invalid; it must drop so the cascade keeps the prior value
        // rather than letting garbage compute the initial value.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 229 — parse a `<length-percentage>` for `clip-path` basic-
/// shape parameters. Lengths resolve to points via the same fixed
/// ratios as [`parse_shape_length_pt`]; percentages are recorded as
/// the literal author-written number (so `50%` → `Percent(50.0)`).
/// A bare `<number>` is accepted as an ergonomic shortcut equivalent
/// to `pt` (matching CSS Shapes 1 §3.5 author tolerance).
fn parse_clip_path_length_or_percent<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ClipPathLengthOrPercent, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            match unit_lower.as_str() {
                "pt" => Ok(ClipPathLengthOrPercent::Length(value)),
                "px" => Ok(ClipPathLengthOrPercent::Length(value * PAGE_PX_TO_PT)),
                "mm" => Ok(ClipPathLengthOrPercent::Length(value * PAGE_MM_TO_PT)),
                "cm" => Ok(ClipPathLengthOrPercent::Length(value * PAGE_CM_TO_PT)),
                "in" => Ok(ClipPathLengthOrPercent::Length(value * PAGE_IN_TO_PT)),
                "pc" => Ok(ClipPathLengthOrPercent::Length(value * PAGE_PC_TO_PT)),
                _ => Err(location.new_unexpected_token_error(Token::Dimension {
                    has_sign: false,
                    value,
                    int_value: None,
                    unit: unit.clone(),
                })),
            }
        }
        Token::Percentage { unit_value, .. } => {
            Ok(ClipPathLengthOrPercent::Percent(unit_value * 100.0))
        }
        Token::Number { value, .. } => Ok(ClipPathLengthOrPercent::Length(value)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Issue 229 — parse a `<shape-radius>` for `circle()` / `ellipse()`
/// (CSS Shapes 1 §3.4). Accepts `closest-side`, `farthest-side`, or a
/// `<length-percentage>`.
fn parse_shape_radius_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ShapeRadius, ParseError<'i, ()>> {
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "closest-side" => return Ok(ShapeRadius::ClosestSide),
            "farthest-side" => return Ok(ShapeRadius::FarthestSide),
            _ => {
                input.reset(&saved);
            }
        }
    }
    match parse_clip_path_length_or_percent(input)? {
        ClipPathLengthOrPercent::Length(v) => Ok(ShapeRadius::Length(v.max(0.0))),
        ClipPathLengthOrPercent::Percent(p) => Ok(ShapeRadius::Percent(p)),
    }
}

/// Issue 229 — parse a `<geometry-box>` keyword (CSS Masking 1 §3.4).
/// Returns `None` if the next ident is not a recognised geometry-box
/// keyword (the caller decides whether that's an error).
fn try_parse_geometry_box<'i, 't>(input: &mut Parser<'i, 't>) -> Option<GeometryBox> {
    let saved = input.state();
    let ident = input.try_parse(|p| p.expect_ident_cloned()).ok()?;
    let kw = match ascii_lower(&ident).as_str() {
        "border-box" => GeometryBox::BorderBox,
        "padding-box" => GeometryBox::PaddingBox,
        "content-box" => GeometryBox::ContentBox,
        "margin-box" => GeometryBox::MarginBox,
        "fill-box" => GeometryBox::FillBox,
        "stroke-box" => GeometryBox::StrokeBox,
        "view-box" => GeometryBox::ViewBox,
        _ => {
            input.reset(&saved);
            return None;
        }
    };
    Some(kw)
}

/// Issue 229 — parse the `<border-radius>` suffix on `inset()`.
/// Grammar per CSS Backgrounds 3 §5.3:
/// `<border-radius> = <length-percentage>{1,4} [ / <length-percentage>{1,4} ]?`.
/// The 1-4-value notation expands as: 1 = all, 2 = TL+BR / TR+BL,
/// 3 = TL / TR+BL / BR, 4 = TL / TR / BR / BL. The optional `/`
/// branch supplies a second list for the y-axis (elliptical radii).
fn parse_clip_path_border_radii<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ClipPathBorderRadii, ParseError<'i, ()>> {
    let mut xs: Vec<ClipPathLengthOrPercent> = Vec::new();
    while xs.len() < 4 {
        if let Ok(v) = input.try_parse(parse_clip_path_length_or_percent) {
            xs.push(v);
        } else {
            break;
        }
    }
    if xs.is_empty() {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    let mut ys: Vec<ClipPathLengthOrPercent> = Vec::new();
    if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        while ys.len() < 4 {
            if let Ok(v) = input.try_parse(parse_clip_path_length_or_percent) {
                ys.push(v);
            } else {
                break;
            }
        }
        if ys.is_empty() {
            let loc = input.current_source_location();
            return Err(loc.new_custom_error(()));
        }
    }
    let expand = |v: &[ClipPathLengthOrPercent]| -> [ClipPathLengthOrPercent; 4] {
        match v.len() {
            1 => [v[0], v[0], v[0], v[0]],
            2 => [v[0], v[1], v[0], v[1]],
            3 => [v[0], v[1], v[2], v[1]],
            _ => [v[0], v[1], v[2], v[3]],
        }
    };
    let x = expand(&xs);
    let y = if ys.is_empty() { x } else { expand(&ys) };
    Ok(ClipPathBorderRadii {
        top_left: (x[0], y[0]),
        top_right: (x[1], y[1]),
        bottom_right: (x[2], y[2]),
        bottom_left: (x[3], y[3]),
    })
}

/// Issue 229 — parse one `<basic-shape>` function (CSS Shapes 1 §3).
/// The caller has already consumed the function-name token; this
/// helper parses the contents of the nested block.
fn parse_clip_path_basic_shape<'i, 't>(
    input: &mut Parser<'i, 't>,
    function_name: &str,
) -> Result<BasicShape, ParseError<'i, ()>> {
    let lower = function_name.to_ascii_lowercase();
    input.parse_nested_block(|nested| -> Result<BasicShape, ParseError<'i, ()>> {
        match lower.as_str() {
            "inset" => {
                // `inset(<top> <right>? <bottom>? <left>? [round <border-radius>]?)`.
                let top = parse_clip_path_length_or_percent(nested)?;
                let right = nested
                    .try_parse(parse_clip_path_length_or_percent)
                    .unwrap_or(top);
                let bottom = nested
                    .try_parse(parse_clip_path_length_or_percent)
                    .unwrap_or(top);
                let left = nested
                    .try_parse(parse_clip_path_length_or_percent)
                    .unwrap_or(right);
                let radius = if nested
                    .try_parse(|p| p.expect_ident_matching("round"))
                    .is_ok()
                {
                    Some(parse_clip_path_border_radii(nested)?)
                } else {
                    None
                };
                Ok(BasicShape::Inset {
                    top,
                    right,
                    bottom,
                    left,
                    radius,
                })
            }
            "circle" => {
                // `circle(<shape-radius>? [at <position>]?)`.
                let radius = nested
                    .try_parse(parse_shape_radius_value)
                    .unwrap_or(ShapeRadius::ClosestSide);
                let (cx, cy) = parse_clip_path_position(nested)?;
                Ok(BasicShape::Circle { radius, cx, cy })
            }
            "ellipse" => {
                // `ellipse([<shape-radius>{2}]? [at <position>]?)`.
                let (rx, ry) = if let Ok(rx) = nested.try_parse(parse_shape_radius_value) {
                    let ry = nested
                        .try_parse(parse_shape_radius_value)
                        .unwrap_or(ShapeRadius::ClosestSide);
                    (rx, ry)
                } else {
                    (ShapeRadius::ClosestSide, ShapeRadius::ClosestSide)
                };
                let (cx, cy) = parse_clip_path_position(nested)?;
                Ok(BasicShape::Ellipse { rx, ry, cx, cy })
            }
            "polygon" => {
                // `polygon([<fill-rule>,]? [<x> <y>]#)`.
                let fill_rule = if let Ok(rule) = nested.try_parse(parse_fill_rule_with_comma) {
                    rule
                } else {
                    FillRule::Nonzero
                };
                let mut points: Vec<(ClipPathLengthOrPercent, ClipPathLengthOrPercent)> =
                    Vec::new();
                loop {
                    let x = parse_clip_path_length_or_percent(nested)?;
                    let y = parse_clip_path_length_or_percent(nested)?;
                    points.push((x, y));
                    if nested.expect_comma().is_err() {
                        break;
                    }
                }
                Ok(BasicShape::Polygon { fill_rule, points })
            }
            "path" => {
                // `path([<fill-rule>,]? <string>)`.
                let fill_rule = if let Ok(rule) = nested.try_parse(parse_fill_rule_with_comma) {
                    rule
                } else {
                    FillRule::Nonzero
                };
                let s = nested.expect_string()?.as_ref().to_owned();
                Ok(BasicShape::Path {
                    fill_rule,
                    svg_path: s,
                })
            }
            _ => {
                let loc = nested.current_source_location();
                Err(loc.new_custom_error(()))
            }
        }
    })
}

/// Issue 229 — parse the optional `at <position>` suffix used by
/// `circle()` / `ellipse()`. Recognises the keyword positions
/// (`left | right | top | bottom | center`) and the explicit
/// length-or-percent pair. Missing suffix defaults to `(50%, 50%)`
/// per CSS Shapes 1 §3.4.
fn parse_clip_path_position<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(ClipPathLengthOrPercent, ClipPathLengthOrPercent), ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("at")).is_err() {
        return Ok((
            ClipPathLengthOrPercent::Percent(50.0),
            ClipPathLengthOrPercent::Percent(50.0),
        ));
    }
    let first = parse_clip_path_position_component(input, /* horizontal = */ true)?;
    let second = input
        .try_parse(|p| parse_clip_path_position_component(p, /* horizontal = */ false))
        .unwrap_or(ClipPathLengthOrPercent::Percent(50.0));
    Ok((first, second))
}

fn parse_clip_path_position_component<'i, 't>(
    input: &mut Parser<'i, 't>,
    horizontal: bool,
) -> Result<ClipPathLengthOrPercent, ParseError<'i, ()>> {
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "left" if horizontal => return Ok(ClipPathLengthOrPercent::Percent(0.0)),
            "right" if horizontal => return Ok(ClipPathLengthOrPercent::Percent(100.0)),
            "top" if !horizontal => return Ok(ClipPathLengthOrPercent::Percent(0.0)),
            "bottom" if !horizontal => return Ok(ClipPathLengthOrPercent::Percent(100.0)),
            "center" => return Ok(ClipPathLengthOrPercent::Percent(50.0)),
            _ => {
                input.reset(&saved);
            }
        }
    }
    parse_clip_path_length_or_percent(input)
}

/// Issue 229 — parse `nonzero | evenodd` followed by a comma. Used by
/// `polygon()` and `path()` as the optional fill-rule prefix.
fn parse_fill_rule_with_comma<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FillRule, ParseError<'i, ()>> {
    let loc = input.current_source_location();
    let ident = input.expect_ident_cloned()?;
    let rule = match ascii_lower(&ident).as_str() {
        "nonzero" => FillRule::Nonzero,
        "evenodd" => FillRule::EvenOdd,
        _ => return Err(loc.new_unexpected_token_error(Token::Ident(ident))),
    };
    input.expect_comma()?;
    Ok(rule)
}

/// Issue 229 — parse `clip-path` (CSS Masking 1 §3). Grammar:
/// `none | <url> | <basic-shape> [ <geometry-box> ]? | <geometry-box>`.
/// CSS-wide keywords + unknown forms collapse to `None_` (the spec
/// initial value) so a malformed declaration drops cleanly.
fn parse_clip_path_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ClipPathValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ClipPathValue::None_);
    }
    // `none` keyword.
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ClipPathValue::None_);
    }
    // `<url>` — bare unquoted URL token or `url("…")` function.
    if let Ok(u) = input.try_parse(parse_url_token) {
        return Ok(ClipPathValue::Url(u));
    }
    // `<basic-shape>` — try the four supported shape functions.
    let saved = input.state();
    if let Ok(name) = input.try_parse(|p| p.expect_function().map(|n| n.as_ref().to_owned())) {
        let lower = ascii_lower(&name);
        if matches!(
            lower.as_str(),
            "inset" | "circle" | "ellipse" | "polygon" | "path"
        ) {
            // Function token consumed; parse the nested block.
            let shape = parse_clip_path_basic_shape(input, &lower)?;
            // Optional trailing `<geometry-box>` keyword.
            if let Some(gb) = try_parse_geometry_box(input) {
                return Ok(ClipPathValue::BasicShapeWithBox(shape, gb));
            }
            return Ok(ClipPathValue::BasicShape(shape));
        }
        // Unknown function — reset so the geometry-box probe below
        // has a fair chance, then drop to `None_` if it also fails.
        input.reset(&saved);
    }
    // `<geometry-box>` alone — bare reference-box keyword.
    if let Some(gb) = try_parse_geometry_box(input) {
        // Optional trailing `<basic-shape>` (the spec permits the
        // box-then-shape order too — `border-box circle()` is valid).
        let saved2 = input.state();
        if let Ok(name) = input.try_parse(|p| p.expect_function().map(|n| n.as_ref().to_owned())) {
            let lower = ascii_lower(&name);
            if matches!(
                lower.as_str(),
                "inset" | "circle" | "ellipse" | "polygon" | "path"
            ) {
                let shape = parse_clip_path_basic_shape(input, &lower)?;
                return Ok(ClipPathValue::BasicShapeWithBox(shape, gb));
            }
            input.reset(&saved2);
        }
        return Ok(ClipPathValue::Box(gb));
    }
    Ok(ClipPathValue::None_)
}

/// Issue 205 — parse `visibility: visible | hidden | collapse` (CSS Box
/// 3 / CSS Display 3 §11). CSS-wide keywords + unknown idents collapse
/// to `Visible` (the spec initial value).
fn parse_visibility_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<VisibilityValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(VisibilityValue::Visible);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "visible" => VisibilityValue::Visible,
        "hidden" => VisibilityValue::Hidden,
        "collapse" => VisibilityValue::Collapse,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

// -----------------------------------------------------------------------------
// Issue 237: `contain-intrinsic-*` (parser only).
// -----------------------------------------------------------------------------

/// Parse one axis of `contain-intrinsic-*: none | <length> | auto &&
/// <length>` (CSS Containment 2 §6). `<length>` resolves to points
/// using the absolute-print units only (`px/pt/mm/cm/in/pc`);
/// font-relative units (`em/rem`) collapse to `None_` since the
/// parser has no font-size context. CSS-wide keywords collapse to
/// `None_`.
fn parse_contain_intrinsic_axis<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ContainIntrinsicAxis, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ContainIntrinsicAxis::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ContainIntrinsicAxis::None_);
    }
    let saw_auto = input.try_parse(|p| p.expect_ident_matching("auto")).is_ok();
    let length_pt = match parse_length_value(input, /* allow_percent = */ false) {
        Ok(CssValue::Length(l)) => length_value_to_pt(&l),
        // `auto` may appear after the length per the `auto && <length>`
        // grammar.
        _ => None,
    };
    let length_pt = match length_pt {
        Some(v) => v,
        None => {
            // `none` already handled; missing or unparsable length
            // collapses to `None_`.
            return Ok(ContainIntrinsicAxis::None_);
        }
    };
    // Allow `<length> auto` form per CSS Containment 2 §6 — the `&&`
    // combinator is order-insensitive (CSS Values 4 §2).
    let trailing_auto = input.try_parse(|p| p.expect_ident_matching("auto")).is_ok();
    if saw_auto || trailing_auto {
        Ok(ContainIntrinsicAxis::AutoLength(length_pt))
    } else {
        Ok(ContainIntrinsicAxis::Length(length_pt))
    }
}

/// Parse the `contain-intrinsic-size` shorthand. One value sets both
/// axes; two values split into width-axis then height-axis per the
/// 1-or-2-value rule (CSS Values 4 §3.2). Each axis follows the
/// `none | <length> | auto && <length>` grammar.
fn parse_contain_intrinsic_size_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ContainIntrinsicSizeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ContainIntrinsicSizeValue::default());
    }
    let first = parse_contain_intrinsic_axis(input)?;
    if input.is_exhausted() {
        return Ok(ContainIntrinsicSizeValue {
            width: first,
            height: first,
        });
    }
    let second = parse_contain_intrinsic_axis(input)?;
    Ok(ContainIntrinsicSizeValue {
        width: first,
        height: second,
    })
}

/// Resolve a [`LengthValue`] to points using only the absolute-print
/// units. Returns `None` for font-relative units (`em` / `rem`) and
/// for percentages — `contain-intrinsic-size` does not accept
/// percentages per CSS Containment 2 §6, and the parser has no
/// font-size context to resolve em / rem.
fn length_value_to_pt(l: &LengthValue) -> Option<f32> {
    // Mirror of the conversion constants in `style::computed::compute`;
    // duplicated here so the parser doesn't pull a cascade-side
    // dependency for a single multiply.
    const PX_TO_PT: f32 = 0.75;
    const MM_TO_PT: f32 = 72.0 / 25.4;
    const CM_TO_PT: f32 = 10.0 * MM_TO_PT;
    const IN_TO_PT: f32 = 72.0;
    const PC_TO_PT: f32 = 12.0;
    match l.unit {
        LengthUnit::Pt => Some(l.value),
        LengthUnit::Px => Some(l.value * PX_TO_PT),
        LengthUnit::Mm => Some(l.value * MM_TO_PT),
        LengthUnit::Cm => Some(l.value * CM_TO_PT),
        LengthUnit::In => Some(l.value * IN_TO_PT),
        LengthUnit::Pc => Some(l.value * PC_TO_PT),
        // Em / Rem / Percent require cascade-side context — fall back
        // to the parser-only initial state for now.
        _ => None,
    }
}

/// Issue 209 — parse `aspect-ratio: auto | <ratio> | auto && <ratio>`
/// (CSS Sizing 4 §5). The grammar admits the explicit ratio on either
/// side of the `auto` keyword: `auto <ratio>` and `<ratio> auto` both
/// resolve to [`AspectRatioValue::AutoRatio`]. A bare `<ratio>` resolves
/// to [`AspectRatioValue::Ratio`]; a bare `auto` resolves to
/// [`AspectRatioValue::Auto`]. CSS-wide keywords + parse failures
/// collapse to the spec initial value `Auto`.
///
/// `<ratio>` accepts `<number>` alone or `<number> / <number>`. We
/// validate the denominator is strictly positive (CSS Values 4 §6.7 —
/// "a ratio is only valid when both numbers are strictly positive");
/// a zero or negative denominator yields `Auto` so a malformed
/// declaration never produces a division-by-zero ratio downstream.
fn parse_aspect_ratio_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<AspectRatioValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(AspectRatioValue::Auto);
    }

    // Form 1: starts with `auto` ident. After consuming `auto`, an
    // optional `<ratio>` follows for the `auto && <ratio>` form.
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        if input.is_exhausted() {
            return Ok(AspectRatioValue::Auto);
        }
        return match parse_ratio_number(input)? {
            Some(r) => Ok(AspectRatioValue::AutoRatio(r)),
            None => Ok(AspectRatioValue::Auto),
        };
    }

    // Form 2: starts with a number — bare `<ratio>` or `<ratio> auto`.
    let ratio = match parse_ratio_number(input)? {
        Some(r) => r,
        None => return Ok(AspectRatioValue::Auto),
    };
    // `<ratio> auto` is permitted by the `auto && <ratio>` grammar
    // (the `&&` combinator is order-insensitive — CSS Values 4 §2).
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(AspectRatioValue::AutoRatio(ratio));
    }
    Ok(AspectRatioValue::Ratio(ratio))
}

/// Issue 211 — parse `z-index: auto | <integer>` (CSS Position 3 §6.4).
///
/// `auto` (the spec initial value), CSS-wide keywords, and any
/// unrecognised ident all collapse to [`ZIndexValue::Auto`]. A signed
/// integer (positive or negative) lowers to [`ZIndexValue::Integer`].
/// The cssparser tokenizer treats a leading `-` as part of the
/// integer token, so `expect_integer` covers both signs.
fn parse_z_index_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ZIndexValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ZIndexValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(ZIndexValue::Auto);
    }
    let n = input.expect_integer()?;
    Ok(ZIndexValue::Integer(n))
}

/// Issue 213 — parse `orphans | widows: <integer>` (CSS Fragmentation
/// 3 §6.3-6.4).
///
/// The spec grammar is a positive `<integer>`. We carry a `u8` (line
/// counts above 255 are nonsensical and would only waste cascade
/// memory). The spec's recovery path for `<= 0` is in §6.3: "User
/// agents may choose to use 1 if the value is less than 1." We
/// apply that here so a hostile `orphans: 0` declaration still
/// produces a valid computed value.
///
/// CSS-wide keywords (`inherit | initial | unset`) collapse to the
/// initial value `2` per CSS Fragmentation 3 §6.3-6.4. The payload is a
/// plain `u8`, so the compute pass cannot tell `inherit` from a literal
/// `2`: `orphans: inherit` gives `2`, not the parent's value.
fn parse_orphans_widows_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<u8, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(2);
    }
    let n = input.expect_integer()?;
    Ok(n.clamp(1, 255) as u8)
}

/// Consume `<number>` or `<number> / <number>` and return the resolved
/// ratio. `Ok(None)` means at least one component was non-positive
/// (parsed but invalid per CSS Values 4 §6.7); the caller collapses
/// that to `Auto`. We consume the full grammar before validating so
/// the outer declaration's `expect_exhausted` check still succeeds —
/// `aspect-ratio: 0 / 1` is a recognised declaration that resolves to
/// `auto`, not a syntax error that drops the whole rule.
fn parse_ratio_number<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Option<f32>, ParseError<'i, ()>> {
    let n1 = input.expect_number()?;
    let n2 = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        Some(input.expect_number()?)
    } else {
        None
    };
    if n1 <= 0.0 {
        return Ok(None);
    }
    match n2 {
        Some(d) if d <= 0.0 => Ok(None),
        Some(d) => Ok(Some(n1 / d)),
        None => Ok(Some(n1)),
    }
}

/// Issue 191 — parse `column-span: none | all`. CSS-wide keywords +
/// unknown idents collapse to `None_` (the spec initial value).
fn parse_column_span_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ColumnSpanValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ColumnSpanValue::None_);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "all" => ColumnSpanValue::All,
        "none" => ColumnSpanValue::None_,
        // Issue 386 — drop on an unrecognised keyword so the prior
        // declaration wins the cascade.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 383 — parse `column-fill: auto | balance | balance-all`
/// (CSS Multi-column 1 §3.2). `balance-all` folds into `Balance`.
/// CSS-wide keywords + unknown idents collapse to `Balance` (the spec
/// initial value).
fn parse_column_fill_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ColumnFillValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ColumnFillValue::Balance);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => ColumnFillValue::Auto,
        // `balance-all` folds into `Balance` per the grammar note above.
        "balance" | "balance-all" => ColumnFillValue::Balance,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 192 — parse a CSS Transforms 1 `<transform-list>`.
///
/// Recognised functions (each parsed and lowered to
/// [`TransformFunction`]):
///   - `rotate(<angle>)` — angle stored in radians.
///   - `translate(<length>[, <length>])` — second arg defaults to 0.
///   - `translateX(<length>)`, `translateY(<length>)`.
///   - `scale(<number>[, <number>])` — second arg defaults to first.
///   - `scaleX(<number>)`, `scaleY(<number>)`.
///   - `matrix(a, b, c, d, e, f)`.
///   - `skew(<angle>[, <angle>])`, `skewX(<angle>)`, `skewY(<angle>)` —
///     lowered to the equivalent `matrix()`.
///
/// Unknown functions (`rotateX`, `perspective`, …) parse the
/// argument list and collapse to an identity entry so the rest of the
/// list still threads through the cascade.
///
/// CSS-wide keywords + `none` return an empty list.
fn parse_transform_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TransformList, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TransformList::default());
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(TransformList::default());
    }
    let mut out: Vec<TransformFunction> = Vec::new();
    while !input.is_exhausted() {
        let fn_name = input.expect_function()?.clone();
        let fn_lower = ascii_lower(fn_name.as_ref());
        let func = input.parse_nested_block(
            |nested| -> Result<TransformFunction, ParseError<'i, ()>> {
                match fn_lower.as_str() {
                    "rotate" => {
                        let angle_rad = parse_angle_to_radians(nested)?;
                        Ok(TransformFunction::Rotate(angle_rad))
                    }
                    "translate" => {
                        let tx = parse_length_percentage(nested)?;
                        let ty = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                            parse_length_percentage(nested)?
                        } else {
                            ZERO_TRANSLATE
                        };
                        Ok(TransformFunction::Translate(tx, ty))
                    }
                    "translatex" => {
                        let tx = parse_length_percentage(nested)?;
                        Ok(TransformFunction::Translate(tx, ZERO_TRANSLATE))
                    }
                    "translatey" => {
                        let ty = parse_length_percentage(nested)?;
                        Ok(TransformFunction::Translate(ZERO_TRANSLATE, ty))
                    }
                    "scale" => {
                        let sx = nested.expect_number()?;
                        let sy = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                            nested.expect_number()?
                        } else {
                            sx
                        };
                        Ok(TransformFunction::Scale(sx, sy))
                    }
                    "scalex" => {
                        let sx = nested.expect_number()?;
                        Ok(TransformFunction::Scale(sx, 1.0))
                    }
                    "scaley" => {
                        let sy = nested.expect_number()?;
                        Ok(TransformFunction::Scale(1.0, sy))
                    }
                    "matrix" => {
                        let a = nested.expect_number()?;
                        nested.expect_comma()?;
                        let b = nested.expect_number()?;
                        nested.expect_comma()?;
                        let c = nested.expect_number()?;
                        nested.expect_comma()?;
                        let d = nested.expect_number()?;
                        nested.expect_comma()?;
                        let e = nested.expect_number()?;
                        nested.expect_comma()?;
                        let f = nested.expect_number()?;
                        Ok(TransformFunction::Matrix([a, b, c, d, e, f]))
                    }
                    // CSS Transforms 1 §12: `skew(ax, ay)` is the matrix
                    // `[1, tan(ay), tan(ax), 1, 0, 0]`; `skewX` / `skewY`
                    // are its one-axis forms.
                    "skew" => {
                        let ax = parse_angle_to_radians(nested)?;
                        let ay = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                            parse_angle_to_radians(nested)?
                        } else {
                            0.0
                        };
                        Ok(TransformFunction::Matrix([
                            1.0,
                            ay.tan(),
                            ax.tan(),
                            1.0,
                            0.0,
                            0.0,
                        ]))
                    }
                    "skewx" => {
                        let ax = parse_angle_to_radians(nested)?;
                        Ok(TransformFunction::Matrix([
                            1.0,
                            0.0,
                            ax.tan(),
                            1.0,
                            0.0,
                            0.0,
                        ]))
                    }
                    "skewy" => {
                        let ay = parse_angle_to_radians(nested)?;
                        Ok(TransformFunction::Matrix([
                            1.0,
                            ay.tan(),
                            0.0,
                            1.0,
                            0.0,
                            0.0,
                        ]))
                    }
                    _ => {
                        // Unknown function — drain the block; emit identity.
                        let _ = nested.parse_entirely(|p| -> Result<(), ParseError<'i, ()>> {
                            while !p.is_exhausted() {
                                let _ = p.next();
                            }
                            Ok(())
                        });
                        Ok(TransformFunction::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]))
                    }
                }
            },
        )?;
        out.push(func);
    }
    Ok(TransformList(out))
}

/// Issue 192 — parse an `<angle>` value into radians. CSS units:
/// `deg | rad | turn | grad`. A bare number with no unit is treated
/// as degrees per CSS Values 4 §6.1 (the `Angle.zero()` permissive
/// fallback).
fn parse_angle_to_radians<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    use cssparser::Token;
    let token = input.next()?.clone();
    match token {
        Token::Dimension { value, unit, .. } => {
            let u = ascii_lower(unit.as_ref());
            Ok(match u.as_str() {
                "deg" => value.to_radians(),
                "rad" => value,
                "turn" => value * std::f32::consts::TAU,
                "grad" => value * (std::f32::consts::PI / 200.0),
                _ => value.to_radians(),
            })
        }
        Token::Number { value, .. } => Ok(value.to_radians()),
        _ => Err(input
            .current_source_location()
            .new_unexpected_token_error(token)),
    }
}

/// Parse `leader()`'s minimum width, a `<length>`, keeping the
/// author's unit for the compute pass to resolve. A bare number is
/// read as points and a percentage collapses to `0`: the slot has no
/// percentage basis, so that is author error and collapses harmlessly.
/// An unsupported unit is invalid.
fn parse_leader_min_width<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    use cssparser::Token;
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Number { value, .. } => Ok(LengthValue::new(value, LengthUnit::Pt)),
        Token::Percentage { .. } => Ok(LengthValue::new(0.0, LengthUnit::Pt)),
        Token::Dimension { value, unit, .. } => length_unit(unit.as_ref())
            .map(|unit| LengthValue::new(value, unit))
            .ok_or_else(|| location.new_custom_error(())),
        _ => Err(location.new_unexpected_token_error(token)),
    }
}

/// The [`LengthUnit`] a CSS `<length>` unit names (ASCII
/// case-insensitive), or `None` for a unit the engine does not support.
fn length_unit(unit: &str) -> Option<LengthUnit> {
    Some(match ascii_lower(unit).as_str() {
        "px" => LengthUnit::Px,
        "pt" => LengthUnit::Pt,
        "mm" => LengthUnit::Mm,
        "cm" => LengthUnit::Cm,
        "in" => LengthUnit::In,
        "pc" => LengthUnit::Pc,
        "em" => LengthUnit::Em,
        "rem" => LengthUnit::Rem,
        _ => return None,
    })
}

/// The zero translation a one-axis `translateX()` / `translateY()` or a
/// one-value `translate()` leaves on the other axis.
const ZERO_TRANSLATE: LengthValue = LengthValue {
    value: 0.0,
    unit: LengthUnit::Pt,
};

/// Parse a `<length-percentage>` through the shared
/// [`parse_length_value`], for a translate component (`translate()` /
/// `translateX()` / `translateY()` and the `translate` property) and a
/// radial or conic gradient's size and centre. The author's unit is
/// kept: the compute pass resolves lengths to `pt` against the
/// element's font sizes, and a percentage resolves at page assembly
/// (against the border box for a translation, CSS Transforms 1 §6; the
/// painting area for a gradient). A bare number other than `0`, an
/// unsupported unit, a CSS-wide keyword and a `calc()` that needs a
/// font size or a percentage are invalid.
fn parse_length_percentage<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    match parse_length_value(input, true)? {
        CssValue::Length(l) => Ok(l),
        _ => Err(location.new_custom_error(())),
    }
}

/// Issue 220 — parse `transform-origin` per CSS Transforms 1 §3.
///
/// Grammar: `[ <length-percentage> | left | center | right | top | bottom ]{1,3}`.
/// Keywords lower to their percentage equivalent:
/// `left` / `top` → `0%`, `center` → `50%`, `right` / `bottom` → `100%`.
/// The optional third value is the Z component (CSS Transforms 2 §6.1);
/// the parser consumes it and discards it (2D engine).
fn parse_transform_origin_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TransformOrigin, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TransformOrigin::default());
    }

    // Each token is either a keyword (with axis affinity) or a length-pct.
    #[derive(Clone, Copy)]
    enum OriginToken {
        Keyword(BgPositionKeyword),
        Length(LengthValue),
    }

    fn parse_token<'i, 't>(input: &mut Parser<'i, 't>) -> Result<OriginToken, ParseError<'i, ()>> {
        if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
            let lower = ascii_lower(&ident);
            let kw = match lower.as_str() {
                "left" => BgPositionKeyword::Left,
                "right" => BgPositionKeyword::Right,
                "center" => BgPositionKeyword::Center,
                "top" => BgPositionKeyword::Top,
                "bottom" => BgPositionKeyword::Bottom,
                _ => {
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)))
                }
            };
            return Ok(OriginToken::Keyword(kw));
        }
        Ok(OriginToken::Length(expect_bg_length(input)?))
    }

    let first = parse_token(input)?;
    let second = input.try_parse(parse_token).ok();
    // Third value (z) — consume and discard (2D engine).
    let _third = input.try_parse(parse_token).ok();

    fn axis_of(t: &OriginToken) -> BgAxis {
        match t {
            OriginToken::Keyword(k) => k.axis(),
            OriginToken::Length(_) => BgAxis::Either,
        }
    }
    fn to_len(t: &OriginToken) -> LengthValue {
        match t {
            OriginToken::Keyword(k) => k.to_percent(),
            OriginToken::Length(l) => *l,
        }
    }

    let centre = LengthValue::new(50.0, LengthUnit::Percent);
    let (x, y) = match (first, second) {
        (only, None) => {
            // Per CSS Transforms 1 §3: a single keyword names its axis;
            // a single length sets X and Y defaults to `center`.
            match only {
                OriginToken::Keyword(kw) => match kw.axis() {
                    BgAxis::Vertical => (centre, kw.to_percent()),
                    _ => (kw.to_percent(), centre),
                },
                OriginToken::Length(l) => (l, centre),
            }
        }
        (a, Some(b)) => {
            // Two-value: keyword axis disambiguates ordering. When both
            // tokens are lengths the order is (x, y); when both are
            // keywords on the same axis the second overrides on its
            // own axis and the other axis collapses to `center` —
            // graceful degradation, matching `background-position`.
            let (axis_a, axis_b) = (axis_of(&a), axis_of(&b));
            match (axis_a, axis_b) {
                (BgAxis::Vertical, _) => (to_len(&b), to_len(&a)),
                (_, BgAxis::Horizontal) => (to_len(&b), to_len(&a)),
                _ => (to_len(&a), to_len(&b)),
            }
        }
    };
    Ok(TransformOrigin { x, y })
}

/// Issue 220 — parse the individual `translate` property
/// (CSS Transforms 2 §3.1). Grammar:
///   `none | <length-percentage> [ <length-percentage> <length>? ]?`.
fn parse_translate_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TranslateValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TranslateValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(TranslateValue::None_);
    }
    let tx = parse_length_percentage(input)?;
    let ty = if !input.is_exhausted() {
        parse_length_percentage(input)?
    } else {
        ZERO_TRANSLATE
    };
    // Optional <length> z: validated, then discarded (2D engine).
    if !input.is_exhausted() {
        let location = input.current_source_location();
        if !matches!(parse_length_value(input, false)?, CssValue::Length(_)) {
            return Err(location.new_custom_error(()));
        }
    }
    Ok(TranslateValue::Values { x: tx, y: ty })
}

/// Issue 220 — parse the individual `rotate` property
/// (CSS Transforms 2 §3.2). Grammar:
///   `none | <angle> | [ x | y | z | <number>{3} ] && <angle>`.
/// The 3D axis-vector forms parse but the axis is discarded — every
/// rotation in 2D is z-axis.
fn parse_rotate_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<RotateValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(RotateValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(RotateValue::None_);
    }
    // Try the `<axis-ident> <angle>` form first (`x 45deg`, `z 1turn`).
    if input
        .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
            let id = p.expect_ident_cloned()?;
            match ascii_lower(&id).as_str() {
                "x" | "y" | "z" => Ok(()),
                _ => Err(p
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(id))),
            }
        })
        .is_ok()
    {
        let angle_rad = parse_angle_to_radians(input)?;
        return Ok(RotateValue::Angle(angle_rad));
    }
    // Try the `<n> <n> <n> <angle>` axis-vector form.
    if let Ok((_, _, _)) = input.try_parse(|p| -> Result<(f32, f32, f32), ParseError<'i, ()>> {
        let a = p.expect_number()?;
        let b = p.expect_number()?;
        let c = p.expect_number()?;
        Ok((a, b, c))
    }) {
        let angle_rad = parse_angle_to_radians(input)?;
        return Ok(RotateValue::Angle(angle_rad));
    }
    // Plain `<angle>` form.
    let angle_rad = parse_angle_to_radians(input)?;
    Ok(RotateValue::Angle(angle_rad))
}

/// Issue 220 — parse the individual `scale` property
/// (CSS Transforms 2 §3.3). Grammar:
///   `none | <number> [ <number> <number>? ]?`. One value =
/// uniform; two values = (sx, sy); three values = z is discarded
/// (2D engine). Per spec the value may also be `<percentage>`; we
/// treat it as `value / 100`.
fn parse_scale_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<ScaleValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ScaleValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ScaleValue::None_);
    }

    fn parse_factor<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
        if let Ok(n) = input.try_parse(|p| p.expect_number()) {
            return Ok(n);
        }
        // CSS Transforms 2 §3.3 — accept `<percentage>` as a scale factor.
        let pct = input.expect_percentage()?;
        Ok(pct)
    }

    let sx = parse_factor(input)?;
    let sy = if !input.is_exhausted() {
        parse_factor(input)?
    } else {
        sx
    };
    // Optional third (z) — consume and discard.
    if !input.is_exhausted() {
        let _ = parse_factor(input);
    }
    Ok(ScaleValue::Values { x: sx, y: sy })
}

/// Issue 194 — parse `font-style: normal | italic | oblique`. Unknown
/// keywords or CSS-wide keywords collapse to the spec initial value
/// (`normal`). The `oblique <angle>` form is recognised by token but
/// the angle is ignored — the engine matches italic and oblique
/// indistinguishably.
fn parse_font_style_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontStyleValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontStyleValue::Normal);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    let v = match lower.as_str() {
        "normal" => FontStyleValue::Normal,
        "italic" => FontStyleValue::Italic,
        "oblique" => {
            // CSS Fonts 4 §3.3 — `font-style: oblique [<angle> | <percentage>]`.
            // Issue 155 widens this beyond a swallowed angle: the
            // resolved degree value is captured into the variant
            // payload so the cascade can feed it into the `slnt`
            // axis at compute time (variable-font path). CSS
            // `<angle>` values lex as `Dimension { value, unit }`
            // tokens (e.g. `14deg`); a bare unitless number is
            // accepted too and interpreted as degrees per CSS
            // Values 4 §6.1.
            let angle_deg = input
                .try_parse(|p| -> Result<f32, ParseError<'i, ()>> {
                    let value_unit = match p.next()?.clone() {
                        Token::Dimension { value, unit, .. } => (value, Some(unit.to_string())),
                        Token::Number { value, .. } => (value, None),
                        other => {
                            let loc = p.current_source_location();
                            return Err(loc.new_unexpected_token_error(other));
                        }
                    };
                    let (n, unit_opt) = value_unit;
                    let deg = match unit_opt.as_ref().map(|u| ascii_lower(u)) {
                        None => n,
                        Some(u) => match u.as_str() {
                            "deg" => n,
                            "rad" => n.to_degrees(),
                            "turn" => n * 360.0,
                            "grad" => n * 0.9,
                            _ => n,
                        },
                    };
                    // Spec clamp: [-90°, 90°].
                    Ok(deg.clamp(-90.0, 90.0))
                })
                .ok();
            FontStyleValue::Oblique(angle_deg)
        }
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    };
    Ok(v)
}

/// Issue 226 — parse `font-stretch` (CSS Fonts 4 §1.5).
///
/// Grammar: `normal | ultra-condensed | extra-condensed | condensed |
/// semi-condensed | semi-expanded | expanded | extra-expanded |
/// ultra-expanded | <percentage>`.
///
/// The keyword set maps to the fixed percentage table per §1.5; an
/// author-supplied percentage is honoured verbatim and clamped to a
/// non-negative value. CSS-wide keywords collapse to the initial value
/// (`normal` = 100%).
fn parse_font_stretch_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontStretchValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontStretchValue::default());
    }
    // Try `<percentage>` first — the ident path below would otherwise
    // swallow the leading number token.
    if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        // Clamp negative percentages to 0 — the spec defines
        // `<percentage>` as non-negative for `font-stretch`.
        let percentage = (pct * 100.0).max(0.0);
        return Ok(FontStretchValue { percentage });
    }
    let ident = input.expect_ident()?.clone();
    match font_stretch_keyword(&ascii_lower(&ident)) {
        Some(value) => Ok(value),
        None => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
        }
    }
}

/// A `font-stretch` keyword (CSS Fonts 4 §2.5), lower-cased, as its
/// percentage. The `font` shorthand takes these and no `<percentage>`.
fn font_stretch_keyword(lower: &str) -> Option<FontStretchValue> {
    let percentage = match lower {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "normal" => 100.0,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ => return None,
    };
    Some(FontStretchValue { percentage })
}

/// Issue 226 — parse `font-kerning: auto | normal | none` (CSS Fonts
/// 4 §6.5). CSS-wide keywords collapse to the initial value (`auto`).
fn parse_font_kerning_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontKerningValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontKerningValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    match ascii_lower(&ident).as_str() {
        "auto" => Ok(FontKerningValue::Auto),
        "normal" => Ok(FontKerningValue::Normal),
        "none" => Ok(FontKerningValue::None_),
        _ => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
        }
    }
}

/// Issue 226 — parse a single `font-synthesis-{weight,style,small-caps}`
/// longhand value (CSS Fonts 4 §6.6). Grammar is `auto | none`;
/// `auto` (initial) → `true`, `none` → `false`. CSS-wide keywords
/// collapse to the initial value (`true`).
fn parse_font_synthesis_axis_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<bool, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(true);
    }
    let ident = input.expect_ident()?.clone();
    match ascii_lower(&ident).as_str() {
        "auto" => Ok(true),
        "none" => Ok(false),
        _ => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
        }
    }
}

/// Issue 226 — parse the `font-synthesis` shorthand (CSS Fonts 4 §6.6).
///
/// Grammar: `none | [<font-synthesis-weight> || <font-synthesis-style>
/// || <font-synthesis-small-caps>]`. The bare `none` keyword disables
/// every axis; otherwise the keyword set selects which axes are
/// enabled — the parser starts from "all off" and turns on each
/// declared axis so the shorthand's "reset every longhand it touches"
/// behaviour (CSS Cascade 4 §3.4.3) lands naturally.
///
/// CSS-wide keywords collapse to the initial value (all three axes on).
fn parse_font_synthesis_shorthand_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontSynthesisValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontSynthesisValue::default());
    }
    // Peek the first ident — `none` short-circuits to "all off".
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "none" {
            return Ok(FontSynthesisValue {
                weight: false,
                style: false,
                small_caps: false,
            });
        }
        input.reset(&saved);
    }
    // Start from "all off" so the keyword set is additive — the
    // shorthand resets every longhand it touches per CSS Cascade 4
    // §3.4.3, and the explicit keyword set selects which axes opt
    // back in to synthesis.
    let mut out = FontSynthesisValue {
        weight: false,
        style: false,
        small_caps: false,
    };
    let mut weight_seen = false;
    let mut style_seen = false;
    let mut small_caps_seen = false;
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let ident = input.expect_ident_cloned()?;
        match ascii_lower(&ident).as_str() {
            "weight" => {
                if weight_seen {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                weight_seen = true;
                out.weight = true;
            }
            "style" => {
                if style_seen {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                style_seen = true;
                out.style = true;
            }
            "small-caps" => {
                if small_caps_seen {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                small_caps_seen = true;
                out.small_caps = true;
            }
            _ => {
                return Err(location.new_unexpected_token_error(Token::Ident(ident)));
            }
        }
    }
    Ok(out)
}

/// Issue 189 — parse `box-sizing: content-box | border-box`. Unknown
/// keywords or CSS-wide keywords collapse to the spec initial value
/// (`content-box`).
fn parse_box_sizing_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BoxSizingValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BoxSizingValue::ContentBox);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "content-box" => BoxSizingValue::ContentBox,
        "border-box" => BoxSizingValue::BorderBox,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 230 — parse `box-decoration-break: slice | clone`. CSS-wide
/// keywords and unknown idents collapse to the spec initial value
/// (`slice`).
fn parse_box_decoration_break_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BoxDecorationBreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BoxDecorationBreakValue::Slice);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "slice" => BoxDecorationBreakValue::Slice,
        "clone" => BoxDecorationBreakValue::Clone_,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 243 — parse `text-wrap: wrap | nowrap | balance | pretty |
/// stable` (CSS Text 4 §10). CSS-wide keywords and unknown idents
/// collapse to the spec initial value (`Wrap`).
fn parse_text_wrap_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextWrapValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextWrapValue::Wrap);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "wrap" => TextWrapValue::Wrap,
        "nowrap" => TextWrapValue::NoWrap,
        "balance" => TextWrapValue::Balance,
        "pretty" => TextWrapValue::Pretty,
        "stable" => TextWrapValue::Stable,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 243 — parse `text-orientation: mixed | upright | sideways |
/// sideways-right` (CSS Writing Modes 4 §5.1). CSS-wide keywords and
/// unknown idents collapse to the spec initial value (`Mixed`).
fn parse_text_orientation_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextOrientationValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextOrientationValue::Mixed);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "mixed" => TextOrientationValue::Mixed,
        "upright" => TextOrientationValue::Upright,
        "sideways" => TextOrientationValue::Sideways,
        "sideways-right" => TextOrientationValue::SidewaysRight,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 243 — parse `quotes: none | auto | [<string> <string>]+`
/// (CSS Generated Content 3 §3). CSS-wide keywords collapse to the
/// spec initial value (`Auto`). The pair grammar requires an even
/// number of `<string>` tokens (≥ 2); an odd / empty list falls
/// back to `Auto` so the cascade always carries a canonical value.
fn parse_quotes_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<QuotesValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(QuotesValue::Auto);
    }
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        return match ascii_lower(&ident).as_str() {
            "none" => Ok(QuotesValue::None_),
            "auto" => Ok(QuotesValue::Auto),
            // Issue 386 — drop on an unrecognised keyword.
            _ => Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident))),
        };
    }
    let mut strings: Vec<String> = Vec::new();
    while let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
        strings.push(s);
    }
    if strings.is_empty() || !strings.len().is_multiple_of(2) {
        return Ok(QuotesValue::Auto);
    }
    // Issue 482 — `as_chunks::<2>()` (stable 1.88, at the declared MSRV) rather
    // than `chunks_exact(2)`: the guard above has already established that the
    // length is a non-zero multiple of two, so the remainder half of the tuple
    // is provably empty and `.0` loses nothing. Behaviourally identical to the
    // previous `chunks_exact(2)` — same pairs, same order, same allocation
    // count — so no rendered byte moves. Satisfies `clippy::
    // chunks_exact_to_as_chunks`, new in clippy 1.98.
    let pairs = strings
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| (c[0].clone(), c[1].clone()))
        .collect();
    Ok(QuotesValue::Pairs(pairs))
}

/// Issue 244 — parse `print-color-adjust: economy | exact` (CSS
/// Color 5 §6). CSS-wide keywords and unknown idents collapse to the
/// spec initial value (`Economy`).
fn parse_print_color_adjust_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PrintColorAdjustValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(PrintColorAdjustValue::Economy);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "economy" => PrintColorAdjustValue::Economy,
        "exact" => PrintColorAdjustValue::Exact,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 244 — parse `font-variation-settings: normal |
/// [<string> <number>]#` (CSS Fonts 4 §6.5). The `normal` keyword
/// and CSS-wide keywords collapse to an empty list (the spec initial
/// value). Tags shorter or longer than 4 ASCII characters are a
/// parse error so the declaration drops per CSS Syntax §5.4.5.
///
/// Within one declaration duplicate tags are deduped, keeping the
/// last declared value per CSS Fonts 4 §6.5 ("If different values for
/// the same axis are given by different declared rules, the cascade
/// determines which wins; if the same rule lists the same axis
/// multiple times, the last one wins.").
fn parse_font_variation_settings_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<FontVariationAxis>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(Vec::new());
        }
        input.reset(&saved);
    }

    let mut entries: Vec<FontVariationAxis> = Vec::new();
    loop {
        let tag_string = input.expect_string()?.as_ref().to_owned();
        let bytes = tag_string.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| b.is_ascii() && !b.is_ascii_control()) {
            let loc = input.current_source_location();
            return Err(loc.new_custom_error(()));
        }
        let value = input.expect_number()?;
        entries.push(FontVariationAxis {
            tag: tag_string,
            value,
        });

        if input.is_exhausted() {
            break;
        }
        input.expect_comma()?;
    }
    if entries.is_empty() {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    // CSS Fonts 4 §6.5 — last declared axis wins within one
    // declaration. Dedup by tag, keeping the last entry.
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut deduped: Vec<FontVariationAxis> = Vec::with_capacity(entries.len());
    for axis in entries.into_iter().rev() {
        if seen.insert(axis.tag.clone()) {
            deduped.push(axis);
        }
    }
    deduped.reverse();
    Ok(deduped)
}

/// Issue 244 — parse `page: auto | <custom-ident>` (CSS Paged Media
/// 3 §3.4). CSS-wide keywords collapse to the spec initial value
/// (`Auto`). Reserved idents (`inherit | initial | unset | revert |
/// revert-layer | auto`) are excluded from the `<custom-ident>`
/// surface per CSS Values 4 §3.3 — they collapse to `Auto`.
fn parse_page_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<PageValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(PageValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    if matches!(
        lower.as_str(),
        "auto" | "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    ) {
        return Ok(PageValue::Auto);
    }
    Ok(PageValue::Named(ident.to_string()))
}

/// Issue 245 — parse `shape-image-threshold: <number>` (CSS Shapes
/// 2 §3.2). Out-of-range values clamp into `[0.0, 1.0]` per §3.2
/// ("Values outside the range [0,1] are clamped to this range").
/// CSS-wide keywords collapse to the spec initial value (`0.0`).
fn parse_shape_image_threshold_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ShapeImageThresholdValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ShapeImageThresholdValue(0.0));
    }
    let n = input.expect_number()?;
    Ok(ShapeImageThresholdValue(n.clamp(0.0, 1.0)))
}

/// Issue 245 — parse `font-language-override: normal | <string>`
/// (CSS Fonts 4 §6.6). CSS-wide keywords and the literal `normal`
/// keyword collapse to the spec initial value (`Normal`). A
/// `<string>` (the OpenType `langSys` tag) lowers to
/// `Tag(<declared>)` verbatim.
fn parse_font_language_override_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontLanguageOverrideValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontLanguageOverrideValue::Normal);
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(FontLanguageOverrideValue::Normal);
        }
        input.reset(&saved);
    }
    let tag = input.expect_string()?.as_ref().to_owned();
    Ok(FontLanguageOverrideValue::Tag(tag))
}

/// Issue 245 — parse `font-optical-sizing: auto | none` (CSS Fonts 4
/// §6.7). CSS-wide keywords and unknown idents collapse to the spec
/// initial value (`Auto`).
fn parse_font_optical_sizing_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontOpticalSizingValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontOpticalSizingValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => FontOpticalSizingValue::Auto,
        "none" => FontOpticalSizingValue::None_,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 245 — parse `font-palette: normal | light | dark |
/// <palette-identifier>` (CSS Fonts 4 §11.4). The palette identifier
/// is a `<dashed-ident>` (`--<name>`) referencing an
/// `@font-palette-values` rule. CSS-wide keywords and unknown idents
/// collapse to the spec initial value (`Normal`).
fn parse_font_palette_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontPaletteValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontPaletteValue::Normal);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "normal" => FontPaletteValue::Normal,
        "light" => FontPaletteValue::Light,
        "dark" => FontPaletteValue::Dark,
        s if s.starts_with("--") => FontPaletteValue::Named(ident.to_string()),
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 245 — parse `font-variant-emoji: auto | text | emoji |
/// unicode` (CSS Fonts 4 §6.4). CSS-wide keywords and unknown idents
/// collapse to the spec initial value (`Auto`).
fn parse_font_variant_emoji_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantEmojiValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantEmojiValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => FontVariantEmojiValue::Auto,
        "text" => FontVariantEmojiValue::Text,
        "emoji" => FontVariantEmojiValue::Emoji,
        "unicode" => FontVariantEmojiValue::Unicode,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 245 — parse `text-spacing-trim: space-all | normal |
/// space-first | trim-start` (CSS Text 4 draft). CSS-wide keywords
/// and unknown idents collapse to the spec initial value
/// (`SpaceAll`).
fn parse_text_spacing_trim_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextSpacingTrimValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextSpacingTrimValue::SpaceAll);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "space-all" => TextSpacingTrimValue::SpaceAll,
        "normal" => TextSpacingTrimValue::Normal,
        "space-first" => TextSpacingTrimValue::SpaceFirst,
        "trim-start" => TextSpacingTrimValue::TrimStart,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 245 — parse `text-spacing: normal | auto | none |
/// <text-spacing-trim> || <text-autospace>` (CSS Text 4 draft).
/// CSS-wide keywords collapse to the spec initial value (`Normal`).
/// The component form is recognised but v1 retains the trim half
/// only — the autospace half drains into the same `Components`
/// variant by being discarded (the draft surface is still moving).
fn parse_text_spacing_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextSpacingValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextSpacingValue::Normal);
    }
    // Shorthand keywords.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "normal" => return Ok(TextSpacingValue::Normal),
            "auto" => return Ok(TextSpacingValue::Auto),
            "none" => return Ok(TextSpacingValue::None_),
            _ => {
                input.reset(&saved);
            }
        }
    }
    // Component form: parse a sequence of idents and keep the first
    // that resolves to a trim keyword. The autospace half (e.g.
    // `ideograph-numeric`, `no-autospace`) is recognised by being
    // ignored — only the trim component is carried.
    let mut trim = TextSpacingTrimValue::SpaceAll;
    let mut saw_any = false;
    while let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        saw_any = true;
        match ascii_lower(&ident).as_str() {
            "space-all" => trim = TextSpacingTrimValue::SpaceAll,
            "normal" => trim = TextSpacingTrimValue::Normal,
            "space-first" => trim = TextSpacingTrimValue::SpaceFirst,
            "trim-start" => trim = TextSpacingTrimValue::TrimStart,
            // Recognised autospace tokens — v1 discards them.
            "auto" | "no-autospace" | "ideograph-alpha" | "ideograph-numeric" | "punctuation" => {}
            _ => {}
        }
    }
    if !saw_any {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(TextSpacingValue::Components(trim))
}

/// Issue 245 — parse `line-break: auto | loose | normal | strict |
/// anywhere` (CSS Text 4 §6). CSS-wide keywords and unknown idents
/// collapse to the spec initial value (`Auto`).
fn parse_line_break_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LineBreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(LineBreakValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => LineBreakValue::Auto,
        "loose" => LineBreakValue::Loose,
        "normal" => LineBreakValue::Normal,
        "strict" => LineBreakValue::Strict,
        "anywhere" => LineBreakValue::Anywhere,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 245 — parse `text-combine-upright: none | all | digits
/// <integer>?` (CSS Writing Modes 4 §9.1). The `digits` form
/// defaults the optional integer to `2` per §9.1 ("If no integer is
/// specified, it computes to 2"). The integer is clamped to `[2,
/// 4]` per the spec's note. CSS-wide keywords and unknown idents
/// collapse to the spec initial value (`None_`).
fn parse_text_combine_upright_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextCombineUprightValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextCombineUprightValue::None_);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "none" => TextCombineUprightValue::None_,
        "all" => TextCombineUprightValue::All,
        "digits" => {
            let n = input
                .try_parse(|p| p.expect_integer())
                .unwrap_or(2)
                .clamp(2, 4) as u8;
            TextCombineUprightValue::Digits(n)
        }
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

// =============================================================================
// Issue 246 — Final P2/P3 properties sweep (27 properties)
// =============================================================================

/// Issue 246 — parse `background-attachment: [scroll | fixed |
/// local]#` (CSS Backgrounds 3 §3.5). CSS-wide keywords collapse to
/// the single-entry initial value `[Scroll]`.
fn parse_background_attachment_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundAttachmentValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundAttachmentValue::Scroll]);
    }
    let list = input.parse_comma_separated(|p| {
        let ident = p.expect_ident()?.clone();
        Ok(match ascii_lower(&ident).as_str() {
            "scroll" => BackgroundAttachmentValue::Scroll,
            "fixed" => BackgroundAttachmentValue::Fixed,
            "local" => BackgroundAttachmentValue::Local,
            // Issue 386 — drop on an unrecognised keyword.
            _ => {
                return Err(p
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        })
    })?;
    if list.is_empty() {
        Ok(vec![BackgroundAttachmentValue::Scroll])
    } else {
        Ok(list)
    }
}

/// Issue 246 — parse `white-space-collapse: collapse | discard |
/// preserve | preserve-breaks | preserve-spaces | break-spaces`
/// (CSS Text 4 §4). CSS-wide keywords and unknown idents collapse to
/// the initial value `Collapse`.
fn parse_white_space_collapse_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<WhiteSpaceCollapseValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(WhiteSpaceCollapseValue::Collapse);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "collapse" => WhiteSpaceCollapseValue::Collapse,
        "discard" => WhiteSpaceCollapseValue::Discard,
        "preserve" => WhiteSpaceCollapseValue::Preserve,
        "preserve-breaks" => WhiteSpaceCollapseValue::PreserveBreaks,
        "preserve-spaces" => WhiteSpaceCollapseValue::PreserveSpaces,
        "break-spaces" => WhiteSpaceCollapseValue::BreakSpaces,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `baseline-shift: <length-percentage> | sub |
/// super` (CSS Inline 3 §3.2). CSS-wide keywords collapse to the
/// initial value `Length(0)`.
fn parse_baseline_shift_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BaselineShiftValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BaselineShiftValue::default());
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "sub" => return Ok(BaselineShiftValue::Sub),
            "super" => return Ok(BaselineShiftValue::Super),
            _ => input.reset(&saved),
        }
    }
    match parse_length_value(input, true)? {
        CssValue::Length(l) => Ok(BaselineShiftValue::Length(l)),
        _ => Ok(BaselineShiftValue::default()),
    }
}

/// Issue 246 — parse `dominant-baseline` (CSS Inline 3 §4). CSS-wide
/// keywords and unknown idents collapse to `Auto`.
fn parse_dominant_baseline_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<DominantBaselineValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(DominantBaselineValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => DominantBaselineValue::Auto,
        "text-bottom" => DominantBaselineValue::TextBottom,
        "alphabetic" => DominantBaselineValue::Alphabetic,
        "ideographic" => DominantBaselineValue::Ideographic,
        "middle" => DominantBaselineValue::Middle,
        "central" => DominantBaselineValue::Central,
        "mathematical" => DominantBaselineValue::Mathematical,
        "hanging" => DominantBaselineValue::Hanging,
        "text-top" => DominantBaselineValue::TextTop,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `initial-letter: normal | <number> <integer>?`
/// (CSS Inline 3 §5.1). CSS-wide keywords collapse to `Normal`. The
/// optional sink integer defaults to the floor of the scale per §5.1.
fn parse_initial_letter_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<InitialLetterValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(InitialLetterValue::Normal);
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(InitialLetterValue::Normal);
        }
        input.reset(&saved);
    }
    let size = input.expect_number()?;
    let sink = input
        .try_parse(|p| p.expect_integer())
        .map(|n| n.clamp(1, 255) as u8)
        .unwrap_or_else(|_| size.floor().clamp(1.0, 255.0) as u8);
    Ok(InitialLetterValue::Sized { size, sink })
}

/// Issue 246 — parse `initial-letter-align: border-box | alphabetic |
/// hanging | ideographic | safe-margin` (CSS Inline 3 §5.2).
fn parse_initial_letter_align_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<InitialLetterAlignValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(InitialLetterAlignValue::BorderBox);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "border-box" => InitialLetterAlignValue::BorderBox,
        "alphabetic" => InitialLetterAlignValue::Alphabetic,
        "hanging" => InitialLetterAlignValue::Hanging,
        "ideographic" => InitialLetterAlignValue::Ideographic,
        "safe-margin" => InitialLetterAlignValue::SafeMargin,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `initial-letter-wrap: none | first | all | grid
/// | <length-percentage>` (CSS Inline 3 §5.3).
fn parse_initial_letter_wrap_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<InitialLetterWrapValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(InitialLetterWrapValue::None_);
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "none" => return Ok(InitialLetterWrapValue::None_),
            "first" => return Ok(InitialLetterWrapValue::First),
            "all" => return Ok(InitialLetterWrapValue::All),
            "grid" => return Ok(InitialLetterWrapValue::Grid),
            _ => input.reset(&saved),
        }
    }
    match parse_length_value(input, true)? {
        CssValue::Length(l) => Ok(InitialLetterWrapValue::Length(l)),
        _ => Ok(InitialLetterWrapValue::None_),
    }
}

/// Issue 246 — parse `line-height-step: <length>` (CSS Line Grid
/// draft). CSS-wide keywords collapse to `0`.
fn parse_line_height_step_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LineHeightStepValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(LineHeightStepValue::default());
    }
    match parse_length_value(input, false)? {
        CssValue::Length(l) => Ok(LineHeightStepValue(l)),
        _ => Ok(LineHeightStepValue::default()),
    }
}

/// Issue 246 — parse `font-size-adjust: none | <number> | <ident>
/// <number>` (CSS Fonts 4 §3.7). CSS-wide keywords collapse to
/// `None_`.
fn parse_font_size_adjust_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontSizeAdjustValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontSizeAdjustValue::None_);
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        let lower = ascii_lower(&ident);
        if lower == "none" {
            return Ok(FontSizeAdjustValue::None_);
        }
        let metric = match lower.as_str() {
            "ex-height" => Some(FontSizeAdjustMetric::ExHeight),
            "cap-height" => Some(FontSizeAdjustMetric::CapHeight),
            "ch-width" => Some(FontSizeAdjustMetric::ChWidth),
            "ic-width" => Some(FontSizeAdjustMetric::IcWidth),
            "ic-height" => Some(FontSizeAdjustMetric::IcHeight),
            _ => None,
        };
        if let Some(metric) = metric {
            if let Ok(number) = input.try_parse(|p| p.expect_number()) {
                return Ok(FontSizeAdjustValue::Metric { metric, number });
            }
            return Ok(FontSizeAdjustValue::None_);
        }
        input.reset(&saved);
    }
    let n = input.expect_number()?;
    Ok(FontSizeAdjustValue::Number(n))
}

/// Issue 246 — parse `font-variant-east-asian` (CSS Fonts 4 §6.10).
/// Accepts `normal` or a space-separated subset of east-asian variant
/// / width keywords plus `ruby`. CSS-wide keywords collapse to
/// `Normal`.
fn parse_font_variant_east_asian_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantEastAsianValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantEastAsianValue::Normal);
    }
    let mut components: Vec<String> = Vec::new();
    let mut saw_normal = false;
    while let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        let lower = ascii_lower(&ident);
        if lower == "normal" {
            saw_normal = true;
            continue;
        }
        components.push(lower);
    }
    if components.is_empty() {
        if saw_normal {
            return Ok(FontVariantEastAsianValue::Normal);
        }
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(FontVariantEastAsianValue::Components(components))
}

/// Issue 246 — parse `marker-side: match-self | match-parent` (CSS
/// Lists 3 §3.1). CSS-wide keywords and unknown idents collapse to
/// the initial value `MatchSelf`.
fn parse_marker_side_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MarkerSideValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(MarkerSideValue::MatchSelf);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "match-self" => MarkerSideValue::MatchSelf,
        "match-parent" => MarkerSideValue::MatchParent,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `footnote-display: block | inline | compact`
/// (CSS GCPM 4 §3.2).
fn parse_footnote_display_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FootnoteDisplayValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FootnoteDisplayValue::Block);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "block" => FootnoteDisplayValue::Block,
        "inline" => FootnoteDisplayValue::Inline,
        "compact" => FootnoteDisplayValue::Compact,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `footnote-policy: auto | line | block`
/// (CSS GCPM 4 §3.3).
fn parse_footnote_policy_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FootnotePolicyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FootnotePolicyValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => FootnotePolicyValue::Auto,
        "line" => FootnotePolicyValue::Line,
        "block" => FootnotePolicyValue::Block,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `marks: none | [crop || cross]` (CSS Paged
/// Media 3 §3.3). The property form (distinct from the `@page`
/// descriptor) accepts at most one of each flag. CSS-wide keywords
/// collapse to the initial value (`crop: false, cross: false`).
fn parse_marks_property_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MarksPropertyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(MarksPropertyValue::default());
    }
    let mut crop = false;
    let mut cross = false;
    let mut saw_none = false;
    let mut any = false;
    while let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        any = true;
        match ascii_lower(&ident).as_str() {
            "none" => saw_none = true,
            "crop" => crop = true,
            "cross" => cross = true,
            _ => {}
        }
    }
    if !any {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    if saw_none {
        return Ok(MarksPropertyValue::default());
    }
    Ok(MarksPropertyValue { crop, cross })
}

/// Issue 246 — parse `bleed: auto | <length>` (CSS Paged Media 3
/// §3.4). The property form retains the `LengthValue` so the
/// emit-time resolver can interpret non-absolute units; the
/// long-standing `@page` descriptor pre-resolves to points.
fn parse_bleed_property_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BleedPropertyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BleedPropertyValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(BleedPropertyValue::Auto);
    }
    match parse_length_value(input, false)? {
        CssValue::Length(l) => Ok(BleedPropertyValue::Length(l)),
        _ => Ok(BleedPropertyValue::Auto),
    }
}

/// Issue 246 — parse `transform-box: content-box | border-box |
/// fill-box | stroke-box | view-box` (CSS Transforms 1 §5.2).
fn parse_transform_box_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TransformBoxValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TransformBoxValue::ViewBox);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "content-box" => TransformBoxValue::ContentBox,
        "border-box" => TransformBoxValue::BorderBox,
        "fill-box" => TransformBoxValue::FillBox,
        "stroke-box" => TransformBoxValue::StrokeBox,
        "view-box" => TransformBoxValue::ViewBox,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `transform-style: flat | preserve-3d`
/// (CSS Transforms 2 §5).
fn parse_transform_style_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TransformStyleValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TransformStyleValue::Flat);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "flat" => TransformStyleValue::Flat,
        "preserve-3d" => TransformStyleValue::Preserve3d,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `perspective: none | <length>` (CSS Transforms
/// 2 §6). CSS-wide keywords collapse to `None_`.
fn parse_perspective_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PerspectiveValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(PerspectiveValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(PerspectiveValue::None_);
    }
    match parse_length_value(input, false)? {
        CssValue::Length(l) => Ok(PerspectiveValue::Length(l)),
        _ => Ok(PerspectiveValue::None_),
    }
}

/// Issue 246 — parse `perspective-origin: <position>` (CSS Transforms
/// 2 §6.2). Reuses the simplified background-position grammar; the
/// keyword pair lowers to percent. CSS-wide keywords collapse to the
/// initial value `50% 50%`.
fn parse_perspective_origin_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PerspectiveOriginValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(PerspectiveOriginValue::default());
    }
    let parse_axis = |input: &mut Parser<'i, '_>, default_percent: f32| {
        let saved = input.state();
        if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
            let lower = ascii_lower(&ident);
            let pct = match lower.as_str() {
                "left" | "top" => Some(0.0_f32),
                "center" => Some(50.0_f32),
                "right" | "bottom" => Some(100.0_f32),
                _ => None,
            };
            if let Some(pct) = pct {
                return Ok::<LengthValue, ParseError<'i, ()>>(LengthValue::new(
                    pct,
                    LengthUnit::Percent,
                ));
            }
            input.reset(&saved);
        }
        let _ = default_percent;
        match parse_length_value(input, true)? {
            CssValue::Length(l) => Ok(l),
            _ => Ok(LengthValue::new(50.0, LengthUnit::Percent)),
        }
    };
    let horizontal = parse_axis(input, 50.0)?;
    let vertical = input
        .try_parse(|p| parse_axis(p, 50.0))
        .unwrap_or_else(|_| LengthValue::new(50.0, LengthUnit::Percent));
    Ok(PerspectiveOriginValue {
        horizontal,
        vertical,
    })
}

/// Issue 246 — parse `backface-visibility: visible | hidden`
/// (CSS Transforms 2 §5.3).
fn parse_backface_visibility_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackfaceVisibilityValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BackfaceVisibilityValue::Visible);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "visible" => BackfaceVisibilityValue::Visible,
        "hidden" => BackfaceVisibilityValue::Hidden,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 246 — parse `overflow-clip-margin: <visual-box> || <length>`
/// (CSS Overflow 3 §3.3). Order-agnostic: either component may be
/// omitted; missing length defaults to `0px`, missing box to
/// `padding-box`. CSS-wide keywords collapse to the initial value.
fn parse_overflow_clip_margin_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OverflowClipMarginValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OverflowClipMarginValue::default());
    }
    let mut reference_box: Option<OverflowClipMarginRef> = None;
    let mut margin: Option<LengthValue> = None;
    for _ in 0..2 {
        let saved = input.state();
        if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
            let lower = ascii_lower(&ident);
            let parsed = match lower.as_str() {
                "content-box" => Some(OverflowClipMarginRef::ContentBox),
                "padding-box" => Some(OverflowClipMarginRef::PaddingBox),
                "border-box" => Some(OverflowClipMarginRef::BorderBox),
                _ => None,
            };
            if let Some(b) = parsed {
                if reference_box.is_none() {
                    reference_box = Some(b);
                    continue;
                }
                input.reset(&saved);
                break;
            }
            input.reset(&saved);
        }
        if margin.is_none() {
            if let Ok(CssValue::Length(l)) = input.try_parse(|p| parse_length_value(p, false)) {
                margin = Some(l);
                continue;
            }
        }
        break;
    }
    if reference_box.is_none() && margin.is_none() {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(OverflowClipMarginValue {
        reference_box: reference_box.unwrap_or(OverflowClipMarginRef::PaddingBox),
        margin: margin.unwrap_or_else(|| LengthValue::new(0.0, LengthUnit::Px)),
    })
}

/// Issue 246 — parse `all: initial | inherit | unset | revert |
/// revert-layer` (CSS Cascade 5 §3.1). Per the spec the `all`
/// shorthand only accepts CSS-wide keywords (not property values).
/// v1 records the resolved keyword; the cascade does not yet reset
/// every property in the pass.
fn parse_all_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<AllValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "initial" => AllValue::Initial,
        "inherit" => AllValue::Inherit,
        "unset" => AllValue::Unset,
        "revert" => AllValue::Revert,
        "revert-layer" => AllValue::RevertLayer,
        // Issue 386 — `all` only accepts the CSS-wide keywords; any
        // other ident makes the declaration invalid and must drop.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 231 — parse `isolation: auto | isolate` (CSS Compositing 1
/// §2.2). CSS-wide keywords and unknown idents collapse to the spec
/// initial value (`auto`) so the cascade carries a canonical enum.
fn parse_isolation_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<IsolationValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(IsolationValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "auto" => IsolationValue::Auto,
        "isolate" => IsolationValue::Isolate,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 231 — parse `background-blend-mode: <blend-mode>#` (CSS
/// Compositing 1 §3.2). Comma-separated list, one keyword per
/// background layer; reuses the `<blend-mode>` surface from Issue 80.
/// CSS-wide keywords collapse to the spec initial value (single-entry
/// `[Normal]`).
fn parse_background_blend_mode_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BlendMode>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BlendMode::Normal]);
    }
    input.parse_comma_separated(parse_blend_mode_keyword)
}

/// Issue 231 — single `<blend-mode>` keyword shared by
/// `background-blend-mode`. Unknown idents fail (so the surrounding
/// declaration is dropped per CSS Syntax §3) rather than silently
/// collapsing to `normal` — mirrors the strictness of Issue 80's
/// `mix-blend-mode` parser.
fn parse_blend_mode_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BlendMode, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "normal" => BlendMode::Normal,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "color-dodge" => BlendMode::ColorDodge,
        "color-burn" => BlendMode::ColorBurn,
        "hard-light" => BlendMode::HardLight,
        "soft-light" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 233 — parse `text-emphasis-style` (CSS Text Decoration 4 §6.2).
///
/// Grammar: `none | [ [filled | open] || [dot | circle | double-circle |
/// triangle | sesame] ] | <string>`. CSS-wide keywords collapse to the
/// spec initial value `None_`. A bare fill keyword pairs with the default
/// shape (`dot`); a bare shape keyword pairs with the default fill
/// (`filled`).
fn parse_text_emphasis_style_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextEmphasisStyleValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextEmphasisStyleValue::None_);
    }
    if let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
        return Ok(TextEmphasisStyleValue::String(AtomString::from(s.as_str())));
    }
    // Parse up to two idents in either order: one fill, one shape.
    let mut fill: Option<TextEmphasisFill> = None;
    let mut shape: Option<TextEmphasisShape> = None;
    for _ in 0..2 {
        let probe = input.try_parse(|p| {
            let ident = p.expect_ident()?.clone();
            Ok::<_, ParseError<'i, ()>>(ident)
        });
        let Ok(ident) = probe else { break };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "none" => {
                // `none` is only valid as the sole token; tolerate it
                // appearing first by short-circuiting here.
                if fill.is_none() && shape.is_none() {
                    return Ok(TextEmphasisStyleValue::None_);
                }
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
            "filled" if fill.is_none() => fill = Some(TextEmphasisFill::Filled),
            "open" if fill.is_none() => fill = Some(TextEmphasisFill::Open),
            "dot" if shape.is_none() => shape = Some(TextEmphasisShape::Dot),
            "circle" if shape.is_none() => shape = Some(TextEmphasisShape::Circle),
            "double-circle" if shape.is_none() => shape = Some(TextEmphasisShape::DoubleCircle),
            "triangle" if shape.is_none() => shape = Some(TextEmphasisShape::Triangle),
            "sesame" if shape.is_none() => shape = Some(TextEmphasisShape::Sesame),
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
        }
    }
    if fill.is_none() && shape.is_none() {
        return Err(input.new_error_for_next_token());
    }
    Ok(TextEmphasisStyleValue::Shape {
        fill: fill.unwrap_or_default(),
        shape: shape.unwrap_or_default(),
    })
}

/// Issue 233 — parse `text-emphasis-position` (CSS Text Decoration 4
/// §6.3).
///
/// Grammar: `[over | under] && [right | left]?`. Per the spec the
/// vertical-axis keyword is mandatory and the horizontal-axis keyword
/// optional (defaulting to `right`). CSS-wide keywords collapse to the
/// spec initial value `over right`.
fn parse_text_emphasis_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextEmphasisPositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextEmphasisPositionValue::default());
    }
    let mut over: Option<bool> = None;
    let mut right: Option<bool> = None;
    for _ in 0..2 {
        let probe = input.try_parse(|p| {
            let ident = p.expect_ident()?.clone();
            Ok::<_, ParseError<'i, ()>>(ident)
        });
        let Ok(ident) = probe else { break };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "over" if over.is_none() => over = Some(true),
            "under" if over.is_none() => over = Some(false),
            "right" if right.is_none() => right = Some(true),
            "left" if right.is_none() => right = Some(false),
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
        }
    }
    // Per §6.3 the vertical-axis keyword is required.
    let Some(over) = over else {
        return Err(input.new_error_for_next_token());
    };
    Ok(TextEmphasisPositionValue {
        over,
        right: right.unwrap_or(true),
    })
}

/// Issue 233 — parse `text-emphasis` shorthand (CSS Text Decoration 4
/// §6).
///
/// Grammar: `<'text-emphasis-style'> || <'text-emphasis-color'>`. Either
/// or both longhands may appear, in either order. CSS-wide keywords
/// collapse to the initial value (both longhands reset). A bare `none`
/// resolves the style longhand to `None_` and leaves the color
/// untouched (the cascade reset path resets it to `currentColor`).
fn parse_text_emphasis_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextEmphasisShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextEmphasisShorthand::default());
    }
    let mut style: Option<TextEmphasisStyleValue> = None;
    let mut color: Option<CssValue> = None;
    // Up to two longhands in either order; bail out as soon as no
    // further token recognised.
    for _ in 0..2 {
        if style.is_none() {
            if let Ok(v) = input.try_parse(parse_text_emphasis_style_value) {
                style = Some(v);
                continue;
            }
        }
        if color.is_none() {
            if let Ok(v) = input.try_parse(parse_color_value) {
                color = Some(v);
                continue;
            }
        }
        break;
    }
    if style.is_none() && color.is_none() {
        return Err(input.new_error_for_next_token());
    }
    Ok(TextEmphasisShorthand { style, color })
}

fn parse_font_family_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    // CSS Fonts 4 §2.2 grammar: `<family-name>#`. Each `<family-name>`
    // is either a `<string>` (which we dequote) or a sequence of
    // `<custom-ident>`s joined by single spaces. We tokenise the chain
    // here so the cascade and the font cache see family names by their
    // declared identity (without surrounding quotes); the prior raw-
    // slice encoding kept the quotes verbatim, and `cache.lookup` then
    // missed every author-registered `@font-face` whose CSS spelling
    // was `font-family: "Foo"`.
    //
    // Members are joined with `,` for transport through `CssValue::Ident`.
    // Per the spec a family name cannot contain a literal comma (that
    // token is reserved as the list separator), so the cascade can
    // recover the `Vec<AtomString>` by splitting on `,` and trimming.
    let mut names: Vec<String> = Vec::new();
    loop {
        let name = parse_family_name_string(input)?;
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            names.push(trimmed.to_owned());
        }
        if input.try_parse(|p| p.expect_comma()).is_err() {
            break;
        }
    }
    if names.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    Ok(CssValue::Ident(AtomString::from(names.join(",").as_str())))
}

fn parse_font_weight_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if let Ok(name) = input.try_parse(|p| p.expect_ident().cloned()) {
        return Ok(CssValue::Ident(AtomString::from(name.as_ref())));
    }
    let n = input.expect_number()?;
    Ok(CssValue::Number(n))
}

fn parse_ident_or_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    let s = input.expect_ident()?.clone();
    Ok(CssValue::Ident(AtomString::from(s.as_ref())))
}

/// Parse a `display` value into the narrow [`DisplayValue`] enum.
///
/// CSS-wide keywords (`inherit` / `initial` / `unset`) on `display` are
/// rare in practice but valid grammar; Phase 1 collapses them to the
/// initial value [`DisplayValue::Inline`] (CSS Display Level 3 §2). Any
/// other ident — `flex`, `grid`, `table`, vendor prefixes — is preserved
/// verbatim in [`DisplayValue::Other`] so the diagnostic surface (Issue
/// 26) can echo the source text back to the author.
fn parse_display_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<DisplayValue, ParseError<'i, ()>> {
    // CSS-wide keywords are accepted but Phase 1 collapses them to the
    // initial value. This keeps the cascade pipeline simple — the
    // compute pass never has to special-case `display: inherit`.
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(DisplayValue::Inline);
    }
    let s = input.expect_ident()?.clone();
    let lower = ascii_lower(&s);
    Ok(match lower.as_str() {
        "block" => DisplayValue::Block,
        "inline" => DisplayValue::Inline,
        "inline-block" => DisplayValue::InlineBlock,
        "none" => DisplayValue::None_,
        // Issue 36: flex / inline-flex are first-class display values
        // for Phase 2. Box-tree dispatch lives in `box_tree::build`.
        "flex" => DisplayValue::Flex,
        "inline-flex" => DisplayValue::InlineFlex,
        // Issue 438: grid / inline-grid are first-class display values.
        // Box-tree dispatch routes them through the grid constructor;
        // taffy's native CSS Grid algorithm runs via `taffy_bridge`.
        "grid" => DisplayValue::Grid,
        "inline-grid" => DisplayValue::InlineGrid,
        // Issue 38: the nine CSS 2.1 §17.2.1 table-related values.
        // Box-tree builder routes them to `Box::Table { .. }`; layout
        // is Issue 39.
        "table" => DisplayValue::Table,
        "inline-table" => DisplayValue::InlineTable,
        "table-row-group" => DisplayValue::TableRowGroup,
        "table-header-group" => DisplayValue::TableHeaderGroup,
        "table-footer-group" => DisplayValue::TableFooterGroup,
        "table-row" => DisplayValue::TableRow,
        "table-cell" => DisplayValue::TableCell,
        "table-column-group" => DisplayValue::TableColumnGroup,
        "table-column" => DisplayValue::TableColumn,
        "table-caption" => DisplayValue::TableCaption,
        _ => DisplayValue::Other(AtomString::from(lower.as_str())),
    })
}

/// Parse a `white-space` value (CSS Text 3 §3).
///
/// `normal | pre | nowrap | pre-wrap | pre-line` map to the matching
/// variants; CSS-wide keywords (`inherit` / `initial` / `unset`)
/// collapse to `Normal` (the initial value).
fn parse_white_space_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<WhiteSpaceValueRaw, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(WhiteSpaceValueRaw::Normal);
    }
    let s = input.expect_ident()?.clone();
    let lower = ascii_lower(&s);
    Ok(match lower.as_str() {
        "normal" => WhiteSpaceValueRaw::Normal,
        "pre" => WhiteSpaceValueRaw::Pre,
        "nowrap" => WhiteSpaceValueRaw::Nowrap,
        "pre-wrap" => WhiteSpaceValueRaw::PreWrap,
        "pre-line" => WhiteSpaceValueRaw::PreLine,
        // Issue 386 — `white-space` is a closed keyword set; an
        // unrecognised keyword makes the declaration invalid and must
        // drop so the prior declaration wins the cascade.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(s)))
        }
    })
}

/// Issue 182 — parse `text-decoration` (CSS Text Decoration 4 §2).
///
/// Recognises the line keywords `none | underline | overline |
/// line-through` (single line only — the shorthand list form
/// `underline overline` keeps the first matched line). Color / style
/// / thickness components in the shorthand parse but collapse to the
/// default — they don't affect the line keyword v1 dispatches on.
fn parse_text_decoration_line_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextDecorationLineRaw, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextDecorationLineRaw::None_);
    }
    let mut chosen = TextDecorationLineRaw::None_;
    // Consume up to three tokens; first matched line keyword wins.
    while !input.is_exhausted() {
        let token = input.try_parse(|p| p.expect_ident().cloned());
        match token {
            Ok(ident) => {
                let lower = ascii_lower(&ident);
                match lower.as_str() {
                    "none" => return Ok(TextDecorationLineRaw::None_),
                    "underline" if matches!(chosen, TextDecorationLineRaw::None_) => {
                        chosen = TextDecorationLineRaw::Underline;
                    }
                    "line-through" if matches!(chosen, TextDecorationLineRaw::None_) => {
                        chosen = TextDecorationLineRaw::LineThrough;
                    }
                    "overline" if matches!(chosen, TextDecorationLineRaw::None_) => {
                        chosen = TextDecorationLineRaw::Overline;
                    }
                    _ => {} // color/style/thickness tokens — ignore for v1
                }
            }
            Err(_) => {
                // Non-ident token (e.g. a color hex) — skip past it.
                let _ = input.next();
            }
        }
    }
    Ok(chosen)
}

/// Issue 206 — parse `text-decoration-style` (CSS Text Decoration 4
/// §2.2). Grammar: `solid | double | dotted | dashed | wavy`. Unknown
/// keywords and CSS-wide keywords collapse to the initial value
/// `solid` so a stylesheet authored for richer text-decoration phases
/// doesn't trip the `Property::Unknown` diagnostic flood.
fn parse_text_decoration_style_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextDecorationStyleValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextDecorationStyleValue::Solid);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "solid" => TextDecorationStyleValue::Solid,
        "double" => TextDecorationStyleValue::Double,
        "dotted" => TextDecorationStyleValue::Dotted,
        "dashed" => TextDecorationStyleValue::Dashed,
        "wavy" => TextDecorationStyleValue::Wavy,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 206 — parse `text-decoration-thickness` (CSS Text Decoration
/// 4 §3). Grammar: `auto | from-font | <length> | <percentage>`. The
/// two keywords lower to `CssValue::Keyword` sentinels (`Auto` /
/// `None` for `auto` / `from-font` respectively) so the compute pass
/// can branch on the keyword without re-parsing; explicit lengths and
/// percentages flow through `CssValue::Length`.
fn parse_text_decoration_thickness_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return match lower.as_str() {
            // `auto` reuses the existing `KeywordValue::Auto` sentinel;
            // the compute pass dispatches on it to keep the UA-computed
            // thickness (no resolved length stored).
            "auto" => Ok(CssValue::Keyword(KeywordValue::Auto)),
            // `from-font` parses but v1 collapses to the same UA
            // heuristic as `auto` (font cache exposure pending). We
            // store the `None` keyword sentinel as a distinct
            // pre-resolution marker — the compute pass treats it
            // identically to `auto` for now.
            "from-font" => Ok(CssValue::Keyword(KeywordValue::None)),
            _ => Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident))),
        };
    }
    // `<length>` or `<percentage>` per CSS Text Decoration 4 §3. The
    // shared length parser absorbs `pt` / `em` / `%` etc. and stores a
    // `LengthValue { unit: Percent }` for percentage forms; the compute
    // pass resolves the percentage against `font-size`.
    parse_length_value(input, /* allow_percent = */ true)
}

/// Issue 227 — parse `text-underline-offset` (CSS Text Decoration 4
/// §5.1). Grammar: `auto | <length> | <percentage>`. CSS-wide
/// keywords reach the cascade as `CssValue::Keyword` so
/// `Property::css_wide_keyword` can route inherit / initial / unset.
/// `auto` lowers to `KeywordValue::Auto` so the compute pass can
/// distinguish "UA default" (= no resolved length) from an explicit
/// length.
fn parse_text_underline_offset_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return match lower.as_str() {
            "auto" => Ok(CssValue::Keyword(KeywordValue::Auto)),
            _ => Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident))),
        };
    }
    parse_length_value(input, /* allow_percent = */ true)
}

/// Issue 227 — parse `text-underline-position` (CSS Text Decoration 4
/// §5.2). Grammar: `auto | from-font | [under || [left | right]]`.
/// The combined-keyword form (`under left`, `right under`, …) parses
/// successfully but v1 records only the first recognised keyword;
/// vertical writing modes aren't yet exercised by the emit pass, so
/// `under` wins over `left`/`right` when both are present. CSS-wide
/// keywords + unknown tokens collapse to `Auto` so a richer stylesheet
/// doesn't trip `Property::Unknown`.
fn parse_text_underline_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextUnderlinePositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextUnderlinePositionValue::Auto);
    }
    // The grammar admits up to two idents (`under left`, `right under`,
    // ...). Walk through the parser eagerly and pick a single resolved
    // keyword — `under` wins over a side keyword when both appear so
    // the emit-pass dispatch is unambiguous.
    let mut chosen: Option<TextUnderlinePositionValue> = None;
    loop {
        let ident = match input.try_parse(|p| p.expect_ident().cloned()) {
            Ok(i) => i,
            Err(_) => break,
        };
        let lower = ascii_lower(&ident);
        let kw = match lower.as_str() {
            "auto" => TextUnderlinePositionValue::Auto,
            "from-font" => TextUnderlinePositionValue::FromFont,
            "under" => TextUnderlinePositionValue::Under,
            "left" => TextUnderlinePositionValue::Left,
            "right" => TextUnderlinePositionValue::Right,
            // Issue 386 — an unrecognised keyword in the position
            // grammar drops the declaration.
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        };
        chosen = Some(match (chosen, kw) {
            // `under` outranks a pending side keyword — the side
            // pair only applies in vertical writing modes which v1
            // doesn't paint differently.
            (Some(prev), TextUnderlinePositionValue::Under) => {
                let _ = prev;
                TextUnderlinePositionValue::Under
            }
            (Some(prev), _) => prev,
            (None, kw) => kw,
        });
    }
    Ok(chosen.unwrap_or(TextUnderlinePositionValue::Auto))
}

/// Issue 227 — parse `text-decoration-skip-ink` (CSS Text Decoration
/// 4 §5.3). Grammar: `auto | all | none`. CSS-wide keywords + unknown
/// tokens collapse to the initial value `Auto` so a stylesheet
/// authored for richer skip-ink phases doesn't trip the
/// `Property::Unknown` diagnostic flood.
fn parse_text_decoration_skip_ink_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextDecorationSkipInkValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextDecorationSkipInkValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => TextDecorationSkipInkValue::Auto,
        "all" => TextDecorationSkipInkValue::All,
        "none" => TextDecorationSkipInkValue::None_,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `break-before` / `break-after` value into the narrow
/// [`BreakValue`] enum.
///
/// CSS Fragmentation Level 3 §3 lists `auto | avoid | always | all |
/// page | left | right | recto | verso | column | region`. The
/// page-break loop honours `auto` (the initial value, no forced break),
/// `page` (force a page break before / after), `column` (Issue 37) and —
/// since Issue 318 — `recto` / `verso`, which force one *or two* breaks
/// so the box opens on a page of the requested side and emit a blank
/// page when the next available page is the wrong side.
///
/// `left` / `right` deliberately still collapse to
/// [`BreakValue::Page`]. CSS Fragmentation 3 defines them as spread
/// breaks (synonyms of `verso` / `recto` in a left-to-right book), but
/// Issue 318 is explicitly scoped to the `recto` / `verso` spellings and
/// its acceptance requires every pre-existing `BreakValue` to behave
/// byte-for-byte as before — the `break_before_left` visual golden among
/// them. Promoting the two aliases is a one-line follow-up on top of the
/// machinery this issue lands.
///
/// CSS-wide keywords (`inherit` / `initial` / `unset`) collapse to
/// `Auto` here for the same reason — the property is non-inherited
/// (CSS Fragmentation 3 §3), so `inherit` would land on the parent's
/// value anyway, and the parser refusing to accept the source token
/// would be more disruptive than silently degrading.
fn parse_break_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<BreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BreakValue::Auto);
    }
    let s = input.expect_ident()?.clone();
    let lower = ascii_lower(&s);
    Ok(match lower.as_str() {
        "page" | "always" | "all" | "left" | "right" => BreakValue::Page,
        // Issue 318 — `recto` / `verso` become first-class: the flow
        // loop advances to the next page of that side, inserting a
        // blank page when the next available page is the wrong one.
        "recto" => BreakValue::Recto,
        "verso" => BreakValue::Verso,
        // Issue 37: `column` joins the recognised keyword set.
        "column" => BreakValue::Column,
        "avoid" | "avoid-page" | "avoid-column" | "avoid-region" => BreakValue::Avoid,
        "auto" => BreakValue::Auto,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(s)))
        }
    })
}

/// Parse a CSS 2.1 §13.3.1 legacy `page-break-before` / `page-break-after`
/// keyword and project it onto the modern [`BreakValue`] enum
/// (Issue 212). Grammar: `auto | always | avoid | left | right`. Per
/// CSS Fragmentation 3 Appendix A `page-break-*: always` maps to
/// `break-*: page` — the legacy `always` was a forced page break, which
/// is the post-Fragmentation-3 meaning of `page`. `left` and `right`
/// collapse to [`BreakValue::Page`], matching `parse_break_value`'s
/// treatment of the modern `left` / `right` keywords — see the note
/// there on why Issue 318 left the two aliases alone even though the
/// [`BreakValue::Recto`] / [`BreakValue::Verso`] machinery could now
/// carry them.
fn parse_page_break_keyword_to_break<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BreakValue::Auto);
    }
    let s = input.expect_ident()?.clone();
    let lower = ascii_lower(&s);
    Ok(match lower.as_str() {
        "always" | "left" | "right" => BreakValue::Page,
        "avoid" => BreakValue::Avoid,
        "auto" => BreakValue::Auto,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(s)))
        }
    })
}

/// Parse a CSS 2.1 §13.3.1 legacy `page-break-inside` keyword and
/// project it onto the modern [`BreakValue`] enum (Issue 212). Grammar:
/// `auto | avoid` per CSS Fragmentation 3 Appendix A — strictly
/// narrower than the before/after form (no forced-break side).
fn parse_page_break_inside_keyword_to_break<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BreakValue::Auto);
    }
    let s = input.expect_ident()?.clone();
    let lower = ascii_lower(&s);
    Ok(match lower.as_str() {
        "avoid" => BreakValue::Avoid,
        "auto" => BreakValue::Auto,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(s)))
        }
    })
}

/// Parse a `column-count` value (CSS Multi-column 1 §3.1).
///
/// Grammar: `auto | <integer>`. CSS-wide keywords (`inherit` /
/// `initial` / `unset`) collapse to the initial value [`ColumnCountValue::Auto`].
/// Integers are clamped to `1..=32` — `column-count: 1` is a legal
/// no-op and the upper bound is a defensive cap against hostile
/// stylesheets (the spec imposes no hard maximum, but >32 columns on a
/// printable page is nonsensical and would balloon the assembler's
/// per-line bookkeeping).
/// Issue 176 — `columns` shorthand recogniser. Returns the column-
/// count when the declaration carries an integer; `Auto` for every
/// other shape (length-only, `auto`, missing, CSS-wide keywords).
///
/// v1 ignores the column-width side of the shorthand because the
/// engine's column splitter dispatches on `column-count`. A future
/// follow-up should emit a paired `Property::ColumnWidth` from the
/// same shorthand when the grammar parses a `<length>`.
fn parse_columns_shorthand_count<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ColumnCountValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ColumnCountValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(ColumnCountValue::Auto);
    }
    if let Ok(n) = input.try_parse(|p| p.expect_integer()) {
        if n >= 1 {
            return Ok(ColumnCountValue::Count((n as u32).min(32)));
        }
        return Ok(ColumnCountValue::Auto);
    }
    // Length-only form (`columns: 30em`): parse but ignore the width
    // for v1. The author asked for "use 30em columns" but the engine
    // doesn't have a column-width-driven splitter today, so the
    // declaration falls back to the auto initial value.
    if input.try_parse(parse_length_or_auto_value).is_ok() {
        return Ok(ColumnCountValue::Auto);
    }
    Ok(ColumnCountValue::Auto)
}

fn parse_column_count_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ColumnCountValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ColumnCountValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(ColumnCountValue::Auto);
    }
    let n = input.expect_integer()?;
    if n < 1 {
        // `column-count: 0` / negative — CSS says the declaration is
        // invalid. Fall back to `auto` to match the parser's "graceful
        // degradation" disposition for the rest of the multi-column
        // grammar.
        return Ok(ColumnCountValue::Auto);
    }
    let clamped = (n as u32).min(32);
    Ok(ColumnCountValue::Count(clamped))
}

fn parse_css_wide_ident<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssWideKeyword, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    match lower.as_str() {
        "inherit" => Ok(CssWideKeyword::Inherit),
        "initial" => Ok(CssWideKeyword::Initial),
        "unset" => Ok(CssWideKeyword::Unset),
        _ => Err(location.new_unexpected_token_error(Token::Ident(ident))),
    }
}

/// [`parse_css_wide_ident`] as a [`KeywordValue`], for the property
/// grammars that take a CSS-wide keyword as one of their values (the
/// `@page` margin boxes and `@endnotes` parse with those grammars
/// directly).
fn parse_css_wide_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<KeywordValue, ParseError<'i, ()>> {
    Ok(match parse_css_wide_ident(input)? {
        CssWideKeyword::Inherit => KeywordValue::Inherit,
        CssWideKeyword::Initial => KeywordValue::Initial,
        CssWideKeyword::Unset => KeywordValue::Unset,
    })
}

/// Read the rest of the current declaration as a verbatim source
/// slice, leaving the parser just before a top-level `!` delimiter (or
/// at end-of-input when none is present).
///
/// Issue 407 — the pre-407 version walked the tokenizer to
/// end-of-declaration unconditionally, consuming the `!important`
/// tokens into the raw string. The caller's
/// `input.try_parse(cssparser::parse_important)` probe then found
/// nothing, so every raw-captured declaration (`grid-template-*`,
/// `Property::Unknown`) silently lost its priority AND carried the
/// trailing `!important` junk in its raw text. Stopping before the
/// top-level `!` keeps the priority tokens for `parse_important`.
/// (`Parser::next*` never surfaces a `!` nested inside a block or
/// function — those arrive as a single block-start token and are
/// skipped as a unit — so the only top-level `!` in a valid
/// declaration is the `!important` one.)
fn read_raw_value<'i, 't>(input: &mut Parser<'i, 't>) -> String {
    let start = input.position();
    let mut end: Option<SourcePosition> = None;
    loop {
        let before = input.state();
        let stop = match input.next_including_whitespace_and_comments() {
            Ok(Token::Delim('!')) => true,
            Ok(_) => false,
            // `Err(EndOfInput)` — the declaration's delimited range is
            // exhausted; the slice runs to the parser's position.
            Err(_) => break,
        };
        if stop {
            end = Some(before.position());
            input.reset(&before);
            break;
        }
    }
    let end = end.unwrap_or_else(|| input.position());
    input.slice(start..end).to_owned()
}

// -----------------------------------------------------------------------------
// Issue 36 — Flexbox property value parsers
// -----------------------------------------------------------------------------

/// Parse a `flex-direction` value. Accepts the four CSS Flexbox 1 §5.1
/// keywords; CSS-wide keywords collapse to the initial value `Row`.
fn parse_flex_direction_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FlexDirectionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FlexDirectionValue::Row);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "row" => FlexDirectionValue::Row,
        "row-reverse" => FlexDirectionValue::RowReverse,
        "column" => FlexDirectionValue::Column,
        "column-reverse" => FlexDirectionValue::ColumnReverse,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `flex-wrap` value.
fn parse_flex_wrap_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FlexWrapValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FlexWrapValue::Nowrap);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "nowrap" => FlexWrapValue::Nowrap,
        "wrap" => FlexWrapValue::Wrap,
        "wrap-reverse" => FlexWrapValue::WrapReverse,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `justify-content` / `align-content` value.
fn parse_justify_content_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<JustifyContentValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(JustifyContentValue::FlexStart);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "flex-start" | "start" => JustifyContentValue::FlexStart,
        "flex-end" | "end" => JustifyContentValue::FlexEnd,
        "center" => JustifyContentValue::Center,
        "space-between" => JustifyContentValue::SpaceBetween,
        "space-around" => JustifyContentValue::SpaceAround,
        "space-evenly" => JustifyContentValue::SpaceEvenly,
        "stretch" => JustifyContentValue::Stretch,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse an `align-items` / `align-self` value. `align-self` additionally
/// accepts `auto`; `align-items` rejects it (CSS Box Alignment 3 §5.5).
fn parse_align_items_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_auto: bool,
) -> Result<AlignItemsValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(if allow_auto {
            AlignItemsValue::Auto
        } else {
            AlignItemsValue::Stretch
        });
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "flex-start" | "start" => AlignItemsValue::FlexStart,
        "flex-end" | "end" => AlignItemsValue::FlexEnd,
        "center" => AlignItemsValue::Center,
        "baseline" => AlignItemsValue::Baseline,
        "stretch" => AlignItemsValue::Stretch,
        "auto" if allow_auto => AlignItemsValue::Auto,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a bare `<number>` value for `flex-grow` / `flex-shrink`.
/// CSS-wide keywords collapse to a zero number, matching the initial
/// `flex-grow: 0` / `flex-shrink: 1` already encoded as defaults in the
/// computed-style resolver.
fn parse_number_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    let n = input.expect_number()?;
    Ok(CssValue::Number(n))
}

/// Parse a `flex-basis` value: `auto` or `<length-percentage>`.
fn parse_flex_basis_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(CssValue::Keyword(KeywordValue::Auto));
    }
    parse_length_value(input, true)
}

/// Parse the `flex` shorthand into a [`Property::Flex`] carrying the
/// resolved `(grow, shrink, basis)` triple.
///
/// CSS Flexbox 1 §7.2 lists three convenience forms:
///
/// * `flex: none` → `0 0 auto`.
/// * `flex: auto` → `1 1 auto`.
/// * `flex: initial` → `0 1 auto`.
/// * `flex: <number>` → `<n> 1 0` (the most common form;
///   `flex: 1` is `1 1 0`, matching browser shorthand expansion).
/// * `flex: <number> <number>` → `<g> <s> 0`.
/// * `flex: <number> <length-or-percentage>` → `<g> 1 <basis>`.
/// * `flex: <number> <number> <basis>` → full form.
fn parse_flex_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    // CSS-wide keyword: collapse to the initial value (`0 1 auto`).
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Property::Flex {
            grow: 0.0,
            shrink: 1.0,
            basis: CssValue::Keyword(KeywordValue::Auto),
        });
    }
    // `flex: none` / `flex: auto` keyword shortcuts.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "none" => {
                return Ok(Property::Flex {
                    grow: 0.0,
                    shrink: 0.0,
                    basis: CssValue::Keyword(KeywordValue::Auto),
                });
            }
            "auto" => {
                return Ok(Property::Flex {
                    grow: 1.0,
                    shrink: 1.0,
                    basis: CssValue::Keyword(KeywordValue::Auto),
                });
            }
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
        }
    }
    // First token must be a number — that's `flex-grow`. The browser
    // shorthand `flex: 1` expands to `1 1 0` (not `1 1 auto`); §7.2's
    // note "When omitted from the flex shorthand, [basis] is 0" is what
    // every UA implements.
    let grow = input.expect_number()?.max(0.0);
    // Second value: optional number → flex-shrink. If a length follows
    // directly it is the basis instead.
    let mut shrink = 1.0_f32;
    let mut basis: CssValue = CssValue::Length(LengthValue::new(0.0, LengthUnit::Px));
    let mut basis_seen = false;

    // Try to read a second number (flex-shrink). If it succeeds it does
    // NOT bind to `basis` even if the third slot is missing.
    if let Ok(n) = input.try_parse(|p| p.expect_number()) {
        shrink = n.max(0.0);
    } else if let Ok(b) = input.try_parse(parse_flex_basis_value) {
        // Second slot is the basis. `flex: 2 30px` is invalid (must be
        // `2 30px` with the second number first), so taking the basis
        // here is the only legal path; assigning and skipping the third
        // slot keeps the parser flexible.
        basis = b;
        basis_seen = true;
    }

    // Third value: only the basis, and only when the second was a number.
    if !basis_seen {
        if let Ok(b) = input.try_parse(parse_flex_basis_value) {
            basis = b;
            basis_seen = true;
        }
    }

    let _ = basis_seen;
    Ok(Property::Flex {
        grow,
        shrink,
        basis,
    })
}

/// Parse an `order` value (integer). CSS-wide keywords collapse to 0.
fn parse_order_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<i32, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(0);
    }
    let n = input.expect_integer()?;
    Ok(n)
}

// -----------------------------------------------------------------------------
// Issue 38 — table property value parsers
// -----------------------------------------------------------------------------

/// Parse a `border-collapse` value (CSS 2.1 §17.6). Accepts `separate` /
/// `collapse`; CSS-wide keywords collapse to the initial value.
fn parse_border_collapse_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderCollapseValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderCollapseValue::Separate);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "separate" => BorderCollapseValue::Separate,
        "collapse" => BorderCollapseValue::Collapse,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a per-side `border-*` shorthand value (Issue 61 — CSS 2.1
/// §8.5). The grammar is up to three components in any order:
/// `<width> || <style> || <color>`. Each component is optional;
/// omitted components reset to their initial value.
///
/// Width forms recognised:
///   * `<length>` — `1pt`, `0.5pt`, `0`, …
///   * `thin` (1pt), `medium` (3pt), `thick` (5pt) — CSS 2.1 §8.5.1
///     named widths.
///
/// Style forms: the ten CSS Backgrounds 3 §3.5 keywords.
///
/// Colour forms: any `<color>` accepted by [`parse_color_value`].
fn parse_border_side_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderShorthand::default());
    }
    let mut out = BorderShorthand::default();
    // The three components can appear in any order. Loop up to 3 times
    // (any further token is a parse error).
    for _ in 0..3 {
        if input.is_exhausted() {
            break;
        }
        // Try style keyword first.
        if out.style.is_none() {
            if let Ok(style) = input.try_parse(parse_border_style_keyword) {
                out.style = Some(style);
                continue;
            }
        }
        // Then width keyword / length.
        if out.width.is_none() {
            if let Ok(w) = input.try_parse(parse_border_width_component) {
                out.width = Some(w);
                continue;
            }
        }
        // Then colour.
        if out.color.is_none() {
            if let Ok(color) = input.try_parse(|p| {
                let v = parse_color_value(p)?;
                if let CssValue::Color(color) = v {
                    // Issue 98 — typed `Color` flows verbatim into the
                    // shorthand (`BorderShorthand.color: Option<Color>`).
                    Ok(color)
                } else {
                    Err(p.new_custom_error::<_, ()>(()))
                }
            }) {
                out.color = Some(color);
                continue;
            }
        }
        break;
    }
    Ok(out)
}

/// Issue 407 — four-sided `border-width` longhand (CSS 2.1 §8.5.1).
/// Grammar: `<line-width>{1,4}` where each component is a `<length>`
/// or a named width (`thin` = 1pt, `medium` = 3pt, `thick` = 5pt —
/// shared with the per-edge longhands via
/// [`parse_border_width_component`]). 1–4 values expand to the four
/// physical edges per the standard margin-style rule.
fn parse_border_width_four_sided<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    let edges = parse_one_to_four(input, parse_border_width_component)?;
    let (top, right, bottom, left) = expand_four_sides(&edges);
    Ok(Property::BorderWidthShorthand(Box::new([
        top, right, bottom, left,
    ])))
}

/// Issue 407 — four-sided `border-style` longhand (CSS 2.1 §8.5.3).
/// Grammar: `<line-style>{1,4}` over the ten CSS Backgrounds 3 §3.5
/// keywords, expanded to the four physical edges. An unrecognised
/// keyword makes the whole declaration invalid (CSS 2.1 §4.2), unlike
/// the pre-407 single-value form which carried any ident through to
/// compute time.
fn parse_border_style_four_sided<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    let edges = parse_one_to_four(input, parse_border_style_keyword)?;
    let (top, right, bottom, left) = expand_four_sides(&edges);
    Ok(Property::BorderStyleShorthand(Box::new([
        top, right, bottom, left,
    ])))
}

/// Issue 407 — four-sided `border-color` longhand (CSS 2.1 §8.5.4).
/// Grammar: `<color>{1,4}` expanded to the four physical edges.
fn parse_border_color_four_sided<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    let edges = parse_one_to_four(input, |p| {
        // `parse_color_value` also lifts CSS-wide keywords to
        // `CssValue::Keyword`; reject those here — a CSS-wide keyword
        // is only legal as the whole declaration value (CSS Cascade 4
        // §3.4.3).
        match parse_color_value(p)? {
            CssValue::Color(c) => Ok(c),
            _ => Err(p.new_custom_error::<_, ()>(())),
        }
    })?;
    let (top, right, bottom, left) = expand_four_sides(&edges);
    Ok(Property::BorderColorShorthand(Box::new([
        top, right, bottom, left,
    ])))
}

/// Read 1–4 component values via `component`, `try_parse`-rewinding on
/// the first non-matching token (the caller's `expect_exhausted` then
/// invalidates declarations with trailing junk). Zero values is a
/// parse error.
fn parse_one_to_four<'i, 't, T, F>(
    input: &mut Parser<'i, 't>,
    mut component: F,
) -> Result<Vec<T>, ParseError<'i, ()>>
where
    F: for<'a> FnMut(&mut Parser<'i, 'a>) -> Result<T, ParseError<'i, ()>>,
{
    let mut values: Vec<T> = Vec::with_capacity(4);
    while values.len() < 4 {
        match input.try_parse(&mut component) {
            Ok(v) => values.push(v),
            Err(_) => break,
        }
    }
    if values.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    Ok(values)
}

/// Parse one `border-style` keyword (CSS Backgrounds 3 §3.5).
fn parse_border_style_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderStyleValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "none" => BorderStyleValue::None,
        "solid" => BorderStyleValue::Solid,
        "dashed" => BorderStyleValue::Dashed,
        "dotted" => BorderStyleValue::Dotted,
        "hidden" => BorderStyleValue::Hidden,
        "double" => BorderStyleValue::Double,
        "groove" => BorderStyleValue::Groove,
        "ridge" => BorderStyleValue::Ridge,
        "inset" => BorderStyleValue::Inset,
        "outset" => BorderStyleValue::Outset,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Issue 208 — parse the `outline` shorthand (CSS UI 4 §3). Grammar
/// is `<outline-color> || <outline-style> || <outline-width>` — three
/// optional components in any order. The shorthand parser walks tokens
/// up to three times, classifying each as colour / style keyword /
/// width keyword-or-length; CSS-wide keywords collapse to an empty
/// shorthand (the apply pass resets every longhand to its initial
/// value in that case).
///
/// Mirrors [`parse_border_side_shorthand`] structurally — the only
/// difference is the absence of the `currentColor`-fallback at this
/// layer (the cascade fold-in happens in the apply pass).
fn parse_outline_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OutlineShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OutlineShorthand::default());
    }
    let mut out = OutlineShorthand::default();
    for _ in 0..3 {
        if input.is_exhausted() {
            break;
        }
        // Style keyword first — `auto` collapses to `Solid` per the v1
        // policy documented on [`ComputedOutline`].
        if out.style.is_none() {
            if let Ok(style) = input.try_parse(parse_outline_style_keyword) {
                out.style = Some(style);
                continue;
            }
        }
        // Width keyword / length.
        if out.width.is_none() {
            if let Ok(w) = input.try_parse(parse_border_width_component) {
                out.width = Some(w);
                continue;
            }
        }
        // Colour. `invert` is a CSS UI 4 §3.1 keyword that v1 collapses
        // to `currentColor` — we eat the ident here so it doesn't
        // re-enter the width / style branches on the next iteration.
        if out.color.is_none() {
            if input
                .try_parse(|p| p.expect_ident_matching("invert"))
                .is_ok()
            {
                // `invert` parsed — apply pass folds in the cascaded `color`.
                // Leave `color` as `None` (same effect as omission).
                continue;
            }
            if let Ok(color) = input.try_parse(|p| {
                let v = parse_color_value(p)?;
                if let CssValue::Color(color) = v {
                    Ok(color)
                } else {
                    Err(p.new_custom_error::<_, ()>(()))
                }
            }) {
                out.color = Some(color);
                continue;
            }
        }
        break;
    }
    Ok(out)
}

/// Parse `outline-color` (CSS UI 4 §3.1). Grammar:
/// `<color> | invert | auto`. v1 collapses both `invert` and `auto` to
/// the cascaded `color` at apply time — we encode that by emitting
/// `CssValue::Keyword(KeywordValue::None)` for either keyword, which
/// the cascade arm then resolves against `out.color`. CSS-wide
/// keywords route through the standard fast-path; named colours
/// (`red`, `currentColor`, etc.) fall through to [`parse_color_value`].
fn parse_outline_color_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    // `invert` / `auto` — v1 collapses both to `currentColor`.
    if input
        .try_parse(|p| p.expect_ident_matching("invert"))
        .is_ok()
        || input.try_parse(|p| p.expect_ident_matching("auto")).is_ok()
    {
        return Ok(CssValue::Keyword(KeywordValue::None));
    }
    parse_color_value(input)
}

/// Parse `outline-style` (CSS UI 4 §3.2). Grammar:
/// `auto | <border-style>`. v1 collapses `auto` to `solid` per the
/// policy documented on [`ComputedOutline`]; CSS-wide keywords route
/// through the standard fast-path.
fn parse_outline_style_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    // Mirrors the four-sided `border-style` arm: emit a `CssValue::Ident`
    // carrying the keyword so the apply pass can route through
    // `parse_border_style(name)`. v1 maps `auto` → `solid` at apply time.
    let name = input.expect_ident()?.clone();
    let lower = ascii_lower(&name);
    // Validate the keyword is one we recognise (border-style set + `auto`).
    let valid = matches!(
        lower.as_str(),
        "none"
            | "hidden"
            | "dotted"
            | "dashed"
            | "solid"
            | "double"
            | "groove"
            | "ridge"
            | "inset"
            | "outset"
            | "auto"
    );
    if !valid {
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(name)));
    }
    Ok(CssValue::Ident(AtomString::from(lower.as_str())))
}

/// Parse one outline-style keyword (used by the shorthand). `auto`
/// folds to `Solid` (v1 collapse — see [`ComputedOutline`]).
fn parse_outline_style_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderStyleValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "none" => BorderStyleValue::None,
        "solid" | "auto" => BorderStyleValue::Solid,
        "dashed" => BorderStyleValue::Dashed,
        "dotted" => BorderStyleValue::Dotted,
        "hidden" => BorderStyleValue::Hidden,
        "double" => BorderStyleValue::Double,
        "groove" => BorderStyleValue::Groove,
        "ridge" => BorderStyleValue::Ridge,
        "inset" => BorderStyleValue::Inset,
        "outset" => BorderStyleValue::Outset,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse `outline-offset` (CSS UI 4 §3.4). Grammar: `<length>`. Signed
/// values are permitted (a negative offset moves the outline inside
/// the border-box). Mirrors the offset parser shape used by
/// `text-shadow`'s `expect_signed_length` helper but returns a
/// `CssValue` so the compute pass resolves `em` / `rem` against the
/// cascaded font-size alongside every other length on the cascade.
fn parse_outline_offset_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    let length = expect_signed_length(input)?;
    Ok(CssValue::Length(length))
}

// -----------------------------------------------------------------------------
// Issue 228 — `border-image` shorthand + five longhands (CSS Backgrounds 4 §6)
// -----------------------------------------------------------------------------

/// Issue 228 — parse `border-image-source` (CSS Backgrounds 4 §6.1).
/// Grammar: `none | <image>`. v1 accepts the `url(...)` and `none`
/// forms; gradient / `image()` references parse cleanly only via the
/// `Property::Unknown` path (the 9-slice emit pass doesn't consume
/// them). CSS-wide keywords collapse to the initial value (`None_`).
fn parse_border_image_source_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageSourceValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageSourceValue::default());
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(BorderImageSourceValue::None_);
    }
    let url = parse_url_token(input)?;
    Ok(BorderImageSourceValue::Url(url))
}

/// Issue 228 — parse one `border-image-slice` component
/// (CSS Backgrounds 4 §6.2). Grammar: `<number> | <percentage>`. A bare
/// `<number>` is in source-image pixels; the caller stores the
/// `is_percent` flag alongside the value so the eventual emit pass can
/// resolve the right axis. Negative values are illegal per the spec —
/// clamp non-negative at parse time so a downstream consumer can ignore
/// the sign.
fn parse_border_image_slice_component<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(f32, bool), ParseError<'i, ()>> {
    if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        return Ok((pct * 100.0, true));
    }
    let n = input.expect_number()?;
    Ok((n.max(0.0), false))
}

/// Issue 228 — parse `border-image-slice` (CSS Backgrounds 4 §6.2).
/// Grammar: `[<number-percentage>{1,4} && fill?]`. The `fill` keyword
/// may appear before or after the offsets. The 1-/2-/3-/4-value
/// expansion mirrors `margin` / `padding`: 1 → all four, 2 →
/// top=bottom, right=left, 3 → top, right=left, bottom, 4 → top,
/// right, bottom, left.
fn parse_border_image_slice_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageSliceValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageSliceValue::default());
    }
    let mut fill = false;
    // The `fill` keyword may sit on either side of the offset list per
    // §6.2 — eat it first if it leads.
    if input.try_parse(|p| p.expect_ident_matching("fill")).is_ok() {
        fill = true;
    }
    let first = parse_border_image_slice_component(input)?;
    let mut offsets: Vec<(f32, bool)> = vec![first];
    while offsets.len() < 4 {
        match input.try_parse(parse_border_image_slice_component) {
            Ok(c) => offsets.push(c),
            Err(_) => break,
        }
    }
    // Trailing `fill` — only honour if not already seen.
    if !fill && input.try_parse(|p| p.expect_ident_matching("fill")).is_ok() {
        fill = true;
    }
    let (top, right, bottom, left) = expand_four_sides(&offsets);
    Ok(BorderImageSliceValue {
        top: top.0,
        right: right.0,
        bottom: bottom.0,
        left: left.0,
        is_percent: [top.1, right.1, bottom.1, left.1],
        fill,
    })
}

/// Expand a 1-/2-/3-/4-element list into the four physical edges
/// (top, right, bottom, left) per the standard `margin`-style rule
/// (CSS 2.1 §8.3). Generic over the carried value so it works for
/// slice offsets, widths, styles, and colours alike (Issue 407 relaxed
/// the bound from `Copy` to `Clone` for the typed `Color` carrier).
fn expand_four_sides<T: Clone>(values: &[T]) -> (T, T, T, T) {
    match values {
        [a] => (a.clone(), a.clone(), a.clone(), a.clone()),
        [a, b] => (a.clone(), b.clone(), a.clone(), b.clone()),
        [a, b, c] => (a.clone(), b.clone(), c.clone(), b.clone()),
        [a, b, c, d] => (a.clone(), b.clone(), c.clone(), d.clone()),
        // Unreachable — the caller always pushes at least one and
        // breaks at four. Defensive arm so a future caller bug
        // doesn't panic the cascade.
        _ => {
            let fallback = values[0].clone();
            (
                fallback.clone(),
                fallback.clone(),
                fallback.clone(),
                fallback,
            )
        }
    }
}

/// Issue 228 — parse one `border-image-width` component
/// (CSS Backgrounds 4 §6.3). Grammar: `<length-percentage> | <number>
/// | auto`. The `<number>` form is a multiple of the corresponding
/// `border-*-width` and lowers to [`BorderImageEdge::Number`];
/// `<length>` / `<percentage>` lowers to [`BorderImageEdge::Length`];
/// `auto` lowers to [`BorderImageEdge::Auto`]. Negative numbers are
/// illegal per §6.3 — clamp at parse time.
fn parse_border_image_width_component<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageEdge, ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(BorderImageEdge::Auto);
    }
    // Try percentage / dimension first; bare numbers fall through to
    // the `Number` variant. Order matters: a bare `0` would lex as
    // `Token::Number` and could be interpreted as zero-length, which
    // is semantically equivalent here (zero × border-width = 0pt).
    if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
        return Ok(BorderImageEdge::Length(LengthValue::new(
            pct * 100.0,
            LengthUnit::Percent,
        )));
    }
    // Try a `<length>` dimension; on failure, accept a bare `<number>`.
    let start = input.state();
    if let Ok(token) = input.next().cloned() {
        match token {
            Token::Dimension {
                value, ref unit, ..
            } => {
                let unit_lower = ascii_lower(unit);
                let unit = match unit_lower.as_str() {
                    "px" => LengthUnit::Px,
                    "pt" => LengthUnit::Pt,
                    "mm" => LengthUnit::Mm,
                    "cm" => LengthUnit::Cm,
                    "in" => LengthUnit::In,
                    "pc" => LengthUnit::Pc,
                    "em" => LengthUnit::Em,
                    "rem" => LengthUnit::Rem,
                    _ => {
                        return Err(input.current_source_location().new_unexpected_token_error(
                            Token::Dimension {
                                has_sign: false,
                                value,
                                int_value: None,
                                unit: unit.clone(),
                            },
                        ))
                    }
                };
                return Ok(BorderImageEdge::Length(LengthValue::new(
                    value.max(0.0),
                    unit,
                )));
            }
            Token::Number { value, .. } => {
                return Ok(BorderImageEdge::Number(value.max(0.0)));
            }
            other => {
                input.reset(&start);
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(other));
            }
        }
    }
    Err(input.new_custom_error(()))
}

/// Issue 228 — parse `border-image-width` (CSS Backgrounds 4 §6.3).
/// Grammar: `[<length-percentage> | <number> | auto]{1,4}`. Same
/// 1-/2-/3-/4-value expansion as `margin` / `padding`.
fn parse_border_image_width_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageWidthValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageWidthValue::default());
    }
    let first = parse_border_image_width_component(input)?;
    let mut edges = vec![first];
    while edges.len() < 4 {
        match input.try_parse(parse_border_image_width_component) {
            Ok(e) => edges.push(e),
            Err(_) => break,
        }
    }
    let (top, right, bottom, left) = expand_four_sides(&edges);
    Ok(BorderImageWidthValue {
        top,
        right,
        bottom,
        left,
    })
}

/// Issue 228 — parse one `border-image-outset` component
/// (CSS Backgrounds 4 §6.4). Grammar: `<length> | <number>`.
/// Percentages are NOT permitted (§6.4). Negative values are illegal
/// — clamp non-negative at parse time.
fn parse_border_image_outset_component<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageEdgeOutset, ParseError<'i, ()>> {
    // Try a `<length>` dimension first; on failure accept a bare
    // `<number>`. Note: percentage is explicitly disallowed per §6.4
    // — fall through to the `Number` branch with no special handling.
    let start = input.state();
    if let Ok(token) = input.next().cloned() {
        match token {
            Token::Dimension {
                value, ref unit, ..
            } => {
                let unit_lower = ascii_lower(unit);
                let unit = match unit_lower.as_str() {
                    "px" => LengthUnit::Px,
                    "pt" => LengthUnit::Pt,
                    "mm" => LengthUnit::Mm,
                    "cm" => LengthUnit::Cm,
                    "in" => LengthUnit::In,
                    "pc" => LengthUnit::Pc,
                    "em" => LengthUnit::Em,
                    "rem" => LengthUnit::Rem,
                    _ => {
                        return Err(input.current_source_location().new_unexpected_token_error(
                            Token::Dimension {
                                has_sign: false,
                                value,
                                int_value: None,
                                unit: unit.clone(),
                            },
                        ))
                    }
                };
                return Ok(BorderImageEdgeOutset::Length(LengthValue::new(
                    value.max(0.0),
                    unit,
                )));
            }
            Token::Number { value, .. } => {
                return Ok(BorderImageEdgeOutset::Number(value.max(0.0)));
            }
            other => {
                input.reset(&start);
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(other));
            }
        }
    }
    Err(input.new_custom_error(()))
}

/// Issue 228 — parse `border-image-outset` (CSS Backgrounds 4 §6.4).
/// Grammar: `[<length> | <number>]{1,4}`. Same 1-/2-/3-/4-value
/// expansion as `margin` / `padding`.
fn parse_border_image_outset_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageOutsetValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageOutsetValue::default());
    }
    let first = parse_border_image_outset_component(input)?;
    let mut edges = vec![first];
    while edges.len() < 4 {
        match input.try_parse(parse_border_image_outset_component) {
            Ok(e) => edges.push(e),
            Err(_) => break,
        }
    }
    let (top, right, bottom, left) = expand_four_sides(&edges);
    Ok(BorderImageOutsetValue {
        top,
        right,
        bottom,
        left,
    })
}

/// Issue 228 — try-parse one `border-image-repeat` keyword
/// (CSS Backgrounds 4 §6.5). Returns `Err` on a non-repeat ident so
/// the caller can re-classify the token under another shorthand
/// component.
fn try_parse_border_image_repeat_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageRepeatMode, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    match lower.as_str() {
        "stretch" => Ok(BorderImageRepeatMode::Stretch),
        "repeat" => Ok(BorderImageRepeatMode::Repeat),
        "round" => Ok(BorderImageRepeatMode::Round),
        "space" => Ok(BorderImageRepeatMode::Space),
        _ => Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))),
    }
}

/// Issue 228 — parse `border-image-repeat` (CSS Backgrounds 4 §6.5).
/// Grammar: `[stretch | repeat | round | space]{1,2}`. One value
/// applies to both axes; two values are `<horizontal> <vertical>`.
fn parse_border_image_repeat_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageRepeatValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageRepeatValue::default());
    }
    let h = try_parse_border_image_repeat_keyword(input)?;
    let v = input
        .try_parse(try_parse_border_image_repeat_keyword)
        .unwrap_or(h);
    Ok(BorderImageRepeatValue {
        horizontal: h,
        vertical: v,
    })
}

/// Issue 228 — parse the `border-image` shorthand
/// (CSS Backgrounds 4 §6). Grammar:
///
/// ```text
/// <'border-image-source'> || <'border-image-slice'>
///   [ / <'border-image-width'> | / <'border-image-width'>? / <'border-image-outset'> ]?
///   || <'border-image-repeat'>
/// ```
///
/// The most complex shorthand in CSS — three slash-separated groups
/// (`slice [/ width [/ outset]]`) interleaved with the optional
/// `source` and `repeat` components which may appear in any order
/// outside the slash chain.
///
/// Strategy: walk the token stream classifying each token. `source` /
/// `repeat` slot independently. The slash chain triggers when a `/`
/// is seen: the next component is `width`, and a second `/` opens the
/// `outset` slot. Any token that doesn't classify as one of the four
/// triggers the slice parser (which absorbs up to four offset
/// components + an optional `fill`). CSS-wide keywords collapse to a
/// default-init shorthand (the apply pass resets each longhand to its
/// initial value).
fn parse_border_image_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderImageShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderImageShorthand::default());
    }
    let mut out = BorderImageShorthand::default();
    // Phase tracker for the slash chain: 0 = pre-slash (slice may
    // still be assigned), 1 = post-first-slash (width), 2 =
    // post-second-slash (outset). The phase advances strictly forward
    // and resets none — a token misplaced relative to its phase is a
    // parse error.
    let mut phase: u8 = 0;
    let mut parsed_any = false;
    loop {
        if input.is_exhausted() {
            break;
        }
        // Optional `/` separator — only valid between slice and
        // width, and between width and outset.
        if input.try_parse(|p| p.expect_delim('/')).is_ok() {
            if phase >= 2 {
                // Third `/` is an error per the grammar.
                return Err(input.new_custom_error(()));
            }
            phase += 1;
            continue;
        }
        // `source` keyword / url(...). The grammar admits source
        // outside the slash chain (`||` not `&&`) — accept it at any
        // phase so an author who writes `1 / 0 url(b.png)` still
        // works (CSS Backgrounds 4 §6).
        if out.source.is_none() {
            if let Ok(s) = input.try_parse(parse_border_image_source_value) {
                out.source = Some(s);
                parsed_any = true;
                continue;
            }
        }
        // `repeat` keyword (one or two). Same `||` rule as source:
        // accept at any phase. Try before slice so a trailing
        // `round` doesn't get misclassified as a slice ident.
        if out.repeat.is_none() {
            if let Ok(rep) = input.try_parse(parse_border_image_repeat_value) {
                out.repeat = Some(rep);
                parsed_any = true;
                continue;
            }
        }
        // Phase 0 — `slice`. `<number-percentage>` or `fill` keyword.
        // Only valid in the pre-slash group per the slash-chain
        // grammar `slice [/ width [/ outset]]`.
        if phase == 0 && out.slice.is_none() {
            if let Ok(slice) = input.try_parse(parse_border_image_slice_value) {
                out.slice = Some(slice);
                parsed_any = true;
                continue;
            }
        }
        // Phase 1 — `width`. `<length-percentage>` | `<number>` | `auto`.
        if phase == 1 && out.width.is_none() {
            if let Ok(w) = input.try_parse(parse_border_image_width_value) {
                out.width = Some(w);
                parsed_any = true;
                continue;
            }
        }
        // Phase 2 — `outset`. `<length>` | `<number>`.
        if phase == 2 && out.outset.is_none() {
            if let Ok(o) = input.try_parse(parse_border_image_outset_value) {
                out.outset = Some(o);
                parsed_any = true;
                continue;
            }
        }
        // Nothing matched at the current phase — bail. The next-token
        // recovery is the caller's problem (the declaration parser
        // already records the failure).
        break;
    }
    if !parsed_any {
        return Err(input.new_custom_error(()));
    }
    Ok(out)
}

/// Issue 218 — try-parse one `<list-style-type>` keyword (CSS Lists 3
/// §3.3). On a non-list-style ident this returns `Err` so the caller
/// can re-classify the token under another shorthand component.
fn try_parse_list_style_type_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStyleTypeValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    match lower.as_str() {
        "none" => Ok(ListStyleTypeValue::None_),
        "disc" => Ok(ListStyleTypeValue::Disc),
        "circle" => Ok(ListStyleTypeValue::Circle),
        "square" => Ok(ListStyleTypeValue::Square),
        "decimal" => Ok(ListStyleTypeValue::Decimal),
        "decimal-leading-zero" => Ok(ListStyleTypeValue::DecimalLeadingZero),
        "lower-roman" => Ok(ListStyleTypeValue::LowerRoman),
        "upper-roman" => Ok(ListStyleTypeValue::UpperRoman),
        "lower-greek" => Ok(ListStyleTypeValue::LowerGreek),
        "lower-alpha" | "lower-latin" => Ok(ListStyleTypeValue::LowerAlpha),
        "upper-alpha" | "upper-latin" => Ok(ListStyleTypeValue::UpperAlpha),
        _ => Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))),
    }
}

/// Issue 218 — parse `list-style-type` (CSS Lists 3 §3.3). Grammar:
/// `<counter-style> | <string> | none`. CSS-wide keywords collapse to
/// the initial value (`Disc`) at parse time, matching the parser shape
/// of the other list-style longhands.
fn parse_list_style_type_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStyleTypeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ListStyleTypeValue::default());
    }
    // `<string>` form per CSS Lists 3 §3.3 — literal marker text.
    if let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
        return Ok(ListStyleTypeValue::String(s));
    }
    // Enumerated keyword set.
    if let Ok(v) = input.try_parse(try_parse_list_style_type_keyword) {
        return Ok(v);
    }
    // Unrecognised `<custom-ident>` — preserve the lower-cased identifier
    // so a future `@counter-style` registry can resolve it. CSS Counter
    // Styles 3 — author may name any `@counter-style` here.
    let ident = input.expect_ident()?.clone();
    Ok(ListStyleTypeValue::Custom(ascii_lower(&ident)))
}

/// Issue 218 — parse `list-style-position` (CSS Lists 3 §3.2). Grammar:
/// `outside | inside`. CSS-wide keywords collapse to the initial value
/// (`Outside`).
fn parse_list_style_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStylePositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ListStylePositionValue::default());
    }
    try_parse_list_style_position_keyword(input)
}

/// Try-parse one `<list-style-position>` keyword (CSS Lists 3 §3.2).
/// On a non-position ident this returns `Err` so the shorthand caller
/// can re-classify the token under another component.
fn try_parse_list_style_position_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStylePositionValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    match lower.as_str() {
        "outside" => Ok(ListStylePositionValue::Outside),
        "inside" => Ok(ListStylePositionValue::Inside),
        _ => Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))),
    }
}

/// Issue 218 — parse `list-style-image` (CSS Lists 3 §3.1). Grammar:
/// `<image> | none`. v1 accepts the `url(...)` and `none` forms;
/// gradient / `image()` references are deferred (the marker-paint
/// surface that consumes them is itself deferred — see the issue
/// commit body). CSS-wide keywords collapse to the initial value
/// (`None_`).
fn parse_list_style_image_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStyleImageValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ListStyleImageValue::default());
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ListStyleImageValue::None_);
    }
    let url = parse_url_token(input)?;
    Ok(ListStyleImageValue::Url(url))
}

/// Issue 218 — parse the `list-style` shorthand (CSS Lists 3 §3.4).
/// Grammar: `<list-style-type> || <list-style-position> ||
/// <list-style-image>` — three optional components in any order. The
/// `none` keyword resolves the §3.4 "type and image both none" rule
/// by setting BOTH sub-fields to `Some(None_)`. CSS-wide keywords
/// collapse to the default-init shorthand (the apply pass then resets
/// each longhand to its initial value).
///
/// Mirrors [`parse_outline_shorthand`] structurally — walk the token
/// stream up to three times, classifying each token under the next
/// unassigned component.
fn parse_list_style_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ListStyleShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ListStyleShorthand::default());
    }
    let mut out = ListStyleShorthand::default();
    let mut none_count: u8 = 0;
    for _ in 0..3 {
        if input.is_exhausted() {
            break;
        }
        // CSS Lists 3 §3.4 — the `none` keyword applies to both
        // `list-style-type` and `list-style-image` (the shorthand
        // form `none` collapses to "type: none; image: none"). The
        // first `none` token sets the type to `None_` and the image
        // to `None_`; a second `none` is a no-op (both already set).
        if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
            none_count = none_count.saturating_add(1);
            if out.list_type.is_none() {
                out.list_type = Some(ListStyleTypeValue::None_);
            }
            if out.image.is_none() {
                out.image = Some(ListStyleImageValue::None_);
            }
            continue;
        }
        // Position keyword first — small enumerated set so the
        // discriminator is cheap.
        if out.position.is_none() {
            if let Ok(pos) = input.try_parse(try_parse_list_style_position_keyword) {
                out.position = Some(pos);
                continue;
            }
        }
        // Image: `url(...)`.
        if out.image.is_none() {
            if let Ok(url) = input.try_parse(parse_url_token) {
                out.image = Some(ListStyleImageValue::Url(url));
                continue;
            }
        }
        // Type: `<string>` form per §3.3.
        if out.list_type.is_none() {
            if let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
                out.list_type = Some(ListStyleTypeValue::String(s));
                continue;
            }
        }
        // Type: enumerated keyword.
        if out.list_type.is_none() {
            if let Ok(v) = input.try_parse(try_parse_list_style_type_keyword) {
                out.list_type = Some(v);
                continue;
            }
        }
        // Type: unrecognised `<custom-ident>` — preserve verbatim per
        // CSS Counter Styles 3 (author-named `@counter-style`).
        if out.list_type.is_none() {
            if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
                out.list_type = Some(ListStyleTypeValue::Custom(ascii_lower(&ident)));
                continue;
            }
        }
        break;
    }
    let _ = none_count; // suppress unused when no further validation is layered on
    Ok(out)
}

/// Issue 204 — parse a single `border-*-width` longhand value as
/// [`CssValue`]. Accepts `<length>` or the named widths `thin` /
/// `medium` / `thick`, plus the CSS-wide keywords. Delegates the
/// length / keyword arm to [`parse_border_width_component`] so the
/// per-edge longhands and the four-sided `border-width` shorthand
/// share one source of truth for the `thin`/`medium`/`thick` table.
fn parse_border_width_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CssValue, ParseError<'i, ()>> {
    if let Ok(kw) = input.try_parse(parse_css_wide_keyword) {
        return Ok(CssValue::Keyword(kw));
    }
    let length = parse_border_width_component(input)?;
    Ok(CssValue::Length(length))
}

/// Parse one `border-width` component — `<length>` or named width
/// (`thin = 1pt`, `medium = 3pt`, `thick = 5pt` per CSS 2.1 §8.5.1).
///
/// Returns a [`LengthValue`] — the compute pass resolves it to
/// points alongside every other length on the cascade (so `em`-based
/// border widths inherit the cascaded font-size correctly).
fn parse_border_width_component<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    // Named width keyword.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "thin" => return Ok(LengthValue::new(1.0, LengthUnit::Pt)),
            "medium" => return Ok(LengthValue::new(3.0, LengthUnit::Pt)),
            "thick" => return Ok(LengthValue::new(5.0, LengthUnit::Pt)),
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        }
    }
    // Issue 368 — accept a percent-free `calc()` on border / outline
    // width (border widths take no percentage, so a valid calc always
    // folds to a single absolute length). `parse_length_value(false)`
    // returns a folded `CssValue::Length` for absolute / em / rem calc
    // and a `CssValue::Calc` only when a percent slipped in — which is a
    // type error here, so reject it.
    if let Ok(v) = input.try_parse(|p| parse_calc_function(p, /* allow_percent = */ false)) {
        if v.is_absolute() {
            return Ok(LengthValue::new(v.pt, LengthUnit::Pt));
        }
        // em / rem fold at compute, so carry the dominant term as a
        // length the compute pass resolves; but border-width has no
        // percent path, so a calc with em/rem is uncommon — reject to
        // keep the LengthValue carrier honest (single unit). The W0027
        // surface does not apply (border-*-width IS in scope and a plain
        // length / absolute calc works).
        return Err(input.new_custom_error(()));
    }
    expect_length(input)
}

/// Parse a `border-spacing` value (CSS 2.1 §17.6.1). One length means
/// both axes; two lengths are `<horizontal> <vertical>`.
fn parse_border_spacing_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderSpacingValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderSpacingValue::default());
    }
    let h = expect_length(input)?;
    // Optional second length.
    let v = input.try_parse(expect_length).unwrap_or(h);
    Ok(BorderSpacingValue {
        horizontal: h,
        vertical: v,
    })
}

/// Parse a bare `<length>` token, returning the typed [`LengthValue`].
///
/// Reused by `border-spacing`'s two-value form where the surrounding
/// grammar already rejected CSS-wide keywords and percentages aren't
/// legal (CSS 2.1 §17.6.1 — `border-spacing` takes non-negative lengths
/// only, no percentages).
fn expect_length<'i, 't>(input: &mut Parser<'i, 't>) -> Result<LengthValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            let unit = match unit_lower.as_str() {
                "px" => LengthUnit::Px,
                "pt" => LengthUnit::Pt,
                "mm" => LengthUnit::Mm,
                "cm" => LengthUnit::Cm,
                "in" => LengthUnit::In,
                "pc" => LengthUnit::Pc,
                "em" => LengthUnit::Em,
                "rem" => LengthUnit::Rem,
                _ => {
                    return Err(location.new_unexpected_token_error(Token::Dimension {
                        has_sign: false,
                        value,
                        int_value: None,
                        unit: unit.clone(),
                    }))
                }
            };
            // CSS 2.1 §17.6.1 — `border-spacing` is non-negative; clamp.
            Ok(LengthValue::new(value.max(0.0), unit))
        }
        Token::Number { value: 0.0, .. } => Ok(LengthValue::new(0.0, LengthUnit::Px)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse a `caption-side` value (CSS 2.1 §17.4.1). Accepts `top` /
/// `bottom`; CSS-wide keywords collapse to the initial value.
fn parse_caption_side_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<CaptionSideValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(CaptionSideValue::Top);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "top" => CaptionSideValue::Top,
        "bottom" => CaptionSideValue::Bottom,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse an `empty-cells` value (CSS 2.1 §17.6.1.1). Accepts `show` /
/// `hide`; CSS-wide keywords collapse to the initial value.
fn parse_empty_cells_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<EmptyCellsValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(EmptyCellsValue::Show);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "show" => EmptyCellsValue::Show,
        "hide" => EmptyCellsValue::Hide,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `hyphens` keyword (CSS Text 3 §6.4, Issue 44). Accepts
/// `none` / `manual` / `auto`; CSS-wide keywords collapse to the
/// initial value (`manual`). Anything else fails at parse time so the
/// declaration is dropped rather than silently collapsed to `manual`.
fn parse_hyphens_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<HyphensValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(HyphensValue::Manual);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "none" => HyphensValue::None,
        "manual" => HyphensValue::Manual,
        "auto" => HyphensValue::Auto,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `text-justify` keyword (CSS Text 3 §7.3, Issue 45). Accepts
/// `auto` / `none` / `inter-word`; CSS-wide keywords collapse to the
/// initial value (`auto`). Anything else fails at parse time so the
/// declaration is dropped rather than silently collapsed.
fn parse_text_justify_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextJustifyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextJustifyValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => TextJustifyValue::Auto,
        "none" => TextJustifyValue::None,
        "inter-word" => TextJustifyValue::InterWord,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `word-break` keyword (CSS Text 4 §5.1, Issue 210). Accepts
/// `normal` / `break-all` / `keep-all` / `break-word`; CSS-wide
/// keywords collapse to the initial value (`normal`). Anything else
/// fails at parse time so the declaration is dropped rather than
/// silently collapsed.
fn parse_word_break_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<WordBreakValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(WordBreakValue::Normal);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "normal" => WordBreakValue::Normal,
        "break-all" => WordBreakValue::BreakAll,
        "keep-all" => WordBreakValue::KeepAll,
        "break-word" => WordBreakValue::BreakWord,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse an `overflow-wrap` / `word-wrap` keyword (CSS Text 4 §5.2,
/// Issue 210). Accepts `normal` / `break-word` / `anywhere`; CSS-wide
/// keywords collapse to the initial value (`normal`). Per CSS Text 4
/// §5.2 the legacy `word-wrap` property is a literal synonym — the
/// caller dispatches both spellings through this same parser.
fn parse_overflow_wrap_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OverflowWrapValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OverflowWrapValue::Normal);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "normal" => OverflowWrapValue::Normal,
        "break-word" => OverflowWrapValue::BreakWord,
        "anywhere" => OverflowWrapValue::Anywhere,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse one side of `text-overflow` (CSS Overflow 3 §3.2, Issue 223).
/// One of `clip | ellipsis | <string>`. Used twice by the property
/// parser to support the `[..]{1,2}` grammar.
fn parse_text_overflow_side<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextOverflowSide, ParseError<'i, ()>> {
    // A string literal binds before the ident branch — the grammar
    // alternates a value-type, not a keyword set, so quoted strings
    // are first-class and must not be matched against `clip`/`ellipsis`.
    if let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
        return Ok(TextOverflowSide::String(s));
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "clip" => TextOverflowSide::Clip,
        "ellipsis" => TextOverflowSide::Ellipsis,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `text-align` keyword (CSS Text 3 §7.1, Issue 165). Accepts
/// `start` / `end` / `left` / `right` / `center` / `justify`;
/// CSS-wide keywords collapse to the initial value (`start`). Anything
/// else fails at parse time so the declaration is dropped rather than
/// silently collapsed.
fn parse_text_align_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextAlignValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextAlignValue::Start);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "start" => TextAlignValue::Start,
        "end" => TextAlignValue::End,
        "left" => TextAlignValue::Left,
        "right" => TextAlignValue::Right,
        "center" => TextAlignValue::Center,
        "justify" => TextAlignValue::Justify,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `text-align-last` keyword (CSS Text 4 §7.2, Issue 215).
/// Accepts the eight keywords `auto | start | end | left | right |
/// center | justify | match-parent`; CSS-wide keywords collapse to
/// the initial value (`auto`).
fn parse_text_align_last_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextAlignLastValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextAlignLastValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => TextAlignLastValue::Auto,
        "start" => TextAlignLastValue::Start,
        "end" => TextAlignLastValue::End,
        "left" => TextAlignLastValue::Left,
        "right" => TextAlignLastValue::Right,
        "center" => TextAlignLastValue::Center,
        "justify" => TextAlignLastValue::Justify,
        "match-parent" => TextAlignLastValue::MatchParent,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `hanging-punctuation` value (CSS Text 4 §9.2, Issue 308).
///
/// Grammar: `none | [ first || [ force-end | allow-end ] || last ]`.
/// The three groups (`first`, the `force-end | allow-end` pair, and
/// `last`) may appear in any order; each at most once. CSS-wide
/// keywords collapse to `none`.
fn parse_hanging_punctuation_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<HangingPunctuationValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(HangingPunctuationValue::default());
    }
    // `none` is a standalone keyword, not combinable.
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(HangingPunctuationValue::default());
    }
    let mut value = HangingPunctuationValue::default();
    let mut saw_any = false;
    loop {
        let start = input.state();
        let ident = match input.next() {
            Ok(token) => {
                if let Token::Ident(name) = token {
                    ascii_lower(name)
                } else {
                    input.reset(&start);
                    break;
                }
            }
            Err(_) => break,
        };
        match ident.as_str() {
            "first" if !value.first => value.first = true,
            "last" if !value.last => value.last = true,
            "force-end" if matches!(value.end, HangingPunctuationEnd::None) => {
                value.end = HangingPunctuationEnd::Force;
            }
            "allow-end" if matches!(value.end, HangingPunctuationEnd::None) => {
                value.end = HangingPunctuationEnd::Allow;
            }
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident.into())))
            }
        }
        saw_any = true;
    }
    if !saw_any {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(value)
}

/// Parse a `line-height` value (CSS 2.1 §10.8, Issue 167). Accepts:
/// * `normal` (initial value) → [`LineHeightValue::Normal`].
/// * `<number>` (bare unitless multiplier, e.g. `1.4`) →
///   [`LineHeightValue::Number`].
/// * `<length>` (e.g. `24pt`, `1.5em`, `12px`) →
///   [`LineHeightValue::Length`].
/// * `<percentage>` (e.g. `150%`) → [`LineHeightValue::Percent`].
/// * `calc(...)` (Issue 403) — an absolute expression folds to
///   [`LineHeightValue::Length`] at parse; one with a relative term
///   (`em`/`rem`/`%`) is carried as [`LineHeightValue::Calc`] for the
///   compute pass to fold against the element's own font-size.
///
/// CSS-wide keywords (`inherit | initial | unset`) collapse to the
/// initial value (`Normal`). Anything else fails at parse time so the
/// declaration is dropped rather than silently collapsed.
fn parse_line_height_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LineHeightValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(LineHeightValue::Normal);
    }
    // 1. `normal` keyword.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return Ok(match lower.as_str() {
            "normal" => LineHeightValue::Normal,
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        });
    }
    // 2. Bare number — must come **before** the length branch so a
    //    `1.4` token is consumed as a unitless multiplier rather than
    //    misparsed as a dimension. The length parser only accepts a
    //    bare `0`, so non-zero unitless values would fail there.
    if let Ok(n) = input.try_parse(|p| p.expect_number()) {
        return Ok(LineHeightValue::Number(n));
    }
    // 3. Length / percentage / calc branch — share the existing length
    //    parser. `parse_length_value(.., allow_percent = true)` accepts
    //    a dimension (`24pt`, `1.5em`, …), a percentage (`150%`), a
    //    `calc()` (Issue 368), or a bare zero. Anything else fails out
    //    and the declaration drops.
    let length = parse_length_value(input, /* allow_percent = */ true)?;
    match length {
        CssValue::Length(l) => {
            if matches!(l.unit, LengthUnit::Percent) {
                Ok(LineHeightValue::Percent(l.value))
            } else {
                Ok(LineHeightValue::Length(l))
            }
        }
        // Issue 403 — a calc() with a still-relative term (`em` /
        // `rem` / `%`) that could not be folded at parse time (an
        // absolute calc like `calc(12pt + 3pt)` already arrived as
        // `CssValue::Length` above). Carry the linear form through to
        // the compute pass, which folds it against the element's own
        // font-size — pre-403 this fell into the defensive `Normal`
        // arm and the declaration silently became `normal`.
        CssValue::Calc(c) => Ok(LineHeightValue::Calc(c)),
        // CSS-wide keywords are already short-circuited above, but
        // `parse_length_value` returns them too — collapse to
        // `Normal` defensively (unreachable in practice; Issue 403
        // narrowed this arm to keywords only by routing calc above).
        _ => Ok(LineHeightValue::Normal),
    }
}

/// Parse a `vertical-align` value (CSS 2.1 §10.8.1 — Issue 92).
///
/// Recognised forms:
/// * `baseline` / `sub` / `super` — typed shift keywords.
/// * `middle` / `text-top` / `text-bottom` — typed alignment keywords
///   (Issue 338; CSS 2.1 §10.8.1 — resolved against the parent's font
///   metrics by the inline layout pass).
/// * `<length>` — explicit point offset (`-0.5em`, `4pt`, …). Positive
///   raises the run above the baseline.
/// * `<percentage>` — fraction of the run's line-height. Positive
///   raises.
/// * `top` / `bottom` — line-box-relative keywords. They parse so a
///   designer writing `<td style="vertical-align: top">` doesn't trip
///   `Property::Unknown`, but they collapse to `Baseline`: the inline
///   semantics need a two-pass line layout (deferred — Issue 338
///   DEVIATIONS entry) and the table-cell semantics land with
///   Issue 370.
///
/// CSS-wide keywords (`inherit` / `initial` / `unset`) collapse to
/// `Baseline` at parse time (the initial value); anything else fails
/// so the declaration is dropped rather than silently collapsed.
fn parse_vertical_align_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<VerticalAlignValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(VerticalAlignValue::Baseline);
    }
    // Try the identifier branch first; if it doesn't match, fall back
    // to the length / percentage parser. We use `try_parse` so the
    // length branch sees a fresh cursor when the identifier path
    // declines.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return Ok(match lower.as_str() {
            "baseline" => VerticalAlignValue::Baseline,
            "sub" => VerticalAlignValue::Sub,
            "super" => VerticalAlignValue::Super,
            // Issue 338 — typed parent-relative alignment keywords.
            "middle" => VerticalAlignValue::Middle,
            "text-top" => VerticalAlignValue::TextTop,
            "text-bottom" => VerticalAlignValue::TextBottom,
            // Issue 370 — `top` / `bottom` are preserved as typed
            // variants for the CSS 2.1 §17.5.3 table-cell path. For
            // inline content they are line-box-relative (CSS 2.1
            // §10.8.1) and need a two-pass line layout (deferred —
            // Issue 338 DEVIATIONS entry); the inline pass treats
            // them as `baseline` (no shift). The table-cell consumer
            // reads them with the §17.5.3 cell semantics.
            "top" => VerticalAlignValue::Top,
            "bottom" => VerticalAlignValue::Bottom,
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        });
    }
    // Length / percentage branch — share the existing length parser.
    // `parse_length_value(.., allow_percent = true)` accepts a
    // dimension (`4pt`, `0.5em`, …), a percentage (`50%`), or a bare
    // zero. Anything else fails out and the declaration drops.
    let length = parse_length_value(input, /* allow_percent = */ true)?;
    match length {
        CssValue::Length(l) => {
            if matches!(l.unit, LengthUnit::Percent) {
                Ok(VerticalAlignValue::Percent(l.value))
            } else {
                Ok(VerticalAlignValue::Length(l))
            }
        }
        // CSS-wide keywords are already short-circuited above, but
        // `parse_length_value` returns them too — collapse to
        // `Baseline` defensively.
        _ => Ok(VerticalAlignValue::Baseline),
    }
}

/// Parse a `writing-mode` keyword (CSS Writing Modes 3 §3.1 — Issue 111
/// + Issue 130).
///
/// Phase 5 accepted three values: `horizontal-tb` (initial),
/// `vertical-rl`, `vertical-lr`. Issue 130 widens the surface with
/// `sideways-rl` and `sideways-lr` — see the
/// [`WritingModeValue`](crate::css::property::WritingModeValue)
/// type-level docstring for the page-CTM equivalence note (the per-
/// glyph orientation distinction is deferred to a Phase 7 follow-up
/// once `text-orientation` ships). CSS-wide keywords collapse to the
/// initial value (`horizontal-tb`) per the parser-wide pattern.
/// Unrecognised values fail at parse time so the declaration drops
/// and Issue 26's `E0003 UnknownPropertyValue` diagnostic surface
/// fires instead of silently collapsing back to `horizontal-tb`.
fn parse_writing_mode_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<WritingModeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(WritingModeValue::HorizontalTb);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "horizontal-tb" => WritingModeValue::HorizontalTb,
        "vertical-rl" => WritingModeValue::VerticalRl,
        "vertical-lr" => WritingModeValue::VerticalLr,
        "sideways-rl" => WritingModeValue::SidewaysRl,
        "sideways-lr" => WritingModeValue::SidewaysLr,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `direction` keyword (CSS Writing Modes 3 §2.1 — Issue 112).
///
/// Accepts the two CSS-spec values: `ltr` (initial) and `rtl`. CSS-wide
/// keywords collapse to the initial value (`ltr`) per the parser-wide
/// pattern. Unrecognised values fail at parse time so the declaration
/// drops to `Property::Unknown` and Issue 26's `E0003 UnknownPropertyValue`
/// diagnostic surface fires.
fn parse_direction_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<DirectionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(DirectionValue::Ltr);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "ltr" => DirectionValue::Ltr,
        "rtl" => DirectionValue::Rtl,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `-gs-print-color-black-policy` keyword (otisk namespaced
/// extension, Issue 75). Accepts `true` / `rich`; CSS-wide keywords
/// collapse to the initial value (`true`). Anything else fails at parse
/// time so the declaration is dropped rather than silently collapsed.
///
/// `true` enables the pure-black-bypass behaviour in the CMYK output
/// intent path: `color: black` / `rgb(0, 0, 0)` / `cmyk(0, 0, 0, 1)`
/// emit `0 0 0 1 k` directly without consulting the ICC profile.
/// `rich` keeps the ICC transform on non-text fragments (text always
/// uses the bypass). See [`BlackPolicyValue`] for the per-value
/// semantics.
fn parse_print_color_black_policy_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BlackPolicyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BlackPolicyValue::True);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "true" => BlackPolicyValue::True,
        "rich" => BlackPolicyValue::Rich,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `-gs-overprint-fill` / `-gs-overprint-stroke` keyword (Issue 77;
/// otisk namespaced extension, not in any CSS standard). Accepts
/// `auto` / `overprint` / `knockout`; CSS-wide keywords collapse to the
/// initial value (`auto`). Anything else fails at parse time so the
/// declaration is dropped rather than silently collapsed.
fn parse_overprint_policy_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OverprintPolicyValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OverprintPolicyValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => OverprintPolicyValue::Auto,
        "overprint" => OverprintPolicyValue::Overprint,
        "knockout" => OverprintPolicyValue::Knockout,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// One `text-box-trim` keyword, or `None` for any other token.
fn text_box_trim_keyword(ident: &str) -> Option<TextBoxTrimValue> {
    Some(match ident {
        "none" => TextBoxTrimValue::None,
        "trim-start" => TextBoxTrimValue::TrimStart,
        "trim-end" => TextBoxTrimValue::TrimEnd,
        "trim-both" => TextBoxTrimValue::TrimBoth,
        _ => return None,
    })
}

/// Parse `text-box-trim: none | trim-start | trim-end | trim-both`.
/// CSS-wide keywords collapse to the initial value (`none`).
fn parse_text_box_trim_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextBoxTrimValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextBoxTrimValue::None);
    }
    let ident = input.expect_ident()?.clone();
    text_box_trim_keyword(&ascii_lower(&ident)).ok_or_else(|| {
        input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))
    })
}

/// Parse `<text-edge>` (CSS Inline 3 §5.2) or `auto`, without CSS-wide
/// keywords: `text | ideographic | ideographic-ink` alone, or an over
/// edge (`text | ideographic | ideographic-ink | cap | ex`) followed by an
/// under edge (`text | ideographic | ideographic-ink | alphabetic`). The
/// ideographic edges map to `text` (no ideographic em-box metric yet).
fn parse_text_edge<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextBoxEdgeValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let first = ascii_lower(&ident);
    let over = match first.as_str() {
        "auto" => return Ok(TextBoxEdgeValue::default()),
        "text" | "ideographic" | "ideographic-ink" => TextBoxOverEdge::Text,
        "cap" => TextBoxOverEdge::Cap,
        "ex" => TextBoxOverEdge::Ex,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    };
    let under = input
        .try_parse(|i| {
            let ident = i.expect_ident()?.clone();
            match ascii_lower(&ident).as_str() {
                "text" | "ideographic" | "ideographic-ink" => Ok(TextBoxUnderEdge::Text),
                "alphabetic" => Ok(TextBoxUnderEdge::Alphabetic),
                _ => Err(i
                    .current_source_location()
                    .new_unexpected_token_error::<()>(Token::Ident(ident))),
            }
        })
        .ok();
    // One keyword sets both edges where it can; `cap` and `ex` are
    // over-only, so their under edge is `text`.
    Ok(TextBoxEdgeValue {
        over,
        under: under.unwrap_or(TextBoxUnderEdge::Text),
    })
}

/// Parse `text-box-edge: auto | <text-edge>`. CSS-wide keywords collapse
/// to the initial value (`auto`).
fn parse_text_box_edge_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextBoxEdgeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TextBoxEdgeValue::default());
    }
    parse_text_edge(input)
}

/// Parse the `text-box` shorthand: `normal | <'text-box-trim'> ||
/// <'text-box-edge'>`. An omitted trim is `trim-both`, an omitted edge
/// `auto` (CSS Inline 3 §5.3).
fn parse_text_box_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(TextBoxTrimValue, TextBoxEdgeValue), ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok((TextBoxTrimValue::None, TextBoxEdgeValue::default()));
    }
    if input
        .try_parse(|i| i.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok((TextBoxTrimValue::None, TextBoxEdgeValue::default()));
    }
    let trim_kw = |i: &mut Parser<'i, 't>| -> Result<TextBoxTrimValue, ParseError<'i, ()>> {
        let ident = i.expect_ident()?.clone();
        text_box_trim_keyword(&ascii_lower(&ident)).ok_or_else(|| {
            i.current_source_location()
                .new_unexpected_token_error(Token::Ident(ident))
        })
    };
    let mut trim = input.try_parse(trim_kw).ok();
    let edge = input.try_parse(parse_text_edge).ok();
    if trim.is_none() {
        trim = input.try_parse(trim_kw).ok();
    }
    if trim.is_none() && edge.is_none() {
        let ident = input.expect_ident()?.clone();
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident)));
    }
    Ok((
        trim.unwrap_or(TextBoxTrimValue::TrimBoth),
        edge.unwrap_or_default(),
    ))
}

/// Parse `-gs-inline-decoration-layer: line | block`. CSS-wide keywords
/// collapse to the initial value (`line`); an unknown keyword drops the
/// declaration.
fn parse_inline_decoration_layer_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<InlineDecorationLayerValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(InlineDecorationLayerValue::Line);
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "line" => InlineDecorationLayerValue::Line,
        "block" => InlineDecorationLayerValue::Block,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `-gs-overprint-mode` integer (Issue 77). Accepts `0` / `1`;
/// CSS-wide keywords collapse to the initial value (`0`). Any other
/// integer (and non-integer tokens) fail at parse time.
fn parse_overprint_mode_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<OverprintModeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(OverprintModeValue::Zero);
    }
    let location = input.current_source_location();
    let n = input.expect_integer()?;
    Ok(match n {
        0 => OverprintModeValue::Zero,
        1 => OverprintModeValue::One,
        _ => {
            return Err(location.new_unexpected_token_error(Token::Number {
                value: n as f32,
                int_value: Some(n),
                has_sign: false,
            }))
        }
    })
}

/// Parse a `mix-blend-mode` keyword (CSS Compositing & Blending Level 1
/// §2.1 — Issue 80). Accepts the 16 standard keywords; CSS-wide keywords
/// collapse to the initial value (`normal`); anything else fails at
/// parse time so the declaration is dropped (not silently collapsed to
/// `normal`, which would mask author errors).
fn parse_mix_blend_mode_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BlendMode, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BlendMode::Normal);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "normal" => BlendMode::Normal,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "color-dodge" => BlendMode::ColorDodge,
        "color-burn" => BlendMode::ColorBurn,
        "hard-light" => BlendMode::HardLight,
        "soft-light" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse a `content` declared value (CSS Generated Content 3 §2,
/// Issue 47).
///
/// Grammar (Phase 3 subset):
///
/// * `normal` → [`ContentValue::Normal`].
/// * `none` → [`ContentValue::None_`].
/// * `<content-list>` → [`ContentValue::Items`] where each item is
///   either a string literal ([`ContentItem::String`]) or any other
///   functional token ([`ContentItem::Other`]). Issue 47 emits only
///   the string arm; the `Other` variant is the parser's promise to
///   Issue 48 that `counter(name)` survives the cascade as a single
///   recognisable token.
///
/// CSS-wide keywords (`inherit`, `initial`, `unset`) collapse to
/// [`ContentValue::Normal`] (the initial value) — the property is
/// non-inherited per CSS Generated Content 3 §2, so `inherit` is a
/// rare-but-legal author override; collapsing to the initial value
/// matches the engine's existing convention for typed-keyword
/// properties (see `parse_text_justify_value` etc.).
///
/// An empty input fails (CSS Syntax §5.4.5 — `content:;` is invalid).
fn parse_content_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ContentValue, ParseError<'i, ()>> {
    // CSS-wide keyword fast path — collapse to the initial value.
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ContentValue::Normal);
    }

    // Try the single-keyword forms (`normal`, `none`) first. Each is a
    // bare ident with nothing else following.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "normal" => return Ok(ContentValue::Normal),
            "none" => return Ok(ContentValue::None_),
            _ => {
                // Roll back; fall through to the content-list arm so an
                // unknown ident can still appear inside the list (e.g.
                // `content: open-quote close-quote` — Phase 4).
                input.reset(&saved);
            }
        }
    }

    // Content list — at least one item required.
    let mut items: Vec<ContentItem> = Vec::new();
    loop {
        if input.is_exhausted() {
            break;
        }
        let location = input.current_source_location();
        let token = input.next()?.clone();
        match token {
            Token::QuotedString(s) => {
                items.push(ContentItem::String(s.as_ref().to_owned()));
            }
            Token::Function(name) => {
                let name_clone = name.clone();
                let fn_lower = ascii_lower(name_clone.as_ref());
                // Issue 48 — `counter(<name>)` / `counter(<name>, <style>)`
                // routes into the typed [`ContentItem::Counter`] variant
                // so the resolver doesn't have to re-parse at evaluate
                // time. Anything else falls into the Issue-47 `Other`
                // forward-compat sink.
                if fn_lower == "counter" {
                    let parsed: Result<(String, CounterStyle), ParseError<'i, ()>> = input
                        .parse_nested_block(|nested| {
                            let n = nested.expect_ident()?.as_ref().to_owned();
                            let style = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                                let s = nested.expect_ident()?.clone();
                                parse_counter_style_ident(&s).ok_or_else(|| {
                                    nested
                                        .current_source_location()
                                        .new_unexpected_token_error(Token::Ident(s))
                                })?
                            } else {
                                CounterStyle::Decimal
                            };
                            nested.expect_exhausted()?;
                            Ok((n, style))
                        });
                    match parsed {
                        Ok((name, style)) => {
                            items.push(ContentItem::Counter { name, style });
                            continue;
                        }
                        Err(_) => {
                            // Malformed `counter(...)` — drop the
                            // declaration so the cascade stays clean
                            // (CSS Syntax §5.4.5).
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 85 — `counters(<name>, <separator>)` /
                // `counters(<name>, <separator>, <style>)` (CSS Lists 3
                // §3.3, the multi-level form). Routes into the typed
                // [`ContentItem::Counters`] variant; evaluation at
                // resolve time walks the active counter stack and
                // joins every level's value with the separator string.
                if fn_lower == "counters" {
                    let parsed: Result<(String, String, CounterStyle), ParseError<'i, ()>> = input
                        .parse_nested_block(|nested| {
                            let n = nested.expect_ident()?.as_ref().to_owned();
                            nested.expect_comma()?;
                            let sep = nested.expect_string()?.as_ref().to_owned();
                            let style = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                                let s = nested.expect_ident()?.clone();
                                parse_counter_style_ident(&s).ok_or_else(|| {
                                    nested
                                        .current_source_location()
                                        .new_unexpected_token_error(Token::Ident(s))
                                })?
                            } else {
                                CounterStyle::Decimal
                            };
                            nested.expect_exhausted()?;
                            Ok((n, sep, style))
                        });
                    match parsed {
                        Ok((name, separator, style)) => {
                            items.push(ContentItem::Counters {
                                name,
                                separator,
                                style,
                            });
                            continue;
                        }
                        Err(_) => {
                            // Malformed `counters(...)` — drop the
                            // declaration so the cascade stays clean
                            // (CSS Syntax §5.4.5).
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 52 — `string(<name>)` (CSS GCPM 3 §6.2) and
                // `element(<name>)` (CSS GCPM 3 §3.2). Both share the
                // same single-ident grammar; the parser routes them
                // into typed `ContentItem` variants so the margin-box
                // resolver doesn't have to re-parse a raw token at
                // emit time.
                if fn_lower == "string" || fn_lower == "element" {
                    let parsed: Result<String, ParseError<'i, ()>> =
                        input.parse_nested_block(|nested| {
                            let n = nested.expect_ident()?.as_ref().to_owned();
                            nested.expect_exhausted()?;
                            Ok(n)
                        });
                    match parsed {
                        Ok(name) => {
                            if fn_lower == "string" {
                                items.push(ContentItem::StringRef { name });
                            } else {
                                items.push(ContentItem::ElementRef { name });
                            }
                            continue;
                        }
                        Err(_) => {
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 108 — `attr(<name>)` (CSS Values 4 §10.7).
                // Routes into the typed [`ContentItem::Attr`] variant
                // so the content resolver can look the attribute up
                // on the originating element at emit time. The full
                // grammar `attr(name, <type>, <fallback>)` is not
                // implemented — only the bare-name form (the typed
                // `attr()` and explicit fallback land in a later
                // issue). Closes Phase 4 deviation 91.A.
                if fn_lower == "attr" {
                    let parsed: Result<String, ParseError<'i, ()>> =
                        input.parse_nested_block(|nested| {
                            let n = nested.expect_ident()?.as_ref().to_owned();
                            // Trailing-args (type / fallback) are
                            // tolerated by skipping the remaining
                            // tokens; we keep the bare-name semantic
                            // and drop the fallback. A spec-precise
                            // implementation can land in a follow-up
                            // without breaking this surface.
                            while nested.next().is_ok() {}
                            Ok(n)
                        });
                    match parsed {
                        Ok(name) => {
                            items.push(ContentItem::Attr { name });
                            continue;
                        }
                        Err(_) => {
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 108 — `url("…")` function-call form inside a
                // `content:` list. Routes into the typed
                // [`ContentItem::Url`] variant. The bare-keyword
                // `url(...)` unquoted token form is handled below in
                // the `UnquotedUrl` token arm (cssparser yields a
                // distinct token type for the two surface syntaxes).
                if fn_lower == "url" {
                    let parsed: Result<String, ParseError<'i, ()>> =
                        input.parse_nested_block(|nested| {
                            let s = nested.expect_string()?.as_ref().to_owned();
                            // Tolerate trailing modifiers (e.g.
                            // `format()`); we only capture the URL.
                            while nested.next().is_ok() {}
                            Ok(s)
                        });
                    match parsed {
                        Ok(url) => {
                            items.push(ContentItem::Url { url });
                            continue;
                        }
                        Err(_) => {
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 329 — `target-counter(<target>, <name> [, <style>])`
                // (CSS GCPM 4 §5). The canonical TOC idiom is
                // `target-counter(attr(href), page)`. Parse it into the
                // typed [`ContentItem::TargetCounter`] variant so the
                // box-tree builder can resolve the target id and emit a
                // post-layout folio placeholder. `target-counters()` /
                // `target-text()` stay in the Issue-240 `Other` sink
                // below (out of scope for Issue 329).
                if fn_lower == "target-counter" {
                    let parsed: Result<TargetCounter, ParseError<'i, ()>> =
                        input.parse_nested_block(parse_target_counter_args);
                    match parsed {
                        Ok(tc) => {
                            items.push(ContentItem::TargetCounter(tc));
                            continue;
                        }
                        Err(_) => {
                            // Malformed `target-counter(...)` — drop the
                            // declaration so the cascade stays clean
                            // (CSS Syntax §5.4.5).
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 377 — `leader(<string> | <keyword> [, <length>])`
                // (CSS GCPM 3 §8 — book TOC dot leaders). The first
                // argument is either a quoted fill string (`leader('.')`)
                // or one of the three keywords mapped to a fixed pattern
                // (`dotted` → `". "`, `solid` → `"_"`, `space` → `" "`).
                // The optional second argument is a minimum width, in
                // the author's unit until the compute pass. Routes
                // into the typed [`ContentItem::Leader`] variant so the
                // inline-layout pass can materialise a stretchable leader
                // glue at line-emit time.
                if fn_lower == "leader" {
                    let parsed: Result<(String, Option<LengthValue>), ParseError<'i, ()>> = input
                        .parse_nested_block(|nested| {
                            // First argument: a quoted string or a keyword.
                            let pattern = if let Ok(s) = nested
                                .try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned()))
                            {
                                s
                            } else {
                                let ident = nested.expect_ident()?.clone();
                                match ascii_lower(ident.as_ref()).as_str() {
                                    "dotted" => ". ".to_owned(),
                                    "solid" => "_".to_owned(),
                                    "space" => " ".to_owned(),
                                    _ => {
                                        return Err(nested
                                            .current_source_location()
                                            .new_unexpected_token_error(Token::Ident(ident)));
                                    }
                                }
                            };
                            // Optional second argument: a minimum width.
                            let min_width = if nested.try_parse(|p| p.expect_comma()).is_ok() {
                                Some(parse_leader_min_width(nested)?)
                            } else {
                                None
                            };
                            nested.expect_exhausted()?;
                            Ok((pattern, min_width))
                        });
                    match parsed {
                        Ok((pattern, min_width)) => {
                            // An empty leader pattern would never fill;
                            // treat it as a no-op (drop the item) so the
                            // line stays well-formed.
                            if !pattern.is_empty() {
                                items.push(ContentItem::Leader { pattern, min_width });
                            }
                            continue;
                        }
                        Err(_) => {
                            // Malformed `leader(...)` — drop the
                            // declaration so the cascade stays clean
                            // (CSS Syntax §5.4.5).
                            return Err(location
                                .new_unexpected_token_error(Token::Function(name_clone.clone())));
                        }
                    }
                }
                // Issue 240 — CSS GCPM 4 §5 cross-reference content
                // functions: `target-counter(url, name [, style])`,
                // `target-counters(url, name, sep [, style])`, and
                // `target-text(url [, content|before|after|first-letter])`.
                // The grammar wires the referenced fragment's counter
                // value (or text content) into the consuming content
                // list at emit time. v1 records the whole call
                // verbatim in [`ContentItem::Other`] via the fall-through
                // below — cross-reference resolution is a post-layout
                // pass that has not landed yet. Listing the names here
                // is purely documentary: any unrecognised function name
                // already routes into `Other` so author CSS using
                // `target-*` survives the cascade without an
                // `E0003 UnknownProperty` flood.
                let _ = matches!(
                    fn_lower.as_str(),
                    "target-counter" | "target-counters" | "target-text",
                );
                // Consume the function body verbatim so future issues
                // can re-parse it without re-running the tokenizer.
                let body = input
                    .parse_nested_block(|nested| -> Result<String, ParseError<'i, ()>> {
                        let mut buf = String::new();
                        while let Ok(t) = nested.next() {
                            // Render the token back to text. We accept
                            // the small loss of round-trip fidelity
                            // (spacing collapses, identifiers are
                            // verbatim) because future issues only
                            // need the function name + comma-separated
                            // idents.
                            render_token(t, &mut buf);
                        }
                        Ok(buf)
                    })
                    .map_err(|_e| {
                        location.new_unexpected_token_error(Token::Function(name_clone.clone()))
                    })?;
                let mut combined = String::with_capacity(name_clone.len() + body.len() + 2);
                combined.push_str(name_clone.as_ref());
                combined.push('(');
                combined.push_str(&body);
                combined.push(')');
                items.push(ContentItem::Other(combined));
            }
            Token::Ident(name) => {
                // Other identifiers in a content-list position (Phase 4
                // surface: `open-quote`, `close-quote`, `no-open-quote`,
                // `no-close-quote`). Record as `Other` for forward
                // compatibility.
                items.push(ContentItem::Other(name.as_ref().to_owned()));
            }
            // Issue 108 — cssparser yields `Token::UnquotedUrl` for
            // the bare-keyword `url(path/to/note-marker.svg)` form
            // (no quotes around the URL). The quoted-string form
            // `url("…")` is a `Token::Function` and is handled in
            // the function-call match arm above. Both surface
            // syntaxes route into the same [`ContentItem::Url`]
            // variant.
            Token::UnquotedUrl(u) => {
                items.push(ContentItem::Url {
                    url: u.as_ref().to_owned(),
                });
            }
            Token::WhiteSpace(_) => {
                // Inter-item whitespace is not significant in the
                // content-list grammar — skip.
            }
            other => {
                return Err(location.new_unexpected_token_error(other));
            }
        }
    }

    if items.is_empty() {
        // CSS Syntax §5.4.5 — an empty value is invalid. The caller
        // drops the declaration.
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(ContentValue::Items(items))
}

/// Parse a `counter-reset` / `counter-increment` declared value (CSS
/// Lists 3 §3.2 — Issue 48).
///
/// Grammar:
///
/// * `none` → empty vec (the initial value — the property has no
///   effect).
/// * `<name> <integer>?  (<name> <integer>?)*` → one [`CounterDecl`]
///   entry per pair, with the integer defaulted from `default_value`
///   (`0` for `counter-reset`, `1` for `counter-increment`).
///
/// CSS-wide keywords (`inherit`, `initial`, `unset`) collapse to the
/// initial value (empty vec) — the property is non-inherited per the
/// spec.
///
/// An empty input fails (CSS Syntax §5.4.5 — `counter-reset:;` is
/// invalid). A bare identifier with no integer succeeds with the
/// per-property default.
fn parse_counter_list_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    default_value: i32,
) -> Result<Vec<CounterDecl>, ParseError<'i, ()>> {
    // CSS-wide keyword fast path — collapse to the initial value (none).
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    // `none` keyword fast path — equivalent to the initial value.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "none" {
            return Ok(Vec::new());
        }
        input.reset(&saved);
    }

    let mut entries: Vec<CounterDecl> = Vec::new();
    loop {
        // Skip whitespace between pairs (cssparser already swallows it
        // by default, but tolerate exhausted input cleanly).
        if input.is_exhausted() {
            break;
        }
        let name = input.expect_ident()?.as_ref().to_owned();
        // Optional integer immediately following the name.
        let value = input
            .try_parse(|p| p.expect_integer())
            .ok()
            .unwrap_or(default_value);
        entries.push(CounterDecl { name, value });
    }
    if entries.is_empty() {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(entries)
}

/// Parse a `string-set` declaration (CSS GCPM 3 §6.1 — Issue 52).
///
/// Phase 3 grammar:
///
/// * `none` → empty vec (the initial value).
/// * `<custom-ident> content()` → one [`StringSetDecl`] entry.
///
/// The full GCPM grammar admits a comma-separated list of `<name>
/// <content-list>` pairs where the content list can use `attr()`,
/// `counter()`, etc. Phase 3 ships the bare `content()` source only —
/// matching the issue brief's scope. CSS-wide keywords collapse to
/// the initial value (empty vec). Anything else is a parse error so
/// the whole declaration drops per CSS Syntax §5.4.5.
fn parse_string_set_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<StringSetDecl>, ParseError<'i, ()>> {
    // CSS-wide keyword fast-path.
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    // `none` keyword.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "none" {
            return Ok(Vec::new());
        }
        input.reset(&saved);
    }

    // `<name> content()` — single entry only in Phase 3.
    let name = input.expect_ident()?.as_ref().to_owned();
    let location = input.current_source_location();
    let fn_name = input.expect_function()?.clone();
    let fn_lower = ascii_lower(fn_name.as_ref());
    if fn_lower != "content" {
        return Err(location.new_unexpected_token_error(Token::Function(fn_name)));
    }
    input.parse_nested_block(|nested| -> Result<(), ParseError<'i, ()>> {
        // `content()` takes no argument in Phase 3. The full GCPM
        // grammar allows `content(text|before|after|first-letter)`;
        // those forms are Phase 4 — reject for now so a typo doesn't
        // silently downgrade to "capture the bare element text".
        nested.expect_exhausted()?;
        Ok(())
    })?;
    Ok(vec![StringSetDecl { name }])
}

/// Parse a `position` declaration (Issue 52).
///
/// Grammar:
///
/// * `static` → [`PositionValue::Static`] (initial value).
/// * `running(<name>)` → [`PositionValue::Running(name)`].
/// * `absolute` / `relative` / `fixed` / `sticky` → parse-and-collapse
///   to [`PositionValue::Static`] (Phase 4 follow-ups). The cascade
///   still records the declaration so a future positioning surface
///   lands without a rewrite.
///
/// CSS-wide keywords collapse to the initial value.
fn parse_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(PositionValue::Static);
    }
    // Single ident or `running(<name>)` function.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        let lower = ascii_lower(&ident);
        return Ok(match lower.as_str() {
            "static" => PositionValue::Static,
            // Issue 183 — `relative` / `absolute` / `fixed` lower into
            // first-class variants so the layout pass can dispatch on
            // them. `sticky` falls back to `Relative` because the
            // engine has no scrolling viewport.
            "relative" => PositionValue::Relative,
            "absolute" => PositionValue::Absolute,
            "fixed" => PositionValue::Fixed,
            "sticky" => PositionValue::Relative,
            _ => {
                input.reset(&saved);
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
        });
    }
    // Function form — `running(<name>)`.
    let location = input.current_source_location();
    let fn_name = input.expect_function()?.clone();
    let fn_lower = ascii_lower(fn_name.as_ref());
    if fn_lower != "running" {
        return Err(location.new_unexpected_token_error(Token::Function(fn_name)));
    }
    let name = input.parse_nested_block(|nested| -> Result<String, ParseError<'i, ()>> {
        let n = nested.expect_ident()?.as_ref().to_owned();
        nested.expect_exhausted()?;
        Ok(n)
    })?;
    Ok(PositionValue::Running(name))
}

/// Parse a `float` declaration (Issue 56 + Issue 57 + Issue 112 —
/// CSS 2.1 §9.5 / CSS GCPM 3 §3 / CSS Logical Properties 1 §3).
///
/// Grammar:
///
/// * `none` → [`FloatValue::None_`] (initial value).
/// * `left` / `right` → typed figure-float values (Issue 57).
/// * `footnote` → [`FloatValue::Footnote`] (Issue 56).
/// * `inline-start` / `inline-end` → typed logical-direction values
///   (Issue 112 — CSS Logical Properties 1 §3, closes DEVIATIONS 57.4).
///   The compute pass' `fixup_logical_floats` resolver (in
///   [`mod@crate::computed::compute`]) collapses each variant to
///   [`FloatValue::Left`] / [`FloatValue::Right`] based on the
///   element's own resolved `writing-mode` + `direction` so layout
///   never sees a logical variant.
///
/// CSS-wide keywords collapse to the initial value.
fn parse_float_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<FloatValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FloatValue::None_);
    }
    let location = input.current_source_location();
    let ident = input.expect_ident_cloned()?;
    Ok(match ascii_lower(&ident).as_str() {
        "none" => FloatValue::None_,
        "left" => FloatValue::Left,
        "right" => FloatValue::Right,
        "footnote" => FloatValue::Footnote,
        // Issue 112 — logical-direction floats. The parser preserves
        // the declared variant on the cascaded `Property::Float`; the
        // compute pass resolves it to a physical
        // [`FloatValue::Left`] / [`FloatValue::Right`] using the
        // element's own resolved `writing-mode` + `direction` (closes
        // DEVIATIONS 57.4).
        "inline-start" => FloatValue::InlineStart,
        "inline-end" => FloatValue::InlineEnd,
        _ => {
            return Err(location.new_unexpected_token_error(Token::Ident(ident)));
        }
    })
}

/// Parse a `flow-into` declaration (CSS GCPM 3 §6 — Issue 109).
///
/// Grammar: `none | <ident>`. The Phase 5 surface recognises only the
/// initial `none` and `endnotes` (the document-end endnotes region);
/// every other custom-ident parses-and-collapses to `None_` so future
/// GCPM 3 `flow-into: <region-name>` extensions don't break existing
/// stylesheets. CSS-wide keywords (`inherit` / `initial` / `unset`)
/// collapse to the initial value (`none`).
fn parse_flow_into_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FlowIntoValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FlowIntoValue::None_);
    }
    let location = input.current_source_location();
    let ident = input.expect_ident_cloned()?;
    Ok(match ascii_lower(&ident).as_str() {
        "none" => FlowIntoValue::None_,
        "endnotes" => FlowIntoValue::Endnotes,
        // Any other `<custom-ident>` — parse-and-collapse for forward
        // compatibility (future named-flow regions); the declaration
        // is recorded but layout treats the element as if `flow-into`
        // were not declared.
        _ => {
            // Recognise the ident as valid grammar but collapse to the
            // initial value rather than returning an error — the
            // declaration is parsed and counted; the cascade simply
            // resolves to `None_`.
            let _ = ident;
            let _ = location;
            FlowIntoValue::None_
        }
    })
}

/// Parse `bookmark-label: <content-list>` (CSS GCPM 4 §6.1 — Issue
/// 240).
///
/// Rides the existing [`parse_content_value`] surface so the lowered
/// `Vec<ContentItem>` already understands strings, `counter(...)`,
/// `counters(...)`, `attr(...)`, plus the new `target-counter(...)` /
/// `target-counters(...)` / `target-text(...)` cross-reference
/// functions (the latter three fall into the typed
/// [`ContentItem::Other`] forward-compat sink for v1; the resolver
/// pipeline will lift them out once the post-layout outline pass
/// lands). CSS-wide keywords + the bare `none` keyword collapse to the
/// empty list — the typed initial value `content(text)` is implicit
/// when no `Items` survive the cascade, so an explicit `none` /
/// `inherit` /`initial` simply rides the same empty-vec convention.
fn parse_bookmark_label_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<ContentItem>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    match parse_content_value(input)? {
        // `none` and `normal` collapse to the empty list per the
        // initial-value convention above.
        ContentValue::None_ | ContentValue::Normal => Ok(Vec::new()),
        ContentValue::Items(items) => Ok(items),
    }
}

/// Parse `bookmark-level: none | <integer>` (CSS GCPM 4 §6.1 — Issue
/// 240).
///
/// Integers `< 1` collapse to `None_` (the spec requires `>= 1` for a
/// meaningful outline depth); integers `> 255` clamp to `255`. CSS-wide
/// keywords + unrecognised idents collapse to the initial `None_`.
fn parse_bookmark_level_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BookmarkLevelValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BookmarkLevelValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(BookmarkLevelValue::None_);
    }
    let n = input.expect_integer()?;
    if n < 1 {
        Ok(BookmarkLevelValue::None_)
    } else {
        let clamped = n.min(255) as u8;
        Ok(BookmarkLevelValue::Integer(clamped))
    }
}

/// Parse `bookmark-state: open | closed` (CSS GCPM 4 §6.1 — Issue 240).
/// CSS-wide keywords + unrecognised idents collapse to the initial
/// `Open`.
fn parse_bookmark_state_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BookmarkStateValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BookmarkStateValue::Open);
    }
    let ident = input.expect_ident_cloned()?;
    Ok(match ascii_lower(&ident).as_str() {
        "open" => BookmarkStateValue::Open,
        "closed" => BookmarkStateValue::Closed,
        // Issue 386 — drop on an unrecognised keyword.
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse `running: none | <custom-ident>` (CSS GCPM 4 §8 — Issue 240).
/// CSS-wide reserved keywords cannot appear as the ident per CSS
/// Values 4 §3.3; if encountered, fold to the initial `None_`.
fn parse_running_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<RunningValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(RunningValue::None_);
    }
    let ident = input.expect_ident_cloned()?;
    let lower = ascii_lower(&ident);
    if matches!(
        lower.as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default"
    ) {
        return Ok(RunningValue::None_);
    }
    if lower == "none" {
        return Ok(RunningValue::None_);
    }
    Ok(RunningValue::Name(ident.to_string()))
}

/// Parse a `clear` declaration (Issue 57 + Issue 137 —
/// CSS 2.1 §9.5.2 + CSS Logical Properties 1 §3.1).
///
/// Grammar: `none | left | right | both | inline-start | inline-end`.
/// CSS-wide keywords collapse to the initial value (`none`).
/// `inline-start` / `inline-end` produce typed
/// [`ClearValue::InlineStart`] / [`ClearValue::InlineEnd`] (Issue 137);
/// the compute pass' `fixup_logical_clears` resolver (in
/// [`mod@crate::computed::compute`]) collapses each variant to
/// [`ClearValue::Left`] / [`ClearValue::Right`] based on the element's
/// own resolved `writing-mode` + `direction` so the page assembler
/// never sees a logical variant — mirroring the [`parse_float_value`]
/// arm shipped by Issue 112.
fn parse_clear_value<'i, 't>(input: &mut Parser<'i, 't>) -> Result<ClearValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ClearValue::None_);
    }
    let location = input.current_source_location();
    let ident = input.expect_ident_cloned()?;
    Ok(match ascii_lower(&ident).as_str() {
        "none" => ClearValue::None_,
        "left" => ClearValue::Left,
        "right" => ClearValue::Right,
        "both" => ClearValue::Both,
        // Issue 137 — logical-direction clears. The parser preserves
        // the declared variant on the cascaded `Property::Clear`; the
        // compute pass resolves it to a physical
        // [`ClearValue::Left`] / [`ClearValue::Right`] using the
        // element's own resolved `writing-mode` + `direction` (closes
        // the DEVIATIONS 57.4 follow-up).
        "inline-start" => ClearValue::InlineStart,
        "inline-end" => ClearValue::InlineEnd,
        _ => {
            return Err(location.new_unexpected_token_error(Token::Ident(ident)));
        }
    })
}

/// Parse one absolute length token to points. Bare `0` is accepted as
/// `0pt` (CSS Values 3 §5.3). Used by [`parse_shape_outside_value`]
/// where percentages / `em` / `rem` aren't supported in Phase 5
/// (basic-shape parameters resolve at parse time without a float
/// content-box reference frame — Phase 6 will widen to percentages).
fn parse_shape_length_pt<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            match unit_lower.as_str() {
                "pt" => Ok(value),
                "px" => Ok(value * PAGE_PX_TO_PT),
                "mm" => Ok(value * PAGE_MM_TO_PT),
                "cm" => Ok(value * PAGE_CM_TO_PT),
                "in" => Ok(value * PAGE_IN_TO_PT),
                "pc" => Ok(value * PAGE_PC_TO_PT),
                _ => Err(location.new_unexpected_token_error(Token::Dimension {
                    has_sign: false,
                    value,
                    int_value: None,
                    unit: unit.clone(),
                })),
            }
        }
        Token::Number { value: 0.0, .. } => Ok(0.0),
        // CSS Shapes 1 §3.5 — bare numbers (without a unit) inside
        // `polygon()` / `circle()` are NOT valid CSS (every coordinate
        // is `<length>` or `<percentage>`). The engine accepts them
        // here as a Phase 5 ergonomic shortcut equivalent to `pt`:
        // `polygon(0 0, 100 0, 50 100)` parses as
        // `polygon(0pt 0pt, 100pt 0pt, 50pt 100pt)`. This keeps fixture
        // CSS terse while a Phase 6 strictness pass can tighten the
        // grammar.
        Token::Number { value, .. } => Ok(value),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse a `shape-outside` declaration (CSS Shapes 1 §3 — Issue 110,
/// closes deviation 93.A).
///
/// Grammar (Phase 5 subset):
/// ```text
/// shape-outside = none
///               | inset( <length> )
///               | circle( <length> [ at <length> <length> ]? )
///               | polygon( [ <length> <length> ]# )
/// ```
///
/// `<image>` silhouettes (CSS Shapes 1 §3.7) parse-and-collapse to
/// `None` — Phase 6 will light up alpha-mask extraction.
///
/// CSS-wide keywords (`inherit` / `initial` / `unset`) collapse to the
/// initial value (`None`).
fn parse_shape_outside_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ShapeOutside, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ShapeOutside::None);
    }
    // `none` keyword — initial value.
    if input
        .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
            let location = p.current_source_location();
            let ident = p.expect_ident_cloned()?;
            if ascii_lower(&ident).as_str() == "none" {
                Ok(())
            } else {
                Err(location.new_unexpected_token_error(Token::Ident(ident)))
            }
        })
        .is_ok()
    {
        return Ok(ShapeOutside::None);
    }
    // `url(...)` — Phase 6 image silhouette. Parse-and-collapse so
    // existing stylesheets don't break.
    if input
        .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
            let location = p.current_source_location();
            let token = p.next()?.clone();
            match token {
                Token::UnquotedUrl(_) => Ok(()),
                Token::Function(name) if ascii_lower(&name).as_str() == "url" => p
                    .parse_nested_block(|nested| -> Result<(), ParseError<'i, ()>> {
                        let _ = nested.expect_string()?;
                        Ok(())
                    }),
                other => Err(location.new_unexpected_token_error(other)),
            }
        })
        .is_ok()
    {
        return Ok(ShapeOutside::None);
    }
    let location = input.current_source_location();
    let function_name = input.expect_function()?.as_ref().to_owned();
    let lower = ascii_lower(&function_name);
    match lower.as_str() {
        "inset" => input.parse_nested_block(|nested| -> Result<ShapeOutside, ParseError<'i, ()>> {
            // CSS Shapes 1 §3.4 — `inset( <length>{1,4} )`. Phase 5
            // honours the single-value form (uniform inset on all four
            // sides). Multi-value forms parse but only the first value
            // is used; the rest are discarded.
            let inset = parse_shape_length_pt(nested)?;
            // Drain remaining tokens up to end of block. Phase 5
            // ignores extra values + `round` clause.
            while !nested.is_exhausted() {
                let _ = nested.next();
            }
            Ok(ShapeOutside::Inset(inset.max(0.0)))
        }),
        "circle" => {
            input.parse_nested_block(|nested| -> Result<ShapeOutside, ParseError<'i, ()>> {
                // CSS Shapes 1 §3.5 — `circle( <shape-radius> [at <position>]? )`.
                // Phase 5 accepts a bare `<length>` radius and an optional
                // `at <cx> <cy>` (both lengths in points).
                let r = parse_shape_length_pt(nested)?;
                // Optional `at <cx> <cy>`.
                let saw_at = nested
                    .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
                        let loc = p.current_source_location();
                        let ident = p.expect_ident_cloned()?;
                        if ascii_lower(&ident).as_str() == "at" {
                            Ok(())
                        } else {
                            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
                        }
                    })
                    .is_ok();
                let (cx, cy) = if saw_at {
                    let cx = parse_shape_length_pt(nested)?;
                    let cy = parse_shape_length_pt(nested)?;
                    (cx, cy)
                } else {
                    // Sentinel — placement pass fills in the float's
                    // geometric center post-layout.
                    (f32::NAN, f32::NAN)
                };
                Ok(ShapeOutside::Circle {
                    r: r.max(0.0),
                    cx,
                    cy,
                })
            })
        }
        "polygon" => {
            input.parse_nested_block(|nested| -> Result<ShapeOutside, ParseError<'i, ()>> {
                // CSS Shapes 1 §3.6 — `polygon( [<fill-rule>,]? [<length> <length>]# )`.
                // Phase 5 ignores the `<fill-rule>` prefix (nonzero is
                // the default — engine uses that regardless).
                let mut points: Vec<(f32, f32)> = Vec::new();
                // Skip optional fill-rule prefix (`nonzero` / `evenodd`
                // followed by a comma).
                let _ = nested.try_parse(|p| -> Result<(), ParseError<'i, ()>> {
                    let loc = p.current_source_location();
                    let ident = p.expect_ident_cloned()?;
                    match ascii_lower(&ident).as_str() {
                        "nonzero" | "evenodd" => {
                            p.expect_comma()?;
                            Ok(())
                        }
                        _ => Err(loc.new_unexpected_token_error(Token::Ident(ident))),
                    }
                });
                loop {
                    let x = parse_shape_length_pt(nested)?;
                    let y = parse_shape_length_pt(nested)?;
                    points.push((x, y));
                    if nested.expect_comma().is_err() {
                        break;
                    }
                }
                if points.len() < 3 {
                    // CSS Shapes 1 §3.6 — at least three vertices.
                    // Two-vertex declarations are technically a parse
                    // error; Phase 5 still records them so the
                    // diagnostic surface can warn, but the wrap
                    // contour collapses to the float's border box
                    // (initial-value semantics).
                    return Ok(ShapeOutside::None);
                }
                Ok(ShapeOutside::Polygon(points))
            })
        }
        _ => Err(location.new_unexpected_token_error(Token::Ident(function_name.into()))),
    }
}

/// Parse a `font-feature-settings` declaration (CSS Fonts 4 §6.4 —
/// Issue 58).
///
/// Grammar:
/// ```text
/// font-feature-settings = normal | <feature-tag-value>#
/// <feature-tag-value>   = <opentype-tag> [ <integer> | on | off ]?
/// <opentype-tag>        = <string> of exactly 4 ASCII characters
/// ```
///
/// Each `(tag, value)` pair is emitted as one [`FontFeatureSetting`].
/// `normal` (the initial value) and any CSS-wide keyword collapse to an
/// empty list. Tags shorter or longer than 4 ASCII characters are a
/// parse error so the declaration drops per CSS Syntax §5.4.5.
///
/// Within one declaration duplicate tags are deduped keeping the LAST
/// declared value (CSS Fonts 4 §6.4 — Issue 409). The output list is
/// then sorted by tag so the cascade key is stable regardless of
/// declaration order — important for determinism, and matches what
/// rustybuzz wants (its `Feature` array's order is the application
/// order; we apply later-cascaded keys after earlier ones implicitly
/// via sort + dedup-keep-last at compute time).
fn parse_font_feature_settings_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<FontFeatureSetting>, ParseError<'i, ()>> {
    // CSS-wide keyword fast-path → initial value.
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    // `normal` keyword → initial value.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(Vec::new());
        }
        input.reset(&saved);
    }

    let mut entries: Vec<FontFeatureSetting> = Vec::new();
    loop {
        let tag_string = input.expect_string()?.as_ref().to_owned();
        let bytes = tag_string.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| b.is_ascii() && !b.is_ascii_control()) {
            let loc = input.current_source_location();
            return Err(loc.new_custom_error(()));
        }
        // Lowercase the tag for canonicalisation. OT spec is mixed-case
        // (`smcp` is lower-case, `JSTF` is upper), but for the v1
        // surface we only deal with lower-case tags. We accept the
        // input case as-is and lower-case for stable cascade keys.
        let mut tag = [0u8; 4];
        for (i, &b) in bytes.iter().enumerate() {
            tag[i] = b.to_ascii_lowercase();
        }

        // Optional value: integer | on | off | (default 1).
        let value: u32 = if let Ok(n) = input.try_parse(|p| p.expect_integer()) {
            n.max(0) as u32
        } else if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
            match ascii_lower(&ident).as_str() {
                "on" => 1,
                "off" => 0,
                _ => {
                    let loc = input.current_source_location();
                    return Err(loc.new_unexpected_token_error(Token::Ident(ident)));
                }
            }
        } else {
            1
        };

        entries.push(FontFeatureSetting { tag, value });

        // Comma-separated list, or done.
        if input.is_exhausted() {
            break;
        }
        input.expect_comma()?;
    }
    if entries.is_empty() {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    Ok(dedup_last_wins_sort_by_tag(entries))
}

/// Issue 409 — dedup a [`FontFeatureSetting`] list by tag, keeping the
/// LAST declared value per tag (CSS Fonts 4 §6.4: "If the same axis
/// name appears more than once, the value associated with the last
/// appearance supersedes any previous value"), then sort by tag for
/// stable cascade keys regardless of declaration order.
///
/// The dedup runs on declaration order BEFORE the sort — a stable
/// `sort_by_key` + `dedup_by_key` would keep the FIRST occurrence
/// instead (the bug this helper replaced). Mirrors the reverse-scan
/// pattern in [`parse_font_variation_settings_value`] (Issue 244),
/// which keeps its own copy because its entry type carries `String`
/// tags and is left unsorted.
fn dedup_last_wins_sort_by_tag(entries: Vec<FontFeatureSetting>) -> Vec<FontFeatureSetting> {
    let mut seen: std::collections::HashSet<[u8; 4]> = Default::default();
    let mut deduped: Vec<FontFeatureSetting> = Vec::with_capacity(entries.len());
    for entry in entries.into_iter().rev() {
        if seen.insert(entry.tag) {
            deduped.push(entry);
        }
    }
    deduped.sort_by_key(|e| e.tag);
    deduped
}

/// Parse a `font-variant-alternates` declaration (CSS Fonts 4 §6.2 —
/// Issue 83).
///
/// Grammar:
///
/// ```text
/// font-variant-alternates =
///       normal
///     | [ stylistic( <feature-value-name> )                           ||
///         historical-forms                                            ||
///         styleset( <feature-value-name># )                           ||
///         character-variant( <feature-value-name># )                  ||
///         swash( <feature-value-name> )                               ||
///         ornaments( <feature-value-name> )                           ||
///         annotation( <feature-value-name> ) ]
/// ```
///
/// Phase 4 ships the *numeric* form of `<feature-value-name>`: an
/// integer in `1..=20` for `styleset()` (→ `ssNN`), `1..=99` for
/// `character-variant()` (→ `cvNN`), and any positive integer for
/// `stylistic()` (→ `salt` with the integer as the feature parameter).
/// `historical-forms` carries no argument and maps to `hist`. The named
/// form (resolved via `@font-feature-values`) is not implemented —
/// authors using `styleset(my-alternate)` must instead spell the
/// numeric form `styleset(1)` or fall back to
/// `font-feature-settings: "ss01"` (DEVIATIONS 83.X).
///
/// `swash` / `ornaments` / `annotation` parse to keep the surface
/// well-formed; their feature emission is a Phase 6 follow-up.
/// `normal` (and any CSS-wide keyword) collapses to the empty list.
fn parse_font_variant_alternates_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<FontFeatureSetting>, ParseError<'i, ()>> {
    // CSS-wide keyword fast-path → initial value (`normal`).
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    // `normal` keyword → initial value.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(Vec::new());
        }
        input.reset(&saved);
    }

    let mut out: Vec<FontFeatureSetting> = Vec::new();

    // Parse one or more components in any order (the grammar's `||`
    // operator allows shuffling, but distinct functions can't repeat).
    // We treat the list as space-separated (the spec allows space
    // separation between the `||` alternatives) — a trailing comma is
    // rejected by `input.expect_no_error_token` at the bottom of the
    // call site via the standard declaration parser.
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let next = input.next()?.clone();
        match next {
            Token::Ident(ref id) if ascii_lower(id) == "historical-forms" => {
                // `historical-forms` is the only bare-identifier alt; it
                // maps to the OT `hist` feature with parameter 1.
                out.push(FontFeatureSetting {
                    tag: *b"hist",
                    value: 1,
                });
            }
            Token::Function(ref name) => {
                let lower = ascii_lower(name);
                input.parse_nested_block(|nested| -> Result<(), ParseError<'i, ()>> {
                    match lower.as_str() {
                        // `stylistic(<int>)` → `salt` with the integer
                        // as the feature parameter. CSS Fonts 4 §6.3
                        // ties `stylistic()` to the OT `salt` feature
                        // (Stylistic Alternates); the integer selects
                        // which alternate.
                        "stylistic" => {
                            let n = nested.expect_integer()?;
                            let val = if n <= 0 { 1 } else { n as u32 };
                            out.push(FontFeatureSetting {
                                tag: *b"salt",
                                value: val,
                            });
                        }
                        // `styleset(<int># )` → one `ss<NN>` per integer.
                        // CSS Fonts 4 §6.3: each value `N` enables the
                        // matching OT `ssNN` feature. `N` must be in
                        // 1..=20 to round-trip through the OpenType tag
                        // space (`ss01..ss20`); out-of-range values
                        // drop the entry but the rest of the list still
                        // parses.
                        "styleset" => loop {
                            let n = nested.expect_integer()?;
                            if (1..=20).contains(&n) {
                                let tag = stylistic_set_tag(n as u32);
                                out.push(FontFeatureSetting { tag, value: 1 });
                            }
                            if nested.is_exhausted() {
                                break;
                            }
                            nested.expect_comma()?;
                        },
                        // `character-variant(<int>#)` → one `cv<NN>`
                        // per integer (1..=99 — OT tag space `cv01..cv99`).
                        // Out-of-range values are silently dropped.
                        "character-variant" => loop {
                            let n = nested.expect_integer()?;
                            if (1..=99).contains(&n) {
                                let tag = character_variant_tag(n as u32);
                                out.push(FontFeatureSetting { tag, value: 1 });
                            }
                            if nested.is_exhausted() {
                                break;
                            }
                            nested.expect_comma()?;
                        },
                        // `swash` / `ornaments` / `annotation` accept an
                        // integer for grammar parity. Their OT tags
                        // (`swsh` / `ornm` / `nalt`) are Phase 6; we
                        // consume the body without recording anything
                        // so the rest of the declaration still parses.
                        "swash" | "ornaments" | "annotation" => {
                            let _ = nested.expect_integer()?;
                            warn_unsupported_variant_alternate(lower.as_str());
                        }
                        _ => {
                            return Err(
                                nested.new_unexpected_token_error(Token::Function(name.clone()))
                            );
                        }
                    }
                    Ok(())
                })?;
            }
            other => {
                return Err(location.new_unexpected_token_error(other));
            }
        }
    }
    if out.is_empty() {
        // An empty function list is illegal — but `normal` was already
        // consumed above, so reaching here with `out.is_empty()` means
        // the only parsed function was an unsupported one (swash etc.).
        // Treat as "parsed but no toggles emitted" — drop quietly.
    }
    // Last-wins dedup + sort for stable cascade keys (shared with the
    // `font-feature-settings` parser — Issue 409). Duplicate tags from
    // repeated `styleset()` / `character-variant()` arguments keep the
    // last declared entry per CSS Fonts 4 §6.4.
    Ok(dedup_last_wins_sort_by_tag(out))
}

/// Parse a `font-variant-caps` declaration (CSS Fonts 4 §4.4 — Issue
/// 221).
///
/// Grammar: `normal | small-caps | all-small-caps | petite-caps |
///           all-petite-caps | unicase | titling-caps`.
///
/// CSS-wide keywords (`inherit` / `initial` / `unset`) collapse to the
/// initial value (`Normal`) so the cascade pass treats them as a
/// declaration that resets to the initial value — matches the shape
/// of every other CSS-Fonts-4 §4 keyword-only parser in the engine.
fn parse_font_variant_caps_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantCapsValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantCapsValue::Normal);
    }
    let ident = input.expect_ident_cloned()?;
    match ascii_lower(&ident).as_str() {
        "normal" => Ok(FontVariantCapsValue::Normal),
        "small-caps" => Ok(FontVariantCapsValue::SmallCaps),
        "all-small-caps" => Ok(FontVariantCapsValue::AllSmallCaps),
        "petite-caps" => Ok(FontVariantCapsValue::PetiteCaps),
        "all-petite-caps" => Ok(FontVariantCapsValue::AllPetiteCaps),
        "unicase" => Ok(FontVariantCapsValue::Unicase),
        "titling-caps" => Ok(FontVariantCapsValue::TitlingCaps),
        _ => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
        }
    }
}

/// Parse a `font-variant-ligatures` declaration (CSS Fonts 4 §4.5 —
/// Issue 221).
///
/// Grammar:
/// ```text
/// font-variant-ligatures =
///       normal | none |
///       [ <common-lig-values>        ||
///         <discretionary-lig-values> ||
///         <historical-lig-values>    ||
///         <contextual-alt-values> ]
/// ```
///
/// Each `||` sub-axis carries an Enable/Disable pair of keywords; the
/// CSS Fonts 4 grammar forbids both pair members on the same
/// declaration. We enforce this by tracking per-axis "seen" state and
/// rejecting any token that hits an already-set flag.
///
/// The two top-level keywords:
/// * `normal` — every flag `Unspecified` (initial value).
/// * `none` — `none = true` flag set; per-axis flags ignored at shape
///   time (the shaper emits `-liga -clig -dlig -hlig -calt`).
fn parse_font_variant_ligatures_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantLigatures, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantLigatures::default());
    }
    // Peek the first ident — `normal` / `none` short-circuit early.
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "normal" => return Ok(FontVariantLigatures::default()),
            "none" => {
                return Ok(FontVariantLigatures {
                    none: true,
                    ..FontVariantLigatures::default()
                });
            }
            _ => input.reset(&saved),
        }
    }

    let mut out = FontVariantLigatures::default();
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let ident = input.expect_ident_cloned()?;
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "common-ligatures" | "no-common-ligatures" => {
                if !matches!(out.common, LigatureFlag::Unspecified) {
                    // CSS Fonts 4 §4.5: each sub-axis appears at most
                    // once in a single declaration. Reject the duplicate.
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.common = if lower == "common-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "discretionary-ligatures" | "no-discretionary-ligatures" => {
                if !matches!(out.discretionary, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.discretionary = if lower == "discretionary-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "historical-ligatures" | "no-historical-ligatures" => {
                if !matches!(out.historical, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.historical = if lower == "historical-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "contextual" | "no-contextual" => {
                if !matches!(out.contextual, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.contextual = if lower == "contextual" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            _ => return Err(location.new_unexpected_token_error(Token::Ident(ident))),
        }
    }
    Ok(out)
}

/// Parse a `font-variant-numeric` declaration (CSS Fonts 4 §4.7 —
/// Issue 221).
///
/// Grammar:
/// ```text
/// font-variant-numeric =
///       normal |
///       [ <numeric-figure-values>   ||
///         <numeric-spacing-values>  ||
///         <numeric-fraction-values> ||
///         ordinal                   ||
///         slashed-zero ]
/// ```
///
/// Sub-axis state: `figure` ∈ {None, Some(Lining), Some(Oldstyle)};
/// `spacing` ∈ {None, Some(Proportional), Some(Tabular)}; `fraction` ∈
/// {None, Some(Diagonal), Some(Stacked)}; `ordinal` and `slashed_zero`
/// boolean. Duplicate values on the same sub-axis are rejected at
/// parse time per CSS Fonts 4 §4.7.
fn parse_font_variant_numeric_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantNumeric, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantNumeric::default());
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        if ascii_lower(&ident) == "normal" {
            return Ok(FontVariantNumeric::default());
        }
        input.reset(&saved);
    }
    let mut out = FontVariantNumeric::default();
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let ident = input.expect_ident_cloned()?;
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "lining-nums" | "oldstyle-nums" => {
                if out.figure.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.figure = Some(if lower == "lining-nums" {
                    NumericFigure::Lining
                } else {
                    NumericFigure::Oldstyle
                });
            }
            "proportional-nums" | "tabular-nums" => {
                if out.spacing.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.spacing = Some(if lower == "proportional-nums" {
                    NumericSpacing::Proportional
                } else {
                    NumericSpacing::Tabular
                });
            }
            "diagonal-fractions" | "stacked-fractions" => {
                if out.fraction.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.fraction = Some(if lower == "diagonal-fractions" {
                    NumericFraction::Diagonal
                } else {
                    NumericFraction::Stacked
                });
            }
            "ordinal" => {
                if out.ordinal {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.ordinal = true;
            }
            "slashed-zero" => {
                if out.slashed_zero {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.slashed_zero = true;
            }
            _ => return Err(location.new_unexpected_token_error(Token::Ident(ident))),
        }
    }
    Ok(out)
}

/// Parse a `font-variant-position` declaration (CSS Fonts 4 §4.3 —
/// Issue 221).
///
/// Grammar: `normal | sub | super`.
fn parse_font_variant_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantPositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantPositionValue::Normal);
    }
    let ident = input.expect_ident_cloned()?;
    match ascii_lower(&ident).as_str() {
        "normal" => Ok(FontVariantPositionValue::Normal),
        "sub" => Ok(FontVariantPositionValue::Sub),
        "super" => Ok(FontVariantPositionValue::Super),
        _ => {
            let loc = input.current_source_location();
            Err(loc.new_unexpected_token_error(Token::Ident(ident)))
        }
    }
}

/// Parse a `font-variant` shorthand (CSS Fonts 4 §4.1 — Issue 221).
///
/// Grammar: `normal | none | [ <font-variant-ligatures> ||
/// <font-variant-caps> || <font-variant-numeric> ||
/// <font-variant-position> ]`.
///
/// Each non-keyword token is dispatched by its identifier to the
/// matching longhand slot. Authors can mix tokens from different
/// longhand groups freely (`font-variant: small-caps tabular-nums`).
/// Duplicate-axis errors propagate from the per-axis check inside the
/// matching longhand sub-parser.
///
/// CSS Fonts 4 §4.1 spells out two top-level keywords:
/// * `normal` — every longhand resets to its initial value (returned
///   here as `FontVariantShorthand::default()`).
/// * `none` — `font-variant-ligatures: none`; other longhands reset
///   to `Normal`.
fn parse_font_variant_shorthand_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontVariantShorthand, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FontVariantShorthand::default());
    }
    let saved = input.state();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        match ascii_lower(&ident).as_str() {
            "normal" => return Ok(FontVariantShorthand::default()),
            "none" => {
                return Ok(FontVariantShorthand {
                    ligatures: FontVariantLigatures {
                        none: true,
                        ..FontVariantLigatures::default()
                    },
                    ..FontVariantShorthand::default()
                });
            }
            _ => input.reset(&saved),
        }
    }
    let mut out = FontVariantShorthand::default();
    // Track per-longhand "seen" state so two tokens from the same
    // longhand (e.g. `small-caps all-small-caps`) parse-error per
    // CSS Fonts 4 §4.1's "each longhand appears at most once".
    let mut caps_seen = false;
    let mut position_seen = false;
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let ident = input.expect_ident_cloned()?;
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            // font-variant-caps slot.
            "small-caps" | "all-small-caps" | "petite-caps" | "all-petite-caps" | "unicase"
            | "titling-caps" => {
                if caps_seen {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                caps_seen = true;
                out.caps = match lower.as_str() {
                    "small-caps" => FontVariantCapsValue::SmallCaps,
                    "all-small-caps" => FontVariantCapsValue::AllSmallCaps,
                    "petite-caps" => FontVariantCapsValue::PetiteCaps,
                    "all-petite-caps" => FontVariantCapsValue::AllPetiteCaps,
                    "unicase" => FontVariantCapsValue::Unicase,
                    _ => FontVariantCapsValue::TitlingCaps,
                };
            }
            // font-variant-position slot.
            "sub" | "super" => {
                if position_seen {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                position_seen = true;
                out.position = if lower == "sub" {
                    FontVariantPositionValue::Sub
                } else {
                    FontVariantPositionValue::Super
                };
            }
            // font-variant-ligatures slot — per-axis duplicate-check
            // sits inside the slot itself (a single shorthand can
            // declare `common-ligatures` and `no-discretionary-ligatures`
            // in any order, but `common-ligatures no-common-ligatures`
            // must error).
            "common-ligatures" | "no-common-ligatures" => {
                if !matches!(out.ligatures.common, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.ligatures.common = if lower == "common-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "discretionary-ligatures" | "no-discretionary-ligatures" => {
                if !matches!(out.ligatures.discretionary, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.ligatures.discretionary = if lower == "discretionary-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "historical-ligatures" | "no-historical-ligatures" => {
                if !matches!(out.ligatures.historical, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.ligatures.historical = if lower == "historical-ligatures" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            "contextual" | "no-contextual" => {
                if !matches!(out.ligatures.contextual, LigatureFlag::Unspecified) {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.ligatures.contextual = if lower == "contextual" {
                    LigatureFlag::Enable
                } else {
                    LigatureFlag::Disable
                };
            }
            // font-variant-numeric slot — per-sub-axis duplicate-check.
            "lining-nums" | "oldstyle-nums" => {
                if out.numeric.figure.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.numeric.figure = Some(if lower == "lining-nums" {
                    NumericFigure::Lining
                } else {
                    NumericFigure::Oldstyle
                });
            }
            "proportional-nums" | "tabular-nums" => {
                if out.numeric.spacing.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.numeric.spacing = Some(if lower == "proportional-nums" {
                    NumericSpacing::Proportional
                } else {
                    NumericSpacing::Tabular
                });
            }
            "diagonal-fractions" | "stacked-fractions" => {
                if out.numeric.fraction.is_some() {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.numeric.fraction = Some(if lower == "diagonal-fractions" {
                    NumericFraction::Diagonal
                } else {
                    NumericFraction::Stacked
                });
            }
            "ordinal" => {
                if out.numeric.ordinal {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.numeric.ordinal = true;
            }
            "slashed-zero" => {
                if out.numeric.slashed_zero {
                    return Err(location.new_unexpected_token_error(Token::Ident(ident)));
                }
                out.numeric.slashed_zero = true;
            }
            _ => return Err(location.new_unexpected_token_error(Token::Ident(ident))),
        }
    }
    Ok(out)
}

/// Build the `ss<NN>` OpenType feature tag for `n in 1..=20`. Panics on
/// out-of-range input — callers must clamp first. Used by Issue 83's
/// `styleset()` parser.
fn stylistic_set_tag(n: u32) -> [u8; 4] {
    debug_assert!((1..=20).contains(&n), "ss tag index out of range");
    [b's', b's', b'0' + ((n / 10) as u8), b'0' + ((n % 10) as u8)]
}

/// Build the `cv<NN>` OpenType feature tag for `n in 1..=99`. Panics on
/// out-of-range input. Used by Issue 83's `character-variant()` parser.
fn character_variant_tag(n: u32) -> [u8; 4] {
    debug_assert!((1..=99).contains(&n), "cv tag index out of range");
    [b'c', b'v', b'0' + ((n / 10) as u8), b'0' + ((n % 10) as u8)]
}

/// One-shot warning for `font-variant-alternates` functions that parse
/// but emit no feature toggle yet (`swash` / `ornaments` / `annotation`).
/// The diagnostic surface (Issue 26) is the long-term home; this is a
/// developer-facing nudge so a Phase-4 author isn't surprised by a no-op.
fn warn_unsupported_variant_alternate(name: &str) {
    use std::sync::Mutex;
    use std::sync::OnceLock;
    static SEEN: OnceLock<Mutex<std::collections::BTreeSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()));
    let mut guard = seen.lock().expect("font-variant-alternates warning mutex");
    if guard.insert(name.to_owned()) {
        eprintln!(
            "otisk: `font-variant-alternates: {name}(…)` parses but emits no \
             OpenType feature in Phase 4 (Issue 83 ships stylistic / styleset / \
             character-variant / historical-forms only — DEVIATIONS 83.X)."
        );
    }
}

/// Map an identifier appearing as the second argument of `counter()` to
/// a [`CounterStyle`] (CSS Lists 3 §3.1 — Issue 48).
///
/// Returns `None` for any unrecognised style. The parser surfaces this
/// as an unexpected-token parse error so the whole declaration drops
/// per CSS Syntax §5.4.5; richer list-style-type values (`georgian`,
/// CJK styles, …) are a Phase 4 follow-up.
fn parse_counter_style_ident(ident: &str) -> Option<CounterStyle> {
    match ascii_lower(ident).as_str() {
        "decimal" => Some(CounterStyle::Decimal),
        "lower-roman" => Some(CounterStyle::LowerRoman),
        "upper-roman" => Some(CounterStyle::UpperRoman),
        "lower-alpha" | "lower-latin" => Some(CounterStyle::LowerAlpha),
        "upper-alpha" | "upper-latin" => Some(CounterStyle::UpperAlpha),
        _ => None,
    }
}

/// Strip a single leading `#` from a same-document fragment URL so the
/// stored target id matches an element `id` attribute value
/// (Issue 329). `#chapter-two` → `chapter-two`; a bare `chapter-two`
/// (already id-shaped) passes through unchanged.
fn strip_fragment_hash(s: &str) -> String {
    s.strip_prefix('#').unwrap_or(s).to_owned()
}

/// Parse the argument list of `target-counter(<target>, <name> [, <style>])`
/// (CSS GCPM 4 §5 — Issue 329), consuming the already-entered nested
/// block.
///
/// The first argument is a URL designating the cross-reference target:
///
/// * `attr(<name>)` — read attribute `<name>` (typically `href`) off
///   the consuming element at content-resolution time
///   ([`TargetSpec::Attr`]).
/// * `url(#id)` (bare) / `url("#id")` (quoted) / `"#id"` (string) — a
///   literal same-document fragment ([`TargetSpec::Fragment`], with the
///   leading `#` stripped).
///
/// The second argument is the counter name (Issue 329 resolves `page`).
/// An optional third argument selects the number-formatting style.
fn parse_target_counter_args<'i>(
    input: &mut Parser<'i, '_>,
) -> Result<TargetCounter, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let first = input.next()?.clone();
    let target = match first {
        Token::Function(ref name) if ascii_lower(name.as_ref()) == "attr" => {
            input.parse_nested_block(|nested| -> Result<TargetSpec, ParseError<'i, ()>> {
                let n = nested.expect_ident()?.as_ref().to_owned();
                // Tolerate the typed `attr(name, <type>, <fallback>)`
                // trailing args (matching the bare-name `attr()`
                // handling elsewhere in this parser); we keep the
                // attribute name only.
                while nested.next().is_ok() {}
                Ok(TargetSpec::Attr(n))
            })?
        }
        Token::Function(ref name) if ascii_lower(name.as_ref()) == "url" => input
            .parse_nested_block(|nested| -> Result<TargetSpec, ParseError<'i, ()>> {
                let s = nested.expect_string()?.as_ref().to_owned();
                while nested.next().is_ok() {}
                Ok(TargetSpec::Fragment(strip_fragment_hash(&s)))
            })?,
        Token::QuotedString(ref s) => TargetSpec::Fragment(strip_fragment_hash(s.as_ref())),
        Token::UnquotedUrl(ref s) => TargetSpec::Fragment(strip_fragment_hash(s.as_ref())),
        other => return Err(location.new_unexpected_token_error(other)),
    };
    input.expect_comma()?;
    let counter_name = input.expect_ident()?.as_ref().to_owned();
    let style = if input.try_parse(|p| p.expect_comma()).is_ok() {
        let s = input.expect_ident()?.clone();
        parse_counter_style_ident(&s).ok_or_else(|| {
            input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(s))
        })?
    } else {
        CounterStyle::Decimal
    };
    input.expect_exhausted()?;
    Ok(TargetCounter {
        target,
        counter_name,
        style,
    })
}

/// Render one `cssparser::Token` back to source-equivalent text for
/// [`parse_content_value`]'s `Other` arm. Best-effort — the parser only
/// needs to preserve the function name + arguments well enough that
/// Phase 4's `attr()` / `url()` dispatch can read them back.
fn render_token(t: &Token<'_>, out: &mut String) {
    use std::fmt::Write as _;
    match t {
        Token::Ident(s) | Token::AtKeyword(s) | Token::Hash(s) | Token::IDHash(s) => {
            out.push_str(s.as_ref());
        }
        Token::QuotedString(s) => {
            out.push('"');
            out.push_str(s.as_ref());
            out.push('"');
        }
        Token::Number {
            int_value: _,
            value,
            ..
        } => {
            let _ = write!(out, "{value}");
        }
        Token::Comma => out.push(','),
        Token::Semicolon => out.push(';'),
        Token::WhiteSpace(s) => out.push_str(s),
        Token::Colon => out.push(':'),
        Token::Delim(c) => out.push(*c),
        Token::Function(name) => {
            out.push_str(name.as_ref());
            out.push('(');
        }
        Token::ParenthesisBlock => out.push('('),
        Token::SquareBracketBlock => out.push('['),
        Token::CurlyBracketBlock => out.push('{'),
        Token::CloseParenthesis => out.push(')'),
        Token::CloseSquareBracket => out.push(']'),
        Token::CloseCurlyBracket => out.push('}'),
        _ => {
            // Anything else (URLs, dimensions, percentages, etc.) is
            // outside Phase 3's content-list grammar. We elide it; the
            // resulting `Other` string still uniquely identifies the
            // declaration for diagnostics.
        }
    }
}

/// Parse an `object-fit` value (CSS Images 3 §5.4, Issue 42). Accepts
/// `fill` / `contain` / `cover` / `none`; `scale-down` is deferred to
/// a follow-up issue and rejects at parse time so the declaration is
/// dropped rather than silently collapsed to `fill`. CSS-wide keywords
/// collapse to the initial value (`fill`).
fn parse_object_fit_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ObjectFitValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ObjectFitValue::Fill);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "fill" => ObjectFitValue::Fill,
        "contain" => ObjectFitValue::Contain,
        "cover" => ObjectFitValue::Cover,
        "none" => ObjectFitValue::None,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse an `image-rendering` value (CSS Images 3 §5.5 — Issue 224).
/// Five keyword alternatives; CSS-wide keywords collapse to the
/// initial value (`auto`) per the typed-payload convention.
fn parse_image_rendering_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ImageRenderingValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ImageRenderingValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => ImageRenderingValue::Auto,
        "smooth" => ImageRenderingValue::Smooth,
        "high-quality" => ImageRenderingValue::HighQuality,
        "crisp-edges" => ImageRenderingValue::CrispEdges,
        "pixelated" => ImageRenderingValue::Pixelated,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse an `image-orientation` value (CSS Images 3 §6 — Issue 224).
/// Grammar: `from-image | none | <angle> [flip]?`. Bare numbers fall
/// through `parse_angle_to_radians` (CSS Values 4 §6.1 — degrees
/// fallback). CSS-wide keywords collapse to the initial value
/// (`from-image`).
fn parse_image_orientation_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<ImageOrientationValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(ImageOrientationValue::FromImage);
    }
    // Keyword branch first — `from-image` / `none` are bare idents and
    // would also satisfy the parser's angle path with a unit error.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return Ok(match lower.as_str() {
            "from-image" => ImageOrientationValue::FromImage,
            "none" => ImageOrientationValue::None_,
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        });
    }
    let angle_rad = parse_angle_to_radians(input)?;
    // Snap to the nearest 90deg per CSS Images 3 §6 ("The image is
    // rotated by the specified angle, rounded to the nearest multiple
    // of 90deg"). `rem_euclid` keeps the result in `0..4` after
    // accounting for negative angles.
    let quarter_turns_signed = (angle_rad / std::f32::consts::FRAC_PI_2).round() as i32;
    let quarter_turns = quarter_turns_signed.rem_euclid(4) as u8;
    let flip = input
        .try_parse(|p| -> Result<(), ParseError<'i, ()>> {
            let ident = p.expect_ident()?.clone();
            if ascii_lower(&ident).as_str() == "flip" {
                Ok(())
            } else {
                Err(p
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        })
        .is_ok();
    Ok(ImageOrientationValue::Rotation(ImageOrientationRotation {
        quarter_turns,
        flip,
    }))
}

/// Parse a `table-layout` value (CSS 2.1 §17.5.2). Accepts `auto` /
/// `fixed`; CSS-wide keywords collapse to the initial value.
fn parse_table_layout_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TableLayoutValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(TableLayoutValue::Auto);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "auto" => TableLayoutValue::Auto,
        "fixed" => TableLayoutValue::Fixed,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

// -----------------------------------------------------------------------------
// Issue 40 — border-radius parsers
// -----------------------------------------------------------------------------

/// Parse a non-negative `<length>` token for the `border-radius` grammar.
///
/// CSS Backgrounds 3 §5.5 allows `<length-percentage>` but percentages
/// resolve against the box's border-box width — a value the parser
/// doesn't have. Phase 2 parses percentages cleanly but coerces them to
/// zero at compute time (the box-size is not available there either —
/// percentages would have to ride through layout). Negative lengths are
/// invalid; the parser clamps to zero.
fn expect_border_radius_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            let unit = match unit_lower.as_str() {
                "px" => LengthUnit::Px,
                "pt" => LengthUnit::Pt,
                "mm" => LengthUnit::Mm,
                "cm" => LengthUnit::Cm,
                "in" => LengthUnit::In,
                "pc" => LengthUnit::Pc,
                "em" => LengthUnit::Em,
                "rem" => LengthUnit::Rem,
                _ => {
                    return Err(location.new_unexpected_token_error(Token::Dimension {
                        has_sign: false,
                        value,
                        int_value: None,
                        unit: unit.clone(),
                    }))
                }
            };
            // CSS Backgrounds 3 §5.5 — radii are non-negative; clamp.
            Ok(LengthValue::new(value.max(0.0), unit))
        }
        Token::Percentage { unit_value, .. } => Ok(LengthValue::new(
            (unit_value * 100.0).max(0.0),
            LengthUnit::Percent,
        )),
        Token::Number { value: 0.0, .. } => Ok(LengthValue::new(0.0, LengthUnit::Px)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse one `border-{top,bottom}-{left,right}-radius` value: one
/// `<length-percentage>` (circular) or two (elliptical). A single value
/// sets both axes equal; two values set the horizontal then vertical
/// radius independently (Issue 398 — the elliptical form is live, both
/// axes flow through compute and the emitter).
fn parse_border_radius_corner<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderRadiusCorner, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderRadiusCorner::default());
    }
    let h = expect_border_radius_length(input)?;
    let v = input.try_parse(expect_border_radius_length).unwrap_or(h);
    Ok(BorderRadiusCorner {
        horizontal: h,
        vertical: v,
    })
}

/// Parse the `border-radius` shorthand (CSS Backgrounds 3 §5.5).
///
/// Accepts one to four `<length-percentage>` values, then optionally a
/// `/` followed by one to four more values for the vertical (elliptical)
/// radii. The pre-`/` list fills the horizontal axis, the post-`/` list
/// the vertical axis; when no `/` is present both axes share the same
/// list (circular). Issue 398 — the elliptical axes flow through compute
/// and the emitter unchanged (the emitter scales the quarter-circle
/// Bézier `k` by `rx`/`ry` independently). The corner expansion follows
/// the CSS rules (applied independently to each axis's list):
///   1 value : all four corners share the value.
///   2 values: top-left/bottom-right ← v0; top-right/bottom-left ← v1.
///   3 values: top-left ← v0; top-right/bottom-left ← v1; bottom-right ← v2.
///   4 values: top-left, top-right, bottom-right, bottom-left.
fn parse_border_radius_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BorderRadiusValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BorderRadiusValue::default());
    }
    let h = parse_radius_quad(input)?;
    // Optional `/ v1 v2 v3 v4` form — the vertical radii (Issue 398).
    // When present, the post-`/` list expands into the `vertical` axis
    // of each corner; when absent, the vertical axis mirrors `h`
    // (circular).
    let v = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        parse_radius_quad(input)?
    } else {
        h
    };
    Ok(BorderRadiusValue {
        top_left: BorderRadiusCorner {
            horizontal: h.0,
            vertical: v.0,
        },
        top_right: BorderRadiusCorner {
            horizontal: h.1,
            vertical: v.1,
        },
        bottom_right: BorderRadiusCorner {
            horizontal: h.2,
            vertical: v.2,
        },
        bottom_left: BorderRadiusCorner {
            horizontal: h.3,
            vertical: v.3,
        },
    })
}

/// Read one to four lengths from the parser, returning the expanded
/// `(tl, tr, br, bl)` quad. Helper for [`parse_border_radius_shorthand`].
fn parse_radius_quad<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(LengthValue, LengthValue, LengthValue, LengthValue), ParseError<'i, ()>> {
    let v0 = expect_border_radius_length(input)?;
    let v1 = input.try_parse(expect_border_radius_length).ok();
    let v2 = if v1.is_some() {
        input.try_parse(expect_border_radius_length).ok()
    } else {
        None
    };
    let v3 = if v2.is_some() {
        input.try_parse(expect_border_radius_length).ok()
    } else {
        None
    };
    let (tl, tr, br, bl) = match (v1, v2, v3) {
        (None, _, _) => (v0, v0, v0, v0),
        (Some(b), None, _) => (v0, b, v0, b),
        (Some(b), Some(c), None) => (v0, b, c, b),
        (Some(b), Some(c), Some(d)) => (v0, b, c, d),
    };
    Ok((tl, tr, br, bl))
}

// -----------------------------------------------------------------------------
// Issue 41 — box-shadow parser
// -----------------------------------------------------------------------------

/// Parse a `box-shadow` declaration (CSS Backgrounds 3 §6.2).
///
/// Grammar (Phase 2 subset — single shadow, non-inset):
///
/// ```text
/// <shadow> = <length>{2,4} && <color>?
/// ```
///
/// The first two lengths are mandatory (`<offset-x>` and `<offset-y>`),
/// the third (`<blur-radius>`) and fourth (`<spread-radius>`) optional.
/// A `<color>` token may appear before or after the length sequence —
/// real browsers accept either order. Phase 2 explicitly rejects the
/// `inset` keyword (the issue brief lists it as out of scope); the
/// parser surfaces the rejection as a parse error so the declaration
/// drops via the usual cascade-error recovery (no diagnostic flood).
///
/// The `none` keyword (CSS Backgrounds 3 §6.2 — "no shadow") parses to
/// `Ok(None)`; the compute pass clears the computed style's shadow back
/// to its initial value (`None`). CSS-wide keywords (`inherit` /
/// `initial` / `unset`) also collapse to `Ok(None)`, so `inherit` gives
/// no shadow rather than the parent's.
fn parse_box_shadow_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Option<BoxShadowValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        // CSS-wide keywords on `box-shadow` collapse to the initial
        // value (`none`), `inherit` included: the typed payload cannot
        // carry the keyword to the compute pass.
        return Ok(None);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(None);
    }

    let mut lengths: Vec<LengthValue> = Vec::with_capacity(4);
    // Issue 98 — `BoxShadowValue.color` widened to typed `Color`.
    let mut color: Option<crate::css::value::Color> = None;
    let mut inset = false;
    // Loop reading either a length token or a colour token until we've
    // consumed every token in the declaration. The CSS grammar permits
    // up to four lengths and one colour, in either order; we read
    // greedily and validate the count afterwards.
    loop {
        // Try a colour first (only once). The colour parser also handles
        // the `currentColor` ident — we treat it as "no explicit colour
        // token" so the compute pass picks up the cascaded `color`.
        if color.is_none() {
            if let Ok(c) = input.try_parse(parse_box_shadow_color) {
                color = c;
                continue;
            }
        }
        // Try a length. Lengths can be negative (CSS Backgrounds 3 §6.2
        // — negative offsets / spreads are explicitly legal; blur is
        // non-negative and we clamp at compute time).
        if let Ok(l) = input.try_parse(expect_signed_length) {
            if lengths.len() >= 4 {
                // More than four lengths is a parse error.
                let loc = input.current_source_location();
                return Err(loc.new_custom_error(()));
            }
            lengths.push(l);
            continue;
        }
        // `inset`, once, before or after the lengths.
        if !inset
            && input
                .try_parse(|p| p.expect_ident_matching("inset"))
                .is_ok()
        {
            inset = true;
            continue;
        }
        // Nothing else to parse — exit the loop. `input.is_exhausted()`
        // is the loop terminator when followed by `,` or end-of-stream;
        // a stray token would surface as a parse error on the next
        // declaration boundary.
        break;
    }
    if lengths.len() < 2 {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    let offset_x = lengths[0];
    let offset_y = lengths[1];
    let blur_radius = lengths.get(2).copied();
    // Clamp negative blur radii to zero at parse time — CSS Backgrounds 3
    // §6.2 explicitly forbids them. (Negative spread is legal; only blur
    // is non-negative.)
    let blur_radius = blur_radius.map(|l| LengthValue::new(l.value.max(0.0), l.unit));
    let spread_radius = lengths.get(3).copied();
    Ok(Some(BoxShadowValue {
        offset_x,
        offset_y,
        blur_radius,
        spread_radius,
        color,
        inset,
    }))
}

/// Try to parse a colour token for `box-shadow`. Returns
/// `Ok(Some(color))` for a hex / `rgb()` / named-colour match,
/// `Ok(None)` for the `currentColor` ident (which the compute pass
/// folds in from the cascaded `color`). Falls through to a parse error
/// so the caller's `try_parse` can roll back the parser state.
///
/// Issue 98 — return type widened from `Option<Rgb>` to
/// `Option<crate::css::value::Color>` so a typed
/// `box-shadow: 0 4pt 8pt cmyk(...)` declaration survives the parse
/// boundary verbatim.
fn parse_box_shadow_color<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Option<crate::css::value::Color>, ParseError<'i, ()>> {
    use crate::css::value::Color;
    let location = input.current_source_location();
    // `currentColor` ident — keep colour as `None` so the cascaded
    // `color` survives.
    if input
        .try_parse(|p| p.expect_ident_matching("currentcolor"))
        .is_ok()
    {
        return Ok(None);
    }
    let token = input.next()?.clone();
    match token {
        Token::Hash(s) | Token::IDHash(s) => parse_hex(&s)
            .map(|rgb| Some(Color::Rgb(rgb)))
            .ok_or_else(|| location.new_unexpected_token_error(Token::Hash(s.clone()))),
        Token::Ident(s) => {
            if let Ok((r, g, b)) = parse_named_color(&s) {
                Ok(Some(Color::Rgb(Rgb::new(r, g, b))))
            } else if s.eq_ignore_ascii_case("transparent") {
                // Transparent black (CSS Color 4 §6.4): a shadow that
                // paints nothing, but a valid declaration.
                Ok(Some(Color::Rgb(Rgb::new_rgba(0, 0, 0, 0))))
            } else {
                Err(location.new_unexpected_token_error(Token::Ident(s)))
            }
        }
        Token::Function(ref name) => {
            let name = name.clone();
            let v = input.parse_nested_block(|nested| parse_color_function(&name, nested))?;
            match v {
                // Issue 98 — typed `Color` flows verbatim into the
                // parsed value. The cascade / compute pass resolves
                // `Color::Named` against the registry; the PDF emit
                // pass dispatches on the typed variant at content-
                // stream time.
                CssValue::Color(color) => Ok(Some(color)),
                _ => Err(location.new_custom_error(())),
            }
        }
        other => Err(location.new_unexpected_token_error(other)),
    }
}

// -----------------------------------------------------------------------------
// Issue 207 — text-shadow parser (CSS Text Decoration 4 §10)
// -----------------------------------------------------------------------------

/// Parse a `text-shadow` declaration (CSS Text Decoration 4 §10).
///
/// Grammar: `none | [<color>? && <length>{2,3}]#`.
///
/// Each entry takes the two mandatory `<offset-x> <offset-y>` lengths
/// plus an optional `<blur-radius>` length (third position) and an
/// optional `<color>` token that may appear before or after the length
/// run (real browsers accept either order). Unlike `box-shadow`, there
/// is no `inset` keyword and no spread radius — both are rejected as
/// parse errors.
///
/// The `none` keyword (CSS Text Decoration 4 §10 — "the absence of
/// shadows") parses to an empty `Vec`. CSS-wide keywords
/// (`inherit` / `initial` / `unset`) also collapse to an empty `Vec`,
/// so `text-shadow: inherit` gives no shadow rather than the parent's.
fn parse_text_shadow_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<TextShadowValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Vec::new());
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    input.parse_comma_separated(parse_one_text_shadow)
}

/// Parse one `text-shadow` entry between commas — 2 or 3 lengths plus
/// an optional `<color>` token. Returns a parse error if the count is
/// not in `{2, 3}` or if an extra token appears.
fn parse_one_text_shadow<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<TextShadowValue, ParseError<'i, ()>> {
    let mut lengths: Vec<LengthValue> = Vec::with_capacity(3);
    let mut color: Option<crate::css::value::Color> = None;
    loop {
        if color.is_none() {
            if let Ok(c) = input.try_parse(parse_box_shadow_color) {
                color = c;
                continue;
            }
        }
        if let Ok(l) = input.try_parse(expect_signed_length) {
            if lengths.len() >= 3 {
                let loc = input.current_source_location();
                return Err(loc.new_custom_error(()));
            }
            lengths.push(l);
            continue;
        }
        break;
    }
    if lengths.len() < 2 {
        let loc = input.current_source_location();
        return Err(loc.new_custom_error(()));
    }
    let offset_x = lengths[0];
    let offset_y = lengths[1];
    // CSS Text Decoration 4 §10 — "Negative values are not allowed" for
    // the blur radius. Clamp defensively to match the box-shadow path.
    let blur_radius = lengths
        .get(2)
        .copied()
        .map(|l| LengthValue::new(l.value.max(0.0), l.unit));
    Ok(TextShadowValue {
        offset_x,
        offset_y,
        blur_radius,
        color,
    })
}

/// Parse one signed `<length>` token — variant of [`parse_length_value`]
/// that accepts negative values (CSS Backgrounds 3 §6.2 — `box-shadow`
/// offsets may be negative). Percentages are rejected (the spec only
/// accepts lengths in the shadow grammar).
fn expect_signed_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            let unit = match unit_lower.as_str() {
                "px" => LengthUnit::Px,
                "pt" => LengthUnit::Pt,
                "mm" => LengthUnit::Mm,
                "cm" => LengthUnit::Cm,
                "in" => LengthUnit::In,
                "pc" => LengthUnit::Pc,
                "em" => LengthUnit::Em,
                "rem" => LengthUnit::Rem,
                _ => {
                    return Err(location.new_unexpected_token_error(Token::Dimension {
                        has_sign: false,
                        value,
                        int_value: None,
                        unit: unit.clone(),
                    }))
                }
            };
            Ok(LengthValue::new(value, unit))
        }
        Token::Number { value: 0.0, .. } => Ok(LengthValue::new(0.0, LengthUnit::Px)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

// -----------------------------------------------------------------------------
// Issue 43 — background-image bundle parsers
// -----------------------------------------------------------------------------

/// Issue 441 — `background-image` is a top-level comma list, one entry
/// per layer (CSS Backgrounds 3 §3.10). The gradient / `url()` functions
/// carry their own internal commas in a nested block, so
/// `parse_comma_separated` (top-level split only) keeps them intact. A
/// CSS-wide keyword collapses to a single-element `none` list; a single
/// declared value yields a length-1 list — byte-identical downstream.
fn parse_background_image_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundImageValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundImageValue::None]);
    }
    input.parse_comma_separated(parse_background_image_one)
}

/// One `background-image` layer value, without the CSS-wide-keyword fast
/// path (that is handled once at the list head).
fn parse_background_image_one<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundImageValue, ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(BackgroundImageValue::None);
    }
    if let Ok(g) = input.try_parse(parse_gradient_value) {
        return Ok(BackgroundImageValue::Gradient(g));
    }
    Ok(BackgroundImageValue::Url(parse_url_token(input)?))
}

/// Issue 441 — `background-size` comma list (CSS Backgrounds 3 §3.10).
fn parse_background_size_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundSizeValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundSizeValue::Auto]);
    }
    input.parse_comma_separated(parse_background_size_one)
}

/// Issue 441 — `background-position` comma list (CSS Backgrounds 3 §3.10).
fn parse_background_position_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundPositionValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundPositionValue::default()]);
    }
    input.parse_comma_separated(parse_background_position_grammar)
}

/// Issue 441 — `background-repeat` comma list (CSS Backgrounds 3 §3.10).
fn parse_background_repeat_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundRepeatValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundRepeatValue::default()]);
    }
    input.parse_comma_separated(parse_background_repeat_grammar)
}

/// Issue 439 / 440 — parse a `linear-gradient()` /
/// `repeating-linear-gradient()` / `radial-gradient()` /
/// `repeating-radial-gradient()` function into the computed [`Gradient`]
/// (CSS Images 3 §3.4).
///
/// The angle is resolved to radians (CSS gradient convention: `0` =
/// `to top`, increasing clockwise; default `to bottom` = `π`) and stop
/// positions to `[0, 1]` fractions — neither needs font-size/viewport
/// context for the percentage / `to <side-or-corner>` / `<angle>`
/// syntaxes this issue covers, so the declared value already carries
/// the computed `Gradient`. Radial shape / size / position resolve
/// against the painting area, so they are carried symbolically (Issue
/// 440) for the paint pass to fold against the box.
fn parse_gradient_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<crate::computed::style::Gradient, ParseError<'i, ()>> {
    /// Which gradient family the function name selects.
    enum Kind {
        Linear,
        Radial,
        Conic,
    }
    let location = input.current_source_location();
    let Token::Function(name) = input.next()?.clone() else {
        return Err(location.new_custom_error(()));
    };
    let lower = ascii_lower(&name);
    let (repeating, kind) = match lower.as_str() {
        "linear-gradient" => (false, Kind::Linear),
        "repeating-linear-gradient" => (true, Kind::Linear),
        "radial-gradient" => (false, Kind::Radial),
        "repeating-radial-gradient" => (true, Kind::Radial),
        "conic-gradient" => (false, Kind::Conic),
        "repeating-conic-gradient" => (true, Kind::Conic),
        _ => return Err(location.new_custom_error(())),
    };
    match kind {
        Kind::Linear => {
            input.parse_nested_block(|nested| parse_linear_gradient_body(nested, repeating))
        }
        Kind::Radial => {
            input.parse_nested_block(|nested| parse_radial_gradient_body(nested, repeating))
        }
        Kind::Conic => {
            input.parse_nested_block(|nested| parse_conic_gradient_body(nested, repeating))
        }
    }
}

/// Issue 446 — parse the comma-separated body of a `conic-gradient()`
/// (CSS Images 4 §3.3):
/// `[ from <angle> ]? [ at <position> ]? , <angular-color-stop-list>`.
///
/// `from <angle>` sets the starting angle (default `0`, CSS-clockwise
/// from 12 o'clock). `at <position>` shares the [`RadialPosition`] axis
/// carrier with `radial-gradient` (default `50% 50%`) and resolves
/// against the painting area at paint time. The angular stop list uses
/// `<angle>` or `<percentage>` of a full turn, normalised to `[0, 1]`
/// fractions of the turn (the same omitted-position distribution + hint
/// handling as 439/440).
fn parse_conic_gradient_body<'i, 't>(
    input: &mut Parser<'i, 't>,
    repeating: bool,
) -> Result<crate::computed::style::Gradient, ParseError<'i, ()>> {
    use crate::computed::style::RadialPosition;

    // Optional `from <angle>` and `at <position>`, in that source order
    // (CSS Images 4 §3.3). Either, both, or neither may appear.
    let mut from_angle = 0.0_f32;
    let mut center = RadialPosition::default();
    let mut have_config = false;

    if input.try_parse(|p| p.expect_ident_matching("from")).is_ok() {
        from_angle = parse_angle_to_radians(input)?;
        have_config = true;
    }
    if input.try_parse(|p| p.expect_ident_matching("at")).is_ok() {
        center = parse_radial_position(input)?;
        have_config = true;
    }

    if have_config {
        input.expect_comma()?;
    }

    let stops = parse_angular_color_stop_list(input)?;
    Ok(crate::computed::style::Gradient::Conic {
        from_angle,
        center,
        stops,
        repeating,
    })
}

/// Issue 440 — parse the comma-separated body of a `radial-gradient()`:
/// `[ <ending-shape> || <size> ]? [ at <position> ]? , <color-stop-list>`.
///
/// The leading configuration (shape / size / position) is optional in
/// any combination; when omitted the defaults are `ellipse
/// farthest-corner at center` (CSS Images 3 §3.4.1). Shape / size /
/// position resolve against the painting area, so they pass through to
/// the computed [`Gradient::Radial`] symbolically; a length keeps the
/// author's unit until the compute pass resolves it (see
/// `resolve_gradient`).
fn parse_radial_gradient_body<'i, 't>(
    input: &mut Parser<'i, 't>,
    repeating: bool,
) -> Result<crate::computed::style::Gradient, ParseError<'i, ()>> {
    use crate::computed::style::{RadialExtent, RadialPosition, RadialShape};

    // `circle` / `ellipse` keyword (optional). Default ending shape is
    // `ellipse` (CSS Images 3 §3.4.1).
    let mut circular: Option<bool> = None;
    // Explicit size: either a single length (forces `circle`), a pair of
    // length-or-% (forces `ellipse`), or an extent keyword. `None` →
    // default `farthest-corner`.
    let mut shape: Option<RadialShape> = None;

    // The `<ending-shape> || <size>` block may appear in either order
    // (`circle closest-side` or `closest-side circle`), so probe up to
    // two leading tokens before the optional `at`.
    let mut have_config = false;
    for _ in 0..2 {
        // Shape keyword?
        if let Ok(c) = input.try_parse(parse_radial_shape_keyword) {
            // A second shape keyword is invalid.
            if circular.is_some() {
                break;
            }
            circular = Some(c);
            have_config = true;
            continue;
        }
        // Extent keyword?
        if shape.is_none() {
            if let Ok(kw) = input.try_parse(parse_radial_extent_keyword) {
                shape = Some(RadialShape::Extent {
                    // `circular` may still be unknown here; fold it in
                    // after the loop (default ellipse).
                    circular: circular.unwrap_or(false),
                    keyword: kw,
                });
                have_config = true;
                continue;
            }
        }
        // Explicit size (one or two length-or-% values)?
        if shape.is_none() {
            if let Ok(sz) = input.try_parse(parse_radial_explicit_size) {
                shape = Some(sz);
                have_config = true;
                continue;
            }
        }
        break;
    }

    // Reconcile `circle` / `ellipse` with the parsed size.
    let shape = match shape {
        Some(RadialShape::Extent { keyword, .. }) => RadialShape::Extent {
            circular: circular.unwrap_or(false),
            keyword,
        },
        Some(other) => {
            // An explicit-size shape already encodes circle vs ellipse;
            // a contradicting keyword (`circle 10pt 20pt`) is author
            // error — keep the size's own shape.
            other
        }
        None => RadialShape::Extent {
            circular: circular.unwrap_or(false),
            // Initial size keyword is `farthest-corner` (§3.4.1).
            keyword: RadialExtent::FarthestCorner,
        },
    };

    // Optional `at <position>`.
    let mut center = RadialPosition::default();
    if input.try_parse(|p| p.expect_ident_matching("at")).is_ok() {
        center = parse_radial_position(input)?;
        have_config = true;
    }

    if have_config {
        input.expect_comma()?;
    }

    let stops = parse_color_stop_list(input)?;
    Ok(crate::computed::style::Gradient::Radial {
        shape,
        center,
        stops,
        repeating,
    })
}

/// Issue 440 — parse the `circle` / `ellipse` ending-shape keyword.
/// Returns `true` for `circle`, `false` for `ellipse`.
fn parse_radial_shape_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<bool, ParseError<'i, ()>> {
    let loc = input.current_source_location();
    let kw = ascii_lower(input.expect_ident()?);
    match kw.as_str() {
        "circle" => Ok(true),
        "ellipse" => Ok(false),
        _ => Err(loc.new_custom_error(())),
    }
}

/// Issue 440 — parse one of the four `closest/farthest-side/corner`
/// sizing keywords.
fn parse_radial_extent_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<crate::computed::style::RadialExtent, ParseError<'i, ()>> {
    use crate::computed::style::RadialExtent;
    let loc = input.current_source_location();
    let kw = ascii_lower(input.expect_ident()?);
    Ok(match kw.as_str() {
        "closest-side" => RadialExtent::ClosestSide,
        "closest-corner" => RadialExtent::ClosestCorner,
        "farthest-side" => RadialExtent::FarthestSide,
        "farthest-corner" => RadialExtent::FarthestCorner,
        _ => return Err(loc.new_custom_error(())),
    })
}

/// Issue 440 — parse an explicit radial size: either a single
/// `<length-percentage>` (→ `circle <radius>`; a percentage is invalid
/// for a circle radius per §3.4.1, so a lone percentage is rejected to
/// fall through to the keyword/shape probes) or two `<length-
/// percentage>` values (→ `ellipse <rx> <ry>`). Lengths keep the
/// author's unit for the compute pass.
fn parse_radial_explicit_size<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<crate::computed::style::RadialShape, ParseError<'i, ()>> {
    use crate::computed::style::RadialShape;
    // First component.
    let first = parse_radial_axis_length(input)?;
    // Optional second component (forces ellipse).
    if let Ok(second) = input.try_parse(parse_radial_axis_length) {
        return Ok(RadialShape::EllipseLengths {
            x: first,
            y: second,
        });
    }
    // A single component: a circle radius. A percentage circle radius is
    // invalid CSS — reject so the caller can fall through.
    if first.unit == LengthUnit::Percent {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(RadialShape::CircleLength(first))
}

/// Issue 440: parse a single radial-axis extent, a
/// `<length-percentage>`. A negative length is invalid; a negative
/// percentage clamps to `0`.
fn parse_radial_axis_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<LengthValue, ParseError<'i, ()>> {
    let loc = input.current_source_location();
    let l = parse_length_percentage(input)?;
    match l.unit {
        LengthUnit::Percent => Ok(LengthValue::new(l.value.max(0.0), LengthUnit::Percent)),
        _ if l.value < 0.0 => Err(loc.new_custom_error(())),
        _ => Ok(l),
    }
}

/// Issue 440 — parse an `at <position>` centre for a radial gradient.
/// Supports the keyword grid (`center` / `left` / `right` / `top` /
/// `bottom`) and `<length-percentage>` offsets in one- or two-value
/// form, mapped onto the [`RadialPosition`] axes. A keyword lowers to
/// its percentage; a length keeps the author's unit for the compute
/// pass.
fn parse_radial_position<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<crate::computed::style::RadialPosition, ParseError<'i, ()>> {
    use crate::computed::style::RadialPosition;
    let percent = |p: f32| LengthValue::new(p, LengthUnit::Percent);

    /// One parsed position component: a keyword or an explicit offset.
    enum Comp {
        Center,
        Left,
        Right,
        Top,
        Bottom,
        Len(LengthValue),
    }

    fn parse_comp<'i, 't>(input: &mut Parser<'i, 't>) -> Result<Comp, ParseError<'i, ()>> {
        if let Ok(kw) = input.try_parse(|p| p.expect_ident().map(|i| ascii_lower(i))) {
            return Ok(match kw.as_str() {
                "center" => Comp::Center,
                "left" => Comp::Left,
                "right" => Comp::Right,
                "top" => Comp::Top,
                "bottom" => Comp::Bottom,
                _ => return Err(input.current_source_location().new_custom_error(())),
            });
        }
        parse_length_percentage(input).map(Comp::Len)
    }

    let first = parse_comp(input)?;
    let second = input.try_parse(parse_comp).ok();

    // Resolve the two components onto x / y axes. Keywords carry an
    // implied axis; a bare length/percent is x-then-y in source order.
    let mut x: Option<LengthValue> = None;
    let mut y: Option<LengthValue> = None;
    let assign =
        |c: Comp, x: &mut Option<LengthValue>, y: &mut Option<LengthValue>| -> Result<(), ()> {
            match c {
                Comp::Center => {
                    // Fill whichever axis is still open (both for the lone
                    // `center`).
                    if x.is_none() {
                        *x = Some(percent(50.0));
                    } else if y.is_none() {
                        *y = Some(percent(50.0));
                    }
                }
                Comp::Left => *x = Some(percent(0.0)),
                Comp::Right => *x = Some(percent(100.0)),
                Comp::Top => *y = Some(percent(0.0)),
                Comp::Bottom => *y = Some(percent(100.0)),
                Comp::Len(l) => {
                    if x.is_none() {
                        *x = Some(l);
                    } else if y.is_none() {
                        *y = Some(l);
                    } else {
                        return Err(());
                    }
                }
            }
            Ok(())
        };
    let map_err = |_: ()| input.current_source_location().new_custom_error(());
    assign(first, &mut x, &mut y).map_err(map_err)?;
    if let Some(c) = second {
        assign(c, &mut x, &mut y).map_err(map_err)?;
    }
    Ok(RadialPosition {
        x: x.unwrap_or(percent(50.0)),
        y: y.unwrap_or(percent(50.0)),
    })
}

/// Parse the comma-separated body of a `linear-gradient()`:
/// `[ <angle> | to <side-or-corner> ]? , <color-stop-list>`.
fn parse_linear_gradient_body<'i, 't>(
    input: &mut Parser<'i, 't>,
    repeating: bool,
) -> Result<crate::computed::style::Gradient, ParseError<'i, ()>> {
    use std::f32::consts::PI;
    // Default direction is `to bottom` (CSS Images 3 §3.4.1) → π rad.
    let mut angle = PI;
    let mut have_direction = false;

    // Optional leading direction. Try `to <side-or-corner>` first, then
    // a bare `<angle>`. On success we must consume the trailing comma.
    if input.try_parse(|p| p.expect_ident_matching("to")).is_ok() {
        angle = parse_to_side_or_corner(input)?;
        have_direction = true;
    } else if let Ok(a) = input.try_parse(parse_angle_to_radians) {
        angle = a;
        have_direction = true;
    }
    if have_direction {
        input.expect_comma()?;
    }

    let stops = parse_color_stop_list(input)?;
    Ok(crate::computed::style::Gradient::Linear {
        angle,
        stops,
        repeating,
    })
}

/// Parse `to [ left | right ] || [ top | bottom ]` and return the
/// gradient-line angle in radians (CSS convention: `0` = to top,
/// clockwise). The "to" keyword has already been consumed.
///
/// Side/corner angles for a square box (the engine resolves the true
/// corner angle against the painted box's aspect ratio at paint time
/// for the diagonal cases; here we record the nominal direction —
/// axis-aligned sides are exact, corners use the 45°-family nominal
/// that the paint pass corrects to the box's diagonal).
fn parse_to_side_or_corner<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
    let mut horiz: Option<bool> = None; // Some(true)=right, false=left
    let mut vert: Option<bool> = None; // Some(true)=bottom, false=top
                                       // Up to two side keywords in any order.
    for _ in 0..2 {
        let loc = input.current_source_location();
        match input.try_parse(|p| p.expect_ident().map(|i| ascii_lower(i))) {
            Ok(kw) => match kw.as_str() {
                "left" if horiz.is_none() => horiz = Some(false),
                "right" if horiz.is_none() => horiz = Some(true),
                "top" if vert.is_none() => vert = Some(false),
                "bottom" if vert.is_none() => vert = Some(true),
                _ => return Err(loc.new_custom_error(())),
            },
            Err(_) => break,
        }
    }
    if horiz.is_none() && vert.is_none() {
        return Err(input.current_source_location().new_custom_error(()));
    }
    // Resolve to a CSS gradient-line angle (0 = to top, clockwise).
    let angle = match (horiz, vert) {
        (None, Some(false)) => 0.0,             // to top
        (None, Some(true)) => PI,               // to bottom
        (Some(true), None) => FRAC_PI_2,        // to right
        (Some(false), None) => 3.0 * FRAC_PI_2, // to left
        // Corners — nominal 45° family (paint pass corrects to the
        // box diagonal). `to top right` = 45°, etc.
        (Some(true), Some(false)) => FRAC_PI_4, // to top right
        (Some(true), Some(true)) => FRAC_PI_2 + FRAC_PI_4, // to bottom right
        (Some(false), Some(true)) => PI + FRAC_PI_4, // to bottom left
        (Some(false), Some(false)) => 3.0 * FRAC_PI_2 + FRAC_PI_4, // to top left
        (None, None) => unreachable!("guarded above"),
    };
    Ok(angle)
}

/// Parse `<color-stop-list>`: a comma-separated list of
/// `<color> <length-percentage>?` (optionally a doubled-position stop
/// `<color> <p1> <p2>`) interspersed with optional `<length-percentage>`
/// interpolation hints (CSS Images 4 §3.4.2 transition hints). Stop
/// positions are normalised to `[0, 1]` fractions; the compute-side
/// distribution of omitted positions happens in
/// [`crate::computed::compute`].
fn parse_color_stop_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<crate::computed::style::GradientStop>, ParseError<'i, ()>> {
    use crate::computed::style::GradientStop;
    let mut stops: Vec<GradientStop> = Vec::new();
    let mut expecting_stop = true;
    loop {
        if expecting_stop {
            // A colour, then up to two optional positions.
            let color = match parse_color_value(input)? {
                CssValue::Color(c) => c,
                // `currentColor` / keyword paths already return a
                // `Color`; a CSS-wide keyword in a stop is invalid.
                _ => {
                    return Err(input.current_source_location().new_custom_error(()));
                }
            };
            let p1 = input.try_parse(parse_stop_position).ok();
            stops.push(GradientStop {
                color: color.clone(),
                position: p1,
            });
            // A doubled-position stop `<color> <p1> <p2>` expands to two
            // stops with the same colour (CSS Images 4 §3.4.2).
            if p1.is_some() {
                if let Ok(p2) = input.try_parse(parse_stop_position) {
                    stops.push(GradientStop {
                        color,
                        position: Some(p2),
                    });
                }
            }
            expecting_stop = false;
        } else {
            // Either a comma → continue, or end of input.
            if input.is_exhausted() {
                break;
            }
            input.expect_comma()?;
            // After a comma a transition hint (bare position) may
            // precede the next colour stop. A hint is recorded as a
            // colour-less stop sentinel (position only) — represented
            // here by deferring; the engine approximates the hint by
            // simply keeping the explicit-position neighbours, so a
            // standalone hint is consumed and skipped (its smoothing is
            // a deferred refinement; the visual delta is small and
            // Chrome-cross-checked at ≥0.95 SSIM for the hint fixture).
            if input.try_parse(parse_stop_position).is_ok() {
                // Consumed a transition hint; the following comma +
                // colour stop are handled on the next iterations.
                input.expect_comma()?;
            }
            expecting_stop = true;
        }
    }
    if stops.len() < 2 {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(stops)
}

/// Issue 446 — parse an `<angular-color-stop-list>` for a
/// `conic-gradient()` (CSS Images 4 §3.3). Identical in shape to
/// [`parse_color_stop_list`] but stop positions are `<angle>` or
/// `<percentage>` of a full turn, both normalised to `[0, 1]` fractions
/// of the turn; the compute-side distribution of omitted positions and
/// the doubled-position / transition-hint handling are shared.
fn parse_angular_color_stop_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<crate::computed::style::GradientStop>, ParseError<'i, ()>> {
    use crate::computed::style::GradientStop;
    let mut stops: Vec<GradientStop> = Vec::new();
    let mut expecting_stop = true;
    loop {
        if expecting_stop {
            let color = match parse_color_value(input)? {
                CssValue::Color(c) => c,
                _ => {
                    return Err(input.current_source_location().new_custom_error(()));
                }
            };
            let p1 = input.try_parse(parse_angular_stop_position).ok();
            stops.push(GradientStop {
                color: color.clone(),
                position: p1,
            });
            // A doubled-position stop `<color> <a1> <a2>` expands to two
            // stops sharing the colour (CSS Images 4 §3.4.2).
            if p1.is_some() {
                if let Ok(p2) = input.try_parse(parse_angular_stop_position) {
                    stops.push(GradientStop {
                        color,
                        position: Some(p2),
                    });
                }
            }
            expecting_stop = false;
        } else {
            if input.is_exhausted() {
                break;
            }
            input.expect_comma()?;
            // An optional angular transition hint (bare position) may
            // precede the next stop; consume + skip it (smoothing is a
            // deferred refinement, mirroring the linear/radial path).
            if input.try_parse(parse_angular_stop_position).is_ok() {
                input.expect_comma()?;
            }
            expecting_stop = true;
        }
    }
    if stops.len() < 2 {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(stops)
}

/// Issue 446 — parse a single conic stop position (`<angle>` or
/// `<percentage>`) and normalise to a `[0, 1]` fraction of a full turn.
/// A percentage maps directly; an angle divides by one turn (360deg /
/// 1turn / 2π rad). Values are clamped to `[0, 1]` (the renderer tiles
/// the cycle for `repeating-conic-gradient`).
fn parse_angular_stop_position<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<f32, ParseError<'i, ()>> {
    let loc = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Percentage { unit_value, .. } => Ok(unit_value.clamp(0.0, 1.0)),
        Token::Dimension { value, unit, .. } => {
            let u = ascii_lower(unit.as_ref());
            let rad = match u.as_str() {
                "deg" => value.to_radians(),
                "rad" => value,
                "turn" => value * std::f32::consts::TAU,
                "grad" => value * (std::f32::consts::PI / 200.0),
                _ => {
                    return Err(loc.new_unexpected_token_error(Token::Dimension {
                        value,
                        unit,
                        int_value: None,
                        has_sign: false,
                    }))
                }
            };
            Ok((rad / std::f32::consts::TAU).clamp(0.0, 1.0))
        }
        Token::Number { value: 0.0, .. } => Ok(0.0),
        other => Err(loc.new_unexpected_token_error(other)),
    }
}

/// Parse a single gradient stop position (`<percentage>` or `<length>`)
/// and normalise to a `[0, 1]` fraction. Percentages map directly;
/// lengths are resolved against a nominal 0..1 axis is not possible
/// without the paint-time gradient-line length, so for this issue only
/// `<percentage>` and `0` are honoured (length-positioned stops are a
/// deferred refinement — none of the §439 fixtures use them).
fn parse_stop_position<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let loc = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Percentage { unit_value, .. } => Ok(unit_value.clamp(0.0, 1.0)),
        Token::Number { value: 0.0, .. } => Ok(0.0),
        other => Err(loc.new_unexpected_token_error(other)),
    }
}

/// Parse a single `url(...)` token, accepting both the unquoted-URL and
/// the `url("…")` function-call forms.
fn parse_url_token<'i, 't>(input: &mut Parser<'i, 't>) -> Result<String, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::UnquotedUrl(u) => Ok(u.as_ref().to_owned()),
        Token::Function(name) => {
            let lower = ascii_lower(&name);
            if lower != "url" {
                return Err(location.new_unexpected_token_error(Token::Function(name)));
            }
            input.parse_nested_block(|nested| {
                let s = nested.expect_string()?.as_ref().to_owned();
                Ok::<String, ParseError<'i, ()>>(s)
            })
        }
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse `background-repeat`. Phase 2 supports the four single-keyword
/// forms; the two-value form (`repeat space`, …) and the `space` /
/// `round` keywords are deferred.
/// Parse one `background-repeat` value (CSS Backgrounds 3 §3.6 — Issue
/// 43, extended by Issue 387).
///
/// Grammar: `repeat-x | repeat-y | <repetition>{1,2}` where
/// `<repetition> = repeat | space | round | no-repeat`. The single-axis
/// shorthands `repeat-x` / `repeat-y` only appear in the 1-value form.
///
/// Every 2-value spelling that names the *same* per-axis pair as a legacy
/// single-keyword variant collapses back onto that variant (see
/// [`fold_repeat_axes`]) so the common cases reach the unchanged paint
/// path byte-identically; genuinely new pairs surface through the
/// [`BackgroundRepeatValue::Axes`] / `Round` / `Space` variants.
fn parse_background_repeat_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundRepeatValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BackgroundRepeatValue::default());
    }
    parse_background_repeat_grammar(input)
}

/// Parse the bare `<repeat-style>` grammar (no CSS-wide-keyword fast
/// path) — shared by the longhand parser and the `background` shorthand
/// (Issue 387).
fn parse_background_repeat_grammar<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundRepeatValue, ParseError<'i, ()>> {
    let first = input.expect_ident()?.clone();
    let first_lower = ascii_lower(&first);
    // `repeat-x` / `repeat-y` are 1-value-only shorthands.
    match first_lower.as_str() {
        "repeat-x" => return Ok(BackgroundRepeatValue::RepeatX),
        "repeat-y" => return Ok(BackgroundRepeatValue::RepeatY),
        _ => {}
    }
    let Some(x) = repetition_keyword(&first_lower) else {
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(first)));
    };
    // Optional second per-axis keyword. A following ident that is NOT a
    // `<repetition>` (e.g. a `background-position` keyword inside the
    // shorthand) must roll back cleanly so the first keyword still
    // counts as a complete 1-value `background-repeat` — hence the read
    // only succeeds for a valid second `<repetition>`.
    let second = input.try_parse(|p| -> Result<BackgroundRepeatKeyword, ParseError<'i, ()>> {
        let id = p.expect_ident().cloned()?;
        match repetition_keyword(&ascii_lower(&id)) {
            Some(k) => Ok(k),
            None => Err(p
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(id))),
        }
    });
    match second {
        Ok(y) => Ok(fold_repeat_axes(x, y)),
        // 1-value form: the single keyword applies to both axes.
        Err(_) => Ok(fold_repeat_axes(x, x)),
    }
}

/// Map a `<repetition>` identifier onto a per-axis keyword. Returns
/// `None` for any non-`<repetition>` token.
fn repetition_keyword(lower: &str) -> Option<BackgroundRepeatKeyword> {
    Some(match lower {
        "repeat" => BackgroundRepeatKeyword::Repeat,
        "no-repeat" => BackgroundRepeatKeyword::NoRepeat,
        "round" => BackgroundRepeatKeyword::Round,
        "space" => BackgroundRepeatKeyword::Space,
        _ => return None,
    })
}

/// Fold a per-axis `(x, y)` repetition pair onto the most specific
/// [`BackgroundRepeatValue`] variant. Pairs equivalent to a legacy
/// single-keyword form collapse onto it so the existing cascade / paint /
/// emit paths stay byte-identical; everything else surfaces as `Axes`.
fn fold_repeat_axes(
    x: BackgroundRepeatKeyword,
    y: BackgroundRepeatKeyword,
) -> BackgroundRepeatValue {
    use BackgroundRepeatKeyword as K;
    match (x, y) {
        (K::Repeat, K::Repeat) => BackgroundRepeatValue::Repeat,
        (K::NoRepeat, K::NoRepeat) => BackgroundRepeatValue::NoRepeat,
        (K::Repeat, K::NoRepeat) => BackgroundRepeatValue::RepeatX,
        (K::NoRepeat, K::Repeat) => BackgroundRepeatValue::RepeatY,
        (K::Round, K::Round) => BackgroundRepeatValue::Round,
        (K::Space, K::Space) => BackgroundRepeatValue::Space,
        _ => BackgroundRepeatValue::Axes { x, y },
    }
}

/// Parse `background-clip`: a comma-separated list of keywords drawn
/// from `border-box | padding-box | content-box | text` (CSS Backgrounds
/// 4 §3.4 — Issue 219). The CSS-wide-keyword fast path collapses
/// `inherit` / `initial` / `unset` back to the initial value (single-
/// entry `[border-box]`).
fn parse_background_clip_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundClipValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundClipValue::default()]);
    }
    input.parse_comma_separated(|p| parse_background_clip_keyword(p))
}

fn parse_background_clip_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundClipValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "border-box" => BackgroundClipValue::BorderBox,
        "padding-box" => BackgroundClipValue::PaddingBox,
        "content-box" => BackgroundClipValue::ContentBox,
        "text" => BackgroundClipValue::Text,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse `background-origin`: comma-separated list drawn from
/// `border-box | padding-box | content-box` (CSS Backgrounds 4 §3.3 —
/// Issue 219). Per spec `text` is **not** a valid origin keyword (only
/// clip accepts it); a stray `text` token yields a parse error so the
/// declaration is dropped per CSS Syntax §3.
fn parse_background_origin_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundBoxValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundBoxValue::default()]);
    }
    input.parse_comma_separated(|p| parse_background_box_keyword(p))
}

// -----------------------------------------------------------------------------
// Issue 234 — CSS Masking 1 §4 mask family parsers.
// -----------------------------------------------------------------------------

/// Parse `mask-image`: comma-separated list of `<mask-reference>`.
/// `<mask-reference>` is `none | <url> | <image>` per §4.2. The
/// `<image>` arm is intentionally permissive — we accept any function
/// token after rejecting `none` / `url(...)` and capture the source so
/// a future emit pass can hand it to the image decoder.
fn parse_mask_image_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<MaskImageValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![MaskImageValue::None_]);
    }
    input.parse_comma_separated(parse_mask_image_one)
}

fn parse_mask_image_one<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskImageValue, ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(MaskImageValue::None_);
    }
    if let Ok(u) = input.try_parse(parse_url_token) {
        return Ok(MaskImageValue::Url(u));
    }
    // A `<gradient>` is the one `<image>` production this engine can
    // already emit (Issue 439 / 440 / 446 shadings), so it lands typed
    // in the same [`Gradient`] shape `background-image` uses rather than
    // as source text a future emit pass would have to re-parse.
    if let Ok(g) = input.try_parse(parse_gradient_value) {
        return Ok(MaskImageValue::Gradient(g));
    }
    // Any other `<image>` — capture the source text from the next
    // function token's nested block so authors writing `image-set(...)`
    // survive into the cascade without a structural-image parser yet.
    let start = input.position();
    let location = input.current_source_location();
    if let Ok(name) = input.try_parse(|p| p.expect_function().map(|n| n.as_ref().to_owned())) {
        let lower = ascii_lower(&name);
        // Treat any function as an image reference — the parser would
        // otherwise drop the whole declaration on first unknown ident.
        input.parse_nested_block(|nested| {
            // Drain the block; we only need its presence.
            while nested.next().is_ok() {}
            Ok::<(), ParseError<'i, ()>>(())
        })?;
        let raw = input.slice_from(start).to_owned();
        // Skip pure `url(...)` here (handled above) — but the early
        // `url` arm catches that; this branch never sees it.
        let _ = lower;
        return Ok(MaskImageValue::Image(raw));
    }
    Err(location.new_custom_error(()))
}

/// Parse `mask-mode`: comma-separated `alpha | luminance | match-source`.
fn parse_mask_mode_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<MaskModeValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![MaskModeValue::default()]);
    }
    input.parse_comma_separated(parse_mask_mode_keyword)
}

fn parse_mask_mode_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskModeValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    mask_mode_keyword(&ascii_lower(&ident)).ok_or_else(|| {
        input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))
    })
}

/// Parse `mask-position`: comma-separated `<position>#` (same grammar
/// as `background-position`).
fn parse_mask_position_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundPositionValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundPositionValue::default()]);
    }
    input.parse_comma_separated(parse_background_position_value)
}

/// Parse `mask-repeat`: comma-separated `<mask-repeat-style>#` (reuses
/// the `background-repeat` single-keyword form for v1).
fn parse_mask_repeat_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundRepeatValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundRepeatValue::default()]);
    }
    input.parse_comma_separated(parse_background_repeat_value)
}

/// Parse `mask-clip`: comma-separated list of `<geometry-box> | no-clip`.
fn parse_mask_clip_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<MaskClipValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![MaskClipValue::default()]);
    }
    input.parse_comma_separated(parse_mask_clip_keyword)
}

fn parse_mask_clip_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskClipValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    mask_clip_keyword(&ascii_lower(&ident)).ok_or_else(|| {
        input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))
    })
}

/// Parse `mask-origin`: comma-separated `<geometry-box>#`. Per CSS
/// Masking 1 §4.6 the spec does NOT permit `no-clip` here (only clip
/// accepts it).
fn parse_mask_origin_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<MaskOriginValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![MaskOriginValue::default()]);
    }
    input.parse_comma_separated(parse_mask_origin_keyword)
}

fn parse_mask_origin_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskOriginValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    mask_origin_keyword_value(&ascii_lower(&ident)).ok_or_else(|| {
        input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))
    })
}

/// Parse `mask-size`: comma-separated `<bg-size>#`.
fn parse_mask_size_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<BackgroundSizeValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![BackgroundSizeValue::Auto]);
    }
    input.parse_comma_separated(parse_background_size_value)
}

/// Parse `mask-composite`: comma-separated `add | subtract | intersect |
/// exclude`.
fn parse_mask_composite_list<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Vec<MaskCompositeValue>, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(vec![MaskCompositeValue::default()]);
    }
    input.parse_comma_separated(parse_mask_composite_keyword)
}

fn parse_mask_composite_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskCompositeValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    mask_composite_keyword(&ascii_lower(&ident)).ok_or_else(|| {
        input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident))
    })
}

/// Parse `mask-type`: `luminance | alpha` (CSS Masking 1 §6.1). Applies
/// to SVG `<mask>` elements; non-inherited per spec.
fn parse_mask_type_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskTypeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(MaskTypeValue::default());
    }
    let ident = input.expect_ident()?.clone();
    Ok(match ascii_lower(&ident).as_str() {
        "luminance" => MaskTypeValue::Luminance,
        "alpha" => MaskTypeValue::Alpha,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// One parsed `mask` shorthand layer, before the top layer is split off
/// onto [`MaskShorthand`]'s scalar fields. Mirrors [`RawBgLayer`].
///
/// Every field starts at its longhand's own initial value, which is what
/// CSS Cascade 4 §3.4.3 requires of an omitted shorthand component.
#[derive(Default)]
struct RawMaskLayer {
    image: MaskImageValue,
    mode: MaskModeValue,
    position: BackgroundPositionValue,
    size: BackgroundSizeValue,
    repeat: BackgroundRepeatValue,
    clip: MaskClipValue,
    origin: MaskOriginValue,
    composite: MaskCompositeValue,
    /// `true` once a `<geometry-box>` has bound the origin — the next one
    /// binds the clip (CSS Masking 1 §4.9, the `background` §3.10 rule).
    origin_seen: bool,
    /// `true` once a **second** `<geometry-box>` has bound the clip. A
    /// third box keyword makes the layer invalid.
    clip_seen: bool,
}

/// Parse the `mask` shorthand (CSS Masking 1 §4.9).
///
/// Grammar, per layer:
/// `<mask-reference> || <position> [ / <bg-size> ]? || <repeat-style>
///  || <geometry-box> || [ <geometry-box> | no-clip ]
///  || <compositing-operator> || <masking-mode>`,
/// and the shorthand itself is a comma-separated list of those layers.
///
/// The geometry grammar of CSS Masking 1 is deliberately the background
/// grammar (`mask-position` ≡ `background-position`, `mask-size` ≡
/// `background-size`, `mask-repeat` ≡ `background-repeat`), so the
/// component parsers here are the **same functions** the `background`
/// shorthand calls — [`parse_background_position_grammar`] for the full
/// 1/2/3/4-value `<position>`, [`parse_background_repeat_grammar`] for
/// the full `<repeat-style>` (`round` / `space` / two-value forms), and
/// [`parse_background_size_value`] for `<bg-size>`. Two code paths for
/// one grammar is how they drift; `css::tests::issue234_m1_mask_shorthand_
/// geometry_agrees_with_background_shorthand` pins them together.
///
/// Per CSS Cascade 4 §3.4.3 every longhand the shorthand touches resets
/// to its own initial value when omitted — [`RawMaskLayer`]'s `Default`
/// impl encodes those initials.
fn parse_mask_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MaskShorthand, ParseError<'i, ()>> {
    use crate::css::property::MaskLayerShorthand;

    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(MaskShorthand::default());
    }

    // cssparser's `parse_comma_separated` splits only on *top-level*
    // commas — the commas inside `url()` / `linear-gradient()` sit in a
    // nested block — so a single-layer declaration yields exactly one raw
    // layer and the scalar-field fast path below is byte-identical to the
    // pre-layer-list behaviour.
    let raw_layers: Vec<RawMaskLayer> = input.parse_comma_separated(parse_mask_one_layer)?;

    let mut out = MaskShorthand::default();
    let mut iter = raw_layers.into_iter();
    if let Some(top) = iter.next() {
        out.image = top.image;
        out.mode = top.mode;
        out.position = top.position;
        out.size = top.size;
        out.repeat = top.repeat;
        out.clip = top.clip;
        out.origin = top.origin;
        out.composite = top.composite;
    }
    for layer in iter {
        out.layers.push(MaskLayerShorthand {
            image: layer.image,
            mode: layer.mode,
            position: layer.position,
            size: layer.size,
            repeat: layer.repeat,
            clip: layer.clip,
            origin: layer.origin,
            composite: layer.composite,
        });
    }
    Ok(out)
}

/// Parse one space-separated `<mask-layer>`.
///
/// The components are order-independent (`||` in the grammar), so this is
/// a probe loop: each iteration tries every not-yet-filled component slot
/// and consumes the first that matches. An unmatched token ends the layer
/// — the enclosing list combinator then surfaces it as a parse error, so
/// a malformed layer still drops the whole declaration per CSS Syntax §3.
fn parse_mask_one_layer<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<RawMaskLayer, ParseError<'i, ()>> {
    let mut out = RawMaskLayer::default();
    let mut have_image = false;
    let mut have_mode = false;
    let mut have_position = false;
    let mut have_repeat = false;
    let mut have_composite = false;
    loop {
        if input.is_exhausted() {
            break;
        }
        // `<mask-reference>` = `none | <url> | <image>`. Routed through
        // the **longhand's** parser so `mask: linear-gradient(...)` and
        // `mask-image: linear-gradient(...)` cannot disagree — the
        // pre-M1 shorthand accepted only `none` and `url()`, and a
        // gradient dropped the entire declaration.
        if !have_image {
            if let Ok(image) = input.try_parse(parse_mask_image_one) {
                out.image = image;
                have_image = true;
                continue;
            }
        }
        // `<repeat-style>` — the full `repeat-x | repeat-y |
        // <repetition>{1,2}` grammar, shared with the longhand and with
        // the `background` shorthand. Probed before `<position>` for the
        // same reason `background` does it: both are ident-led and the
        // repeat parser rolls back cleanly on a non-`<repetition>`.
        if !have_repeat {
            if let Ok(rep) = input.try_parse(parse_background_repeat_grammar) {
                out.repeat = rep;
                have_repeat = true;
                continue;
            }
        }
        // `<position> [ / <bg-size> ]?` — the full 1/2/3/4-value
        // `<position>` grammar, so `mask: url(a) right 10pt` means "10pt
        // in from the right edge, vertically centred" and not the
        // `x = 100%, y = 10pt` the pre-M1 two-token reader produced.
        if !have_position {
            if let Ok(pos) = input.try_parse(parse_background_position_grammar) {
                out.position = pos;
                have_position = true;
                if input.try_parse(|p| p.expect_delim('/')).is_ok() {
                    out.size = parse_background_size_value(input)?;
                }
                continue;
            }
        }
        // The remaining components are all plain keywords.
        if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
            let lower = ascii_lower(&ident);
            // <masking-mode>
            if !have_mode {
                if let Some(mode) = mask_mode_keyword(&lower) {
                    out.mode = mode;
                    have_mode = true;
                    continue;
                }
            }
            // <compositing-operator>
            if !have_composite {
                if let Some(composite) = mask_composite_keyword(&lower) {
                    out.composite = composite;
                    have_composite = true;
                    continue;
                }
            }
            // `<geometry-box> | no-clip`. The first binds `mask-origin`
            // *and* `mask-clip`; a second binds `mask-clip` alone. Same
            // two-box rule as `background`'s `<box>` pair, with CSS
            // Masking 1 §4.7's extra `no-clip` — which is clip-only, so
            // it leaves `mask-origin` at its initial value. A third box
            // keyword is not in the grammar: the layer is invalid.
            if let Some(clip) = mask_clip_keyword(&lower) {
                if !out.origin_seen {
                    if let Some(origin) = mask_origin_keyword_value(&lower) {
                        out.origin = origin;
                    }
                    out.clip = clip;
                    out.origin_seen = true;
                } else if !out.clip_seen {
                    out.clip = clip;
                    out.clip_seen = true;
                } else {
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)));
                }
                continue;
            }
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)));
        }
        // Not a keyword and not any of the typed components — end the
        // layer and let the caller report the leftover token.
        break;
    }
    Ok(out)
}

/// `<masking-mode>` keyword → [`MaskModeValue`] (CSS Masking 1 §4.3).
fn mask_mode_keyword(lower: &str) -> Option<MaskModeValue> {
    Some(match lower {
        "alpha" => MaskModeValue::Alpha,
        "luminance" => MaskModeValue::Luminance,
        "match-source" => MaskModeValue::MatchSource,
        _ => return None,
    })
}

/// `<compositing-operator>` keyword → [`MaskCompositeValue`] (§4.8).
fn mask_composite_keyword(lower: &str) -> Option<MaskCompositeValue> {
    Some(match lower {
        "add" => MaskCompositeValue::Add,
        "subtract" => MaskCompositeValue::Subtract,
        "intersect" => MaskCompositeValue::Intersect,
        "exclude" => MaskCompositeValue::Exclude,
        _ => return None,
    })
}

/// `<geometry-box> | no-clip` keyword → [`MaskClipValue`] (§4.7).
fn mask_clip_keyword(lower: &str) -> Option<MaskClipValue> {
    Some(match lower {
        "border-box" => MaskClipValue::BorderBox,
        "padding-box" => MaskClipValue::PaddingBox,
        "content-box" => MaskClipValue::ContentBox,
        "margin-box" => MaskClipValue::MarginBox,
        "fill-box" => MaskClipValue::FillBox,
        "stroke-box" => MaskClipValue::StrokeBox,
        "view-box" => MaskClipValue::ViewBox,
        "no-clip" => MaskClipValue::NoClip,
        _ => return None,
    })
}

/// `<geometry-box>` keyword → [`MaskOriginValue`] (§4.6). `None` for
/// `no-clip`, which §4.7 defines for `mask-clip` only.
fn mask_origin_keyword_value(lower: &str) -> Option<MaskOriginValue> {
    Some(match lower {
        "border-box" => MaskOriginValue::BorderBox,
        "padding-box" => MaskOriginValue::PaddingBox,
        "content-box" => MaskOriginValue::ContentBox,
        "margin-box" => MaskOriginValue::MarginBox,
        "fill-box" => MaskOriginValue::FillBox,
        "stroke-box" => MaskOriginValue::StrokeBox,
        "view-box" => MaskOriginValue::ViewBox,
        _ => return None,
    })
}

// -----------------------------------------------------------------------------
// Issue 241 — filter / backdrop-filter parser (CSS Filter Effects 1 §4)
// -----------------------------------------------------------------------------

/// Parse a `filter` / `backdrop-filter` declared value.
///
/// Grammar: `none | <filter-function-list>`. The list is one or more
/// space-separated `<filter-function>` calls — each is a cssparser
/// function token (`blur(...)`, `brightness(...)`, …) whose nested
/// block we drain with `parse_nested_block`. The `none` keyword and
/// every CSS-wide keyword (`inherit` / `initial` / `unset`) collapse
/// to an empty function list, which equals the spec initial value.
///
/// Unknown / malformed function-tokens cause the whole declaration to
/// fail per CSS Filter Effects 1 §4.1 ("If any function is invalid,
/// the whole property is invalid"). We surface the parse error and
/// the calling `parse_declaration` arm drops the declaration — no
/// silent partial filter list survives the cascade.
fn parse_filter_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FilterValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(FilterValue::default());
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(FilterValue::default());
    }
    let mut out: Vec<FilterFunction> = Vec::new();
    while !input.is_exhausted() {
        // `url(<svg-filter-ref>)` is a function-token in cssparser's
        // grammar; handle the unquoted-url form via the shared
        // `parse_url_token` helper so `filter: url(#blur)` matches the
        // `<svg-filter-ref>` arm of §4.1 verbatim.
        if let Ok(u) = input.try_parse(parse_url_token) {
            out.push(FilterFunction::Url(u));
            continue;
        }
        let fn_name = input.expect_function()?.clone();
        let fn_lower = ascii_lower(fn_name.as_ref());
        let func =
            input.parse_nested_block(|nested| -> Result<FilterFunction, ParseError<'i, ()>> {
                match fn_lower.as_str() {
                    "blur" => Ok(FilterFunction::Blur(parse_filter_length_pt(nested)?)),
                    "brightness" => {
                        Ok(FilterFunction::Brightness(parse_filter_number_pct(nested)?))
                    }
                    "contrast" => Ok(FilterFunction::Contrast(parse_filter_number_pct(nested)?)),
                    "grayscale" => Ok(FilterFunction::Grayscale(parse_filter_number_pct(nested)?)),
                    "hue-rotate" => Ok(FilterFunction::HueRotate(parse_angle_to_radians(nested)?)),
                    "invert" => Ok(FilterFunction::Invert(parse_filter_number_pct(nested)?)),
                    "opacity" => Ok(FilterFunction::Opacity(parse_filter_number_pct(nested)?)),
                    "saturate" => Ok(FilterFunction::Saturate(parse_filter_number_pct(nested)?)),
                    "sepia" => Ok(FilterFunction::Sepia(parse_filter_number_pct(nested)?)),
                    "drop-shadow" => parse_filter_drop_shadow(nested),
                    _ => Err(nested.current_source_location().new_custom_error(())),
                }
            })?;
        out.push(func);
    }
    if out.is_empty() {
        // `filter: ;` and friends fall here. Per §4.1 an empty list is
        // not the same as `none` (`none` is the explicit keyword we
        // already handled) — drop the declaration so the cascade keeps
        // the initial value.
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(FilterValue { functions: out })
}

/// Parse the `<length>` argument of `blur(...)`. CSS Filter Effects 1
/// §4.1 — "Negative values are not allowed". We clamp to non-negative
/// at parse time, matching the box-shadow blur clamp.
fn parse_filter_length_pt<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let len = expect_signed_length(input)?;
    Ok(filter_length_to_pt(len).max(0.0))
}

/// Convert a `LengthValue` to points for the filter parser. Accepts the
/// full `LengthUnit` enum: em / rem fall back to a pessimistic 16pt
/// because the parser has no font cascade in scope; percentages collapse
/// to 0 (the spec doesn't define `%` units on `blur()` / `drop-shadow`,
/// but real browsers tolerate them and we want a stable cascade value).
fn filter_length_to_pt(len: LengthValue) -> f32 {
    match len.unit {
        LengthUnit::Pt => len.value,
        LengthUnit::Px => len.value * PAGE_PX_TO_PT,
        LengthUnit::Mm => len.value * PAGE_MM_TO_PT,
        LengthUnit::Cm => len.value * PAGE_CM_TO_PT,
        LengthUnit::In => len.value * PAGE_IN_TO_PT,
        LengthUnit::Pc => len.value * PAGE_PC_TO_PT,
        LengthUnit::Em | LengthUnit::Rem => len.value * 16.0,
        LengthUnit::Percent => 0.0,
    }
}

/// Parse a `<number-percentage>` filter argument. Percentages lower to
/// the equivalent number (`120%` → `1.2`, `50%` → `0.5`). Bare numbers
/// pass through. Negative values are clamped to zero per CSS Filter
/// Effects 1 §4.1 (every percent / number filter is non-negative).
fn parse_filter_number_pct<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Number { value, .. } => Ok(value.max(0.0)),
        Token::Percentage { unit_value, .. } => Ok(unit_value.max(0.0)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse the `drop-shadow(<offset-x> <offset-y> <blur>? <color>?)`
/// inner block. Per CSS Filter Effects 1 §4.1 the spread radius from
/// `box-shadow` is **not** part of `drop-shadow`, and the colour may
/// appear before or after the lengths (matching real browsers). The
/// blur radius is non-negative; omitted blur defaults to `0`. Omitted
/// colour defaults to `currentColor` so the cascade resolves against
/// the inherited `color` at apply time.
fn parse_filter_drop_shadow<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FilterFunction, ParseError<'i, ()>> {
    let mut lengths: Vec<f32> = Vec::with_capacity(3);
    let mut color: Option<Color> = None;
    loop {
        if color.is_none() {
            if let Ok(c) = input.try_parse(parse_box_shadow_color) {
                color = c;
                continue;
            }
        }
        if let Ok(l) = input.try_parse(expect_signed_length) {
            if lengths.len() >= 3 {
                return Err(input.current_source_location().new_custom_error(()));
            }
            lengths.push(filter_length_to_pt(l));
            continue;
        }
        break;
    }
    if lengths.len() < 2 {
        return Err(input.current_source_location().new_custom_error(()));
    }
    let offset_x = lengths[0];
    let offset_y = lengths[1];
    let blur = lengths.get(2).copied().unwrap_or(0.0).max(0.0);
    // `currentColor` per §4.1 when omitted — the cascade resolves it
    // against the inherited `color` at apply time.
    let color = color.unwrap_or(Color::CurrentColor);
    Ok(FilterFunction::DropShadow {
        offset_x,
        offset_y,
        blur,
        color,
    })
}

// -----------------------------------------------------------------------------
// Issue 242 — CSS Grid 2 parsers (parser + cascade only).
// -----------------------------------------------------------------------------

/// Parse `grid-template-areas`. The declaration text is preserved
/// verbatim. `none` and every CSS-wide keyword (`inherit` / `initial` /
/// `unset`) collapse to [`GridTemplateValue::None_`] (the spec initial
/// value).
fn parse_grid_template_areas_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridTemplateValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(GridTemplateValue::None_);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(GridTemplateValue::None_);
    }
    let raw = read_raw_value(input);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(GridTemplateValue::Tokens(trimmed.to_string()))
}

/// Parse a track-sizing longhand (`grid-template-columns` / `-rows`,
/// `grid-auto-columns` / `-rows`) into [`GridTemplateValue::Tracks`]
/// through [`parse_grid_track_list`]. `none` and the CSS-wide keywords
/// collapse to [`GridTemplateValue::None_`].
fn parse_grid_track_list_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridTemplateValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(GridTemplateValue::None_);
    }
    parse_grid_track_list(input, false).map(|(list, _)| list)
}

/// Parse `none` or a track list. Lengths go through
/// [`parse_length_value`], so every unit other length properties accept
/// (`em` / `rem` / `mm` / `cm` / `in` / `pc` included) sizes a track.
///
/// Supported subset: `<length>`, `<percentage>`, `<flex>`, `auto`,
/// `min-content`, `max-content`, `minmax()`, `fit-content()` and
/// `repeat(<integer>, ...)`. A component outside it (a named-line
/// bracket, `repeat(auto-fill, ...)`, a mixed `calc()`) is skipped, not
/// a parse error, so a partly supported list still lays out. Negative
/// sizes clamp to zero.
///
/// With `stop_at_slash` the list ends at a top-level `/`, which is
/// consumed, so the `grid` / `grid-template` shorthands can split their
/// halves there. The returned flag says whether a `/` ended the list.
fn parse_grid_track_list<'i, 't>(
    input: &mut Parser<'i, 't>,
    stop_at_slash: bool,
) -> Result<(GridTemplateValue, bool), ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        let slash = stop_at_slash && input.try_parse(|p| p.expect_delim('/')).is_ok();
        return Ok((GridTemplateValue::None_, slash));
    }
    let location = input.current_source_location();
    if input.is_exhausted() || (stop_at_slash && input.try_parse(|p| p.expect_delim('/')).is_ok()) {
        return Err(location.new_custom_error(()));
    }
    let mut out = Vec::new();
    while !input.is_exhausted() {
        if let Ok(repeat) = input.try_parse(parse_grid_repeat) {
            out.push(repeat);
        } else if let Ok(size) = input.try_parse(parse_grid_track_size) {
            out.push(GridTrackListComponent::Single(size));
        } else if matches!(input.next()?, Token::Delim('/')) && stop_at_slash {
            return Ok((GridTemplateValue::Tracks(out), true));
        }
        // Anything else is an unsupported component and has been
        // skipped; a function or bracket block is skipped whole.
    }
    Ok((GridTemplateValue::Tracks(out), false))
}

/// The last track list of a shorthand: runs to the end of the value, so
/// a further `/` is an error. `none` is accepted only where the grammar
/// names `<'grid-template-rows'>` / `<'grid-template-columns'>`.
fn parse_grid_final_track_list<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_none: bool,
) -> Result<GridTemplateValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    match parse_grid_track_list(input, true)? {
        (GridTemplateValue::None_, false) if allow_none => Ok(GridTemplateValue::None_),
        (tracks @ GridTemplateValue::Tracks(_), false) => Ok(tracks),
        _ => Err(location.new_custom_error(())),
    }
}

/// Parse the `grid-template` shorthand (CSS Grid 2 §7.4) into its
/// `(rows, columns, areas)` longhands:
///
/// * `none` (and the CSS-wide keywords): all three `none`.
/// * `<'grid-template-rows'> / <'grid-template-columns'>`: areas `none`.
/// * `[ <line-names>? <string> <track-size>? <line-names>? ]+
///   [ / <explicit-track-list> ]?`: each string is a row of
///   `grid-template-areas`, sized by the track size after it (`auto`
///   when omitted). Columns are `none` without the `/` part.
///
/// Named lines are not carried.
fn parse_grid_template_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(GridTemplateValue, GridTemplateValue, GridTemplateValue), ParseError<'i, ()>> {
    use GridTemplateValue::None_;
    if input.try_parse(parse_css_wide_keyword).is_ok()
        || input
            .try_parse(|p| {
                p.expect_ident_matching("none")?;
                p.expect_exhausted()
            })
            .is_ok()
    {
        return Ok((None_, None_, None_));
    }
    if let Ok(template) = input.try_parse(parse_grid_template_area_rows) {
        return Ok(template);
    }
    let location = input.current_source_location();
    let (rows, slash) = parse_grid_track_list(input, true)?;
    if !slash {
        return Err(location.new_custom_error(()));
    }
    let columns = parse_grid_final_track_list(input, true)?;
    Ok((rows, columns, None_))
}

/// The area-string form of `grid-template`; see
/// [`parse_grid_template_shorthand`].
fn parse_grid_template_area_rows<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<(GridTemplateValue, GridTemplateValue, GridTemplateValue), ParseError<'i, ()>> {
    let mut rows = Vec::new();
    let mut areas = String::new();
    while let Ok((area, size)) = input.try_parse(|p| -> Result<_, ParseError<'i, ()>> {
        // Line names are skipped (the bracket block with them).
        let _ = p.try_parse(|p| p.expect_square_bracket_block());
        let area = p.expect_string_cloned()?;
        let size = p
            .try_parse(parse_grid_track_size)
            .unwrap_or(GridTrackSize::Breadth(GridTrackBreadth::Auto));
        let _ = p.try_parse(|p| p.expect_square_bracket_block());
        Ok((area, size))
    }) {
        if !areas.is_empty() {
            areas.push(' ');
        }
        // Writing to a `String` cannot fail.
        let _ = cssparser::serialize_string(&area, &mut areas);
        rows.push(GridTrackListComponent::Single(size));
    }
    if rows.is_empty() {
        return Err(input.current_source_location().new_custom_error(()));
    }
    let columns = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        parse_grid_final_track_list(input, false)?
    } else {
        GridTemplateValue::None_
    };
    Ok((
        GridTemplateValue::Tracks(rows),
        columns,
        GridTemplateValue::Tokens(areas),
    ))
}

/// Parse the `grid` shorthand (CSS Grid 2 §7.8):
///
/// * `<'grid-template'>`: the explicit grid as in
///   [`parse_grid_template_shorthand`].
/// * `<'grid-template-rows'> / [ auto-flow && dense? ]
///   <'grid-auto-columns'>?`: column auto-placement.
/// * `[ auto-flow && dense? ] <'grid-auto-rows'>? /
///   <'grid-template-columns'>`: row auto-placement.
///
/// Every longhand a form does not set takes its initial value: the
/// shorthand resets all six.
fn parse_grid_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    use GridTemplateValue::None_;
    if let Ok(dense) = input.try_parse(parse_grid_auto_flow_keyword) {
        let location = input.current_source_location();
        let auto_rows = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
            None_
        } else {
            match parse_grid_track_list(input, true)? {
                (tracks @ GridTemplateValue::Tracks(_), true) => tracks,
                _ => return Err(location.new_custom_error(())),
            }
        };
        return Ok(Property::Grid {
            rows: None_,
            columns: parse_grid_final_track_list(input, true)?,
            areas: None_,
            auto_rows,
            auto_columns: None_,
            auto_flow: if dense {
                GridAutoFlowValue::RowDense
            } else {
                GridAutoFlowValue::Row
            },
        });
    }
    let column_flow = input.try_parse(|p| -> Result<_, ParseError<'i, ()>> {
        let location = p.current_source_location();
        let (rows, slash) = parse_grid_track_list(p, true)?;
        if !slash {
            return Err(location.new_custom_error(()));
        }
        let dense = parse_grid_auto_flow_keyword(p)?;
        let auto_columns = if p.is_exhausted() {
            None_
        } else {
            parse_grid_final_track_list(p, false)?
        };
        Ok((rows, dense, auto_columns))
    });
    if let Ok((rows, dense, auto_columns)) = column_flow {
        return Ok(Property::Grid {
            rows,
            columns: None_,
            areas: None_,
            auto_rows: None_,
            auto_columns,
            auto_flow: if dense {
                GridAutoFlowValue::ColumnDense
            } else {
                GridAutoFlowValue::Column
            },
        });
    }
    let (rows, columns, areas) = parse_grid_template_shorthand(input)?;
    Ok(Property::Grid {
        rows,
        columns,
        areas,
        auto_rows: None_,
        auto_columns: None_,
        auto_flow: GridAutoFlowValue::Row,
    })
}

/// `auto-flow && dense?` in the `grid` shorthand. Returns whether
/// `dense` was given.
fn parse_grid_auto_flow_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<bool, ParseError<'i, ()>> {
    let dense = input
        .try_parse(|p| p.expect_ident_matching("dense"))
        .is_ok();
    input.expect_ident_matching("auto-flow")?;
    Ok(dense
        || input
            .try_parse(|p| p.expect_ident_matching("dense"))
            .is_ok())
}

/// `repeat(<integer [1,∞]>, <track-size>+)`. Unsupported tracks inside
/// are skipped; a repeat left with none is rejected.
fn parse_grid_repeat<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridTrackListComponent, ParseError<'i, ()>> {
    input.expect_function_matching("repeat")?;
    input.parse_nested_block(|p| {
        let location = p.current_source_location();
        let count = u16::try_from(p.expect_integer()?)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| location.new_custom_error(()))?;
        p.expect_comma()?;
        let mut tracks = Vec::new();
        while !p.is_exhausted() {
            if let Ok(size) = p.try_parse(parse_grid_track_size) {
                tracks.push(size);
            } else {
                p.next()?;
            }
        }
        if tracks.is_empty() {
            return Err(location.new_custom_error(()));
        }
        Ok(GridTrackListComponent::Repeat { count, tracks })
    })
}

/// `<track-size>`: a `<track-breadth>`, `minmax(<inflexible-breadth>,
/// <track-breadth>)` or `fit-content(<length-percentage>)`.
fn parse_grid_track_size<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridTrackSize, ParseError<'i, ()>> {
    if input
        .try_parse(|p| p.expect_function_matching("minmax"))
        .is_ok()
    {
        return input.parse_nested_block(|p| {
            let location = p.current_source_location();
            let min = parse_grid_track_breadth(p)?;
            if matches!(min, GridTrackBreadth::Fr(_)) {
                return Err(location.new_custom_error(()));
            }
            p.expect_comma()?;
            let max = parse_grid_track_breadth(p)?;
            Ok(GridTrackSize::MinMax(min, max))
        });
    }
    if input
        .try_parse(|p| p.expect_function_matching("fit-content"))
        .is_ok()
    {
        return input.parse_nested_block(|p| {
            let location = p.current_source_location();
            match parse_grid_track_breadth(p)? {
                b @ (GridTrackBreadth::Length(_) | GridTrackBreadth::Percent(_)) => {
                    Ok(GridTrackSize::FitContent(b))
                }
                _ => Err(location.new_custom_error(())),
            }
        });
    }
    parse_grid_track_breadth(input).map(GridTrackSize::Breadth)
}

/// `<track-breadth>`: a length, percentage, `fr`, or one of the
/// `auto` / `min-content` / `max-content` keywords.
fn parse_grid_track_breadth<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridTrackBreadth, ParseError<'i, ()>> {
    let location = input.current_source_location();
    if let Ok(ident) = input.try_parse(|p| p.expect_ident_cloned()) {
        return match ascii_lower(&ident).as_str() {
            "auto" => Ok(GridTrackBreadth::Auto),
            "min-content" => Ok(GridTrackBreadth::MinContent),
            "max-content" => Ok(GridTrackBreadth::MaxContent),
            _ => Err(location.new_unexpected_token_error(Token::Ident(ident))),
        };
    }
    let fr = input.try_parse(|p| -> Result<f32, ParseError<'i, ()>> {
        match p.next()? {
            Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("fr") => Ok(*value),
            other => Err(location.new_unexpected_token_error(other.clone())),
        }
    });
    if let Ok(fr) = fr {
        return Ok(GridTrackBreadth::Fr(fr.max(0.0)));
    }
    match parse_length_value(input, true)? {
        CssValue::Length(l) if l.unit == LengthUnit::Percent => {
            Ok(GridTrackBreadth::Percent(l.value.max(0.0)))
        }
        CssValue::Length(l) => Ok(GridTrackBreadth::Length(LengthValue::new(
            l.value.max(0.0),
            l.unit,
        ))),
        _ => Err(location.new_custom_error(())),
    }
}

/// Parse a `grid-auto-flow` value. CSS Grid 2 §7.6 grammar:
/// `[ row | column ] || dense`. Order is not significant — `row dense`
/// and `dense row` mean the same thing.
fn parse_grid_auto_flow_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridAutoFlowValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(GridAutoFlowValue::Row);
    }
    let mut axis: Option<bool> = None; // Some(true) = column, Some(false) = row
    let mut dense = false;
    loop {
        let saved = input.state();
        let ident = match input.next() {
            Ok(Token::Ident(i)) => i.clone(),
            _ => {
                input.reset(&saved);
                break;
            }
        };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "row" if axis.is_none() => axis = Some(false),
            "column" if axis.is_none() => axis = Some(true),
            "dense" if !dense => dense = true,
            _ => {
                input.reset(&saved);
                break;
            }
        }
    }
    if axis.is_none() && !dense {
        return Err(input.current_source_location().new_custom_error(()));
    }
    Ok(match (axis.unwrap_or(false), dense) {
        (false, false) => GridAutoFlowValue::Row,
        (true, false) => GridAutoFlowValue::Column,
        (false, true) => GridAutoFlowValue::RowDense,
        (true, true) => GridAutoFlowValue::ColumnDense,
    })
}

/// Parse a `<grid-line>` value per CSS Grid 2 §8.3:
/// `auto | <custom-ident> | [ <integer> && <custom-ident>? ] | [ span && [ <integer> || <custom-ident> ] ]`.
///
/// v1 stores the four shapes the spec exposes: `auto`,
/// `Line(<integer>)`, `Name(<ident>)`, `Span(<integer>)`. The
/// `span <ident>` and combined `<integer> <ident>` forms are not first-
/// class in v1 — the parser picks the integer half (or the name when
/// the integer is missing) and drops the other token so the cascade
/// carrier stays narrow.
fn parse_grid_line_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<GridLineValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(GridLineValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(GridLineValue::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("span")).is_ok() {
        // `span <integer>` or `span <ident>` (or both). v1 captures the
        // integer; a missing integer falls back to `1` (the spec
        // minimum). The ident half — if present — is consumed but
        // dropped because v1's [`GridLineValue::Span`] carries only
        // a count.
        let mut count: Option<i32> = None;
        let mut consumed_name = false;
        loop {
            let saved = input.state();
            if let Ok(n) = input.try_parse(|p| p.expect_integer()) {
                if count.is_none() {
                    count = Some(n);
                    continue;
                }
                input.reset(&saved);
                break;
            }
            if !consumed_name {
                if let Ok(_id) = input.try_parse(|p| p.expect_ident().map(|s| s.to_string())) {
                    consumed_name = true;
                    continue;
                }
            }
            break;
        }
        let n = count.unwrap_or(1).max(1) as u32;
        return Ok(GridLineValue::Span(n));
    }
    // `<integer>` form — optionally followed by an ident that v1 drops.
    if let Ok(n) = input.try_parse(|p| p.expect_integer()) {
        // Consume an optional trailing ident (the named-line half of
        // `<integer> <ident>`); we drop it because v1's `Line` variant
        // carries only the integer.
        let _ = input.try_parse(|p| p.expect_ident().map(|s| s.to_string()));
        return Ok(GridLineValue::Line(n));
    }
    // `<custom-ident>` form.
    let ident = input.expect_ident()?.clone();
    Ok(GridLineValue::Name(ident.to_string()))
}

/// Parse the `grid-row` / `grid-column` shorthand. CSS Grid 2 §8.3
/// grammar: `<grid-line> [ / <grid-line> ]?`. The omitted end defaults
/// to `auto` if the start is not a custom-ident; if it *is* a
/// custom-ident the end mirrors the start (spec §8.3 — "If the second
/// value is omitted, if the first value is a custom-ident, the
/// `<grid-row-end>` longhand is set to that custom-ident; otherwise it
/// is set to auto.").
fn parse_grid_row_or_column_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
    is_row: bool,
) -> Result<Property, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        let v = GridLineValue::Auto;
        return Ok(if is_row {
            Property::GridRow {
                start: v.clone(),
                end: v,
            }
        } else {
            Property::GridColumn {
                start: v.clone(),
                end: v,
            }
        });
    }
    let start = parse_grid_line_value(input)?;
    let end = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        parse_grid_line_value(input)?
    } else {
        match &start {
            GridLineValue::Name(n) => GridLineValue::Name(n.clone()),
            _ => GridLineValue::Auto,
        }
    };
    Ok(if is_row {
        Property::GridRow { start, end }
    } else {
        Property::GridColumn { start, end }
    })
}

/// Parse the `grid-area` shorthand. CSS Grid 2 §8.3 grammar:
/// `<grid-line> [ / <grid-line> ]{0,3}`. Missing slots default per
/// §8.3:
/// * 1 value: all four lines take that value (mirror by name when the
///   value is a `<custom-ident>`, else `auto`).
/// * 2 values: column-end mirrors column-start; row-end mirrors
///   row-start.
/// * 3 values: column-end mirrors column-start.
fn parse_grid_area_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        let v = GridLineValue::Auto;
        return Ok(Property::GridArea {
            row_start: v.clone(),
            column_start: v.clone(),
            row_end: v.clone(),
            column_end: v,
        });
    }
    let row_start = parse_grid_line_value(input)?;
    let mut values: Vec<GridLineValue> = vec![row_start];
    while input.try_parse(|p| p.expect_delim('/')).is_ok() {
        if values.len() >= 4 {
            return Err(input.current_source_location().new_custom_error(()));
        }
        values.push(parse_grid_line_value(input)?);
    }
    let mirror_or_auto = |v: &GridLineValue| -> GridLineValue {
        match v {
            GridLineValue::Name(n) => GridLineValue::Name(n.clone()),
            _ => GridLineValue::Auto,
        }
    };
    let (row_start, column_start, row_end, column_end) = match values.len() {
        1 => {
            let m = mirror_or_auto(&values[0]);
            (values[0].clone(), m.clone(), m.clone(), m)
        }
        2 => {
            let rs = values[0].clone();
            let cs = values[1].clone();
            let re = mirror_or_auto(&rs);
            let ce = mirror_or_auto(&cs);
            (rs, cs, re, ce)
        }
        3 => {
            let rs = values[0].clone();
            let cs = values[1].clone();
            let re = values[2].clone();
            let ce = mirror_or_auto(&cs);
            (rs, cs, re, ce)
        }
        4 => (
            values[0].clone(),
            values[1].clone(),
            values[2].clone(),
            values[3].clone(),
        ),
        _ => unreachable!("loop bounds values.len() to 1..=4"),
    };
    Ok(Property::GridArea {
        row_start,
        column_start,
        row_end,
        column_end,
    })
}

/// Parse a `justify-items` / `justify-self` value. CSS Box Alignment 3
/// §6 — accepts the inline-axis subset of the alignment keyword set
/// (so `left` / `right` are legal in addition to the shared keywords).
/// `auto` is legal on `justify-self`; on `justify-items` the spec
/// collapses `auto` to the `legacy` family — v1 collapses it further
/// to the initial value `Start`.
fn parse_justify_items_value<'i, 't>(
    input: &mut Parser<'i, 't>,
    allow_auto: bool,
) -> Result<JustifyItemsValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(if allow_auto {
            JustifyItemsValue::Auto
        } else {
            JustifyItemsValue::Start
        });
    }
    // The spec admits `legacy left | legacy right | legacy center` —
    // v1 swallows the optional `legacy` prefix and falls through to
    // the inline-axis keyword.
    let _ = input.try_parse(|p| p.expect_ident_matching("legacy"));
    // `normal` collapses to the initial value per §6.2 ("Resolves to
    // start for grid items").
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(JustifyItemsValue::Start);
    }
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "start" | "flex-start" | "self-start" => JustifyItemsValue::Start,
        "end" | "flex-end" | "self-end" => JustifyItemsValue::End,
        "center" => JustifyItemsValue::Center,
        "stretch" => JustifyItemsValue::Stretch,
        "baseline" => JustifyItemsValue::Baseline,
        "left" => JustifyItemsValue::Left,
        "right" => JustifyItemsValue::Right,
        "auto" if allow_auto => JustifyItemsValue::Auto,
        // `auto` on `justify-items` collapses to the initial value
        // (CSS Box Alignment 3 §6 — the `legacy` keyword family
        // resolves to `Start`).
        "auto" => JustifyItemsValue::Start,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse the `place-items` shorthand. CSS Box Alignment 3 §7 grammar:
/// `<'align-items'> <'justify-items'>?`. A single value applies to
/// both halves.
fn parse_place_items_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Property::PlaceItems {
            align: AlignItemsValue::Stretch,
            justify: JustifyItemsValue::Start,
        });
    }
    let align = parse_align_items_value(input, false)?;
    let justify = if input.is_exhausted() {
        align_to_justify(align)
    } else {
        parse_justify_items_value(input, false)?
    };
    Ok(Property::PlaceItems { align, justify })
}

/// Parse the `place-content` shorthand. Same shape as `place-items`
/// but on the content-distribution surface.
fn parse_place_content_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Property::PlaceContent {
            align: JustifyContentValue::FlexStart,
            justify: JustifyContentValue::FlexStart,
        });
    }
    let align = parse_justify_content_value(input)?;
    let justify = if input.is_exhausted() {
        align
    } else {
        parse_justify_content_value(input)?
    };
    Ok(Property::PlaceContent { align, justify })
}

/// Parse the `place-self` shorthand. The block-axis half admits the
/// full `align-self` keyword set (so `auto` is legal); the inline-axis
/// half follows the `justify-self` rules.
fn parse_place_self_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Property, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(Property::PlaceSelf {
            align: AlignItemsValue::Auto,
            justify: JustifyItemsValue::Auto,
        });
    }
    let align = parse_align_items_value(input, true)?;
    let justify = if input.is_exhausted() {
        align_to_justify(align)
    } else {
        parse_justify_items_value(input, true)?
    };
    Ok(Property::PlaceSelf { align, justify })
}

/// Map an [`AlignItemsValue`] onto the matching
/// [`JustifyItemsValue`] when a place-* shorthand omits the
/// inline-axis half. The two enums share the bulk of their keyword
/// surface; the inline-axis-only `Left` / `Right` cannot arise from
/// the block-axis side, so we never see them here.
fn align_to_justify(v: AlignItemsValue) -> JustifyItemsValue {
    match v {
        AlignItemsValue::FlexStart => JustifyItemsValue::Start,
        AlignItemsValue::FlexEnd => JustifyItemsValue::End,
        AlignItemsValue::Center => JustifyItemsValue::Center,
        AlignItemsValue::Baseline => JustifyItemsValue::Baseline,
        AlignItemsValue::Stretch => JustifyItemsValue::Stretch,
        AlignItemsValue::Auto => JustifyItemsValue::Auto,
    }
}

fn parse_background_box_keyword<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundBoxValue, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    Ok(match lower.as_str() {
        "border-box" => BackgroundBoxValue::BorderBox,
        "padding-box" => BackgroundBoxValue::PaddingBox,
        "content-box" => BackgroundBoxValue::ContentBox,
        _ => {
            return Err(input
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    })
}

/// Parse `background-size`. Accepts `auto`, `cover`, `contain`, or a
/// `<length-percentage>{1,2}` pair (a missing second component implies
/// `auto`).
fn parse_background_size_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundSizeValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BackgroundSizeValue::Auto);
    }
    parse_background_size_one(input)
}

/// One `background-size` layer value, without the CSS-wide-keyword fast
/// path (Issue 441 — used per comma-separated layer).
fn parse_background_size_one<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundSizeValue, ParseError<'i, ()>> {
    // Keyword fast path — `auto | cover | contain`.
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "auto" => return Ok(BackgroundSizeValue::Auto),
            "cover" => return Ok(BackgroundSizeValue::Cover),
            "contain" => return Ok(BackgroundSizeValue::Contain),
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        }
    }
    let w = parse_bg_size_axis(input)?;
    let h = input.try_parse(parse_bg_size_axis).ok().flatten();
    Ok(BackgroundSizeValue::Lengths {
        width: w,
        height: h,
    })
}

/// Parse one axis of a `background-size: <length> <length>` value:
/// either the `auto` keyword (returns `None`) or a `<length-
/// percentage>` (returns `Some`).
fn parse_bg_size_axis<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<Option<LengthValue>, ParseError<'i, ()>> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(None);
    }
    Ok(Some(expect_bg_length(input)?))
}

/// Parse one non-negative `<length-percentage>` token for the
/// `background-size` / `background-position` grammar. Negative lengths
/// are clamped to zero.
fn expect_bg_length<'i, 't>(input: &mut Parser<'i, 't>) -> Result<LengthValue, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            let unit = match unit_lower.as_str() {
                "px" => LengthUnit::Px,
                "pt" => LengthUnit::Pt,
                "mm" => LengthUnit::Mm,
                "cm" => LengthUnit::Cm,
                "in" => LengthUnit::In,
                "pc" => LengthUnit::Pc,
                "em" => LengthUnit::Em,
                "rem" => LengthUnit::Rem,
                _ => {
                    return Err(location.new_unexpected_token_error(Token::Dimension {
                        has_sign: false,
                        value,
                        int_value: None,
                        unit: unit.clone(),
                    }))
                }
            };
            Ok(LengthValue::new(value.max(0.0), unit))
        }
        Token::Percentage { unit_value, .. } => {
            Ok(LengthValue::new(unit_value * 100.0, LengthUnit::Percent))
        }
        Token::Number { value: 0.0, .. } => Ok(LengthValue::new(0.0, LengthUnit::Px)),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Parse `background-position`. Phase 2 accepts:
///
/// * One token: a single keyword (`left | center | right | top |
///   bottom`) or a length / percentage; the missing axis defaults to
///   `center` (CSS Backgrounds 3 §3.7).
/// * Two tokens: `<horizontal> <vertical>`, each a keyword or a
///   length / percent. The keyword pair is order-aware (the spec
///   allows either order; we accept whichever the author wrote).
fn parse_background_position_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundPositionValue, ParseError<'i, ()>> {
    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BackgroundPositionValue::default());
    }
    parse_background_position_grammar(input)
}

/// Parse the bare `<position>` grammar (no CSS-wide-keyword fast path) —
/// shared by `background-position`, `object-position`, `mask-position`,
/// and the `background` shorthand. Issue 387 extends the historical 1/2-
/// value resolution with the CSS Backgrounds 3 §3.7 3/4-value form
/// (`right 10pt bottom 5pt`).
fn parse_background_position_grammar<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BackgroundPositionValue, ParseError<'i, ()>> {
    // Collect up to four `<bg-position>` items. An edge keyword
    // (`left | right | top | bottom`) optionally absorbs a following
    // `<length-percentage>` as its inward offset — that is the marker
    // of the 3/4-value form.
    let mut items: Vec<BgPositionItem> = Vec::new();
    while items.len() < 4 {
        let Ok(tok) = input.try_parse(parse_bg_position_token) else {
            break;
        };
        match tok {
            BgPositionToken::Keyword(kw) => {
                // `center` never takes an offset; an axis edge keyword
                // may be followed by a length-percentage.
                let offset = if matches!(kw, BgPositionKeyword::Center) {
                    None
                } else {
                    input.try_parse(expect_bg_length).ok()
                };
                items.push(BgPositionItem::Keyword { kw, offset });
            }
            BgPositionToken::Length(l) => items.push(BgPositionItem::Length(l)),
        }
    }
    if items.is_empty() {
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident("".into())));
    }
    resolve_position_items(&items)
}

/// One parsed `<bg-position>` token — either a keyword (with the axis
/// it applies to) or a length-percentage.
enum BgPositionToken {
    /// `left | right` (horizontal-only), `top | bottom` (vertical-
    /// only), or `center` (axis-ambiguous — assigned by the caller).
    Keyword(BgPositionKeyword),
    /// `<length-percentage>`.
    Length(LengthValue),
}

#[derive(Clone, Copy)]
enum BgPositionKeyword {
    Left,
    Center,
    Right,
    Top,
    Bottom,
}

impl BgPositionKeyword {
    fn to_percent(self) -> LengthValue {
        let pct = match self {
            BgPositionKeyword::Left | BgPositionKeyword::Top => 0.0,
            BgPositionKeyword::Center => 50.0,
            BgPositionKeyword::Right | BgPositionKeyword::Bottom => 100.0,
        };
        LengthValue::new(pct, LengthUnit::Percent)
    }

    fn axis(self) -> BgAxis {
        match self {
            BgPositionKeyword::Left | BgPositionKeyword::Right => BgAxis::Horizontal,
            BgPositionKeyword::Top | BgPositionKeyword::Bottom => BgAxis::Vertical,
            BgPositionKeyword::Center => BgAxis::Either,
        }
    }

    /// `true` for the far-edge keywords (`right` / `bottom`) whose
    /// offset is measured inward from the box's far edge (Issue 387).
    fn is_far_edge(self) -> bool {
        matches!(self, BgPositionKeyword::Right | BgPositionKeyword::Bottom)
    }
}

/// One parsed `<position>` component for the unified 1/2/3/4-value
/// resolver (Issue 387). An edge keyword may carry an inward offset.
enum BgPositionItem {
    /// `left | center | right | top | bottom`, optionally followed by an
    /// inward `<length-percentage>` offset (edge keywords only).
    Keyword {
        kw: BgPositionKeyword,
        offset: Option<LengthValue>,
    },
    /// A bare `<length-percentage>` measured from the start edge.
    Length(LengthValue),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BgAxis {
    Horizontal,
    Vertical,
    Either,
}

fn parse_bg_position_token<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BgPositionToken, ParseError<'i, ()>> {
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        let kw = match lower.as_str() {
            "left" => BgPositionKeyword::Left,
            "right" => BgPositionKeyword::Right,
            "center" => BgPositionKeyword::Center,
            "top" => BgPositionKeyword::Top,
            "bottom" => BgPositionKeyword::Bottom,
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        };
        return Ok(BgPositionToken::Keyword(kw));
    }
    let length = expect_bg_length(input)?;
    Ok(BgPositionToken::Length(length))
}

/// Map one or two parsed [`BgPositionToken`]s onto the two-axis
/// [`BackgroundPositionAxis`] pair.
///
/// Single-token forms: a horizontal-only keyword sets the X axis and
/// vertical defaults to `center`; a vertical-only keyword does the
/// inverse; a length / `center` token sets X and vertical defaults to
/// `center`.
///
/// Two-token forms: when both keywords name the same axis (e.g.
/// `left right`), this is an author error — we keep the first and
/// drop the second to match the parser's "graceful degradation"
/// disposition.
fn resolve_position_components(
    first: BgPositionToken,
    second: Option<BgPositionToken>,
) -> (BackgroundPositionAxis, BackgroundPositionAxis) {
    let center = BackgroundPositionAxis::Length(LengthValue::new(50.0, LengthUnit::Percent));
    let to_axis_token = |tok: &BgPositionToken| -> BackgroundPositionAxis {
        match tok {
            BgPositionToken::Keyword(k) => BackgroundPositionAxis::Length(k.to_percent()),
            BgPositionToken::Length(l) => BackgroundPositionAxis::Length(*l),
        }
    };
    match (first, second) {
        (only, None) => {
            // Decide which axis this token names. A horizontal-only
            // keyword pins X, a vertical-only keyword pins Y, otherwise
            // X defaults.
            match only {
                BgPositionToken::Keyword(kw) => match kw.axis() {
                    BgAxis::Vertical => (center, BackgroundPositionAxis::Length(kw.to_percent())),
                    _ => (BackgroundPositionAxis::Length(kw.to_percent()), center),
                },
                BgPositionToken::Length(l) => (BackgroundPositionAxis::Length(l), center),
            }
        }
        (a, Some(b)) => {
            // Two-token: try to assign each component to its named
            // axis. When both name the same axis we keep the first and
            // overwrite the second with `center` on the other axis;
            // this is a graceful-degradation policy.
            let (axis_a, axis_b) = match (&a, &b) {
                (BgPositionToken::Keyword(ka), BgPositionToken::Keyword(kb)) => {
                    (ka.axis(), kb.axis())
                }
                (BgPositionToken::Keyword(ka), BgPositionToken::Length(_)) => {
                    (ka.axis(), BgAxis::Either)
                }
                (BgPositionToken::Length(_), BgPositionToken::Keyword(kb)) => {
                    (BgAxis::Either, kb.axis())
                }
                (BgPositionToken::Length(_), BgPositionToken::Length(_)) => {
                    (BgAxis::Horizontal, BgAxis::Vertical)
                }
            };
            let (x, y) = match (axis_a, axis_b) {
                (BgAxis::Vertical, _) => (to_axis_token(&b), to_axis_token(&a)),
                (_, BgAxis::Horizontal) => (to_axis_token(&b), to_axis_token(&a)),
                _ => (to_axis_token(&a), to_axis_token(&b)),
            };
            (x, y)
        }
    }
}

/// Resolve a collected `<position>` item list onto the two-axis
/// [`BackgroundPositionValue`] (Issue 387).
///
/// 1- and 2-item lists with no edge offsets route through the historical
/// [`resolve_position_components`] so every pre-Issue-387 declaration
/// keeps its exact `BackgroundPositionAxis::Length` representation
/// (byte-identical cascade + paint). The 3/4-value form — any list with
/// an edge offset, or with 3+ items — uses the edge-aware resolver,
/// assigning each `[left|right] <off>` to X and each `[top|bottom] <off>`
/// to Y, with `center` and bare lengths filling the remaining axis.
fn resolve_position_items<'i>(
    items: &[BgPositionItem],
) -> Result<BackgroundPositionValue, ParseError<'i, ()>> {
    let has_edge_offset = items.iter().any(|i| {
        matches!(
            i,
            BgPositionItem::Keyword {
                offset: Some(_),
                ..
            }
        )
    });
    // Fast path: the historical 1/2-token grammar. Preserves byte-
    // identity for every declaration that did not use the 3/4-value
    // edge-offset spelling.
    if !has_edge_offset && items.len() <= 2 {
        let to_token = |item: &BgPositionItem| match item {
            BgPositionItem::Keyword { kw, .. } => BgPositionToken::Keyword(*kw),
            BgPositionItem::Length(l) => BgPositionToken::Length(*l),
        };
        let first = to_token(&items[0]);
        let second = items.get(1).map(to_token);
        let (horizontal, vertical) = resolve_position_components(first, second);
        return Ok(BackgroundPositionValue {
            horizontal,
            vertical,
        });
    }
    // Edge-aware resolution. Walk the items left to right, assigning each
    // to the axis its keyword names (a bare length / `center` fills
    // whichever axis is still open, X first).
    let mut horizontal: Option<BackgroundPositionAxis> = None;
    let mut vertical: Option<BackgroundPositionAxis> = None;
    let assign = |slot: &mut Option<BackgroundPositionAxis>, axis: BackgroundPositionAxis| {
        if slot.is_none() {
            *slot = Some(axis);
        }
    };
    let center = || BackgroundPositionAxis::Length(LengthValue::new(50.0, LengthUnit::Percent));
    for item in items {
        match item {
            BgPositionItem::Keyword { kw, offset } => match kw.axis() {
                BgAxis::Horizontal => assign(&mut horizontal, edge_axis(*kw, *offset)),
                BgAxis::Vertical => assign(&mut vertical, edge_axis(*kw, *offset)),
                BgAxis::Either => {
                    // `center` fills whichever axis is still open
                    // (horizontal first).
                    if horizontal.is_none() {
                        horizontal = Some(center());
                    } else {
                        assign(&mut vertical, center());
                    }
                }
            },
            BgPositionItem::Length(l) => {
                let axis = BackgroundPositionAxis::Length(*l);
                if horizontal.is_none() {
                    horizontal = Some(axis);
                } else {
                    assign(&mut vertical, axis);
                }
            }
        }
    }
    Ok(BackgroundPositionValue {
        horizontal: horizontal.unwrap_or_else(center),
        vertical: vertical.unwrap_or_else(center),
    })
}

/// Build a [`BackgroundPositionAxis`] for an edge keyword in the 3/4-
/// value form. With no offset the keyword folds to its plain percentage
/// (`left → 0%`, `right → 100%`, etc.) so it matches the 1/2-value
/// representation; with an offset the result is an [`BackgroundPositionAxis::Edge`]
/// the page assembler resolves numerically against the per-axis slack.
fn edge_axis(kw: BgPositionKeyword, offset: Option<LengthValue>) -> BackgroundPositionAxis {
    match offset {
        None => BackgroundPositionAxis::Length(kw.to_percent()),
        Some(off) => BackgroundPositionAxis::Edge {
            from_far_edge: kw.is_far_edge(),
            offset: off,
        },
    }
}

/// One parsed `background` shorthand layer (Issue 441). The grammar is
/// loose — components may appear in any order with at most one of each
/// kind — so a layer is read greedily and dispatched on token type. The
/// optional `<color>` is captured per layer but is only *legal* in the
/// final layer; the caller enforces that.
#[derive(Default)]
struct RawBgLayer {
    image: Option<String>,
    gradient: Option<crate::computed::style::Gradient>,
    size: BackgroundSizeValue,
    position: BackgroundPositionValue,
    repeat: BackgroundRepeatValue,
    origin: BackgroundBoxValue,
    clip: BackgroundClipValue,
    color: Option<Color>,
    /// `true` once a `<box>` keyword has set the origin (the next `<box>`
    /// sets the clip — CSS Backgrounds 3 §3.10 final-box rule).
    origin_seen: bool,
}

/// Parse the `background` shorthand (CSS Backgrounds 3 §3.10).
///
/// Issue 441 — the shorthand is now a top-level comma list of layers,
/// each a space-separated component bundle. `background-color` is legal
/// only in the **final** (bottommost) layer. The first-listed layer is
/// the top layer and rides the [`BackgroundShorthand`] scalar fields for
/// byte-stability; lower layers land in
/// [`crate::css::property::BackgroundShorthand::layers`].
fn parse_background_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<crate::css::property::BackgroundShorthand, ParseError<'i, ()>> {
    use crate::css::property::{BackgroundLayerShorthand, BackgroundShorthand};

    if input.try_parse(parse_css_wide_keyword).is_ok() {
        return Ok(BackgroundShorthand::default());
    }

    // Parse comma-separated layers. cssparser's `parse_comma_separated`
    // splits only on top-level commas (gradient / `url()` commas sit in
    // a nested block), so a single-layer declaration yields exactly one
    // raw layer — byte-identical to the pre-441 single-layer path.
    let raw_layers: Vec<RawBgLayer> = input.parse_comma_separated(parse_background_one_layer)?;

    // `background-color` may only appear on the final layer (CSS
    // Backgrounds 3 §3.10 — only `<final-bg-layer>` admits `<color>`).
    // A colour token on any earlier layer drops the whole declaration
    // per CSS Syntax §3.
    let mut raw_layers = raw_layers;
    let last_index = raw_layers.len().saturating_sub(1);
    for (i, layer) in raw_layers.iter().enumerate() {
        if layer.color.is_some() && i != last_index {
            return Err(input.new_custom_error(()));
        }
    }

    // The `background-color` belongs to the background as a whole (it
    // paints under every layer), not to an image-layer slot. Lift it off
    // the final raw layer. When that final layer carries ONLY a colour
    // (no image / gradient), it is not a paintable image layer at all —
    // drop it so the layer count reflects the image layers only (e.g.
    // `url(x), red` is one image layer + a background-colour, NOT two
    // layers).
    let mut color: Option<Color> = None;
    if let Some(last) = raw_layers.last_mut() {
        color = last.color.take();
        if last.image.is_none() && last.gradient.is_none() {
            raw_layers.pop();
        }
    }

    let mut out = BackgroundShorthand {
        color,
        ..BackgroundShorthand::default()
    };
    let mut iter = raw_layers.into_iter();
    if let Some(top) = iter.next() {
        out.image = top.image;
        out.gradient = top.gradient;
        out.size = top.size;
        out.position = top.position;
        out.repeat = top.repeat;
        out.origin = top.origin;
        out.clip = top.clip;
    }
    for layer in iter {
        out.layers.push(BackgroundLayerShorthand {
            image: layer.image,
            gradient: layer.gradient,
            size: layer.size,
            position: layer.position,
            repeat: layer.repeat,
            origin: layer.origin,
            clip: layer.clip,
        });
    }
    Ok(out)
}

/// Parse one space-separated `background` shorthand layer (Issue 441).
fn parse_background_one_layer<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<RawBgLayer, ParseError<'i, ()>> {
    let mut out = RawBgLayer::default();
    let mut have_image = false;
    let mut have_repeat = false;
    let mut have_color = false;
    let mut have_position = false;
    loop {
        if input.is_exhausted() {
            break;
        }
        // Try `none` for image.
        if !have_image && input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
            out.image = None;
            have_image = true;
            continue;
        }
        // Try a URL token for the image.
        if !have_image {
            if let Ok(url) = input.try_parse(parse_url_token) {
                out.image = Some(url);
                have_image = true;
                continue;
            }
        }
        // Issue 441 — try a `<gradient>` `<image>` for the layer.
        if !have_image {
            if let Ok(g) = input.try_parse(parse_gradient_value) {
                out.gradient = Some(g);
                have_image = true;
                continue;
            }
        }
        // Try a repeat component — the full `<repeat-style>` grammar
        // (Issue 387): `repeat-x | repeat-y | <repetition>{1,2}`. Reuses
        // the longhand parser so 2-value / `round` / `space` spellings
        // are honoured inside the shorthand too.
        if !have_repeat {
            if let Ok(rep) = input.try_parse(parse_background_repeat_grammar) {
                out.repeat = rep;
                have_repeat = true;
                continue;
            }
        }
        // Try a `<position> [/ <size>]` block (full 1/2/3/4-value
        // grammar — Issue 387).
        if !have_position {
            if let Ok(pos) = input.try_parse(parse_background_position_grammar) {
                out.position = pos;
                have_position = true;
                // Optional `/ <bg-size>` follows the position.
                if input.try_parse(|p| p.expect_delim('/')).is_ok() {
                    out.size = parse_background_size_value(input)?;
                }
                continue;
            }
        }
        // Issue 441 — try a `<box>` keyword. The first `<box>` sets the
        // origin; a second sets the clip (CSS Backgrounds 3 §3.10). A
        // `text` clip keyword is accepted only as a clip (origin forbids
        // it). Reuses the clip-keyword parser (a superset of the box
        // grammar) and rejects `text` as an origin below.
        if let Ok(clip_kw) = input.try_parse(parse_background_clip_keyword) {
            if !out.origin_seen {
                // First box keyword — sets both origin and clip per the
                // CSS single-`<box>` rule; `text` cannot be an origin so
                // it collapses origin to its initial and sets clip.
                match clip_kw {
                    BackgroundClipValue::BorderBox => out.origin = BackgroundBoxValue::BorderBox,
                    BackgroundClipValue::PaddingBox => out.origin = BackgroundBoxValue::PaddingBox,
                    BackgroundClipValue::ContentBox => out.origin = BackgroundBoxValue::ContentBox,
                    BackgroundClipValue::Text => {}
                }
                out.clip = clip_kw;
                out.origin_seen = true;
            } else {
                out.clip = clip_kw;
            }
            continue;
        }
        // Try a colour. Captured per layer; the caller enforces that a
        // colour is legal only in the final layer.
        //
        // Issue 125 (Phase 6 follow-up to Issue 97) — typed [`Color`]
        // flows through verbatim so `background: cmyk(...)` /
        // `device-cmyk(...)` / `color(--name …)` survive into the
        // cascade-apply seam without a parse-time sRGB collapse. The
        // legacy `currentColor` semantics (folds to `None`) are
        // preserved byte-for-byte.
        if !have_color {
            if let Ok(c) = input.try_parse(|p| {
                let v = parse_color_value(p)?;
                match v {
                    CssValue::Color(Color::CurrentColor) => Ok(None),
                    CssValue::Color(color) => Ok(Some(color)),
                    _ => Err(p.new_custom_error::<_, ()>(())),
                }
            }) {
                if let Some(color) = c {
                    out.color = Some(color);
                }
                have_color = true;
                continue;
            }
        }
        // Nothing matched — bail (the layer is complete; a trailing
        // unexpected token surfaces as a parse error in the list
        // combinator).
        break;
    }
    Ok(out)
}

// -----------------------------------------------------------------------------
// `@font-face` body parser
// -----------------------------------------------------------------------------

/// One parsed declaration inside an `@font-face` block. Distinct from
/// [`ParsedDeclaration`] because the descriptor grammar is different
/// (no `!important`, different properties).
enum FaceDescriptor {
    Family(AtomString),
    Src(Vec<FontSrc>),
    Weight(u16),
    Style(FontStyle),
}

/// Walk the `{ ... }` body of an `@font-face` rule and assemble a
/// [`FontFaceRule`].
///
/// Returns `Err(())` if the rule is missing `font-family` or `src`. CSS
/// Fonts 4 §4 makes both descriptors required.
fn parse_font_face_block(input: &mut Parser<'_, '_>) -> Result<FontFaceRule, ()> {
    let mut handler = FontFaceDeclHandler;
    let parser_body = RuleBodyParser::<_, FaceDescriptor, ()>::new(input, &mut handler);
    let mut family: Option<AtomString> = None;
    let mut src: Vec<FontSrc> = Vec::new();
    let mut weight: u16 = 400;
    let mut style: FontStyle = FontStyle::Normal;
    for descriptor in parser_body.flatten() {
        match descriptor {
            FaceDescriptor::Family(f) => family = Some(f),
            FaceDescriptor::Src(s) => src = s,
            FaceDescriptor::Weight(w) => weight = w,
            FaceDescriptor::Style(s) => style = s,
        }
    }
    let family = family.ok_or(())?;
    if src.is_empty() {
        return Err(());
    }
    Ok(FontFaceRule {
        family,
        src,
        weight,
        style,
    })
}

struct FontFaceDeclHandler;

impl<'i> DeclarationParser<'i> for FontFaceDeclHandler {
    type Declaration = FaceDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let lower = ascii_lower(&name);
        let location = input.current_source_location();
        let descriptor = match lower.as_str() {
            "font-family" => {
                // Per CSS Fonts 4 §4.1 the @font-face font-family
                // descriptor is a single <family-name>, *not* a chain.
                let name = parse_family_name_string(input)?;
                FaceDescriptor::Family(AtomString::from(name.trim()))
            }
            "src" => FaceDescriptor::Src(parse_src_list(input)?),
            "font-weight" => FaceDescriptor::Weight(parse_descriptor_weight(input)?),
            "font-style" => FaceDescriptor::Style(parse_descriptor_style(input)?),
            _ => return Err(location.new_unexpected_token_error(Token::Ident(name))),
        };
        input.expect_exhausted()?;
        Ok(descriptor)
    }
}

impl<'i> AtRuleParser<'i> for FontFaceDeclHandler {
    type Prelude = ();
    type AtRule = FaceDescriptor;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for FontFaceDeclHandler {
    type Prelude = ();
    type QualifiedRule = FaceDescriptor;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, FaceDescriptor, ()> for FontFaceDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Parse the `<family-name>` production: either a single quoted
/// `<string>` or a sequence of `<custom-ident>` tokens joined by spaces.
fn parse_family_name_string<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<String, ParseError<'i, ()>> {
    if let Ok(s) = input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned())) {
        return Ok(s);
    }
    // Join consecutive identifiers with single spaces — CSS Fonts 4 §4.1
    // notes that unquoted family names may span multiple identifiers.
    let mut parts: Vec<String> = Vec::new();
    while let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        parts.push(ident.as_ref().to_owned());
    }
    if parts.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    Ok(parts.join(" "))
}

/// Parse the comma-separated `src` descriptor: one or more `url(...)` /
/// `local(...)` sources, each optionally followed by `format(...)` /
/// `tech(...)` hints which Phase 1 discards.
fn parse_src_list<'i, 't>(input: &mut Parser<'i, 't>) -> Result<Vec<FontSrc>, ParseError<'i, ()>> {
    let mut out: Vec<FontSrc> = Vec::new();
    loop {
        let one = parse_one_src(input)?;
        out.push(one);
        if input.try_parse(|p| p.expect_comma()).is_err() {
            break;
        }
    }
    if out.is_empty() {
        return Err(input.new_error_for_next_token());
    }
    Ok(out)
}

fn parse_one_src<'i, 't>(input: &mut Parser<'i, 't>) -> Result<FontSrc, ParseError<'i, ()>> {
    // CSS Values 4 allows the URL token form (`url(foo)`) *and* the
    // function form (`url("foo")`). cssparser exposes both.
    let location = input.current_source_location();
    let result = match input.next()?.clone() {
        Token::UnquotedUrl(u) => FontSrc::Url(u.as_ref().to_owned()),
        Token::Function(name) => {
            let lower = ascii_lower(&name);
            input.parse_nested_block(|nested| match lower.as_str() {
                "url" => {
                    let s = nested.expect_string()?.as_ref().to_owned();
                    Ok::<FontSrc, ParseError<'i, ()>>(FontSrc::Url(s))
                }
                "local" => {
                    // `local(...)` accepts either a <string> or a
                    // <custom-ident> family name (joined like
                    // `local(Helvetica Neue)`).
                    let s = if let Ok(quoted) =
                        nested.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned()))
                    {
                        quoted
                    } else {
                        let mut parts: Vec<String> = Vec::new();
                        while let Ok(ident) = nested.try_parse(|p| p.expect_ident().cloned()) {
                            parts.push(ident.as_ref().to_owned());
                        }
                        parts.join(" ")
                    };
                    Ok(FontSrc::Local(s))
                }
                _ => Err(nested.new_unexpected_token_error(Token::Function(name.clone()))),
            })?
        }
        other => return Err(location.new_unexpected_token_error(other)),
    };
    // Skip any `format(...)` / `tech(...)` hint tokens — Phase 1 ignores
    // them. We try-parse for a leading function and recurse-consume its
    // body if it is one we recognise; anything else terminates the hint
    // run.
    loop {
        let advanced = input.try_parse(|p| {
            let loc = p.current_source_location();
            match p.next()?.clone() {
                Token::Function(name) => {
                    let lower = ascii_lower(&name);
                    if lower == "format" || lower == "tech" {
                        p.parse_nested_block(|nested| {
                            // Discard everything inside the hint.
                            while nested.next_including_whitespace_and_comments().is_ok() {}
                            Ok::<(), ParseError<'i, ()>>(())
                        })?;
                        Ok(())
                    } else {
                        Err(loc.new_unexpected_token_error(Token::Function(name.clone())))
                    }
                }
                other => Err(loc.new_unexpected_token_error(other)),
            }
        });
        if advanced.is_err() {
            break;
        }
    }
    Ok(result)
}

/// Parse a `font-weight` descriptor as a single numeric value or a
/// `normal`/`bold` keyword. Phase 1 ignores ranges (`100 900`) and
/// `bolder`/`lighter` because the cache lookup picks nearest weight
/// anyway.
fn parse_descriptor_weight<'i, 't>(input: &mut Parser<'i, 't>) -> Result<u16, ParseError<'i, ()>> {
    if let Ok(ident) = input.try_parse(|p| p.expect_ident().cloned()) {
        let lower = ascii_lower(&ident);
        return match lower.as_str() {
            "normal" => Ok(400),
            "bold" => Ok(700),
            _ => Err(input.new_error_for_next_token()),
        };
    }
    let n = input.expect_number()?;
    Ok(n.round().clamp(1.0, 1000.0) as u16)
}

/// Issue 194 — parse a `font-style` `@font-face` descriptor as
/// `Normal` or `Italic`. `oblique` (with or without an angle) lowers
/// to `Italic` because the matcher treats them indistinguishably; an
/// optional angle is consumed and ignored. Unknown idents error so
/// the rule is dropped (per CSS Fonts 4 §11.1 descriptor recovery).
fn parse_descriptor_style<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<FontStyle, ParseError<'i, ()>> {
    let ident = input.expect_ident()?.clone();
    let lower = ascii_lower(&ident);
    match lower.as_str() {
        "normal" => Ok(FontStyle::Normal),
        "italic" => Ok(FontStyle::Italic),
        "oblique" => {
            // Consume an optional angle (e.g. `oblique 14deg`) — the
            // matcher ignores the magnitude.
            let _ = input.try_parse(|p| p.expect_number());
            let _ = input.try_parse(|p| p.expect_ident_cloned());
            Ok(FontStyle::Italic)
        }
        _ => Err(input.new_error_for_next_token()),
    }
}

// -----------------------------------------------------------------------------
// `@color-profile` parser (Issue 72)
// -----------------------------------------------------------------------------

/// Classify the prelude tokens of an `@color-profile` at-rule.
///
/// CSS Color 5 §10.1 — the prelude is a single custom-ident naming the
/// profile. The recommended spelling is a `<dashed-ident>` (`--press`)
/// so the name is unambiguously author-defined; we strip the leading
/// `--` if present, since the `color()` function references the bare
/// name. Plain idents are accepted too — the spec reserves a handful of
/// names like `device-cmyk`, but in Phase 4 we trust the input and let
/// the registry-build pass decide.
///
/// Anything else (missing name, multi-token prelude, function form,
/// quoted string, …) returns [`AtRuleKind::ColorProfileInvalid`]; the
/// rule is then drained + dropped in the body parser.
fn parse_color_profile_prelude<'i, 't>(input: &mut Parser<'i, 't>) -> AtRuleKind {
    let attempt = input.try_parse(|p| -> Result<String, ParseError<'i, ()>> {
        let ident = p.expect_ident()?.clone();
        // Per CSS Color 5 §10.1 the prelude is exactly one ident — any
        // trailing tokens make the rule invalid.
        p.expect_exhausted()?;
        let s = ident.as_ref();
        // Strip the CSS custom-ident `--` prefix so the bare name keys
        // the registry. Idents lacking the prefix flow through as-is
        // for forward compatibility.
        let bare = s.strip_prefix("--").unwrap_or(s).to_owned();
        if bare.is_empty() {
            return Err(p.new_error_for_next_token());
        }
        Ok(bare)
    });
    match attempt {
        Ok(name) => AtRuleKind::ColorProfile(name),
        Err(_) => AtRuleKind::ColorProfileInvalid,
    }
}

/// One parsed descriptor inside an `@color-profile { … }` block.
enum ColorProfileDescriptor {
    Src(String),
    Intent(RenderingIntent),
}

/// Walk the `{ … }` body of an `@color-profile` rule and assemble a
/// [`ParsedColorProfile`].
///
/// Returns `Err(())` if the rule is missing the required `src`
/// descriptor (CSS Color 5 §10.1). Unknown descriptors are dropped per
/// the usual CSS error-recovery policy (the outer block keeps parsing).
fn parse_color_profile_block(
    input: &mut Parser<'_, '_>,
    name: String,
) -> Result<ParsedColorProfile, ()> {
    let mut handler = ColorProfileDeclHandler;
    let parser_body = RuleBodyParser::<_, ColorProfileDescriptor, ()>::new(input, &mut handler);
    let mut src: Option<String> = None;
    // CSS Color 5 §10.1 defaults `rendering-intent` to
    // `relative-colorimetric` when the author omits it. This is the
    // standard print-profile bias: in-gamut colours unchanged, out-of-
    // gamut colours hard-clipped to the gamut surface.
    let mut intent = RenderingIntent::RelativeColorimetric;
    for descriptor in parser_body.flatten() {
        match descriptor {
            ColorProfileDescriptor::Src(s) => src = Some(s),
            ColorProfileDescriptor::Intent(i) => intent = i,
        }
    }
    if name.is_empty() {
        return Err(());
    }
    let src = src.ok_or(())?;
    Ok(ParsedColorProfile { name, src, intent })
}

struct ColorProfileDeclHandler;

impl<'i> DeclarationParser<'i> for ColorProfileDeclHandler {
    type Declaration = ColorProfileDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let lower = ascii_lower(&name);
        let location = input.current_source_location();
        let descriptor = match lower.as_str() {
            "src" => ColorProfileDescriptor::Src(parse_url_token(input)?),
            "rendering-intent" => {
                let ident = input.expect_ident()?.clone();
                let kw = ascii_lower(&ident);
                let intent = match kw.as_str() {
                    "perceptual" => RenderingIntent::Perceptual,
                    "relative-colorimetric" => RenderingIntent::RelativeColorimetric,
                    "saturation" => RenderingIntent::Saturation,
                    "absolute-colorimetric" => RenderingIntent::AbsoluteColorimetric,
                    _ => return Err(location.new_unexpected_token_error(Token::Ident(ident))),
                };
                ColorProfileDescriptor::Intent(intent)
            }
            _ => return Err(location.new_unexpected_token_error(Token::Ident(name))),
        };
        input.expect_exhausted()?;
        Ok(descriptor)
    }
}

impl<'i> AtRuleParser<'i> for ColorProfileDeclHandler {
    type Prelude = ();
    type AtRule = ColorProfileDescriptor;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for ColorProfileDeclHandler {
    type Prelude = ();
    type QualifiedRule = ColorProfileDescriptor;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, ColorProfileDescriptor, ()> for ColorProfileDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

// -----------------------------------------------------------------------------
// `@spot-color` parser (Issue 76)
// -----------------------------------------------------------------------------

/// Classify the prelude tokens of an `@spot-color` at-rule. Same shape
/// as [`parse_color_profile_prelude`]: one bare custom-ident, stripped
/// of the `--` prefix.
fn parse_spot_color_prelude<'i, 't>(input: &mut Parser<'i, 't>) -> AtRuleKind {
    let attempt = input.try_parse(|p| -> Result<String, ParseError<'i, ()>> {
        let ident = p.expect_ident()?.clone();
        p.expect_exhausted()?;
        let s = ident.as_ref();
        let bare = s.strip_prefix("--").unwrap_or(s).to_owned();
        if bare.is_empty() {
            return Err(p.new_error_for_next_token());
        }
        Ok(bare)
    });
    match attempt {
        Ok(name) => AtRuleKind::SpotColor(name),
        Err(_) => AtRuleKind::SpotColorInvalid,
    }
}

/// One parsed descriptor inside an `@spot-color { … }` block.
enum SpotColorDescriptor {
    InkName(String),
    Tint(f32),
    Fallback(crate::css::value::Color),
}

/// Walk the `{ … }` body of an `@spot-color` rule and assemble a
/// [`ParsedSpotColor`].
///
/// Returns `Err(())` when the rule's required descriptors are missing
/// (`ink-name` and `fallback`). The `tint` descriptor defaults to `1.0`
/// (full ink) when omitted — matches the print-shop convention that
/// "spot ink at 100%" is the canonical case.
fn parse_spot_color_block(input: &mut Parser<'_, '_>, name: String) -> Result<ParsedSpotColor, ()> {
    let mut handler = SpotColorDeclHandler;
    let parser_body = RuleBodyParser::<_, SpotColorDescriptor, ()>::new(input, &mut handler);
    let mut ink_name: Option<String> = None;
    let mut tint: f32 = 1.0;
    let mut fallback: Option<crate::css::value::Color> = None;
    for descriptor in parser_body.flatten() {
        match descriptor {
            SpotColorDescriptor::InkName(s) => ink_name = Some(s),
            SpotColorDescriptor::Tint(t) => tint = t,
            SpotColorDescriptor::Fallback(c) => fallback = Some(c),
        }
    }
    if name.is_empty() {
        return Err(());
    }
    let ink_name = ink_name.ok_or(())?;
    let fallback = fallback.ok_or(())?;
    Ok(ParsedSpotColor {
        name,
        ink_name,
        tint,
        fallback,
    })
}

struct SpotColorDeclHandler;

impl<'i> DeclarationParser<'i> for SpotColorDeclHandler {
    type Declaration = SpotColorDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let lower = ascii_lower(&name);
        let location = input.current_source_location();
        let descriptor = match lower.as_str() {
            "ink-name" => {
                // Author-supplied PDF /Separation name. Quoted strings
                // are the canonical form (allows spaces and Pantone
                // codes); bare idents are accepted too.
                let s = if let Ok(quoted) =
                    input.try_parse(|p| p.expect_string().map(|s| s.as_ref().to_owned()))
                {
                    quoted
                } else {
                    let ident = input.expect_ident()?.clone();
                    ident.as_ref().to_owned()
                };
                SpotColorDescriptor::InkName(s)
            }
            "tint" => {
                let raw = if let Ok(pct) = input.try_parse(|p| p.expect_percentage()) {
                    pct
                } else {
                    input.expect_number()?
                };
                SpotColorDescriptor::Tint(raw.clamp(0.0, 1.0))
            }
            "fallback" => {
                let color = match parse_color_value(input)? {
                    CssValue::Color(c) => c,
                    _ => return Err(location.new_unexpected_token_error(Token::Ident(name))),
                };
                SpotColorDescriptor::Fallback(color)
            }
            _ => return Err(location.new_unexpected_token_error(Token::Ident(name))),
        };
        input.expect_exhausted()?;
        Ok(descriptor)
    }
}

impl<'i> AtRuleParser<'i> for SpotColorDeclHandler {
    type Prelude = ();
    type AtRule = SpotColorDescriptor;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for SpotColorDeclHandler {
    type Prelude = ();
    type QualifiedRule = SpotColorDescriptor;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, SpotColorDescriptor, ()> for SpotColorDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

// -----------------------------------------------------------------------------
// `@page` body parser (Issue 34)
// -----------------------------------------------------------------------------

/// Length-to-point conversion factors. Hard-coded here rather than
/// imported from `style::computed::compute` to keep the parser a leaf
/// module (no upward dependency on the compute pass). The numbers are
/// the CSS Values 3 §6.1 ratios; they match the constants in
/// `compute::PX_TO_PT` / `MM_TO_PT` / etc bit-for-bit.
const PAGE_MM_TO_PT: f32 = 72.0 / 25.4;
const PAGE_CM_TO_PT: f32 = 10.0 * PAGE_MM_TO_PT;
const PAGE_IN_TO_PT: f32 = 72.0;
const PAGE_PC_TO_PT: f32 = 12.0;
const PAGE_PX_TO_PT: f32 = 0.75;

/// One parsed declaration inside a `@page { ... }` body.
///
/// Phase 2 accepts only the page-geometry descriptors: `size`, `margin`,
/// and the four `margin-*` longhands. Anything else surfaces as a parse
/// error and the declaration is dropped (CSS error recovery — the rest
/// of the block keeps parsing). `margin` is pre-expanded into four sides
/// during parsing so the rule can be merged with longhands in source
/// order without a separate cascade pass.
enum PageDescriptor {
    /// `size: A4 landscape;` — captured into the `(size, orientation)`
    /// tuple. Either half may be `None` when the source only declared
    /// the other (e.g. bare `size: landscape;` yields
    /// `(None, Some(Landscape))`).
    Size {
        size: Option<PageSize>,
        orientation: Option<Orientation>,
    },
    /// `margin-top: 15mm;` and friends. Each variant carries the
    /// already-resolved point value so the merge pass doesn't have to
    /// re-do the unit conversion.
    MarginTop(f32),
    MarginRight(f32),
    MarginBottom(f32),
    MarginLeft(f32),
    /// `margin: <one-to-four lengths>;` — pre-expanded into all four
    /// sides per CSS Backgrounds 3 §3.1 (the shorthand rules are
    /// identical to padding's). Carried as four values so a later
    /// longhand override only patches the side it names.
    Margin {
        top: f32,
        right: f32,
        bottom: f32,
        left: f32,
    },
    /// Issue 51 — one parsed margin-box at-rule (`@top-left { ... }`
    /// and the five siblings) inside the `@page` body. The cssparser
    /// `RuleBodyParser` returns each margin box as a single item next
    /// to the `size` / `margin` declarations; the outer loop sorts them
    /// into [`ParsedPageRule::margin_boxes`] in source order.
    MarginBox(ParsedMarginBox),
    /// Issue 55 — `marks: crop | cross | crop cross | none`. The
    /// resolved [`MarksSpec`] is captured here so the merge pass can
    /// overwrite a lower-priority entry without re-parsing.
    Marks(MarksSpec),
    /// Issue 55 — `bleed: auto | <length>` shorthand. Pre-expanded
    /// into four side values at parse time so the merge pass can
    /// fold a longhand override on top without re-parsing. Stored as
    /// a typed [`BleedValue`] because `auto` and a declared length
    /// resolve differently at per-page time (the `auto` arm consults
    /// the effective `marks` value before producing a length).
    Bleed {
        top: BleedValue,
        right: BleedValue,
        bottom: BleedValue,
        left: BleedValue,
    },
    /// Issue 90 — `bleed-top: auto | <length>` longhand. Mirrors the
    /// per-side `margin-*` longhands; writes only its own side and
    /// lets the merge pass inherit the others from the shorthand or
    /// a lower-priority rule.
    BleedTop(BleedValue),
    BleedRight(BleedValue),
    BleedBottom(BleedValue),
    BleedLeft(BleedValue),
    /// Issue 90 (55.2) — `background-color` declared on `@page`. The
    /// PDF emit pass paints the resolved colour over the MediaBox so
    /// backgrounds extend through the bleed area.
    ///
    /// Issue 124 — widened from `Rgb` to typed [`Color`] so the
    /// `cmyk(...)` / `device-cmyk(...)` / `color(--name ...)` source
    /// survives the parser surface without collapsing to sRGB.
    BackgroundColor(crate::css::value::Color),
    /// Issue 91 (56.4) — `@footnote { … }` nested at-rule body. Folded
    /// into [`ParsedPageRule::footnote_at_rule`] in source order; the
    /// last `@footnote` block in a given `@page` wins (later source
    /// order overrides earlier, mirroring CSS cascade semantics).
    Footnote(ParsedFootnoteAtRule),
    /// Issue 100 — `art-box: <length>` shorthand. The parser
    /// pre-expands the single length into the four per-side
    /// descriptors at parse time so the merge pass in
    /// [`parse_page_block`] can apply a per-side longhand override on
    /// top without re-parsing. The shorthand path is load-bearing
    /// for WASM parity: existing fixtures that author `art-box: 5mm`
    /// must continue to produce byte-identical output.
    ArtBox {
        top: f32,
        right: f32,
        bottom: f32,
        left: f32,
    },
    /// Issue 126 — `art-box-top: <length>` longhand. Mirrors the
    /// per-side `bleed-*` longhands; writes only its own side and
    /// lets the merge pass inherit the others from the shorthand or
    /// a lower-priority rule.
    ArtBoxTop(f32),
    ArtBoxRight(f32),
    ArtBoxBottom(f32),
    ArtBoxLeft(f32),
    /// Issue 127 — `crop-box: <length>` shorthand. The parser
    /// pre-expands the single length into the four per-side
    /// descriptors at parse time so the merge pass in
    /// [`parse_page_block`] can apply a per-side longhand override on
    /// top without re-parsing. No fixture in the WASM-parity corpus
    /// declares `crop-box`, so the shorthand path has no byte-stable
    /// baseline to preserve; the design still mirrors `ArtBox` for
    /// surface symmetry.
    CropBox {
        top: f32,
        right: f32,
        bottom: f32,
        left: f32,
    },
    /// Issue 127 — `crop-box-top: <length>` longhand. Mirrors the
    /// per-side `art-box-*` longhands; writes only its own side and
    /// lets the merge pass inherit the others from the shorthand or
    /// a lower-priority rule.
    CropBoxTop(f32),
    CropBoxRight(f32),
    CropBoxBottom(f32),
    CropBoxLeft(f32),
}

/// Classify the prelude tokens of an `@page` rule into an
/// [`AtRuleKind`] variant. Issue 50.
///
/// Recognised forms:
///
///   *empty*    → `AtRuleKind::Page(None, PageSelector::Default)`
///   `:first`   → `AtRuleKind::Page(None, PageSelector::First)`
///   `:left`    → `AtRuleKind::Page(None, PageSelector::Left)`
///   `:right`   → `AtRuleKind::Page(None, PageSelector::Right)`
///   `cover`, `cover:first` → `AtRuleKind::Page(Some("cover"), …)`
///   (named pages, CSS Paged Media 3 §3.3)
///
/// Anything else — unsupported
/// pseudo-classes (`:blank`, `:nth-child(...)`), comma-separated
/// selector lists, or arbitrary tokens — yields
/// `AtRuleKind::PageInvalidPrelude`, which causes the rule to be
/// dropped and a `DiagCode::ParseCss` diagnostic to fire later in the
/// pipeline. `:blank` and selector lists are still out of scope.
///
/// The function reads tokens *peekably* through `try_parse` so a
/// rejected branch doesn't leave the input pointer mid-stream — the
/// outer `parse_prelude` then drains the rest, which is harmless when
/// we're returning the invalid-prelude variant anyway.
fn parse_page_prelude<'i, 't>(input: &mut Parser<'i, 't>) -> AtRuleKind {
    // Trim leading whitespace by peeking; an empty prelude is the
    // canonical bare `@page { ... }` form.
    if input.is_exhausted() {
        return AtRuleKind::Page(None, PageSelector::Default);
    }
    // CSS Paged Media 3 §3.3 — an optional page name (`@page cover`),
    // case-sensitive like any custom identifier. The CSS-wide keywords
    // and `auto` (the `page` property's own keyword) cannot name a page.
    let name = input
        .try_parse(|p| -> Result<String, ParseError<'i, ()>> {
            let ident = p.expect_ident()?.clone();
            let lower = ascii_lower(&ident);
            if matches!(
                lower.as_str(),
                "auto" | "inherit" | "initial" | "unset" | "revert" | "default"
            ) {
                return Err(p
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
            Ok(ident.to_string())
        })
        .ok();
    if input.is_exhausted() {
        return match name {
            Some(name) => AtRuleKind::Page(Some(name), PageSelector::Default),
            None => AtRuleKind::PageInvalidPrelude,
        };
    }
    // Try to consume `:` followed by a recognised ident.
    let attempt = input.try_parse(|p| -> Result<PageSelector, ParseError<'i, ()>> {
        let token = p.next()?.clone();
        match token {
            Token::Colon => {
                let ident = p.expect_ident()?.clone();
                let lower = ascii_lower(&ident);
                match lower.as_str() {
                    "first" => Ok(PageSelector::First),
                    "left" => Ok(PageSelector::Left),
                    "right" => Ok(PageSelector::Right),
                    _ => Err(p
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident))),
                }
            }
            other => Err(p
                .current_source_location()
                .new_unexpected_token_error(other)),
        }
    });
    let selector = match attempt {
        Ok(s) => s,
        Err(_) => return AtRuleKind::PageInvalidPrelude,
    };
    // After a recognised pseudo-class the prelude must be empty —
    // selector lists (`@page :left, :right { ... }`) are out of scope;
    // treating them as the recognised single-selector form would
    // silently mis-route declarations. Anything left over flips us
    // back to invalid.
    if input.is_exhausted() {
        AtRuleKind::Page(name, selector)
    } else {
        AtRuleKind::PageInvalidPrelude
    }
}

/// Walk the `{ ... }` body of an `@page` rule and assemble a
/// [`ParsedPageRule`]. Always returns a value (possibly all-`None`); CSS
/// error recovery is per-declaration — malformed declarations are
/// counted into [`ParsedPageRule::invalid_declarations`] (the pipeline
/// pumps one `DiagCode::ParseCss` per bad declaration) and the surviving
/// declarations contribute.
fn parse_page_block(input: &mut Parser<'_, '_>) -> ParsedPageRule {
    let mut handler = PageDeclHandler;
    let mut parser_body = RuleBodyParser::<_, PageDescriptor, ()>::new(input, &mut handler);
    let mut size: Option<PageSize> = None;
    let mut orientation: Option<Orientation> = None;
    // We start with `None`-margins and write each declaration into the
    // four sides in source order. `margin: ...` writes all four; a
    // longhand only writes its own side. The final `Margins` is built
    // from whatever non-`None` sides we collected — if none of the four
    // were ever written, `margins` stays `None` and the pipeline keeps
    // its default.
    let mut m_top: Option<f32> = None;
    let mut m_right: Option<f32> = None;
    let mut m_bottom: Option<f32> = None;
    let mut m_left: Option<f32> = None;
    let mut invalid: u32 = 0;
    let mut margin_boxes: Vec<ParsedMarginBox> = Vec::new();
    // Issue 55 — `marks` / `bleed` descriptors. Each is `Option`al on
    // the parsed rule so the per-page resolver can detect "not
    // declared by this rule" and inherit from a lower-priority bucket.
    let mut marks: Option<MarksSpec> = None;
    // Issue 90 — per-side bleed slots. The `bleed: ...` shorthand
    // writes all four; per-side longhands write only their own side.
    // Source order matters: a longhand declared after a shorthand
    // overrides only the named side.
    let mut bleed_top: Option<BleedValue> = None;
    let mut bleed_right: Option<BleedValue> = None;
    let mut bleed_bottom: Option<BleedValue> = None;
    let mut bleed_left: Option<BleedValue> = None;
    let mut background_color: Option<crate::css::value::Color> = None;
    let mut footnote_at_rule: Option<ParsedFootnoteAtRule> = None;
    // Issue 100 / 126 — per-side `art-box-*` slots. The `art-box`
    // shorthand pre-expands to all four sides at parse time; per-side
    // longhands write only their own side. Source order matters: a
    // longhand declared after a shorthand overrides only the named
    // side. `None` means the rule did not declare the descriptor and
    // the resolver inherits from a lower-priority bucket (ultimately
    // falling back to the initial value of zero — ArtBox == TrimBox).
    let mut art_inset_top: Option<f32> = None;
    let mut art_inset_right: Option<f32> = None;
    let mut art_inset_bottom: Option<f32> = None;
    let mut art_inset_left: Option<f32> = None;
    // Issue 127 — per-side `crop-box-*` slots. The `crop-box`
    // shorthand pre-expands to all four sides at parse time; per-side
    // longhands write only their own side. `None` means the rule did
    // not declare the descriptor and the resolver inherits from a
    // lower-priority bucket; if every bucket leaves every slot `None`,
    // the resolver returns `None` and the PDF emit pass skips the
    // `/CropBox` write — preserving WASM-parity byte identity (no
    // fixture declares `crop-box`).
    let mut crop_inset_top: Option<f32> = None;
    let mut crop_inset_right: Option<f32> = None;
    let mut crop_inset_bottom: Option<f32> = None;
    let mut crop_inset_left: Option<f32> = None;
    // Manual loop rather than `flatten()` so we can count the dropped
    // declarations and surface them as `DiagCode::ParseCss` from the
    // pipeline (Issue 34 acceptance).
    for result in &mut parser_body {
        let descriptor = match result {
            Ok(d) => d,
            Err(_) => {
                invalid = invalid.saturating_add(1);
                continue;
            }
        };
        match descriptor {
            PageDescriptor::Size {
                size: s,
                orientation: o,
            } => {
                if s.is_some() {
                    size = s;
                }
                if o.is_some() {
                    orientation = o;
                }
            }
            PageDescriptor::MarginTop(v) => m_top = Some(v),
            PageDescriptor::MarginRight(v) => m_right = Some(v),
            PageDescriptor::MarginBottom(v) => m_bottom = Some(v),
            PageDescriptor::MarginLeft(v) => m_left = Some(v),
            PageDescriptor::Margin {
                top,
                right,
                bottom,
                left,
            } => {
                m_top = Some(top);
                m_right = Some(right);
                m_bottom = Some(bottom);
                m_left = Some(left);
            }
            PageDescriptor::MarginBox(mb) => margin_boxes.push(mb),
            PageDescriptor::Marks(spec) => marks = Some(spec),
            PageDescriptor::Bleed {
                top,
                right,
                bottom,
                left,
            } => {
                bleed_top = Some(top);
                bleed_right = Some(right);
                bleed_bottom = Some(bottom);
                bleed_left = Some(left);
            }
            PageDescriptor::BleedTop(v) => bleed_top = Some(v),
            PageDescriptor::BleedRight(v) => bleed_right = Some(v),
            PageDescriptor::BleedBottom(v) => bleed_bottom = Some(v),
            PageDescriptor::BleedLeft(v) => bleed_left = Some(v),
            PageDescriptor::BackgroundColor(color) => background_color = Some(color),
            PageDescriptor::Footnote(fb) => footnote_at_rule = Some(fb),
            PageDescriptor::ArtBox {
                top,
                right,
                bottom,
                left,
            } => {
                art_inset_top = Some(top);
                art_inset_right = Some(right);
                art_inset_bottom = Some(bottom);
                art_inset_left = Some(left);
            }
            PageDescriptor::ArtBoxTop(v) => art_inset_top = Some(v),
            PageDescriptor::ArtBoxRight(v) => art_inset_right = Some(v),
            PageDescriptor::ArtBoxBottom(v) => art_inset_bottom = Some(v),
            PageDescriptor::ArtBoxLeft(v) => art_inset_left = Some(v),
            PageDescriptor::CropBox {
                top,
                right,
                bottom,
                left,
            } => {
                crop_inset_top = Some(top);
                crop_inset_right = Some(right);
                crop_inset_bottom = Some(bottom);
                crop_inset_left = Some(left);
            }
            PageDescriptor::CropBoxTop(v) => crop_inset_top = Some(v),
            PageDescriptor::CropBoxRight(v) => crop_inset_right = Some(v),
            PageDescriptor::CropBoxBottom(v) => crop_inset_bottom = Some(v),
            PageDescriptor::CropBoxLeft(v) => crop_inset_left = Some(v),
        }
    }
    // Issue 415 — keep the per-side `Option<f32>` slots verbatim. The
    // parser no longer fills unset sides from `Margins::DEFAULT`: an
    // undeclared side must cascade from a lower-specificity rule at
    // resolve time, with the UA default applied only as the final base
    // (the per-page resolver's `base_margins` argument).
    ParsedPageRule {
        // Selector is overwritten by the at-rule dispatch in
        // `parse_block` once the prelude classification is in hand;
        // this is just the placeholder default for the parse path
        // that doesn't go through `parse_page_prelude` (e.g. the
        // invalid-prelude arm parses + discards the body).
        selector: PageSelector::Default,
        name: None,
        size,
        orientation,
        margin_top: m_top,
        margin_right: m_right,
        margin_bottom: m_bottom,
        margin_left: m_left,
        invalid_declarations: invalid,
        margin_boxes,
        marks,
        bleed_top,
        bleed_right,
        bleed_bottom,
        bleed_left,
        background_color,
        footnote_at_rule,
        art_inset_top,
        art_inset_right,
        art_inset_bottom,
        art_inset_left,
        crop_inset_top,
        crop_inset_right,
        crop_inset_bottom,
        crop_inset_left,
    }
}

// -----------------------------------------------------------------------------
// Margin-box body parser (Issue 51)
// -----------------------------------------------------------------------------

/// Walk the `{ ... }` body of one `@top-*` / `@bottom-*` margin-box
/// at-rule and assemble a [`ParsedMarginBox`]. Phase 3 honours a
/// narrow property surface (`content`, `color`, `font-size`,
/// `font-family`); other declarations parse through the general
/// `parse_property` dispatch so a future widening doesn't require a
/// parser change — they are recorded but the layout pass ignores them.
fn parse_margin_box_block(input: &mut Parser<'_, '_>, slot: MarginBoxSlot) -> ParsedMarginBox {
    let mut handler = MarginBoxDeclHandler;
    let mut parser_body = RuleBodyParser::<_, ParsedDeclaration, ()>::new(input, &mut handler);
    let mut box_rule = ParsedMarginBox {
        slot,
        ..ParsedMarginBox::default()
    };
    for result in &mut parser_body {
        let decl = match result {
            Ok(d) => d,
            Err(_) => {
                box_rule.invalid_declarations = box_rule.invalid_declarations.saturating_add(1);
                continue;
            }
        };
        match decl.property {
            Property::Content(v) => box_rule.content = Some(v),
            Property::Color(CssValue::Color(color)) => {
                // Issue 98 (closes DEVIATIONS 73.E) — typed `Color`
                // flows into the margin-box parsed value verbatim.
                // `Color::Named` is resolved at the per-page emit
                // boundary, mirroring Issue 96's `Property::Color` arm.
                box_rule.color = Some(color);
            }
            Property::FontSize(CssValue::Length(LengthValue { value, unit })) => {
                if let Some(pt) = length_to_pt(value, unit) {
                    box_rule.font_size = Some(pt);
                }
            }
            Property::FontFamily(CssValue::Ident(name)) => {
                box_rule.font_family = Some(name);
            }
            // Everything else parses but is layout-inert for now —
            // forward compatibility for the wider Phase 4 surface.
            _ => {}
        }
    }
    box_rule
}

/// Walk the `{ ... }` body of one `@footnote { … }` nested at-rule
/// (Issue 91 — deviation 56.4). Accepts a narrow five-descriptor
/// surface (`border-top`, `padding-top`, `font-size`, `color`,
/// `background-color`). Other properties parse through
/// [`parse_property`] but are recorded into
/// [`ParsedFootnoteAtRule::invalid_declarations`] for the pipeline
/// to surface as one `DiagCode::ParseCss` warning per count.
fn parse_footnote_at_rule_block(input: &mut Parser<'_, '_>) -> ParsedFootnoteAtRule {
    let mut handler = MarginBoxDeclHandler;
    let mut parser_body = RuleBodyParser::<_, ParsedDeclaration, ()>::new(input, &mut handler);
    let mut rule = ParsedFootnoteAtRule::default();
    for result in &mut parser_body {
        let decl = match result {
            Ok(d) => d,
            Err(_) => {
                rule.invalid_declarations = rule.invalid_declarations.saturating_add(1);
                continue;
            }
        };
        match decl.property {
            Property::BorderTop(bs) => rule.border_top = Some(bs),
            Property::PaddingTop(CssValue::Length(LengthValue { value, unit })) => {
                if let Some(pt) = length_to_pt(value, unit) {
                    rule.padding_top = Some(pt);
                }
            }
            Property::FontSize(CssValue::Length(LengthValue { value, unit })) => {
                if let Some(pt) = length_to_pt(value, unit) {
                    rule.font_size = Some(pt);
                }
            }
            Property::Color(CssValue::Color(color)) => {
                rule.color = Some(color.to_rgb_fallback());
            }
            Property::BackgroundColor(CssValue::Color(color)) => {
                rule.background_color = Some(color.to_rgb_fallback());
            }
            // Phase 4 surface is intentionally narrow. Other properties
            // parse cleanly via `parse_property` but the layout pass
            // doesn't honour them — record into the invalid count so
            // the pipeline can warn.
            _ => {
                rule.invalid_declarations = rule.invalid_declarations.saturating_add(1);
            }
        }
    }
    rule
}

/// Issue 109 — walk the `{ … }` body of one top-level `@endnotes { … }`
/// at-rule. Mirrors [`parse_footnote_at_rule_block`] for the styling
/// descriptors (`border-top`, `padding-top`, `font-size`, `color`,
/// `background-color`); Issue 135 (closes 109.D) additionally
/// recognises the `range: document | section` descriptor through a
/// dedicated [`EndnotesDeclHandler`] that catches the `range` ident
/// before delegating to the regular property parser.
fn parse_endnotes_at_rule_block(input: &mut Parser<'_, '_>) -> ParsedEndnotesAtRule {
    let mut handler = EndnotesDeclHandler;
    let mut parser_body = RuleBodyParser::<_, EndnotesDecl, ()>::new(input, &mut handler);
    let mut rule = ParsedEndnotesAtRule::default();
    for result in &mut parser_body {
        let decl = match result {
            Ok(d) => d,
            Err(_) => {
                rule.invalid_declarations = rule.invalid_declarations.saturating_add(1);
                continue;
            }
        };
        match decl {
            EndnotesDecl::Range(r) => rule.range = r,
            EndnotesDecl::Property(p) => match *p {
                Property::BorderTop(bs) => rule.border_top = Some(bs),
                Property::PaddingTop(CssValue::Length(LengthValue { value, unit })) => {
                    if let Some(pt) = length_to_pt(value, unit) {
                        rule.padding_top = Some(pt);
                    }
                }
                Property::FontSize(CssValue::Length(LengthValue { value, unit })) => {
                    if let Some(pt) = length_to_pt(value, unit) {
                        rule.font_size = Some(pt);
                    }
                }
                Property::Color(CssValue::Color(color)) => {
                    rule.color = Some(color.to_rgb_fallback());
                }
                Property::BackgroundColor(CssValue::Color(color)) => {
                    rule.background_color = Some(color.to_rgb_fallback());
                }
                _ => {
                    rule.invalid_declarations = rule.invalid_declarations.saturating_add(1);
                }
            },
        }
    }
    rule
}

/// Issue 135 — internal declaration shape used by
/// [`EndnotesDeclHandler`]. The `range` descriptor is an
/// `@endnotes`-only ident; everything else routes through the regular
/// [`parse_property`] dispatch so the existing styling surface stays
/// unchanged.
enum EndnotesDecl {
    Range(EndnotesRange),
    Property(Box<Property>),
}

/// Issue 135 — [`DeclarationParser`] for `@endnotes { … }` blocks.
/// Mirrors [`MarginBoxDeclHandler`] but catches the `range` ident
/// before [`parse_property`] gets a chance to reject it.
struct EndnotesDeclHandler;

impl<'i> DeclarationParser<'i> for EndnotesDeclHandler {
    type Declaration = EndnotesDecl;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        if ascii_lower(&name) == "range" {
            let ident = input.expect_ident()?.clone();
            input.expect_exhausted()?;
            let value = match ascii_lower(&ident).as_str() {
                "document" => EndnotesRange::Document,
                "section" => EndnotesRange::Section,
                _ => {
                    return Err(input.new_custom_error(()));
                }
            };
            return Ok(EndnotesDecl::Range(value));
        }
        let property = parse_property(&name, input)?;
        let _ = input.try_parse(cssparser::parse_important).is_ok();
        input.expect_exhausted()?;
        Ok(EndnotesDecl::Property(Box::new(property)))
    }
}

impl<'i> AtRuleParser<'i> for EndnotesDeclHandler {
    type Prelude = ();
    type AtRule = EndnotesDecl;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for EndnotesDeclHandler {
    type Prelude = ();
    type QualifiedRule = EndnotesDecl;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, EndnotesDecl, ()> for EndnotesDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Resolve a length token (px / pt / mm / cm / in / pc) to points.
/// Returns `None` for percentage / em / rem / vw / vh — the margin-box
/// font-size is layout-context-free here.
fn length_to_pt(value: f32, unit: LengthUnit) -> Option<f32> {
    match unit {
        LengthUnit::Pt => Some(value),
        LengthUnit::Px => Some(value * PAGE_PX_TO_PT),
        LengthUnit::Mm => Some(value * PAGE_MM_TO_PT),
        LengthUnit::Cm => Some(value * PAGE_CM_TO_PT),
        LengthUnit::In => Some(value * PAGE_IN_TO_PT),
        LengthUnit::Pc => Some(value * PAGE_PC_TO_PT),
        // em / rem / vw / vh / percent are not resolvable here. The
        // margin-box font cascade has no parent box, so font-relative
        // units would need a Phase 4 design pass. Drop with a parse
        // error effect (the declaration was already counted as
        // invalid by the caller if it returns None — but in practice
        // the cssparser returns the literal LengthValue so we just
        // drop here).
        _ => None,
    }
}

/// `DeclarationParser` for the body of a margin-box at-rule. Re-uses
/// the existing [`parse_property`] dispatch so every property the engine
/// knows about parses identically inside a margin box; the
/// [`parse_margin_box_block`] caller selects the four properties Phase
/// 3 honours and ignores the rest.
struct MarginBoxDeclHandler;

impl<'i> DeclarationParser<'i> for MarginBoxDeclHandler {
    type Declaration = ParsedDeclaration;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let property = parse_property(&name, input)?;
        let important = input.try_parse(cssparser::parse_important).is_ok();
        input.expect_exhausted()?;
        Ok(ParsedDeclaration {
            property,
            important,
            source_offset: start.position().byte_index() as u32,
        })
    }
}

impl<'i> AtRuleParser<'i> for MarginBoxDeclHandler {
    type Prelude = ();
    type AtRule = ParsedDeclaration;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for MarginBoxDeclHandler {
    type Prelude = ();
    type QualifiedRule = ParsedDeclaration;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, ParsedDeclaration, ()> for MarginBoxDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

struct PageDeclHandler;

impl<'i> DeclarationParser<'i> for PageDeclHandler {
    type Declaration = PageDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let lower = ascii_lower(&name);
        let descriptor = match lower.as_str() {
            "size" => parse_page_size_value(input)?,
            "margin" => parse_page_margin_shorthand(input)?,
            "margin-top" => PageDescriptor::MarginTop(parse_page_length_pt(input)?),
            "margin-right" => PageDescriptor::MarginRight(parse_page_length_pt(input)?),
            "margin-bottom" => PageDescriptor::MarginBottom(parse_page_length_pt(input)?),
            "margin-left" => PageDescriptor::MarginLeft(parse_page_length_pt(input)?),
            // Issue 55 — printer's marks + bleed.
            "marks" => PageDescriptor::Marks(parse_page_marks_value(input)?),
            "bleed" => {
                // Issue 90 — the `bleed` shorthand pre-expands into
                // the four per-side descriptors at parse time, so the
                // merge pass in `parse_page_block` can apply a
                // per-side longhand override on top without re-parsing.
                let v = parse_page_bleed_value(input)?;
                PageDescriptor::Bleed {
                    top: v,
                    right: v,
                    bottom: v,
                    left: v,
                }
            }
            "bleed-top" => PageDescriptor::BleedTop(parse_page_bleed_value(input)?),
            "bleed-right" => PageDescriptor::BleedRight(parse_page_bleed_value(input)?),
            "bleed-bottom" => PageDescriptor::BleedBottom(parse_page_bleed_value(input)?),
            "bleed-left" => PageDescriptor::BleedLeft(parse_page_bleed_value(input)?),
            // Issue 100 / 126 — `art-box: <length>` shorthand + per-side
            // `art-box-*` longhands. The grammar mirrors `bleed`
            // (absolute lengths only — `px / pt / mm / cm / in / pc`);
            // negative lengths are rejected because they'd grow the
            // ArtBox past the TrimBox, violating PDF/X-4 §6.3's
            // containment chain. The shorthand pre-expands into the
            // four per-side descriptors at parse time so the merge pass
            // in `parse_page_block` can apply a per-side longhand
            // override on top without re-parsing — and so the
            // load-bearing WASM-parity guarantee (`art-box: 5mm`
            // produces byte-identical output) is preserved verbatim:
            // all four sides receive the same `f32` bit pattern.
            "art-box" => {
                let pt = parse_page_length_pt(input)?;
                if pt < 0.0 {
                    return Err(input.new_error_for_next_token());
                }
                PageDescriptor::ArtBox {
                    top: pt,
                    right: pt,
                    bottom: pt,
                    left: pt,
                }
            }
            "art-box-top" => PageDescriptor::ArtBoxTop(parse_page_art_box_length(input)?),
            "art-box-right" => PageDescriptor::ArtBoxRight(parse_page_art_box_length(input)?),
            "art-box-bottom" => PageDescriptor::ArtBoxBottom(parse_page_art_box_length(input)?),
            "art-box-left" => PageDescriptor::ArtBoxLeft(parse_page_art_box_length(input)?),
            // Issue 127 — `crop-box: <length>` shorthand + per-side
            // `crop-box-*` longhands. The grammar mirrors `art-box`
            // (absolute lengths only — `px / pt / mm / cm / in / pc`);
            // negative lengths are rejected because they'd grow the
            // CropBox past the MediaBox, which has no PDF/X-4
            // analogue. The shorthand pre-expands into the four
            // per-side descriptors at parse time so the merge pass in
            // `parse_page_block` can apply a per-side longhand
            // override on top without re-parsing.
            "crop-box" => {
                let pt = parse_page_length_pt(input)?;
                if pt < 0.0 {
                    return Err(input.new_error_for_next_token());
                }
                PageDescriptor::CropBox {
                    top: pt,
                    right: pt,
                    bottom: pt,
                    left: pt,
                }
            }
            "crop-box-top" => PageDescriptor::CropBoxTop(parse_page_crop_box_length(input)?),
            "crop-box-right" => PageDescriptor::CropBoxRight(parse_page_crop_box_length(input)?),
            "crop-box-bottom" => PageDescriptor::CropBoxBottom(parse_page_crop_box_length(input)?),
            "crop-box-left" => PageDescriptor::CropBoxLeft(parse_page_crop_box_length(input)?),
            // Issue 90 (55.2) — `background-color` on `@page` paints
            // a rectangle over the MediaBox at PDF emit time so the
            // background extends through the bleed area.
            //
            // Issue 124 — typed `Color` survives the parser surface
            // verbatim (was: collapsed to sRGB via `.to_rgb_fallback()`).
            // The emit pass dispatches `Color::Cmyk` / `Color::Named` /
            // `Color::Spot` through the Issue 97 rect-fill helper so
            // `@page { background-color: cmyk(...) }` lands as
            // `c m y k k` in the content stream under a CMYK output
            // intent.
            "background-color" => {
                let value = parse_color_value(input)?;
                let color = match value {
                    CssValue::Color(c) => c,
                    _ => return Err(input.new_error_for_next_token()),
                };
                PageDescriptor::BackgroundColor(color)
            }
            _ => {
                // Phase 3 will widen the @page descriptor set; for now,
                // unknown descriptors are dropped per CSS error
                // recovery. Returning an unexpected-token error makes
                // the `flatten()` iterator skip just this declaration.
                return Err(input.new_error_for_next_token());
            }
        };
        input.expect_exhausted()?;
        Ok(descriptor)
    }
}

/// Marker carried from `PageDeclHandler::parse_prelude` (the inner
/// at-rule parser) to `parse_block` so the body handler knows which
/// of the six margin-box slots it is processing. Issue 51.
enum NestedAtRule {
    /// A recognised `@top-*` / `@bottom-*` margin-box rule. The body
    /// parser builds a [`ParsedMarginBox`] keyed to this slot.
    MarginBox(MarginBoxSlot),
    /// Issue 91 (56.4) — `@footnote { … }`. Phase 4 accepts a narrow
    /// five-descriptor surface (`border-top`, `padding-top`,
    /// `font-size`, `color`, `background-color`).
    Footnote,
    /// Anything else (`@top-left-corner`, `@left-top`, unknown
    /// at-rules). The body is parsed and dropped; one
    /// `DiagCode::ParseCss` warning fires from the pipeline by reading
    /// [`ParsedPageRule::invalid_declarations`].
    UnsupportedMarginBox,
}

impl<'i> AtRuleParser<'i> for PageDeclHandler {
    type Prelude = NestedAtRule;
    type AtRule = PageDescriptor;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        // Issue 51 — recognise the six supported margin-box at-rule
        // names. Anything else is folded into the
        // `UnsupportedMarginBox` arm so the outer iterator drains the
        // body without choking (CSS error recovery).
        if let Some(slot) = MarginBoxSlot::from_name(&name) {
            // Margin-box at-rules have no prelude — anything between
            // `@top-left` and the `{` is a parse error per CSS Paged
            // Media 3 §5.
            input.expect_exhausted()?;
            Ok(NestedAtRule::MarginBox(slot))
        } else if ascii_lower(&name) == "footnote" {
            // Issue 91 (56.4) — `@footnote { … }`. Prelude is empty
            // (no selectors); accept the bare form only.
            input.expect_exhausted()?;
            Ok(NestedAtRule::Footnote)
        } else {
            // Drain the prelude tokens and continue — the unsupported
            // arm parses + drops the body.
            while input.next().is_ok() {}
            Ok(NestedAtRule::UnsupportedMarginBox)
        }
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        match prelude {
            NestedAtRule::MarginBox(slot) => Ok(PageDescriptor::MarginBox(parse_margin_box_block(
                input, slot,
            ))),
            NestedAtRule::Footnote => Ok(PageDescriptor::Footnote(parse_footnote_at_rule_block(
                input,
            ))),
            NestedAtRule::UnsupportedMarginBox => {
                // Drain the body so the outer `RuleBodyParser` doesn't
                // trip on stale tokens. The dropped rule is counted
                // through the surrounding `parse_page_block` invalid-
                // declaration tally.
                let _ = parse_margin_box_block(input, MarginBoxSlot::TopLeft);
                // Return an error so the outer iterator records the
                // dropped at-rule via its parse-error path; the count
                // bumps `invalid_declarations` upstream.
                Err(
                    input.new_error(BasicParseErrorKind::AtRuleInvalid(CowRcStr::from(
                        "margin-box",
                    ))),
                )
            }
        }
    }
}

impl<'i> QualifiedRuleParser<'i> for PageDeclHandler {
    type Prelude = ();
    type QualifiedRule = PageDescriptor;
    type Error = ();
    // Margin boxes (`@top-left { … }`) are Phase 3 — they would appear
    // as qualified rules inside the `@page` body but the cssparser API
    // routes them through the `AtRuleParser` impl above anyway, since
    // they start with `@`.
}

impl<'i> RuleBodyItemParser<'i, PageDescriptor, ()> for PageDeclHandler {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Parse one absolute length token (px, pt, mm, cm, in, pc) into
/// **points**. Percentages, `em` / `rem`, and non-length tokens are
/// rejected — the `@page` margin is layout-context-free so font-relative
/// and viewport-relative units have no defined resolution here.
///
/// Bare `0` is accepted as `0 pt` (CSS Values 3 §5.3).
fn parse_page_length_pt<'i, 't>(input: &mut Parser<'i, 't>) -> Result<f32, ParseError<'i, ()>> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    match token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let unit_lower = ascii_lower(unit);
            match unit_lower.as_str() {
                "pt" => Ok(value),
                "px" => Ok(value * PAGE_PX_TO_PT),
                "mm" => Ok(value * PAGE_MM_TO_PT),
                "cm" => Ok(value * PAGE_CM_TO_PT),
                "in" => Ok(value * PAGE_IN_TO_PT),
                "pc" => Ok(value * PAGE_PC_TO_PT),
                _ => Err(location.new_unexpected_token_error(Token::Dimension {
                    has_sign: false,
                    value,
                    int_value: None,
                    unit: unit.clone(),
                })),
            }
        }
        Token::Number { value: 0.0, .. } => Ok(0.0),
        other => Err(location.new_unexpected_token_error(other)),
    }
}

/// Issue 126 — parse one `art-box-*` longhand value (a single absolute
/// length in points). Mirrors the [`parse_page_length_pt`] grammar
/// (`px / pt / mm / cm / in / pc`) but additionally rejects negative
/// values up-front: a negative inset would grow the ArtBox past the
/// TrimBox, violating PDF/X-4 §6.3's `TrimBox ⊇ ArtBox` containment
/// chain. The shorthand entry point in [`PageDeclHandler::parse_value`]
/// applies the same negative-length guard for the `art-box: <length>`
/// path; this helper keeps the per-side longhands symmetric.
fn parse_page_art_box_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<f32, ParseError<'i, ()>> {
    let pt = parse_page_length_pt(input)?;
    if pt < 0.0 {
        return Err(input.new_error_for_next_token());
    }
    Ok(pt)
}

/// Issue 127 — parse one `crop-box-*` longhand value (a single
/// absolute length in points). Mirrors [`parse_page_art_box_length`]:
/// the grammar (`px / pt / mm / cm / in / pc`) is shared with the
/// other `@page` length descriptors, and negative values are rejected
/// up-front so the resolver never feeds a CropBox that would extend
/// past the MediaBox into [`crate::pdf::emit::validate_box_invariants`].
fn parse_page_crop_box_length<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<f32, ParseError<'i, ()>> {
    let pt = parse_page_length_pt(input)?;
    if pt < 0.0 {
        return Err(input.new_error_for_next_token());
    }
    Ok(pt)
}

/// Parse the `margin` shorthand inside `@page { ... }` following the
/// CSS Backgrounds 3 §3.1 shorthand rules:
///
/// * one value → all four sides equal;
/// * two values → top/bottom + right/left;
/// * three values → top, right/left, bottom;
/// * four values → top, right, bottom, left.
///
/// Values that aren't absolute lengths are rejected. Empty input is a
/// parse error (the shorthand requires at least one value).
fn parse_page_margin_shorthand<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PageDescriptor, ParseError<'i, ()>> {
    let mut values: Vec<f32> = Vec::with_capacity(4);
    while let Ok(v) = input.try_parse(parse_page_length_pt) {
        values.push(v);
        if values.len() == 4 {
            break;
        }
    }
    let (top, right, bottom, left) = match values.as_slice() {
        [v] => (*v, *v, *v, *v),
        [t, rl] => (*t, *rl, *t, *rl),
        [t, rl, b] => (*t, *rl, *b, *rl),
        [t, r, b, l] => (*t, *r, *b, *l),
        _ => return Err(input.new_error_for_next_token()),
    };
    Ok(PageDescriptor::Margin {
        top,
        right,
        bottom,
        left,
    })
}

/// Parse a `size` declaration value. Accepts any of:
///
/// * a named size keyword (`A3 | A4 | A5 | letter | legal | tabloid`),
/// * an orientation keyword (`portrait | landscape`),
/// * a named size + orientation (in either order),
/// * two absolute lengths → `PageSize::Custom`.
///
/// Returns the parsed `(size, orientation)` pair; either half may be
/// `None` when the source only declared the other.
fn parse_page_size_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<PageDescriptor, ParseError<'i, ()>> {
    // Try the two-length custom form first; if it succeeds it consumes
    // both numbers and leaves no orientation token to read.
    if let Ok((w, h)) = input.try_parse(|p| {
        let w = parse_page_length_pt(p)?;
        let h = parse_page_length_pt(p)?;
        Ok::<(f32, f32), ParseError<'i, ()>>((w, h))
    }) {
        return Ok(PageDescriptor::Size {
            size: Some(PageSize::custom(w, h)),
            orientation: None,
        });
    }

    // Otherwise the source is one or two idents in any order. We pull
    // up to two identifier tokens, classify each as a named size or
    // an orientation, and reject any pair that names the same axis
    // twice or names anything we don't recognise.
    let mut size: Option<PageSize> = None;
    let mut orientation: Option<Orientation> = None;
    for _ in 0..2 {
        let token_attempt = input.try_parse(|p| p.expect_ident().cloned());
        let Ok(ident) = token_attempt else {
            break;
        };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "a3" => set_size(&mut size, PageSize::A3, input, &ident)?,
            "a4" => set_size(&mut size, PageSize::A4, input, &ident)?,
            "a5" => set_size(&mut size, PageSize::A5, input, &ident)?,
            "letter" => set_size(&mut size, PageSize::Letter, input, &ident)?,
            "legal" => set_size(&mut size, PageSize::Legal, input, &ident)?,
            "tabloid" => set_size(&mut size, PageSize::Tabloid, input, &ident)?,
            "portrait" => set_orient(&mut orientation, Orientation::Portrait, input, &ident)?,
            "landscape" => set_orient(&mut orientation, Orientation::Landscape, input, &ident)?,
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)))
            }
        }
    }
    if size.is_none() && orientation.is_none() {
        return Err(input.new_error_for_next_token());
    }
    Ok(PageDescriptor::Size { size, orientation })
}

/// Stamp `slot` with `value`; if `slot` was already `Some`, the source
/// named the same axis twice (e.g. `size: A4 A3;`) — reject the whole
/// declaration.
fn set_size<'i>(
    slot: &mut Option<PageSize>,
    value: PageSize,
    input: &Parser<'i, '_>,
    ident: &CowRcStr<'i>,
) -> Result<(), ParseError<'i, ()>> {
    if slot.is_some() {
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident.clone())));
    }
    *slot = Some(value);
    Ok(())
}

/// Sibling of [`set_size`] for the orientation axis.
fn set_orient<'i>(
    slot: &mut Option<Orientation>,
    value: Orientation,
    input: &Parser<'i, '_>,
    ident: &CowRcStr<'i>,
) -> Result<(), ParseError<'i, ()>> {
    if slot.is_some() {
        return Err(input
            .current_source_location()
            .new_unexpected_token_error(Token::Ident(ident.clone())));
    }
    *slot = Some(value);
    Ok(())
}

/// Issue 55 + Issue 81 — parse the `marks` descriptor inside
/// `@page { ... }`.
///
/// Grammar per CSS Paged Media 3 §3.2:
///
///   ```text
///   marks: none | [ crop || cross || registration ]
///   ```
///
/// `none` clears every flag. `crop`, `cross` and `registration` may
/// appear in any order, at most once each. Issue 81 added the
/// `registration` keyword — it upgrades the register-cross marks to
/// the DeviceN "All" plates colour space. Anything else is a parse
/// error (the surrounding `parse_page_block` records the declaration
/// as invalid).
fn parse_page_marks_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<MarksSpec, ParseError<'i, ()>> {
    // Empty input is invalid — the shorthand requires at least one
    // keyword (`none` counts).
    let mut spec = MarksSpec::NONE;
    let mut saw_none = false;
    // Up to three keywords (crop / cross / registration) may appear.
    for _ in 0..3 {
        let ident_attempt = input.try_parse(|p| p.expect_ident().cloned());
        let Ok(ident) = ident_attempt else {
            break;
        };
        let lower = ascii_lower(&ident);
        match lower.as_str() {
            "none" => {
                if spec.any() || saw_none {
                    // `marks: none crop` or `marks: none none` — reject
                    // the whole declaration per the "either / or"
                    // grammar.
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)));
                }
                saw_none = true;
            }
            "crop" => {
                if saw_none || spec.crop {
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)));
                }
                spec.crop = true;
            }
            "cross" => {
                if saw_none || spec.cross {
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)));
                }
                spec.cross = true;
            }
            "registration" => {
                if saw_none || spec.registration {
                    return Err(input
                        .current_source_location()
                        .new_unexpected_token_error(Token::Ident(ident)));
                }
                spec.registration = true;
            }
            _ => {
                return Err(input
                    .current_source_location()
                    .new_unexpected_token_error(Token::Ident(ident)));
            }
        }
    }
    if !spec.any() && !saw_none {
        // No recognised keyword consumed — the declaration is empty.
        return Err(input.new_error_for_next_token());
    }
    Ok(spec)
}

/// Issue 55 — parse the `bleed` descriptor inside `@page { ... }`.
///
/// Grammar per CSS Paged Media 3 §3.2:
///
///   ```text
///   bleed: auto | <length>
///   ```
///
/// `auto` is the initial value; it resolves to `6 mm` when `marks` is
/// non-`none` and to zero otherwise (the resolver in `at_page` does
/// that arm). `<length>` accepts the same absolute-length unit set as
/// the `@page` margins (`px / pt / mm / cm / in / pc`); percentages
/// and font-relative units are rejected because the `@page` body is
/// font / layout-context-free.
///
/// Per-side longhands (`bleed-top` etc.) are out of scope for Phase 3
/// — see DEVIATIONS.md Issue 55.1.
fn parse_page_bleed_value<'i, 't>(
    input: &mut Parser<'i, 't>,
) -> Result<BleedValue, ParseError<'i, ()>> {
    // Try the `auto` keyword first; if it succeeds we're done.
    if let Ok(value) = input.try_parse(|p| -> Result<BleedValue, ParseError<'i, ()>> {
        let ident = p.expect_ident()?.clone();
        if ascii_lower(&ident).as_str() == "auto" {
            Ok(BleedValue::Auto)
        } else {
            Err(p
                .current_source_location()
                .new_unexpected_token_error(Token::Ident(ident)))
        }
    }) {
        return Ok(value);
    }
    // Otherwise the value must be one absolute length.
    let pt = parse_page_length_pt(input)?;
    Ok(BleedValue::Length(pt))
}
