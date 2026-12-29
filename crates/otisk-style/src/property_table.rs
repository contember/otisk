//! The per-property bookkeeping around [`Property`], generated from one
//! table.
//!
//! Each row names one or more `Property` variants, the CSS property name
//! they parse from (then any other name the parser maps onto the same
//! variants), whether the property is inherited, and the
//! [`ComputedStyle`] fields the property sets:
//!
//! ```text
//! Padding | PaddingShorthand => "padding", { padding, padding_percent };
//! Color => "color", inherited { color };
//! ```
//!
//! A shorthand lists the fields of every longhand it sets, reset-only
//! sub-properties included, because a CSS-wide keyword on a shorthand
//! applies to all of them (CSS Cascade 4 §7.3). `inherited` follows the
//! property's "Inherited:" line in its spec, and a shorthand is inherited
//! when all its longhands are.
//!
//! From the rows, [`property_table!`] generates:
//!
//! - `Property::table_name`, behind [`Property::name`];
//! - [`canonical_name`], which maps every name of a row to its first one.
//!   The parser records a CSS-wide keyword under that name in
//!   [`Property::CssWide`];
//! - [`copy_css_wide`], which resolves such a declaration by copying the
//!   row's fields from the parent (`inherit`, and `unset` on an inherited
//!   property) or from the initial style (`initial`, and `unset` on any
//!   other);
//! - [`copy_all`], the same for every row except `direction` (and `all`
//!   itself): the `all` shorthand (CSS Cascade 4 §3.2).
//!
//! The `Property` enum stays hand-written so the public API snapshot can
//! read it. A variant without a row, or a row naming a variant that does
//! not exist, fails to compile. The parser's name dispatch
//! (`css::parse::parse_property`) stays a hand-written match because
//! names and variants are not one to one (`padding` is `Padding` or
//! `PaddingShorthand` depending on the value); the guard tests in
//! `computed::compute` check it against this table.

use crate::computed::style::ComputedStyle;
use crate::css::property::Property;
use crate::css::value::CssWideKeyword;

/// The style a CSS-wide keyword copies from.
fn keyword_source<'a>(
    keyword: CssWideKeyword,
    inherited: bool,
    parent: &'a ComputedStyle,
    initial: &'a ComputedStyle,
) -> &'a ComputedStyle {
    match keyword {
        CssWideKeyword::Inherit => parent,
        CssWideKeyword::Initial => initial,
        CssWideKeyword::Unset if inherited => parent,
        CssWideKeyword::Unset => initial,
    }
}

/// `true` for a row marked `inherited`.
macro_rules! inherited_flag {
    () => {
        false
    };
    (inherited) => {
        true
    };
}

/// Expands the rows below; see the module docs for the row syntax. The
/// trailing `@no_computed_value:` list holds the variants that carry their
/// declared name in a `name` field and set nothing.
macro_rules! property_table {
    (
        $(
            $( $variant:ident )|+ => $name:literal $( | $alias:literal )*,
                $( $inherited:ident )? { $( $($field:ident).+ ),* $(,)? };
        )*
        @no_computed_value: $( $dynamic:ident ),+ $(,)?
    ) => {
        impl Property {
            /// The CSS property name; see [`Property::name`].
            pub(crate) fn table_name(&self) -> &str {
                match self {
                    $( $( Property::$variant { .. } )|+ => $name, )*
                    Property::CssWide { name, .. } => *name,
                    $( Property::$dynamic { name, .. } )|+ => name.as_str(),
                }
            }
        }

        /// The table's name for a lower-cased property name, or `None` for
        /// a property the engine does not model.
        pub(crate) fn canonical_name(name: &str) -> Option<&'static str> {
            match name {
                $( $name $( | $alias )* => Some($name), )*
                _ => None,
            }
        }

        /// Resolve `name: keyword` by copying the fields the property sets
        /// from `parent` or `initial`. `name` is a canonical name; `all` is
        /// [`copy_all`]'s job and copies nothing here.
        pub(crate) fn copy_css_wide(
            name: &str,
            keyword: CssWideKeyword,
            out: &mut ComputedStyle,
            parent: &ComputedStyle,
            initial: &ComputedStyle,
        ) {
            match name {
                $( $name => {
                    let _src = keyword_source(
                        keyword,
                        inherited_flag!($($inherited)?),
                        parent,
                        initial,
                    );
                    $( out.$($field).+ = _src.$($field).+.clone(); )*
                } )*
                _ => {}
            }
        }

        /// Resolve `all: keyword`: every row but `direction` (CSS Cascade 4
        /// §3.2 leaves it, and `unicode-bidi`, out).
        pub(crate) fn copy_all(
            keyword: CssWideKeyword,
            out: &mut ComputedStyle,
            parent: &ComputedStyle,
            initial: &ComputedStyle,
        ) {
            $(
                if $name != "direction" {
                    let _src = keyword_source(
                        keyword,
                        inherited_flag!($($inherited)?),
                        parent,
                        initial,
                    );
                    $( out.$($field).+ = _src.$($field).+.clone(); )*
                }
            )*
        }

        /// Every row as `(name, aliases, inherited, fields)`, for the guard
        /// tests. A field is spelled as in the row (`padding . top` may come
        /// out with spaces).
        #[cfg(test)]
        pub(crate) const TABLE_ROWS: &[(&str, &[&str], bool, &[&str])] = &[
            $( (
                $name,
                &[$($alias),*],
                inherited_flag!($($inherited)?),
                &[$( stringify!($($field).+) ),*],
            ), )*
        ];
    };
}

property_table! {
    Color => "color", inherited { color };
    FontSize => "font-size", inherited { font_size };
    FontFamily => "font-family", inherited { font_family };
    FontWeight => "font-weight", inherited { font_weight };
    Padding | PaddingShorthand => "padding", { padding, padding_percent };
    PaddingTop => "padding-top" | "padding-block-start",
        { padding.top, padding_percent.top, padding_percent.top_offset };
    PaddingRight => "padding-right" | "padding-inline-end",
        { padding.right, padding_percent.right, padding_percent.right_offset };
    PaddingBottom => "padding-bottom" | "padding-block-end",
        { padding.bottom, padding_percent.bottom, padding_percent.bottom_offset };
    PaddingLeft => "padding-left" | "padding-inline-start",
        { padding.left, padding_percent.left, padding_percent.left_offset };
    Margin | MarginShorthand => "margin",
        {
            margin, margin_percent, margin_left_auto, margin_right_auto, margin_top_auto,
            margin_bottom_auto
        };
    MarginTop => "margin-top" | "margin-block-start",
        { margin.top, margin_percent.top, margin_percent.top_offset, margin_top_auto };
    MarginRight => "margin-right" | "margin-inline-end",
        { margin.right, margin_percent.right, margin_percent.right_offset, margin_right_auto };
    MarginBottom => "margin-bottom" | "margin-block-end",
        { margin.bottom, margin_percent.bottom, margin_percent.bottom_offset, margin_bottom_auto };
    MarginLeft => "margin-left" | "margin-inline-start",
        { margin.left, margin_percent.left, margin_percent.left_offset, margin_left_auto };
    Width => "width" | "inline-size", { width };
    Height => "height" | "block-size", { height };
    BackgroundColor => "background-color", { background_color, background_spot };
    // `border` also resets `border-image` (CSS Backgrounds 3 §4.4).
    Border => "border",
        {
            border, border_image_source, border_image_slice, border_image_width,
            border_image_outset, border_image_repeat
        };
    BorderWidthShorthand => "border-width",
        { border.top.width, border.right.width, border.bottom.width, border.left.width };
    BorderColorShorthand => "border-color",
        {
            border.top.color, border.top.color_explicit, border.right.color,
            border.right.color_explicit, border.bottom.color, border.bottom.color_explicit,
            border.left.color, border.left.color_explicit
        };
    BorderStyleShorthand => "border-style",
        { border.top.style, border.right.style, border.bottom.style, border.left.style };
    BorderTop => "border-top" | "border-block-start", { border.top };
    BorderRight => "border-right" | "border-inline-end", { border.right };
    BorderBottom => "border-bottom" | "border-block-end", { border.bottom };
    BorderLeft => "border-left" | "border-inline-start", { border.left };
    BorderTopColor => "border-top-color" | "border-block-start-color",
        { border.top.color, border.top.color_explicit };
    BorderRightColor => "border-right-color" | "border-inline-end-color",
        { border.right.color, border.right.color_explicit };
    BorderBottomColor => "border-bottom-color" | "border-block-end-color",
        { border.bottom.color, border.bottom.color_explicit };
    BorderLeftColor => "border-left-color" | "border-inline-start-color",
        { border.left.color, border.left.color_explicit };
    BorderTopStyle => "border-top-style" | "border-block-start-style", { border.top.style };
    BorderRightStyle => "border-right-style" | "border-inline-end-style", { border.right.style };
    BorderBottomStyle => "border-bottom-style" | "border-block-end-style", { border.bottom.style };
    BorderLeftStyle => "border-left-style" | "border-inline-start-style", { border.left.style };
    BorderTopWidth => "border-top-width" | "border-block-start-width", { border.top.width };
    BorderRightWidth => "border-right-width" | "border-inline-end-width", { border.right.width };
    BorderBottomWidth => "border-bottom-width" | "border-block-end-width", { border.bottom.width };
    BorderLeftWidth => "border-left-width" | "border-inline-start-width", { border.left.width };
    // `outline-offset` is not a longhand of `outline` (CSS UI 4 §3.1).
    Outline => "outline", { outline.color, outline.style, outline.width };
    OutlineColor => "outline-color", { outline.color };
    OutlineStyle => "outline-style", { outline.style };
    OutlineWidth => "outline-width", { outline.width };
    OutlineOffset => "outline-offset", { outline.offset };
    BorderImage => "border-image",
        {
            border_image_source, border_image_slice, border_image_width, border_image_outset,
            border_image_repeat
        };
    BorderImageSource => "border-image-source", { border_image_source };
    BorderImageSlice => "border-image-slice", { border_image_slice };
    BorderImageWidth => "border-image-width", { border_image_width };
    BorderImageOutset => "border-image-outset", { border_image_outset };
    BorderImageRepeat => "border-image-repeat", { border_image_repeat };
    ListStyle => "list-style", inherited
        { list_style_type, list_style_position, list_style_image };
    ListStyleType => "list-style-type", inherited { list_style_type };
    ListStylePosition => "list-style-position", inherited { list_style_position };
    ListStyleImage => "list-style-image", inherited { list_style_image };
    Display => "display", { display };
    WhiteSpace => "white-space", inherited { white_space };
    TextDecoration => "text-decoration",
        {
            text_decoration, text_decoration_color, text_decoration_style,
            text_decoration_thickness
        };
    TextDecorationLine => "text-decoration-line", { text_decoration };
    TextDecorationColor => "text-decoration-color", { text_decoration_color };
    TextDecorationStyle => "text-decoration-style", { text_decoration_style };
    TextDecorationThickness => "text-decoration-thickness", { text_decoration_thickness };
    TextUnderlineOffset => "text-underline-offset", inherited { text_underline_offset };
    TextUnderlinePosition => "text-underline-position", inherited { text_underline_position };
    TextDecorationSkipInk => "text-decoration-skip-ink", inherited { text_decoration_skip_ink };
    TextEmphasis => "text-emphasis", inherited { text_emphasis_style, text_emphasis_color };
    TextEmphasisStyle => "text-emphasis-style", inherited { text_emphasis_style };
    TextEmphasisColor => "text-emphasis-color", inherited { text_emphasis_color };
    TextEmphasisPosition => "text-emphasis-position", inherited { text_emphasis_position };
    TextShadow => "text-shadow", inherited { text_shadow };
    Top => "top" | "inset-block-start", { inset_top };
    Right => "right" | "inset-inline-end", { inset_right };
    Bottom => "bottom" | "inset-block-end", { inset_bottom };
    Left => "left" | "inset-inline-start", { inset_left };
    // Logical properties map under the only supported writing mode,
    // `horizontal-tb` + `ltr`: block is top/bottom, inline is left/right.
    MarginBlock => "margin-block",
        {
            margin.top, margin.bottom, margin_percent.top, margin_percent.top_offset,
            margin_percent.bottom, margin_percent.bottom_offset, margin_top_auto,
            margin_bottom_auto
        };
    MarginInline => "margin-inline",
        {
            margin.left, margin.right, margin_percent.left, margin_percent.left_offset,
            margin_percent.right, margin_percent.right_offset, margin_left_auto,
            margin_right_auto
        };
    PaddingBlock => "padding-block",
        {
            padding.top, padding.bottom, padding_percent.top, padding_percent.top_offset,
            padding_percent.bottom, padding_percent.bottom_offset
        };
    PaddingInline => "padding-inline",
        {
            padding.left, padding.right, padding_percent.left, padding_percent.left_offset,
            padding_percent.right, padding_percent.right_offset
        };
    InsetBlock => "inset-block", { inset_top, inset_bottom };
    InsetInline => "inset-inline", { inset_left, inset_right };
    Inset => "inset", { inset_top, inset_right, inset_bottom, inset_left };
    BorderBlock => "border-block", { border.top, border.bottom };
    BorderInline => "border-inline", { border.left, border.right };
    MinWidth => "min-width" | "min-inline-size", { min_width };
    MinHeight => "min-height" | "min-block-size", { min_height };
    MaxWidth => "max-width" | "max-inline-size", { max_width };
    MaxHeight => "max-height" | "max-block-size", { max_height };
    TextIndent => "text-indent", inherited { text_indent };
    // The "set explicitly" and "reset implicitly" longhands of CSS Fonts 4
    // §2.8. `font-synthesis-*` and `font-palette` cascade independently.
    Font => "font", inherited
        {
            font_family, font_size, font_stretch, font_style, font_variant_caps, font_weight,
            line_height, font_feature_settings, font_kerning, font_language_override,
            font_optical_sizing, font_size_adjust, font_variant_alternates,
            font_variant_east_asian, font_variant_emoji, font_variant_ligatures,
            font_variant_numeric, font_variant_position, font_variation_settings
        };
    BoxSizing => "box-sizing", { box_sizing };
    BoxDecorationBreak => "box-decoration-break", { box_decoration_break };
    TextWrap => "text-wrap", inherited { text_wrap };
    TextOrientation => "text-orientation", inherited { text_orientation };
    Quotes => "quotes", inherited { quotes };
    PrintColorAdjust => "print-color-adjust", inherited { print_color_adjust };
    FontVariationSettings => "font-variation-settings", inherited { font_variation_settings };
    Page => "page", { page };
    ShapeMargin => "shape-margin", { shape_margin };
    ShapeImageThreshold => "shape-image-threshold", { shape_image_threshold };
    FontLanguageOverride => "font-language-override", inherited { font_language_override };
    FontOpticalSizing => "font-optical-sizing", inherited { font_optical_sizing };
    FontPalette => "font-palette", inherited { font_palette };
    FontVariantEmoji => "font-variant-emoji", inherited { font_variant_emoji };
    TextSpacing => "text-spacing", inherited { text_spacing };
    TextSpacingTrim => "text-spacing-trim", inherited { text_spacing_trim };
    LineBreak => "line-break", inherited { line_break };
    TextCombineUpright => "text-combine-upright", inherited { text_combine_upright };
    BackgroundAttachment => "background-attachment", { background_attachment };
    TextAlignAll => "text-align-all", inherited { text_align_all };
    WhiteSpaceCollapse => "white-space-collapse", inherited { white_space_collapse };
    BaselineShift => "baseline-shift", { baseline_shift };
    DominantBaseline => "dominant-baseline", inherited { dominant_baseline };
    InitialLetter => "initial-letter", { initial_letter };
    InitialLetterAlign => "initial-letter-align", inherited { initial_letter_align };
    InitialLetterWrap => "initial-letter-wrap", inherited { initial_letter_wrap };
    LineHeightStep => "line-height-step", inherited { line_height_step };
    FontSizeAdjust => "font-size-adjust", inherited { font_size_adjust };
    FontVariantEastAsian => "font-variant-east-asian", inherited { font_variant_east_asian };
    MarkerSide => "marker-side", inherited { marker_side };
    FootnoteDisplay => "footnote-display", { footnote_display };
    FootnotePolicy => "footnote-policy", { footnote_policy };
    Marks => "marks", { marks };
    Bleed => "bleed", { bleed };
    TransformBox => "transform-box", { transform_box };
    TransformStyle => "transform-style", { transform_style };
    Perspective => "perspective", { perspective };
    PerspectiveOrigin => "perspective-origin", { perspective_origin };
    BackfaceVisibility => "backface-visibility", { backface_visibility };
    OverflowClipMargin => "overflow-clip-margin", { overflow_clip_margin };
    // `all` sets every other row; the compute pass resolves it through
    // `copy_all` and records the keyword in `ComputedStyle::all` itself.
    All => "all", {};
    Isolation => "isolation", { isolation };
    BackgroundBlendMode => "background-blend-mode", { background_blend_mode };
    MaskImage => "mask-image", { mask_image };
    MaskMode => "mask-mode", { mask_mode };
    MaskPosition => "mask-position", { mask_position };
    MaskRepeat => "mask-repeat", { mask_repeat };
    MaskClip => "mask-clip", { mask_clip };
    MaskOrigin => "mask-origin", { mask_origin };
    MaskSize => "mask-size", { mask_size };
    MaskComposite => "mask-composite", { mask_composite };
    Mask => "mask",
        {
            mask_image, mask_mode, mask_position, mask_repeat, mask_clip, mask_origin, mask_size,
            mask_composite
        };
    MaskType => "mask-type", { mask_type };
    Filter => "filter", { filter };
    BackdropFilter => "backdrop-filter", { backdrop_filter };
    FontStyle => "font-style", inherited { font_style };
    FontStretch => "font-stretch", inherited { font_stretch };
    FontKerning => "font-kerning", inherited { font_kerning };
    FontSynthesis => "font-synthesis", inherited
        { font_synthesis_weight, font_synthesis_style, font_synthesis_small_caps };
    FontSynthesisWeight => "font-synthesis-weight", inherited { font_synthesis_weight };
    FontSynthesisStyle => "font-synthesis-style", inherited { font_synthesis_style };
    FontSynthesisSmallCaps => "font-synthesis-small-caps", inherited
        { font_synthesis_small_caps };
    Transform => "transform", { transform };
    TransformOrigin => "transform-origin", { transform_origin };
    Translate => "translate", { translate };
    Rotate => "rotate", { rotate };
    Scale => "scale", { scale };
    ColumnSpan => "column-span", { column_span };
    ColumnFill => "column-fill", { column_fill };
    Overflow => "overflow" | "overflow-x" | "overflow-y", { overflow };
    ClipPath => "clip-path", { clip_path };
    Visibility => "visibility", inherited { visibility };
    ContainIntrinsicSize => "contain-intrinsic-size",
        { contain_intrinsic_width, contain_intrinsic_height };
    ContainIntrinsicWidth => "contain-intrinsic-width", { contain_intrinsic_width };
    ContainIntrinsicHeight => "contain-intrinsic-height", { contain_intrinsic_height };
    ContainIntrinsicInlineSize => "contain-intrinsic-inline-size", { contain_intrinsic_width };
    ContainIntrinsicBlockSize => "contain-intrinsic-block-size", { contain_intrinsic_height };
    AspectRatio => "aspect-ratio", { aspect_ratio };
    ZIndex => "z-index", { z_index };
    Orphans => "orphans", inherited { orphans };
    Widows => "widows", inherited { widows };
    LetterSpacing => "letter-spacing", inherited { letter_spacing };
    Opacity => "opacity", { opacity };
    TextTransform => "text-transform", inherited { text_transform };
    WordSpacing => "word-spacing", inherited { word_spacing };
    TabSize => "tab-size", inherited { tab_size };
    TextOverflow => "text-overflow", { text_overflow };
    BreakBefore => "break-before" | "page-break-before", { break_before };
    BreakAfter => "break-after" | "page-break-after", { break_after };
    BreakInside => "break-inside" | "page-break-inside", { break_inside };
    // `columns` also covers `column-width`, which has no computed field
    // (see the apply pass).
    ColumnCount => "column-count" | "columns", { column_count };
    ColumnWidth => "column-width", {};
    FlexDirection => "flex-direction", { flex.direction };
    FlexWrap => "flex-wrap", { flex.wrap };
    JustifyContent => "justify-content", { flex.justify_content };
    AlignItems => "align-items", { flex.align_items };
    AlignContent => "align-content", { flex.align_content };
    // `column-gap` is stored twice: for flex and for multi-column.
    Gap | GapShorthand => "gap", { flex.row_gap, flex.column_gap, column_gap };
    RowGap => "row-gap", { flex.row_gap };
    ColumnGap => "column-gap", { flex.column_gap, column_gap };
    Flex => "flex", { flex_item.grow, flex_item.shrink, flex_item.basis };
    FlexGrow => "flex-grow", { flex_item.grow };
    FlexShrink => "flex-shrink", { flex_item.shrink };
    FlexBasis => "flex-basis", { flex_item.basis };
    AlignSelf => "align-self", { flex_item.align_self };
    Order => "order", { flex_item.order };
    Grid => "grid",
        {
            grid.template_rows, grid.template_columns, grid.template_areas, grid.auto_rows,
            grid.auto_columns, grid.auto_flow
        };
    GridTemplate => "grid-template",
        { grid.template_rows, grid.template_columns, grid.template_areas };
    GridTemplateColumns => "grid-template-columns", { grid.template_columns };
    GridTemplateRows => "grid-template-rows", { grid.template_rows };
    GridTemplateAreas => "grid-template-areas", { grid.template_areas };
    GridAutoRows => "grid-auto-rows", { grid.auto_rows };
    GridAutoColumns => "grid-auto-columns", { grid.auto_columns };
    GridAutoFlow => "grid-auto-flow", { grid.auto_flow };
    GridRow => "grid-row", { grid_item.row_start, grid_item.row_end };
    GridRowStart => "grid-row-start", { grid_item.row_start };
    GridRowEnd => "grid-row-end", { grid_item.row_end };
    GridColumn => "grid-column", { grid_item.column_start, grid_item.column_end };
    GridColumnStart => "grid-column-start", { grid_item.column_start };
    GridColumnEnd => "grid-column-end", { grid_item.column_end };
    GridArea => "grid-area",
        { grid_item.row_start, grid_item.column_start, grid_item.row_end, grid_item.column_end };
    JustifyItems => "justify-items", { grid.justify_items };
    JustifySelf => "justify-self", { grid_item.justify_self };
    PlaceItems => "place-items", { flex.align_items, grid.justify_items };
    PlaceContent => "place-content", { flex.align_content, flex.justify_content };
    PlaceSelf => "place-self", { flex_item.align_self, grid_item.justify_self };
    BorderCollapse => "border-collapse", inherited { table.border_collapse };
    BorderSpacing => "border-spacing", inherited
        { table.border_spacing_horizontal, table.border_spacing_vertical };
    CaptionSide => "caption-side", inherited { table.caption_side };
    EmptyCells => "empty-cells", inherited { table.empty_cells };
    TableLayout => "table-layout", { table.table_layout };
    BorderRadius => "border-radius", { border_radii };
    BorderTopLeftRadius => "border-top-left-radius" | "border-start-start-radius",
        { border_radii.top_left };
    BorderTopRightRadius => "border-top-right-radius" | "border-start-end-radius",
        { border_radii.top_right };
    BorderBottomRightRadius => "border-bottom-right-radius" | "border-end-end-radius",
        { border_radii.bottom_right };
    BorderBottomLeftRadius => "border-bottom-left-radius" | "border-end-start-radius",
        { border_radii.bottom_left };
    BoxShadow => "box-shadow", { box_shadow };
    ObjectFit => "object-fit", { object_fit };
    ObjectPosition => "object-position", { object_position };
    ImageRendering => "image-rendering", inherited { image_rendering };
    ImageOrientation => "image-orientation", inherited { image_orientation };
    // `assemble_background_layers` rebuilds the scalar top layer and
    // `layers` from the declared `decl_*` lists, so those lists are what
    // has to be copied.
    BackgroundImage => "background-image",
        { background.image, background.gradient, background.decl_images, background.layers };
    BackgroundSize => "background-size", { background.size, background.decl_sizes };
    BackgroundPosition => "background-position", { background.position, background.decl_positions };
    BackgroundRepeat => "background-repeat", { background.repeat, background.decl_repeats };
    BackgroundClip => "background-clip", { background_clip };
    BackgroundOrigin => "background-origin", { background_origin };
    Background => "background",
        {
            background, background_color, background_spot, background_clip, background_origin,
            background_attachment
        };
    Hyphens => "hyphens", inherited { hyphens };
    TextJustify => "text-justify", inherited { text_justify };
    WordBreak => "word-break", inherited { word_break };
    OverflowWrap => "overflow-wrap" | "word-wrap", inherited { overflow_wrap };
    TextAlign => "text-align", inherited { text_align };
    TextAlignLast => "text-align-last", inherited { text_align_last };
    HangingPunctuation => "hanging-punctuation", inherited { hanging_punctuation };
    LineHeight => "line-height", inherited { line_height };
    Content => "content", { content };
    CounterReset => "counter-reset", { counter_reset };
    CounterIncrement => "counter-increment", { counter_increment };
    CounterSet => "counter-set", { counter_set };
    StringSet => "string-set", { string_set };
    Position => "position", { position };
    Float => "float", { float };
    Clear => "clear", { clear };
    ShapeOutside => "shape-outside", { shape_outside };
    FlowInto => "flow-into", { flow_into };
    BookmarkLabel => "bookmark-label", { bookmark_label };
    BookmarkLevel => "bookmark-level", { bookmark_level };
    BookmarkState => "bookmark-state", { bookmark_state };
    Running => "running", { running };
    FontFeatureSettings => "font-feature-settings", inherited { font_feature_settings };
    FontVariantAlternates => "font-variant-alternates", inherited { font_variant_alternates };
    FontVariantCaps => "font-variant-caps", inherited { font_variant_caps };
    FontVariantLigatures => "font-variant-ligatures", inherited { font_variant_ligatures };
    FontVariantNumeric => "font-variant-numeric", inherited { font_variant_numeric };
    FontVariantPosition => "font-variant-position", inherited { font_variant_position };
    FontVariant => "font-variant", inherited
        {
            font_variant_caps, font_variant_ligatures, font_variant_numeric,
            font_variant_position, font_variant_alternates, font_variant_east_asian,
            font_variant_emoji
        };
    // otisk extensions. The overprint policy is inherited so one
    // declaration on `:root` covers the document; the black policy is read
    // from the root element only.
    PrintColorBlackPolicy => "-gs-print-color-black-policy", { print_color_black_policy };
    OverprintFill => "-gs-overprint-fill", inherited { overprint_fill };
    OverprintStroke => "-gs-overprint-stroke", inherited { overprint_stroke };
    OverprintMode => "-gs-overprint-mode", inherited { overprint_mode };
    InlineDecorationLayer => "-gs-inline-decoration-layer", inherited { inline_decoration_layer };
    TextBoxTrim => "text-box-trim", { text_box_trim };
    TextBoxEdge => "text-box-edge", inherited { text_box_edge };
    // A shorthand over a non-inherited and an inherited longhand, which a
    // row cannot express (the guard test forbids one field under both
    // kinds): a CSS-wide keyword on `text-box` resolves `text-box-trim`
    // only, and `text-box-edge` keeps what it inherited.
    TextBox => "text-box", { text_box_trim };
    MixBlendMode => "mix-blend-mode", { mix_blend_mode };
    VerticalAlign => "vertical-align", { vertical_align };
    WritingMode => "writing-mode", inherited { writing_mode };
    Direction => "direction", inherited { direction };

    @no_computed_value: Unknown, CalcUnsupported, CustomProperty, PendingVar
}
