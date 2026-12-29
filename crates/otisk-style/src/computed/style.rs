//! `ComputedStyle` — one resolved value per Phase 1 property.
//!
//! See `SPECIFICATION.md` §7 for the property whitelist and
//! `crates/otisk/src/style/css/property.rs` (Issue 13) for the *declared*
//! enum. This module is the value type Issue 14 produces and Issue 15
//! (box tree) reads.
//!
//! Resolution rules baked into the field types:
//!
//! * Lengths are **resolved to points** (`f32 pt`). All `px`, `em`, `rem`
//!   inputs get folded into `pt` at compute time so layout never has to
//!   know about CSS units.
//! * Colours are sRGB 8-bit, no alpha. CSS `rgba()` parses but the alpha
//!   byte was already dropped by the parser (Phase 1 §7).
//! * Percentages on `width` / `height` / `padding-*` / `margin-*` are
//!   preserved as [`SizeValue::Percent`]: percentages depend on
//!   containing-block dimensions which only exist at layout time
//!   (Issue 16). Percentages on `font-size`, by contrast, *are* resolved
//!   here against the parent's `font-size` since the parent's value is
//!   always available.

use std::sync::Arc;

use crate::atom::AtomString;
use crate::css::property::{
    AlignItemsValue, BackgroundBoxValue, BackgroundClipValue, BackgroundPositionValue,
    BackgroundRepeatValue, BackgroundSizeValue, BlackPolicyValue, BlendMode, BorderCollapseValue,
    BreakValue, CaptionSideValue, ClearValue, ColumnCountValue, ContentValue, CounterDecl,
    DirectionValue, EmptyCellsValue, FilterValue, FlexDirectionValue, FlexWrapValue, FloatValue,
    FlowIntoValue, FontVariantCapsValue, FontVariantLigatures, FontVariantNumeric,
    FontVariantPositionValue, GridAutoFlowValue, GridLineValue, GridTemplateValue,
    HangingPunctuationValue, HyphensValue, JustifyContentValue, JustifyItemsValue, LineHeightValue,
    MaskClipValue, MaskCompositeValue, MaskImageValue, MaskModeValue, MaskOriginValue,
    MaskTypeValue, OverflowWrapValue, OverprintModeValue, OverprintPolicyValue, PositionValue,
    ShapeOutside, StringSetDecl, TableLayoutValue, TextAlignLastValue, TextAlignValue,
    TextJustifyValue, VerticalAlignValue, WordBreakValue, WritingModeValue,
};
use crate::css::value::{Color, LengthUnit, LengthValue, Rgb};
use otisk_color::SpotPaint;

/// `display` per CSS Display Level 3 §2.
///
/// Phase 1 only models the four values the property whitelist allows the
/// UA stylesheet to set; author rules can still write `display: inline`
/// or `display: block` and they will be honoured. Issue 36 added the two
/// flexbox variants. Issue 38 (Phase 2) added the ten CSS 2.1 §17 table
/// variants; layout for them lands in Issue 39. Anything outside the
/// enum falls back to [`Display::Inline`] with a TODO — Issue 26 owns
/// the "unknown value" diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Display {
    /// Generates a block-level box. Default for `<div>`, `<p>`, `<h1>` …
    Block,
    /// Generates an inline-level box. Default for `<span>`, `<a>`, `<em>` …
    Inline,
    /// Inline-level box whose contents form a block formatting context.
    InlineBlock,
    /// Element generates no box; descendants are not rendered.
    None,
    /// `display: flex` — block-level flex container (Issue 36).
    Flex,
    /// `display: inline-flex` — inline-level flex container (Issue 36).
    /// Phase 2 routes this through the same layout path as [`Display::Flex`].
    InlineFlex,
    /// `display: grid` — block-level grid container (Issue 438). Laid out
    /// via taffy's native CSS Grid algorithm in `otisk-layout`'s
    /// `taffy_bridge`.
    Grid,
    /// `display: inline-grid` — inline-level grid container (Issue 438).
    /// Routed through the same layout path as [`Display::Grid`].
    InlineGrid,
    /// `display: table` — block-level table wrapper (Issue 38).
    Table,
    /// `display: inline-table` — inline-level table wrapper.
    InlineTable,
    /// `display: table-row-group` — wraps `table-row` siblings.
    TableRowGroup,
    /// `display: table-header-group` (semantic-only in Phase 2).
    TableHeaderGroup,
    /// `display: table-footer-group` (semantic-only in Phase 2).
    TableFooterGroup,
    /// `display: table-row`.
    TableRow,
    /// `display: table-cell`.
    TableCell,
    /// `display: table-column-group`. Phase 2 does not lay out
    /// `<colgroup>` directly — the value is recorded for forward
    /// compatibility with Issue 39's column-sizing pass.
    TableColumnGroup,
    /// `display: table-column`. Phase 2 records the value but generates
    /// no painted box (CSS 2.1 §17.4 — column boxes are non-rendering).
    TableColumn,
    /// `display: table-caption`.
    TableCaption,
}

/// CSS Display 3 §2.1 `<display-outside>` axis — how the box's parent
/// positions it. The full spec also defines `run-in`; otisk
/// doesn't model it (no fixture in the corpus uses it).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayOutside {
    /// Block-level — participates in a block formatting context.
    Block,
    /// Inline-level — participates in an inline formatting context.
    Inline,
}

/// CSS Display 3 §2.2 `<display-inside>` axis — how the box formats
/// its children. The full spec also defines `flow-root`, `grid`, and
/// `ruby`; otisk treats `inline-block` as `(inline, flow-root)`
/// internally but does not need `flow-root` as a standalone variant
/// because no other code path needs to distinguish it from `flow`.
/// `grid` lands when the layout pass ships.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayInside {
    /// Normal flow (block + inline children). Default for `block`,
    /// `inline`, and the block formatting context inside `inline-block`.
    Flow,
    /// Flex container — children are laid out as flex items.
    Flex,
    /// Grid container — children are laid out as grid items (Issue 438).
    Grid,
    /// Table wrapper — children are laid out via the table algorithm.
    Table,
}

impl Display {
    /// CSS Display 3 §3.3 outside axis. Returns `None` for the
    /// "no box" / "internal table" variants that don't decompose
    /// cleanly into `outside × inside` (those are CSS Display 3
    /// `<display-internal>` and `<display-box>` types; see §2.3 / §2.5).
    #[must_use]
    pub fn outside(self) -> Option<DisplayOutside> {
        match self {
            Display::Block | Display::Flex | Display::Grid | Display::Table => {
                Some(DisplayOutside::Block)
            }
            Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable => Some(DisplayOutside::Inline),
            // `display: none` and the internal table variants
            // (`table-row-group`, `table-cell`, etc.) don't carry a
            // meaningful outside axis — they only make sense in a
            // specific parent context.
            Display::None
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumnGroup
            | Display::TableColumn
            | Display::TableCaption => None,
        }
    }

    /// CSS Display 3 §3.3 inside axis. Returns `None` for the same
    /// "no box" / "internal table" cases as [`Display::outside`].
    #[must_use]
    pub fn inside(self) -> Option<DisplayInside> {
        match self {
            Display::Block | Display::Inline | Display::InlineBlock => Some(DisplayInside::Flow),
            Display::Flex | Display::InlineFlex => Some(DisplayInside::Flex),
            Display::Grid | Display::InlineGrid => Some(DisplayInside::Grid),
            Display::Table | Display::InlineTable => Some(DisplayInside::Table),
            Display::None
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumnGroup
            | Display::TableColumn
            | Display::TableCaption => None,
        }
    }

    /// Reconstruct a [`Display`] from an `(outside, inside)` pair.
    /// Used by the box-tree builder's blockification hoist (CSS
    /// Display 3 §3.3) to map an inline-shaped variant back to its
    /// block-level equivalent after `position: absolute|fixed` /
    /// `float` forces the outside axis to `block`. `inline-block`
    /// (= `inline flow-root`) is folded into `Block` here because
    /// `flow-root` is not a distinct inside variant in otisk and
    /// blockification doesn't preserve the `flow-root` distinction —
    /// a blockified `inline-block` becomes a plain `block` box.
    #[must_use]
    pub fn from_parts(outside: DisplayOutside, inside: DisplayInside) -> Display {
        match (outside, inside) {
            (DisplayOutside::Block, DisplayInside::Flow) => Display::Block,
            (DisplayOutside::Block, DisplayInside::Flex) => Display::Flex,
            (DisplayOutside::Block, DisplayInside::Grid) => Display::Grid,
            (DisplayOutside::Block, DisplayInside::Table) => Display::Table,
            (DisplayOutside::Inline, DisplayInside::Flow) => Display::Inline,
            (DisplayOutside::Inline, DisplayInside::Flex) => Display::InlineFlex,
            (DisplayOutside::Inline, DisplayInside::Grid) => Display::InlineGrid,
            (DisplayOutside::Inline, DisplayInside::Table) => Display::InlineTable,
        }
    }
}

/// CSS Text 3 §3 / §4.1.1 — `white-space` keyword.
///
/// Controls how whitespace inside an element is collapsed, whether
/// newlines force breaks, and whether the line-breaker is allowed to
/// wrap on soft break opportunities.
///
/// | Value      | Spaces collapse | Newlines collapse | Wrap on soft breaks |
/// |------------|-----------------|-------------------|---------------------|
/// | `Normal`   | yes             | yes (→ space)     | yes                 |
/// | `Pre`      | no              | no (forced break) | no                  |
/// | `PreWrap`  | no              | no (forced break) | yes                 |
/// | `PreLine`  | yes             | no (forced break) | yes                 |
/// | `Nowrap`   | yes             | yes (→ space)     | no                  |
///
/// `Normal` is the initial value (CSS 2.1 §16.6) and matches the byte-
/// identical pre-Issue-175 inline-shaping path; the WASM-parity
/// baseline keys off that default.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WhiteSpaceValue {
    /// `white-space: normal` — collapse spaces, treat newlines as
    /// spaces, allow wrapping. The CSS Text 3 default.
    #[default]
    Normal,
    /// `white-space: pre` — preserve every space, newlines force a
    /// break, no soft wrapping.
    Pre,
    /// `white-space: pre-wrap` — preserve every space, newlines force
    /// a break, soft wrapping allowed at space boundaries.
    PreWrap,
    /// `white-space: pre-line` — collapse spaces, but preserve newlines
    /// as forced breaks, allow wrapping.
    PreLine,
    /// `white-space: nowrap` — collapse spaces (like Normal) but
    /// suppress every soft break opportunity (the line grows without
    /// wrapping).
    Nowrap,
}

/// CSS Text Decoration 4 §2 — `text-decoration-line` resolved value.
/// Inherited per §3 ("Computed value: as specified"). The default
/// `None` keeps glyphs unadorned; the inline shaper propagates the
/// value onto every emitted [`crate::layout::inline::GlyphFragment`]
/// so the PDF emitter can paint the matching stroke.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextDecorationLine {
    #[default]
    None,
    Underline,
    LineThrough,
    Overline,
}

impl WhiteSpaceValue {
    /// `true` when newlines (`\n`) inside text content should force a
    /// line break rather than be collapsed to whitespace.
    #[must_use]
    pub fn preserves_newlines(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap | Self::PreLine)
    }

    /// `true` when consecutive whitespace characters must be emitted
    /// verbatim rather than collapsed to a single U+0020.
    #[must_use]
    pub fn preserves_spaces(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap)
    }

    /// `true` when the line-breaker may wrap at soft break opportunities
    /// (whitespace boundaries) inside the run. `Pre` and `Nowrap`
    /// suppress soft wrapping.
    #[must_use]
    pub fn allows_soft_wrap(self) -> bool {
        matches!(self, Self::Normal | Self::PreWrap | Self::PreLine)
    }
}

impl Display {
    /// `true` if the computed display is one of the CSS 2.1 §17 table-
    /// related values (anything routed through `Box::Table` by Issue 38's
    /// box-tree builder). Used by [`Display::is_table_container`] and by
    /// downstream layout dispatch.
    #[must_use]
    pub fn is_table_part(self) -> bool {
        matches!(
            self,
            Display::Table
                | Display::InlineTable
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableRow
                | Display::TableCell
                | Display::TableColumnGroup
                | Display::TableColumn
                | Display::TableCaption
        )
    }

    /// `true` for the table-wrapper variants (`Table` / `InlineTable`).
    /// Issue 39's layout pass dispatches on this to find the root of a
    /// table sub-tree.
    #[must_use]
    pub fn is_table_container(self) -> bool {
        matches!(self, Display::Table | Display::InlineTable)
    }
}

/// One value, four sides — `padding-{top,right,bottom,left}` or
/// `margin-{top,right,bottom,left}`. Units are always `pt`.
///
/// We use `f32` for parity with the rest of the layout pipeline; CSS
/// typesetting never needs sub-`f32` precision (§ design rationale in
/// `crate::css::value`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    /// Convenience for `padding: 10pt` style uniform construction.
    #[must_use]
    pub fn uniform(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

/// Issue 357 — percentage declarations for `margin-*` / `padding-*`.
///
/// CSS 2.1 §8.3 / §8.4: **all** margin and padding percentages
/// (including the vertical sides) resolve against the containing
/// block's **width**, which is unknown at compute time. The computed
/// [`Edges`] therefore stay a plain-`pt` carrier (its sides hold `0.0`
/// for a percent declaration) and this sidecar records the raw percent
/// value (`25.0` for `25%`) per side. Layout pushes the percents
/// through to taffy as `LengthPercentage::percent` (taffy resolves
/// against the parent's content width per spec) and the engine-side
/// consumers resolve at their use sites via
/// `LayoutTree::used_margin` / `used_padding`.
///
/// `None` per side = the side is a plain length already resolved into
/// the corresponding [`Edges`] field. Every field `None` (the default)
/// keeps pre-Issue-357 documents byte-identical.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PercentEdges {
    /// Percent declared for the top side, if any (raw CSS value:
    /// `10.0` means `10%`).
    pub top: Option<f32>,
    /// Percent declared for the right side, if any.
    pub right: Option<f32>,
    /// Percent declared for the bottom side, if any.
    pub bottom: Option<f32>,
    /// Percent declared for the left side, if any.
    pub left: Option<f32>,
    /// Issue 368 — absolute offset (in points) carried alongside the
    /// percent when the side was declared with a `calc()` that mixes a
    /// percent with a length (e.g. `padding-left: calc(10% + 4pt)`). The
    /// side resolves to `cb_width × percent/100 + offset`. `0.0` (the
    /// default) is the plain-percent case (`padding-left: 10%`), keeping
    /// pre-368 documents byte-identical. Only meaningful for a side whose
    /// percent field is `Some`.
    pub top_offset: f32,
    /// See [`Self::top_offset`].
    pub right_offset: f32,
    /// See [`Self::top_offset`].
    pub bottom_offset: f32,
    /// See [`Self::top_offset`].
    pub left_offset: f32,
}

impl PercentEdges {
    /// `true` when at least one side carries a percent declaration.
    #[must_use]
    pub fn any(&self) -> bool {
        self.top.is_some() || self.right.is_some() || self.bottom.is_some() || self.left.is_some()
    }

    /// Resolve against a containing-block width: percent sides become
    /// `cb_width × p/100` (CSS 2.1 §8.3/§8.4 — vertical sides resolve
    /// against the **width** too), length sides keep `base`'s value.
    /// The `p / 100.0` then `× cb_width` order matches taffy's
    /// `LengthPercentage::percent(p / 100.0)` resolution so engine-side
    /// use sites agree bit-for-bit with the rects taffy produced.
    #[must_use]
    pub fn resolve(&self, base: Edges, cb_width: f32) -> Edges {
        // Issue 368 — when a side carries a calc()-derived offset, the
        // resolved side is `cb_width × p/100 + offset`. Plain-percent
        // sides have `offset == 0.0` so the arithmetic is unchanged.
        let side = |pct: Option<f32>, len: f32, offset: f32| match pct {
            Some(p) => (p / 100.0) * cb_width + offset,
            None => len,
        };
        Edges {
            top: side(self.top, base.top, self.top_offset),
            right: side(self.right, base.right, self.right_offset),
            bottom: side(self.bottom, base.bottom, self.bottom_offset),
            left: side(self.left, base.left, self.left_offset),
        }
    }
}

/// Resolved value for `width` / `height` / sizing-shaped longhands.
///
/// `Percent` survives the compute pass because the containing block is
/// not yet known. Layout (Issue 16) is what resolves it to a `pt`. The
/// `Length` variant is always already in `pt` — see the module note.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SizeValue {
    /// `auto` — the default for `width` / `height`. Layout chooses the
    /// value based on containing block + content size.
    #[default]
    Auto,
    /// Resolved length in points.
    Length(f32),
    /// Unresolved percentage. The number is the raw percent value
    /// (e.g. `50.0` for `50%`, **not** `0.5`).
    Percent(f32),
    /// Issue 368 — a `calc()` result that mixes a percent term with an
    /// absolute offset (e.g. `calc(100% - 20pt)`). `percent` is the raw
    /// percent coefficient (`100.0`), `length` the points offset
    /// (`-20.0`), em/rem already folded at compute. Layout resolves it
    /// against the containing-block width as `cb_width × percent/100 +
    /// length` (CSS Values 3 §10.4 — the result clamps, per the
    /// property, *after* resolution; it is never rejected). A
    /// percent-free `calc()` never reaches here — compute collapses it to
    /// [`SizeValue::Length`].
    Calc {
        /// Raw percent coefficient (`100.0` for `100%`).
        percent: f32,
        /// Absolute offset in points (em/rem already folded).
        length: f32,
    },
}

/// Border-style per CSS Backgrounds 3 §3.5.
///
/// Phase 1 only painted `Solid`; Phase 2 (Issue 40) wires the remaining
/// CSS Backgrounds 3 values into the PDF emitter. The four 3D-bevel
/// styles (`Groove` / `Ridge` / `Inset` / `Outset`) shade their edges
/// directionally per CSS 2.1 §8.5.3 (Issue 396). Unknown idents collapse
/// to `None` for now; Issue 26 will diagnose.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderStyle {
    /// `border-style: none` — the initial value. Width is forced to 0
    /// regardless of `border-width`, per CSS Backgrounds 3 §3.5.
    #[default]
    None,
    /// `border-style: solid`. A continuous stroke.
    Solid,
    /// `border-style: dashed`. Phase 2 emits a dash pattern keyed off
    /// the border-width (default `[width*2 width*2]`).
    Dashed,
    /// `border-style: dotted`. Phase 2 emits a `[0 width*2]` dash with
    /// round line caps so each dash becomes a circular dot.
    Dotted,
    /// `border-style: hidden`. Renders nothing (same paint behaviour as
    /// `None` but with a non-zero declared cascade footprint —
    /// `border-collapse: collapse` uses this for conflict resolution).
    Hidden,
    /// `border-style: double`. Two parallel solid strokes with a gap
    /// equal to `border-width / 3` per CSS 2.1 §8.5.3 (`border-style:
    /// double`).
    Double,
    /// `border-style: groove`. Carved-into-the-canvas bevel: the
    /// emitter darkens the top/left edges and lightens the bottom/right
    /// edges (CSS 2.1 §8.5.3), one solid stroke per side. The inverse of
    /// `ridge`.
    Groove,
    /// `border-style: ridge`. Raised-out-of-the-canvas bevel — the
    /// per-edge inverse of `groove`: top/left lighten, bottom/right
    /// darken (Issue 396).
    Ridge,
    /// `border-style: inset`. Pressed-in bevel: top/left edges darken,
    /// bottom/right lighten (CSS 2.1 §8.5.3). The per-edge inverse of
    /// `outset` (Issue 396).
    Inset,
    /// `border-style: outset`. Raised bevel — the per-edge inverse of
    /// `inset`: top/left lighten, bottom/right darken.
    Outset,
}

/// One side of a border: width, style, colour. Per-side because CSS
/// allows `border-top: 1pt solid red; border-right: 0;` independently.
///
/// Issue 98 (Phase 5 — closes DEVIATIONS 73.C) — `color` widened from
/// `Rgb` to typed [`Color`]. `cmyk(...)` / `device-cmyk(...)` /
/// `color(--name …)` declared on `border-color` / `border` shorthands
/// flow through to the PDF emit pass verbatim. `Color::Named` /
/// `Color::Spot` carry owned `String`s, so `BorderSide` (and the
/// transitively wider [`Border`]) is no longer `Copy`.
///
/// Issue 99 — `color_explicit` distinguishes "author wrote a colour
/// token (including `currentColor` ident and `rgb(0,0,0)`)" from "no
/// colour observed, fall through to the property's initial value
/// (`currentColor`)". Replaces the Issue 98 brittle
/// `Color::Rgb(0,0,0)` sentinel inside `fixup_border_color` — the
/// sentinel mis-detected explicit black as "still default" and
/// inherited the cascaded `color` over an author-explicit `border-color:
/// rgb(0,0,0)` declaration. The flag carries `false` after a `Default`
/// construction (matching the CSS-defined initial value of
/// `border-color`); cascade arms set it to `true` when applying.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderSide {
    /// Width in points. Forced to 0 when `style == BorderStyle::None`.
    pub width: f32,
    pub style: BorderStyle,
    pub color: crate::css::value::Color,
    /// Issue 99 — `true` iff the cascade observed an explicit author
    /// declaration for this side's colour (including the
    /// `currentColor` ident — a `border-color: currentColor` longhand
    /// is "author-explicit"). `false` means the side is still at the
    /// CSS-defined initial value (`currentColor`); `fixup_border_color`
    /// substitutes the cascaded `color` into `color` after the apply
    /// pass.
    pub color_explicit: bool,
}

impl Default for BorderSide {
    fn default() -> Self {
        Self {
            width: 0.0,
            style: BorderStyle::None,
            // Initial value per CSS Backgrounds 3 §3.5: the colour falls
            // back to `currentColor`. Phase 1 captures it as black; the
            // compute pass overwrites with the cascaded `color` when
            // `border-color` is unset. Issue 98 widens the carrier to
            // [`Color`]; the initial value is `Color::Rgb(0,0,0)`.
            color: crate::css::value::Color::Rgb(Rgb::new(0, 0, 0)),
            // Issue 99 — initial value is "no author declaration
            // observed"; `fixup_border_color` inherits the cascaded
            // `color` if `style != None`.
            color_explicit: false,
        }
    }
}

/// All four border sides.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Border {
    pub top: BorderSide,
    pub right: BorderSide,
    pub bottom: BorderSide,
    pub left: BorderSide,
}

/// Resolved `outline` (CSS UI 4 §3 — Issue 208). One uniform stroke
/// painted OUTSIDE the border-box at a per-element offset; non-inherited
/// and zero-impact on layout (the spec defines outlines as a paint-only
/// effect that doesn't reserve space).
///
/// Carrier shape parallels [`BorderSide`] minus the `color_explicit`
/// flag — `outline-color` doesn't participate in the `currentColor`
/// fixup pass that `fixup_border_color` runs on `BorderSide`, because
/// outline is a single uniform stroke whose `currentColor` resolves
/// against the element's own cascaded `color` at apply time.
///
/// Initial values per CSS UI 4 §3:
///   * `outline-color`: `invert` — collapsed to `currentColor` in v1
///     (the canonical XOR-with-backdrop form requires per-pixel
///     backdrop sampling, deferred). The cascade apply pass folds the
///     element's resolved `color` in when the source omits the value
///     or declares `invert` explicitly.
///   * `outline-style`: `none` — initial value forces the painted
///     width to 0 just like `border-style: none` does in §3.5 of CSS
///     Backgrounds 3 (we mirror that here so a stray `outline-width`
///     declaration without a style never paints).
///   * `outline-width`: `medium` (3pt per the named-width table in
///     CSS 2.1 §8.5.1).
///   * `outline-offset`: `0` (CSS UI 4 §3.4).
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedOutline {
    /// Stroke colour. Typed [`Color`] so a `cmyk(...)` declaration
    /// survives end-to-end. v1 resolves the `invert` keyword to the
    /// element's cascaded `color` at apply time.
    pub color: crate::css::value::Color,
    /// Stroke style. Reuses the `border-style` keyword set (CSS
    /// Backgrounds 3 §3.5). v1 collapses `auto` to `Solid` at apply
    /// time — the spec defines `auto` as "UA-defined" and `Solid` is
    /// the print-friendly choice that matches every visited browser.
    pub style: BorderStyle,
    /// Stroke width in points. Forced to `0` when `style` is `None`
    /// or `Hidden` (mirrors `BorderSide` to keep the emit fast-path
    /// uniform).
    pub width: f32,
    /// Distance (in points) from the border edge — positive values
    /// move the outline OUTSIDE the box (CSS UI 4 §3.4). The page
    /// assembler inflates the border-box by `width + offset` on each
    /// side before pushing the outline fragment.
    pub offset: f32,
}

impl Default for ComputedOutline {
    fn default() -> Self {
        Self {
            // CSS UI 4 §3.1 initial value is `invert`. We carry the
            // cascaded `color`'s default (opaque sRGB black) until the
            // apply pass observes a declaration and folds the resolved
            // colour in.
            color: crate::css::value::Color::Rgb(Rgb::new(0, 0, 0)),
            // §3.2 initial value.
            style: BorderStyle::None,
            // §3.3 initial value (`medium` = 3pt per CSS 2.1 §8.5.1).
            // Forced to 0 in [`fixup_outline_width`] because the
            // initial `style: None` zeros the painted width anyway.
            width: 3.0,
            // §3.4 initial value.
            offset: 0.0,
        }
    }
}

/// Per-corner radii in **points**, resolved from the cascaded
/// `border-radius` shorthand / longhands (CSS Backgrounds 3 §5.5).
///
/// Each corner carries `(rx, ry)`. The circular form keeps `rx == ry`;
/// the elliptical (`/`) form (Issue 398) resolves the two axes
/// independently and the emitter scales the quarter-arc Bézier per axis
/// (see [`crate::pdf::content`]). Initial value: all four corners zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderRadii {
    pub top_left: CornerRadius,
    pub top_right: CornerRadius,
    pub bottom_right: CornerRadius,
    pub bottom_left: CornerRadius,
}

/// One corner's `(rx, ry)` radius pair in points.
///
/// The circular form sets `rx == ry`; the elliptical (`/`) form
/// (Issue 398 — e.g. `border-radius: 40pt / 20pt`) resolves the two axes
/// independently, and the emitter scales the quarter-arc Bézier by `rx`
/// and `ry` separately.
///
/// Issue 394 — a `<percentage>` corner radius (e.g. `border-radius: 50%`)
/// resolves against the **border-box** dimensions (CSS Backgrounds 3
/// §5.5), a layout-time quantity the compute pass does not have. The
/// compute pass therefore leaves `rx`/`ry` at `0.0` and stashes the raw
/// percentage in `rx_pct`/`ry_pct`; the single assembly-time chokepoint
/// `clamp_radii_to_box` folds the percentage into pt against the box
/// `w`/`h` and clears the percent fields *before* the clamp/shrink runs.
/// On every non-percent render both fields stay `None`, so the resolved
/// pt geometry — and the emitted bytes — are byte-identical to the
/// pre-Issue-394 baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadius {
    /// Horizontal (x-axis) radius in points.
    pub rx: f32,
    /// Vertical (y-axis) radius in points.
    pub ry: f32,
    /// Issue 394 — unresolved horizontal `<percentage>` (e.g. `50.0`
    /// for `50%`), `None` for a pt-resolved radius. Folded into `rx`
    /// against the border-box **width** at assembly time, then cleared.
    pub rx_pct: Option<f32>,
    /// Issue 394 — unresolved vertical `<percentage>`, `None` for a
    /// pt-resolved radius. Folded into `ry` against the border-box
    /// **height** at assembly time, then cleared.
    pub ry_pct: Option<f32>,
}

impl CornerRadius {
    /// Construct a circular radius (`rx == ry`) in points (no
    /// unresolved percentage).
    #[must_use]
    pub fn circular(r: f32) -> Self {
        Self {
            rx: r,
            ry: r,
            rx_pct: None,
            ry_pct: None,
        }
    }

    /// `true` if at least one axis is positive — i.e. the corner is
    /// actually rounded.
    ///
    /// Issue 394 — this is a **pt-based** answer and deliberately ignores
    /// `rx_pct`/`ry_pct`: an unresolved percentage is not yet known to be
    /// rounded (a `50%` radius on a zero-width box resolves to `0`).
    /// `clamp_radii_to_box` folds percentages into pt before any emit
    /// path consults `is_rounded()` / [`BorderRadii::any_rounded`].
    #[must_use]
    pub fn is_rounded(self) -> bool {
        self.rx > 0.0 || self.ry > 0.0
    }
}

impl BorderRadii {
    /// `true` iff any corner has a non-zero radius. The PDF emitter
    /// uses this to dispatch the rounded-rect path constructor.
    #[must_use]
    pub fn any_rounded(self) -> bool {
        self.top_left.is_rounded()
            || self.top_right.is_rounded()
            || self.bottom_right.is_rounded()
            || self.bottom_left.is_rounded()
    }
}

/// Resolved flex *container* properties — written when the cascade
/// produces `flex-direction`, `flex-wrap`, `justify-content`,
/// `align-items`, `align-content`, or any of the gap longhands. Only
/// consulted when [`ComputedStyle::display`] is [`Display::Flex`] /
/// [`Display::InlineFlex`]; the layout pass ignores the fields on every
/// other display value. Initial values per CSS Flexbox 1 §5: row,
/// nowrap, flex-start (main), stretch (cross-items), stretch (cross-
/// lines), zero gaps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlexContainer {
    pub direction: FlexDirectionValue,
    pub wrap: FlexWrapValue,
    pub justify_content: JustifyContentValue,
    pub align_items: AlignItemsValue,
    pub align_content: JustifyContentValue,
    /// `row-gap` in points. Always non-negative; zero is the initial value.
    pub row_gap: f32,
    /// `column-gap` in points.
    pub column_gap: f32,
}

/// Resolved flex *item* properties — written on every element regardless
/// of its parent's display. The layout pass only consults the fields when
/// the box's parent is a [`Display::Flex`] / [`Display::InlineFlex`]
/// container; on every other parent they are inert. Initial values per
/// CSS Flexbox 1 §7: grow 0, shrink 1, basis auto, align-self auto,
/// order 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlexItem {
    /// `flex-grow` non-negative number.
    pub grow: f32,
    /// `flex-shrink` non-negative number.
    pub shrink: f32,
    /// `flex-basis` resolved value. [`FlexBasis::Auto`] is the initial
    /// value; the resolver treats `0` as `Length(0.0)` rather than `Auto`
    /// so a `flex: 1` author rule (which expands to `1 1 0`) lays out
    /// proportionally rather than picking up the item's intrinsic width.
    pub basis: FlexBasis,
    /// `align-self` keyword. `Auto` defers to the container's
    /// `align-items`.
    pub align_self: AlignItemsValue,
    /// `order` integer (negative values valid).
    pub order: i32,
}

impl Default for FlexItem {
    fn default() -> Self {
        Self {
            grow: 0.0,
            shrink: 1.0,
            basis: FlexBasis::Auto,
            align_self: AlignItemsValue::Auto,
            order: 0,
        }
    }
}

/// Resolved CSS Grid 2 *container* properties (Issue 242). The four
/// track-sizing fields hold typed track lists with every length in
/// `pt`; `template_areas` holds the area strings verbatim. The `grid`
/// and `grid-template` shorthands write the same fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridContainer {
    /// `grid-template-columns` declared value (CSS Grid 2 §7.2). Initial
    /// value [`GridTemplateValue::None_`].
    pub template_columns: GridTemplateValue,
    /// `grid-template-rows` declared value (§7.2).
    pub template_rows: GridTemplateValue,
    /// `grid-template-areas` declared value (§7.3). Initial value
    /// `none`; the stored source preserves the original string-list
    /// shape for the future area-grid builder.
    pub template_areas: GridTemplateValue,
    /// `grid-auto-rows` (§7.5).
    pub auto_rows: GridTemplateValue,
    /// `grid-auto-columns` (§7.5).
    pub auto_columns: GridTemplateValue,
    /// `grid-auto-flow` (§7.6). Initial value
    /// [`GridAutoFlowValue::Row`].
    pub auto_flow: GridAutoFlowValue,
    /// `justify-items` (§11) — drives self-alignment of items along the
    /// inline axis when the items' own `justify-self` is `auto`.
    pub justify_items: JustifyItemsValue,
}

/// Resolved CSS Grid 2 *item* properties (Issue 242). Carried on every
/// element regardless of its parent's display; the layout pass only
/// consults the fields when the parent is a grid container.
#[derive(Clone, Debug, PartialEq)]
pub struct GridItem {
    /// `grid-row-start` (CSS Grid 2 §8.3). Initial value
    /// [`GridLineValue::Auto`].
    pub row_start: GridLineValue,
    /// `grid-row-end`.
    pub row_end: GridLineValue,
    /// `grid-column-start`.
    pub column_start: GridLineValue,
    /// `grid-column-end`.
    pub column_end: GridLineValue,
    /// `justify-self` keyword. Initial value `auto` per CSS Box
    /// Alignment 3 §6.1 — defers to the container's `justify-items`.
    pub justify_self: JustifyItemsValue,
}

impl Default for GridItem {
    fn default() -> Self {
        Self {
            row_start: GridLineValue::Auto,
            row_end: GridLineValue::Auto,
            column_start: GridLineValue::Auto,
            column_end: GridLineValue::Auto,
            // CSS Box Alignment 3 §6.1 initial value: `auto`.
            justify_self: JustifyItemsValue::Auto,
        }
    }
}

/// Resolved `box-shadow` (Issue 41 — CSS Backgrounds 3 §6.2).
///
/// Phase 2 scope: **single, non-inset** shadow. Multi-shadow stacks
/// (`box-shadow: a, b, c`) and inset shadows are deferred to Phase 3
/// (Issue 41 brief — "Out of scope"). The four declared lengths are
/// resolved to points; the colour is the cascaded value at compute
/// time (i.e. the cascaded `color` is folded into a missing
/// `<color>` token here, so the emitter never has to consult anything
/// other than this struct).
///
/// A box without a `box-shadow` declaration has
/// [`ComputedStyle::box_shadow`] = `None`; the emitter skips the entire
/// shadow path for such boxes (the WASM parity SHA-256 baseline keys
/// off this — fixtures with no shadow emit byte-identical PDFs).
///
/// Issue 98 (Phase 5 — closes DEVIATIONS 73.D) — `color` widened from
/// `Rgb` to typed [`Color`]. A missing `<color>` token in source still
/// falls through to the cascaded `color` at compute time, but the
/// cascaded `color` is itself typed `Color` (Issue 96) so the widened
/// carrier preserves `cmyk(...)` / `device-cmyk(...)` declarations
/// end-to-end. `Color::Named` / `Color::Spot` carry owned `String`s,
/// so `BoxShadow` is no longer `Copy`.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxShadow {
    /// Horizontal offset in points. Positive = right.
    pub offset_x: f32,
    /// Vertical offset in points. Positive = down.
    pub offset_y: f32,
    /// Blur radius in points (non-negative). `0` selects the sharp-
    /// shadow fast path; `> 0` selects the Gaussian-blurred bitmap path.
    pub blur_radius: f32,
    /// Spread radius in points. Positive expands the shadow box; negative
    /// contracts it (CSS Backgrounds 3 §6.2).
    pub spread_radius: f32,
    /// Shadow tint — resolved to the cascaded typed [`Color`] at compute
    /// time (a missing `<color>` token in source falls through to the
    /// cascaded `color`, mirroring CSS Backgrounds 3 §6.2's
    /// `currentColor` default). Issue 98 widened the carrier so the
    /// shadow's CMYK / named-profile declaration survives end-to-end.
    pub color: crate::css::value::Color,
    /// `inset`: the shadow is drawn inside the padding box, around the
    /// padding box moved by the offset and shrunk by the spread (CSS
    /// Backgrounds 3 §7.1).
    pub inset: bool,
}

/// Resolved single `text-shadow` entry (Issue 207 — CSS Text Decoration
/// 4 §10). Lengths resolved to points; the colour is the cascaded
/// `<color>` token, or the cascaded `color` when the source omitted
/// the `<color>` (CSS Text Decoration 4 §10 — "If a color is not
/// specified, the value of the color property is used").
///
/// `text-shadow` has no `inset` keyword and no spread radius (CSS Text
/// Decoration 4 §10), so the struct is narrower than [`BoxShadow`]. The
/// list of shadows is held on [`ComputedStyle::text_shadow`].
#[derive(Clone, Debug, PartialEq)]
pub struct TextShadow {
    /// Horizontal offset in points. Positive = right.
    pub offset_x: f32,
    /// Vertical offset in points. Positive = down (engine y-down).
    pub offset_y: f32,
    /// Blur radius in points (non-negative). v1 ignores this value when
    /// emitting the shadow glyphs — see the emit comment in
    /// `crates/otisk/src/page/assemble.rs` near the text-shadow loop
    /// for the limitation rationale.
    pub blur_radius: f32,
    /// Shadow tint — resolved to the cascaded typed [`Color`] at compute
    /// time (a missing `<color>` token in source falls through to the
    /// cascaded `color`).
    pub color: crate::css::value::Color,
}

/// Resolved table-related properties (Issue 38 — CSS 2.1 §17).
///
/// Only consulted when the box is a table-related display variant (see
/// [`Display::is_table_part`]); every other box still carries them,
/// because all but `table-layout` are inherited, and the layout pass
/// ignores them there.
/// Issue 39 owns the actual layout consumption of these values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Table {
    /// `border-collapse` — `Separate` (initial) or `Collapse`.
    pub border_collapse: BorderCollapseValue,
    /// `border-spacing` resolved to points on both axes.
    /// Both default to 0pt — the CSS 2.1 initial value is `0` (so an
    /// unset author rule renders adjacent cells touching).
    pub border_spacing_horizontal: f32,
    /// Vertical spacing in points. See [`Self::border_spacing_horizontal`].
    pub border_spacing_vertical: f32,
    /// `caption-side` — `Top` (initial) or `Bottom`.
    pub caption_side: CaptionSideValue,
    /// `empty-cells` — `Show` (initial) or `Hide`.
    pub empty_cells: EmptyCellsValue,
    /// `table-layout` — `Auto` (initial) or `Fixed`.
    pub table_layout: TableLayoutValue,
}

/// Resolved `background-size` (Issue 43 — CSS Backgrounds 3 §3.9).
///
/// `Auto` paints the image at intrinsic pixel dimensions
/// (1 px = 1 pt at 72 DPI). `Cover` / `Contain` use the same uniform-
/// scale algorithm as `object-fit: cover` / `contain` (CSS Images 3
/// §5.4). `Lengths { width, height }` carries author-supplied lengths
/// or percentages already resolved against the cascaded font-size; a
/// percentage survives as a sentinel ([`BackgroundLength::Percent`])
/// because percentages on `background-size` resolve against the
/// **background painting area** (the box's padding box — CSS
/// Backgrounds 3 §3.9), a value not available until the page
/// assembler runs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BackgroundSize {
    /// `background-size: auto` (initial value).
    #[default]
    Auto,
    /// `background-size: cover`.
    Cover,
    /// `background-size: contain`.
    Contain,
    /// `background-size: <w> <h>`. Either component may be `Auto` (the
    /// CSS keyword maps onto [`BackgroundLength::Auto`]).
    Lengths {
        /// Width component.
        width: BackgroundLength,
        /// Height component.
        height: BackgroundLength,
    },
}

/// One axis of a [`BackgroundSize::Lengths`] or one component of
/// [`BackgroundPosition`]. Percentages are preserved so the page
/// assembler can resolve them against the background painting area.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BackgroundLength {
    /// `auto` (Phase 2 sentinel for "preserve aspect").
    #[default]
    Auto,
    /// Resolved length in points.
    Length(f32),
    /// Unresolved percentage (`50.0` for `50%`).
    Percent(f32),
    /// Issue 387 — `background-position` 3/4-value edge-relative offset
    /// measured *inward from the far edge* (`right 10pt` / `bottom 5pt`).
    /// The page assembler resolves it numerically against the per-axis
    /// slack (`slack − offset`), so the offset is carried untouched here.
    /// Near-edge offsets (`left 10pt`) need no new variant — they equal
    /// the plain length / percent from the start edge.
    FarLength(f32),
    /// Issue 387 — far-edge offset expressed as a percentage of the
    /// per-axis slack (`right 20%` → `slack − 20% · slack`).
    FarPercent(f32),
}

/// Resolved `background-position` (Issue 43 — CSS Backgrounds 3 §3.7).
///
/// Each axis carries an offset that the page assembler applies to the
/// background painting area to position the image. The initial value
/// is `(0%, 0%)` — top-left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BackgroundPosition {
    /// Horizontal offset.
    pub x: BackgroundLength,
    /// Vertical offset.
    pub y: BackgroundLength,
}

/// Resolved `background-repeat` (Issue 43, extended by Issue 387).
///
/// The four legacy variants keep their exact identity so the page
/// assembler's tile-mode mapping and the PDF tiling-pattern emit stay
/// byte-identical for every pre-Issue-387 declaration. Issue 387 adds
/// the `round` / `space` behaviours and the per-axis [`Self::Axes`]
/// form for mixed 2-value spellings.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundRepeat {
    /// `repeat` (initial value).
    #[default]
    Repeat,
    /// `no-repeat`.
    NoRepeat,
    /// `repeat-x`.
    RepeatX,
    /// `repeat-y`.
    RepeatY,
    /// `round` on both axes — rescale the tile so a whole number fits.
    Round,
    /// `space` on both axes — whole tiles with the slack distributed
    /// as equal gaps.
    Space,
    /// 2-value form whose per-axis pair has no legacy single-keyword
    /// name (e.g. `round no-repeat`).
    Axes {
        /// Horizontal axis repetition.
        x: BackgroundRepeatAxis,
        /// Vertical axis repetition.
        y: BackgroundRepeatAxis,
    },
}

/// One axis of [`BackgroundRepeat::Axes`] (Issue 387).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundRepeatAxis {
    /// `repeat` — tile this axis.
    #[default]
    Repeat,
    /// `no-repeat` — paint once on this axis.
    NoRepeat,
    /// `round` — rescale so a whole number of tiles fits this axis.
    Round,
    /// `space` — whole tiles with the slack distributed as gaps.
    Space,
}

/// Issue 439 — one colour stop of a CSS gradient (CSS Images 3 §3.4).
///
/// `position` is the stop's resolved offset along the gradient line as a
/// **fraction in `[0, 1]`** (0 = start, 1 = end), or `None` when the
/// author omitted it (the compute pass distributes omitted stops evenly
/// between their explicit neighbours per the §3.4.3 placement
/// algorithm). The colour is the typed [`Color`] so `rgba()` /
/// `transparent` / `cmyk(...)` stops survive to the PDF emit pass and
/// composite via `/ca` consistent with rgba backgrounds (Issue 427).
///
/// This type is deliberately gradient-kind-agnostic — Issue 440
/// (`radial-gradient`) reuses it unchanged; only the geometry
/// (`Gradient::Linear` vs a future `Gradient::Radial`) differs.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop {
    /// Typed stop colour (sRGB / CMYK / named / spot / `transparent`).
    pub color: Color,
    /// Resolved offset fraction in `[0, 1]`, or `None` for an
    /// author-omitted position that the compute pass fills in.
    pub position: Option<f32>,
}

/// Issue 439 — a resolved CSS gradient `background-image` value.
///
/// Foundational gradient infra: `linear-gradient()` /
/// `repeating-linear-gradient()` land here today; Issue 440 adds a
/// `Radial { … }` variant alongside `Linear` so the parse → compute →
/// paint plumbing generalises from axial (PDF `/ShadingType 2`) to
/// radial (`/ShadingType 3`) without reshaping callers.
#[derive(Clone, Debug, PartialEq)]
pub enum Gradient {
    /// `linear-gradient()` / `repeating-linear-gradient()`.
    Linear {
        /// Gradient-line angle in **radians**, measured the CSS way:
        /// `0` points to the top (`to top`), increasing clockwise, so
        /// the default `to bottom` is `π`. `to <side-or-corner>` and
        /// `<angle>` syntaxes both resolve to this single angle in the
        /// compute pass.
        angle: f32,
        /// Colour stops in author order, positions resolved to `[0, 1]`
        /// fractions where present.
        stops: Vec<GradientStop>,
        /// `true` for `repeating-linear-gradient()` — the paint pass
        /// tiles the stop list across the gradient line via the PDF
        /// shading function domain / `Extend`.
        repeating: bool,
    },
    /// Issue 440 — `radial-gradient()` /
    /// `repeating-radial-gradient()`.
    ///
    /// Painted as a PDF `/ShadingType 3` radial shading: two concentric
    /// circles (inner radius 0 at [`Self::Radial::center`], outer radius
    /// = the resolved x-axis radius), with an `ellipse` shape mapped onto
    /// the circular shading by a CTM scale of `ry / rx` on the y axis.
    /// The shape / size / position are carried symbolically because the
    /// `closest/farthest-side/corner` keywords and `<percentage>` sizes
    /// resolve against the background painting area — a value only the
    /// paint pass has.
    Radial {
        /// Ending-shape + size descriptor, resolved against the box at
        /// paint time.
        shape: RadialShape,
        /// Centre position (`at <position>`), resolved against the
        /// painting area at paint time.
        center: RadialPosition,
        /// Colour stops in author order, positions resolved to `[0, 1]`
        /// fractions where present (shared with [`Self::Linear`]).
        stops: Vec<GradientStop>,
        /// `true` for `repeating-radial-gradient()` — the paint pass
        /// tiles the stop cycle across the radius via the PDF shading
        /// function domain / `Extend`, mirroring the linear case.
        repeating: bool,
    },
    /// Issue 446 — `conic-gradient()` / `repeating-conic-gradient()`
    /// (CSS Images 4 §3.3).
    ///
    /// PDF has no native angular/conic shading type (only axial Type 2
    /// and radial Type 3 map onto a single 1-D parametric ramp), so this
    /// is painted as a `/ShadingType 1` *function-based* shading over the
    /// box's 2-D domain whose colour function is a `/FunctionType 4`
    /// PostScript calculator computing `atan2(y − cy, x − cx)` → a
    /// normalised turn → the stop colour. The centre is carried
    /// symbolically (resolves against the painting area at paint time,
    /// exactly like [`Self::Radial::center`]).
    Conic {
        /// Starting angle in **radians**, CSS convention: `0` points up
        /// (12 o'clock) and the sweep runs clockwise. `from <angle>`
        /// resolves here; the default is `0`.
        from_angle: f32,
        /// Centre position (`at <position>`, default `50% 50%`),
        /// resolved against the painting area at paint time.
        center: RadialPosition,
        /// Colour stops in author order, positions resolved to `[0, 1]`
        /// fractions of a full turn where present (shared with
        /// [`Self::Linear`] / [`Self::Radial`]).
        stops: Vec<GradientStop>,
        /// `true` for `repeating-conic-gradient()` — the paint pass tiles
        /// the stop cycle across the turn, mirroring the linear / radial
        /// cases.
        repeating: bool,
    },
}

/// Issue 440 — the ending shape + size of a `radial-gradient()`
/// (CSS Images 3 §3.4.1). Carried symbolically because the sizing
/// keywords and percentage extents resolve against the background
/// painting area, which only the paint pass knows.
///
/// An explicit length keeps the author's unit while the stylesheet is
/// parsed; the compute pass resolves it to `pt` (`em` against the
/// element's own font-size, `rem` against the root's). A percentage
/// stays a percentage (`LengthUnit::Percent`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadialShape {
    /// `circle <extent-keyword>` / `ellipse <extent-keyword>` — one of
    /// the four `closest/farthest-side/corner` keywords. `circular`
    /// distinguishes `circle` (a single radius) from `ellipse` (two
    /// independent radii). `farthest-corner` is the initial value when
    /// no size is given (CSS Images 3 §3.4.1).
    Extent {
        /// `true` for `circle`, `false` for `ellipse`.
        circular: bool,
        /// Which of the four sizing keywords.
        keyword: RadialExtent,
    },
    /// `circle <length>`: an explicit single radius. Never a
    /// percentage (CSS Images 3 §3.4.1).
    CircleLength(LengthValue),
    /// `ellipse <length-percentage> <length-percentage>`: explicit x/y
    /// radii. A percentage is of the painting-area dimension on that
    /// axis.
    EllipseLengths {
        /// Horizontal (x-axis) radius.
        x: LengthValue,
        /// Vertical (y-axis) radius.
        y: LengthValue,
    },
}

/// Issue 440 — the four CSS radial-gradient sizing keywords
/// (CSS Images 3 §3.4.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RadialExtent {
    /// `closest-side` — the ending shape touches the painting-area side
    /// nearest the centre on each axis.
    ClosestSide,
    /// `closest-corner` — the ending shape passes through the corner
    /// nearest the centre.
    ClosestCorner,
    /// `farthest-side` — the side farthest from the centre on each axis.
    FarthestSide,
    /// `farthest-corner` — the corner farthest from the centre. The
    /// initial value when no size is specified.
    FarthestCorner,
}

/// Issue 440: the centre of a `radial-gradient()` or
/// `conic-gradient()` (`at <position>`, CSS Images 3 §3.4.1), as two
/// offsets from the top-left corner of the painting area. A length
/// keeps the author's unit while the stylesheet is parsed and is in
/// `pt` once computed (`em` against the element's own font-size, `rem`
/// against the root's); a percentage (`LengthUnit::Percent`) resolves
/// against the painting area. The default centre is `(50%, 50%)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadialPosition {
    /// Horizontal axis offset from the left edge of the painting area.
    pub x: LengthValue,
    /// Vertical axis offset from the top edge of the painting area.
    pub y: LengthValue,
}

impl Default for RadialPosition {
    fn default() -> Self {
        // CSS Images 3 §3.4.1 — the default centre is `center` (50% 50%).
        Self {
            x: LengthValue::new(50.0, LengthUnit::Percent),
            y: LengthValue::new(50.0, LengthUnit::Percent),
        }
    }
}

/// Resolved background-image properties (Issue 43 — CSS Backgrounds 3
/// §3). Always populated; an unset `background-image` carries `None`
/// in [`Self::image`], in which case the page assembler emits no
/// background-image fragment and the PDF emit is byte-identical to a
/// pre-Issue-43 render. `size`, `position`, and `repeat` are carried
/// regardless of `image` because the cascade may set them ahead of an
/// `background-image` declaration that lands on a descendant; the
/// fields are inert when `image` is `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Background {
    /// `background-image: url(...)` — `None` for the initial value
    /// (`none`).
    ///
    /// Issue 441 — these scalar fields (`image` / `gradient` / `size` /
    /// `position` / `repeat`) hold the **top** (first-listed) background
    /// layer, which is also the *only* layer for the common single-layer
    /// case. Keeping them as a flat single-layer fast path is what makes
    /// the multi-layer refactor byte-identical for every existing
    /// single-layer fixture: when [`Self::layers`] is empty the page
    /// assembler threads exactly the pre-Issue-441 code path. Additional
    /// (lower) layers live in [`Self::layers`].
    pub image: Option<String>,
    /// Issue 439 — `background-image: linear-gradient(...)`. `None`
    /// unless the author declared a gradient. Mutually exclusive with
    /// [`Self::image`] within a single layer (the parser stores at most
    /// one); kept as a separate field so the existing `url()` consumer
    /// (`otisk-box-tree` image registration) stays byte-identical and
    /// the gradient paint path is purely additive.
    pub gradient: Option<Gradient>,
    /// `background-size` of the top layer.
    pub size: BackgroundSize,
    /// `background-position` of the top layer.
    pub position: BackgroundPosition,
    /// `background-repeat` of the top layer.
    pub repeat: BackgroundRepeat,
    /// Issue 441 — additional background layers **below** the top layer
    /// carried in the scalar fields above, ordered top-to-bottom
    /// (`layers[0]` is the second-listed layer, painted directly under
    /// the top one). Empty for every single-layer background — the
    /// byte-stable fast path. Per CSS Backgrounds 3 §3.10 layers paint
    /// last-listed first (bottommost), so the page assembler walks this
    /// vec in reverse (bottom-up) and paints the top scalar layer last.
    pub layers: Vec<BackgroundLayer>,
    /// Issue 441 — declared `background-image` comma list, one entry per
    /// layer, in author (top-to-bottom) order. Transient cascade scratch:
    /// the cascade-apply pass records the declared lists here and the
    /// `assemble_background_layers` finalize step folds them (with the
    /// `background-size` / `-position` / `-repeat` lists and the element's
    /// `background-clip` / `background-origin` lists, repeating shorter
    /// lists per CSS Backgrounds 3 §3.10) into the top scalar fields plus
    /// [`Self::layers`]. A single declared value leaves a length-1 list,
    /// so the assembled top layer is byte-identical to the pre-441 path.
    pub decl_images: Vec<(Option<String>, Option<Gradient>)>,
    /// Issue 441 — declared `background-size` comma list (see
    /// [`Self::decl_images`]).
    pub decl_sizes: Vec<BackgroundSize>,
    /// Issue 441 — declared `background-position` comma list.
    pub decl_positions: Vec<BackgroundPosition>,
    /// Issue 441 — declared `background-repeat` comma list.
    pub decl_repeats: Vec<BackgroundRepeat>,
}

/// Issue 441 — one resolved background layer below the top layer (the top
/// layer rides the scalar fields on [`Background`] for byte-stability).
///
/// Self-contained: carries its own image-or-gradient plus the per-layer
/// `size` / `position` / `repeat` / `origin` / `clip` resolved values, so
/// the page assembler can paint it without consulting the element's
/// `background_clip` / `background_origin` lists (which describe the top
/// layer's slot-0 entry). An empty layer (`image == None && gradient ==
/// None`) paints nothing — it only occupies a stacking slot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundLayer {
    /// `background-image: url(...)` for this layer — `None` for `none`.
    pub image: Option<String>,
    /// `linear-gradient(...)` / `radial-gradient(...)` for this layer.
    pub gradient: Option<Gradient>,
    /// `background-size` for this layer.
    pub size: BackgroundSize,
    /// `background-position` for this layer.
    pub position: BackgroundPosition,
    /// `background-repeat` for this layer.
    pub repeat: BackgroundRepeat,
    /// `background-origin` keyword for this layer.
    pub origin: crate::css::property::BackgroundBoxValue,
    /// `background-clip` keyword for this layer.
    pub clip: crate::css::property::BackgroundClipValue,
}

/// Issue 234 (M2) — the resolved CSS Masking 1 §4 mask layer stack, the
/// mask family's used-value tier.
///
/// Parallel to [`Background`], and deliberately *not* a copy of it. The
/// two differ in exactly two places, both forced by the spec:
///
/// * **No scalar top layer.** [`Background`] keeps the first layer in
///   flat fields so the pre-Issue-441 single-layer paint path stays
///   byte-identical; masks have no paint path to keep byte-identical
///   yet, so every layer lives in [`Self::layers`] and the emit pass
///   walks one uniform list.
/// * **No `decl_*` cascade scratch.** The eight `mask-*` longhands are
///   already stored verbatim on [`ComputedStyle`] (Issue 234), so
///   `assemble_mask_layers` lowers straight from those at the end of
///   the cascade instead of shadowing them with a second set of fields.
///
/// [`Self::layers`] is **empty** whenever no declared layer carries a
/// mask reference — the overwhelmingly common case of a document with
/// no masking at all, and the short-circuit that keeps a mask-free
/// render allocation-free and byte-identical. A list where *some* layer
/// has a reference keeps **every** layer, reference-bearing or not,
/// because a sourceless layer still occupies a `mask-composite`
/// stacking slot (CSS Masking 1 §4.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mask {
    /// The element's mask layers in author order — `layers[0]` is the
    /// **top** (first-listed) layer, matching CSS Masking 1 §3.10's
    /// layer ordering. Painted bottom-up, so the emit pass walks this
    /// in reverse exactly as it does [`Background::layers`].
    pub layers: Vec<MaskLayer>,
}

impl Mask {
    /// `true` when at least one layer carries a mask reference — i.e.
    /// when this element would render differently masked than unmasked.
    ///
    /// The one predicate for "this element is masked". `W0037
    /// MaskDeclarationIgnored` (Issue 234) fires off exactly this, so
    /// the diagnostic and the future emit pass can never disagree about
    /// what counts as a mask.
    #[must_use]
    pub fn paints(&self) -> bool {
        self.layers.iter().any(|l| l.source.is_reference())
    }

    /// Issue 234 (M3, widened by M7) — the layer stack the engine's
    /// backends actually paint, bottom-up-composited by the assembler, or
    /// `None` when this mask is a shape no backend has yet.
    ///
    /// The **one** predicate for "is this mask painted or merely warned
    /// about". `W0037 MaskDeclarationIgnored` fires for
    /// `paints() && painted_layers().is_none()`, and the page assembler
    /// paints exactly `painted_layers()`, so the diagnostic and the emit
    /// pass cannot disagree about a given document — the same reason
    /// [`Self::paints`] exists. [`Self::painted_layer`] is this predicate
    /// narrowed to a one-layer stack, not a second one.
    ///
    /// Returned in **author order** — `[0]` is the top layer — because
    /// that is the order [`Self::layers`] is stored in and re-ordering
    /// here would put the §3.10 layer index and the compositing order in
    /// two places. CSS Masking 1 §4.5 composites each layer against the
    /// accumulation of the layers *below* it, so the assembler walks this
    /// slice in reverse.
    ///
    /// The test is **all-or-nothing**: one unpaintable layer means the
    /// element is not masked at all and `W0037` says so. Painting the
    /// paintable subset would change the composited coverage — a dropped
    /// `intersect` layer reveals artwork the author cut away — which is
    /// the failure direction this lane keeps refusing.
    ///
    /// What each layer must be, and what each exclusion is waiting for:
    ///
    /// * **a source the engine can turn into coverage.** Issue 234 (M5)
    ///   made that every modelled kind: a raster `url(m.png)`, a CSS
    ///   `<gradient>` (linear, radial *and* conic), an external SVG used as
    ///   an image, and a same-document `url(#m)` naming an SVG `<mask>`
    ///   element. The one permanent exclusion is
    ///   [`MaskSourceKind::NoImage`] — an `<image>` function the engine has
    ///   no model for (`image-set()`, `cross-fade()`, `element()`), which
    ///   has no coverage to compute and so keeps warning. A layer that
    ///   declares no source at all (`mask-image: url(a.png), none`) is that
    ///   same variant and gets the same answer: it is a fully transparent
    ///   black layer that a `mask-composite: intersect` above it would
    ///   legitimately wipe the element with, and until the backends can
    ///   paint "nothing" as a layer the honest answer is `W0037`.
    /// * **any `mask-mode`** — Issue 234 (M4). `luminance`, `alpha` and the
    ///   initial `match-source` all resolve to a coverage channel here
    ///   (`match-source` on a raster source is **alpha**, measured against
    ///   Chrome, plan §A3), and both backends read that one resolution.
    ///   The counter-intuitive consequence is deliberate and matches every
    ///   browser: a fully-opaque black-and-white PNG under the initial
    ///   `mask-mode` has uniform alpha and therefore masks *nothing*. That
    ///   is painted, not warned about here — `W0038 MaskSourceUniformlyOpaque` is the
    ///   diagnostic that says so.
    /// * **any `mask-composite`** — Issue 234 (M7). All four operators are
    ///   vector-exact in PDF and exact on the preview's coverage bytes
    ///   (masking plan §A1, §A4), so none of them gates painting any more.
    ///
    /// Every `mask-clip` value paints, `no-clip` included (Issue 234
    /// M6): a `no-clip` layer's painting area resolves to the **page**
    /// rather than to one of the element's boxes, which is the larger
    /// mask-group `/BBox` plan §1.6 asks for and is what lets a tile
    /// placed past the border box still cover the subtree's overflow.
    ///
    /// A layer that passes every test can still fail to paint if its asset
    /// never arrived; that case already raises `W0011 ImageLoadFailed`
    /// (Issue 234 M2) and is deliberately not a second diagnostic.
    #[must_use]
    pub fn painted_layers(&self) -> Option<&[MaskLayer]> {
        if self.layers.is_empty() {
            return None;
        }
        self.layers
            .iter()
            .all(Self::layer_is_paintable)
            .then_some(&self.layers[..])
    }

    /// One layer's half of [`Self::painted_layers`]. Private on purpose:
    /// the stack-level answer is the predicate callers are allowed to ask
    /// for, so nothing outside this file can paint a subset of a stack.
    ///
    /// Two questions, deliberately separate. First: is there a source to
    /// read at all? `used_mask_mode` answers `Some` for an explicitly
    /// declared `alpha` / `luminance` whatever the source is — the mode is
    /// a property of the declaration, not of the artwork — so an
    /// `image-set()` the engine cannot decode would slip through on
    /// `mask-mode: luminance` alone if the kind were not tested here.
    ///
    /// Second: does the mode resolve? The `Some(Luminance)` there is a
    /// **probe, not an answer**. This predicate runs in the cascade
    /// front-end, where a `url(#m)` reference has not been resolved to an
    /// SVG `<mask>` element yet and its `mask-type` is therefore unknown —
    /// the page assembler supplies the real one. What is being asked here
    /// is only "does this source resolve to a coverage channel *at all*",
    /// and every arm of `used_mask_mode` that answers `Some` for one
    /// `MaskTypeValue` answers `Some` for the other, so the probe value
    /// cannot change the outcome. Passing `None` instead would report
    /// "unpaintable" for a perfectly paintable `url(#m)`.
    fn layer_is_paintable(layer: &MaskLayer) -> bool {
        use crate::css::property::MaskTypeValue;
        layer.source.kind() != MaskSourceKind::NoImage
            && layer
                .used_mask_mode(Some(MaskTypeValue::Luminance))
                .is_some()
    }

    /// Issue 234 (M3) — [`Self::painted_layers`] narrowed to a stack of
    /// exactly one layer.
    ///
    /// Not a second predicate: it *is* `painted_layers`, plus a length
    /// test. The narrowing has one caller, `W0038
    /// MaskSourceUniformlyOpaque`, and the reason it needs it is that
    /// `W0038`'s claim — "the channel your source declares is opaque
    /// everywhere, so its artwork does nothing" — is only provable from a
    /// single source. Over a stack the composited coverage is a function
    /// of every layer and both operators-that-invert (`exclude`,
    /// `subtract`) turn uniformly-opaque inputs into coverage that very
    /// much does something, so a stack stays silent rather than risk a
    /// diagnostic that overstates.
    #[must_use]
    pub fn painted_layer(&self) -> Option<&MaskLayer> {
        match self.painted_layers()? {
            [only] => Some(only),
            _ => None,
        }
    }
}

/// Issue 234 (M2) — one resolved mask layer (CSS Masking 1 §4).
///
/// Every component is already cycled to this layer's index per §3.10 and
/// resolved to a used value, so the emit pass reads one self-contained
/// struct per layer and never re-indexes a longhand list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaskLayer {
    /// `mask-image` for this layer.
    pub source: MaskSource,
    /// `mask-mode` for this layer. Left as the declared keyword —
    /// `match-source` resolves against the *fetched* source's kind
    /// (CSS Masking 1 §4.3), which is not known at compute time.
    pub mode: crate::css::property::MaskModeValue,
    /// `mask-composite` operator combining this layer with the
    /// accumulation of the layers below it (§4.5).
    pub composite: crate::css::property::MaskCompositeValue,
    /// `mask-size`, resolved exactly as `background-size` is — the two
    /// grammars are the same production and share one resolver.
    pub size: BackgroundSize,
    /// `mask-position`, resolved exactly as `background-position` is.
    pub position: BackgroundPosition,
    /// `mask-repeat`, resolved exactly as `background-repeat` is.
    pub repeat: BackgroundRepeat,
    /// `mask-origin` — the positioning area, with the SVG-only
    /// `<geometry-box>` keywords already collapsed onto a CSS box (see
    /// [`MaskBox`]).
    pub origin: MaskBox,
    /// `mask-clip` — the painting area, or [`MaskClip::NoClip`].
    pub clip: MaskClip,
}

impl MaskLayer {
    /// Issue 234 (M4) — the **used value** of this layer's `mask-mode`
    /// (CSS Masking 1 §4.3), with `match-source` resolved against the
    /// source's own kind.
    ///
    /// This is the one place the `match-source` table is written down.
    /// Both backends read the coverage channel that comes out of it (via
    /// the page assembler's `SoftMask::coverage`), so neither can pick a
    /// channel of its own.
    ///
    /// | `mask-mode` | source kind | used value |
    /// |---|---|---|
    /// | `alpha` | any | `Alpha` |
    /// | `luminance` | any | `Luminance` |
    /// | `match-source` | raster image | `Alpha` |
    /// | `match-source` | external SVG used as an *image* | `Alpha` |
    /// | `match-source` | CSS gradient | `Alpha` |
    /// | `match-source` | SVG `<mask>` element (`url(#m)`) | the element's `mask-type` |
    /// | `match-source` | no source / un-modelled `<image>` | `None` |
    ///
    /// Every row was **measured against Chrome 147**, on all six source
    /// kinds, exact pixels — masking plan §A3. It is counter-intuitive
    /// enough to be worth restating: the initial `mask-mode` on a PNG is
    /// `alpha`, so a fully-opaque black-and-white PNG masks *nothing*.
    /// Chrome does exactly that; so do we.
    ///
    /// An explicitly declared `alpha` / `luminance` overrides an SVG
    /// `<mask>` element's `mask-type` **in both directions** (also
    /// measured, plan §A3.3): `mask-type` is consulted only under
    /// `match-source`.
    ///
    /// `svg_mask_type` supplies that referenced element's `mask-type`.
    /// Issue 234 (M5) is what feeds it a real value: the page assembler
    /// looks the `<mask id="m">` element up in the inline `<svg>` carrier
    /// the box-tree registered for it and maps `usvg::MaskType` onto
    /// [`crate::css::property::MaskTypeValue`]. Note the direction — the
    /// answer comes from the **referenced** element, not from a
    /// `mask-type` declaration on the referencing box (`MaskTypeValue` on
    /// [`ComputedStyle`] is that one, and it says nothing about this).
    ///
    /// Pass `None` when the referenced element is genuinely not in hand;
    /// the `url(#m)` row then returns `None`, meaning "not resolvable
    /// here" — deliberately not "luminance", so a caller cannot mistake a
    /// failed lookup for a resolved answer. `Mask::painted_layer` passes a
    /// deliberate probe value instead, for the reason documented there.
    #[must_use]
    pub fn used_mask_mode(
        &self,
        svg_mask_type: Option<crate::css::property::MaskTypeValue>,
    ) -> Option<MaskModeUsed> {
        use crate::css::property::{MaskModeValue, MaskTypeValue};
        match self.mode {
            MaskModeValue::Alpha => Some(MaskModeUsed::Alpha),
            MaskModeValue::Luminance => Some(MaskModeUsed::Luminance),
            MaskModeValue::MatchSource => match self.source.kind() {
                MaskSourceKind::RasterImage
                | MaskSourceKind::SvgImage
                | MaskSourceKind::Gradient => Some(MaskModeUsed::Alpha),
                MaskSourceKind::SvgMaskElement => match svg_mask_type? {
                    MaskTypeValue::Luminance => Some(MaskModeUsed::Luminance),
                    MaskTypeValue::Alpha => Some(MaskModeUsed::Alpha),
                },
                MaskSourceKind::NoImage => None,
            },
        }
    }
}

/// Issue 234 (M4) — the used value of `mask-mode` (CSS Masking 1 §4.3):
/// which channel of the mask source becomes the mask value.
///
/// Distinct from [`crate::css::property::MaskModeValue`], which carries
/// the *declared* keyword and therefore has a third `match-source`
/// variant. Once [`MaskLayer::used_mask_mode`] has run there is no
/// `match-source` left, and this two-variant enum is what makes that a
/// type-level fact rather than a comment.
///
/// The page assembler maps it onto `otisk_image::MaskCoverage`, the input
/// of the single shared coverage collapse both backends call. The mapping
/// is one `match` in one function; the *formula* is not duplicated (the
/// crate graph forbids `otisk-style` depending on the image-codec tier,
/// which is why there are two enums and not one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskModeUsed {
    /// Coverage is the source's `luminance x alpha`.
    Luminance,
    /// Coverage is the source's alpha channel alone.
    Alpha,
}

/// Issue 234 (M4) — how a resolved [`MaskSource`] answers
/// `mask-mode: match-source` (CSS Masking 1 §4.3).
///
/// The distinction Chrome actually draws is the **reference form**, not
/// the file type: the identical black-and-white SVG artwork resolves to
/// `alpha` when referenced as an image (`url(shape.svg)`) and to the
/// `<mask>` element's `mask-type` when referenced as an element
/// (`url(#m)`) — measured, masking plan §A3.2 row 6.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskSourceKind {
    /// A raster image referenced by URL (`url(m.png)`, `url(m.jpg)`,
    /// `url(m.webp)`, a non-SVG `data:` URL). `match-source` => `alpha`.
    ///
    /// Classified by URL rather than by the decoded bytes because
    /// `Mask::painted_layer` — the one predicate `W0037` and the emitter
    /// share — runs in the cascade front-end, before any asset is
    /// fetched. A `.svg` served as a PNG
    /// (or the reverse) is therefore classified by its name; that costs a
    /// warning, never a wrong paint, because the unpaintable arms all
    /// fail *closed* into `W0037`.
    RasterImage,
    /// An SVG file referenced as an **image** (`url(shape.svg)`,
    /// `url(m.svg#id)`, `url(m.svgz)`, a `data:image/svg+xml` URL).
    /// `match-source` => `alpha`. Issue 234 (M5) paints it: the carrier is
    /// rasterised through resvg and collapsed by
    /// `otisk_image::coverage_of` like any other source.
    SvgImage,
    /// A same-document fragment (`url(#m)`) naming an SVG `<mask>`
    /// element. `match-source` => that element's own `mask-type`, which
    /// Issue 234 (M5) reads off `usvg::MaskType` after the box-tree has
    /// registered the inline `<svg>` carrier the element lives in.
    SvgMaskElement,
    /// A CSS gradient. `match-source` => `alpha` — the gradient's alpha
    /// channel, not its luminance. Issue 234 (M5) paints all three kinds
    /// (linear, radial, conic) by evaluating the stop ramp straight into
    /// the coverage plane.
    Gradient,
    /// `mask-image: none`, or an `<image>` function the engine has no
    /// model for (`image-set()`, `cross-fade()`, `element()`). There is
    /// no source to match, so `match-source` has no answer.
    NoImage,
}

/// Issue 234 (M2) — a resolved `mask-image` reference.
///
/// The split mirrors [`BackgroundLayer`]'s `image` / `gradient` pair but
/// as one enum, because `mask-image` has a third outcome background does
/// not: an `<image>` function the engine has no model for, which must
/// still count as a reference so `W0037` can tell the author their mask
/// was dropped rather than let it vanish.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MaskSource {
    /// `mask-image: none` — the initial value. Paints no mask; the
    /// layer still occupies a `mask-composite` stacking slot.
    #[default]
    None,
    /// `mask-image: url(...)`, carried verbatim. A **same-document**
    /// fragment (`url(#m)`, an SVG `<mask>` element) is a reference too
    /// but is not a fetchable asset — see
    /// `otisk_box_tree`'s mask registration.
    Url(String),
    /// `mask-image: <gradient>`, resolved into the same [`Gradient`] the
    /// `background` shading emit consumes.
    Gradient(Gradient),
    /// `mask-image: <image>` for an `<image>` production this engine has
    /// no typed model for (`image-set()`, `cross-fade()`, `element()`),
    /// carried as its un-parsed source text.
    Unsupported(String),
}

impl MaskSource {
    /// `true` for anything but [`Self::None`] — i.e. the author asked
    /// for this layer to mask something.
    #[must_use]
    pub fn is_reference(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// The fetchable asset URL for this source, if it has one.
    ///
    /// `None` for `none`, for a gradient (painted, not fetched), for an
    /// un-modelled `<image>` function, and for a **same-document
    /// fragment** `url(#id)` — that names an SVG `<mask>` element in the
    /// current document, not an asset, and handing it to the resolver
    /// would raise a spurious fetch failure. `url(m.svg#id)` *is*
    /// returned: the file is fetched here and the fragment selects
    /// within it later.
    #[must_use]
    pub fn asset_url(&self) -> Option<&str> {
        match self {
            Self::Url(url) if !url.starts_with('#') => Some(url.as_str()),
            _ => None,
        }
    }

    /// Issue 234 (M5) — the same-document fragment id this source names,
    /// i.e. the `m` of `mask-image: url(#m)`.
    ///
    /// The complement of [`Self::asset_url`], which deliberately refuses
    /// this form: `#m` is not a file to fetch, it is an SVG `<mask>`
    /// element in the current document. `url(m.svg#m)` is an asset and so
    /// answers `None` here and a URL there — one reference form each.
    #[must_use]
    pub fn fragment_id(&self) -> Option<&str> {
        match self {
            Self::Url(url) => url.strip_prefix('#'),
            _ => None,
        }
    }

    /// Issue 234 (M5) — the gradient this source paints, if it is one.
    #[must_use]
    pub fn gradient(&self) -> Option<&Gradient> {
        match self {
            Self::Gradient(g) => Some(g),
            _ => None,
        }
    }

    /// Issue 234 (M4) — classify this source for `mask-mode: match-source`
    /// (CSS Masking 1 §4.3). See [`MaskSourceKind`].
    #[must_use]
    pub fn kind(&self) -> MaskSourceKind {
        match self {
            Self::None => MaskSourceKind::NoImage,
            Self::Unsupported(_) => MaskSourceKind::NoImage,
            Self::Gradient(_) => MaskSourceKind::Gradient,
            Self::Url(url) if url.starts_with('#') => MaskSourceKind::SvgMaskElement,
            Self::Url(url) if url_names_an_svg(url) => MaskSourceKind::SvgImage,
            Self::Url(_) => MaskSourceKind::RasterImage,
        }
    }
}

/// Does this asset URL name an SVG file?
///
/// Extension-and-`data:`-media-type only, deliberately: the classification
/// has to be available in the cascade front-end where `W0037` is raised,
/// which is before any byte is fetched (see [`MaskSourceKind::RasterImage`]).
/// The fragment and query are stripped first so `url(m.svg#glyph)` and
/// `url(m.svg?v=2)` classify with `url(m.svg)`.
fn url_names_an_svg(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return lower.starts_with("data:image/svg+xml");
    }
    let path = lower
        .split_once('#')
        .map_or(lower.as_str(), |(head, _)| head);
    let path = path.split_once('?').map_or(path, |(head, _)| head);
    path.ends_with(".svg") || path.ends_with(".svgz")
}

/// Issue 234 (M2) — the used value of a mask `<geometry-box>`.
///
/// `mask-origin` / `mask-clip` accept a wider keyword set than their
/// `background` counterparts: `<shape-box>` (the three CSS boxes plus
/// `margin-box`) **and** the SVG-only `fill-box` / `stroke-box` /
/// `view-box`. CSS Masking 1 §4.6 / §4.7 define what those three mean on
/// an element that has a CSS layout box, and this enum is the result of
/// applying that rule:
///
/// | declared | used, on a CSS box | why |
/// |---|---|---|
/// | `fill-box` | `content-box` | §4.6 — "the used value is `content-box`" |
/// | `stroke-box` | `border-box` | §4.6 — "the used value is `border-box`" |
/// | `view-box` | `border-box` | §4.6 — "the used value is `border-box`" |
///
/// Resolving them here, in the used-value tier, rather than at paint
/// time is what keeps the decision in one documented place: every
/// backend then sees only the four boxes it can actually measure. This
/// engine's `ComputedStyle` is only ever built for HTML elements — SVG
/// subtrees are rendered by the vendored `svg2pdf`, which reads
/// `usvg`'s own mask model and never consults these fields — so the
/// "element with an associated CSS layout box" precondition always
/// holds here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskBox {
    /// The margin box — mask-only; `background-origin` cannot name it.
    MarginBox,
    /// The border box. `mask-origin`'s initial value (CSS Masking 1
    /// §4.6 — note this differs from `background-origin`, whose initial
    /// value is `padding-box`), and the used value of `stroke-box` /
    /// `view-box`.
    #[default]
    BorderBox,
    /// The padding box.
    PaddingBox,
    /// The content box — also the used value of `fill-box`.
    ContentBox,
}

impl MaskBox {
    /// The used `mask-origin` box for a declared keyword.
    #[must_use]
    pub fn from_origin(value: crate::css::property::MaskOriginValue) -> Self {
        use crate::css::property::MaskOriginValue as V;
        match value {
            V::MarginBox => Self::MarginBox,
            // `stroke-box` / `view-box` → `border-box` (§4.6).
            V::BorderBox | V::StrokeBox | V::ViewBox => Self::BorderBox,
            V::PaddingBox => Self::PaddingBox,
            // `fill-box` → `content-box` (§4.6).
            V::ContentBox | V::FillBox => Self::ContentBox,
        }
    }

    /// The equivalent `background-origin` keyword, or `None` for
    /// `margin-box` — the one box the `background` machinery cannot
    /// name.
    ///
    /// This is the seam the mask geometry helpers use to delegate to the
    /// `background` ones instead of re-deriving the same rectangles.
    #[must_use]
    pub fn as_background_origin(self) -> Option<crate::css::property::BackgroundBoxValue> {
        use crate::css::property::BackgroundBoxValue as B;
        match self {
            Self::MarginBox => None,
            Self::BorderBox => Some(B::BorderBox),
            Self::PaddingBox => Some(B::PaddingBox),
            Self::ContentBox => Some(B::ContentBox),
        }
    }

    /// The equivalent `background-clip` keyword, or `None` for
    /// `margin-box`. See [`Self::as_background_origin`].
    #[must_use]
    pub fn as_background_clip(self) -> Option<crate::css::property::BackgroundClipValue> {
        use crate::css::property::BackgroundClipValue as B;
        match self {
            Self::MarginBox => None,
            Self::BorderBox => Some(B::BorderBox),
            Self::PaddingBox => Some(B::PaddingBox),
            Self::ContentBox => Some(B::ContentBox),
        }
    }
}

/// Issue 234 (M2) — the used value of `mask-clip` (CSS Masking 1 §4.7):
/// a [`MaskBox`], or `no-clip`.
///
/// `no-clip` has no `background-clip` counterpart at all — it means the
/// mask is not clipped to any box, so the mask group's extent is the
/// element's ink rather than one of its edges (the plan's §1.6 `/BBox`
/// consequence, which M6 owns).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaskClip {
    /// Clip the mask to this box.
    Box(MaskBox),
    /// `mask-clip: no-clip` — do not clip the mask.
    NoClip,
}

impl Default for MaskClip {
    /// `border-box`, the CSS Masking 1 §4.7 initial value.
    fn default() -> Self {
        Self::Box(MaskBox::BorderBox)
    }
}

impl MaskClip {
    /// The used `mask-clip` value for a declared keyword.
    #[must_use]
    pub fn from_clip(value: crate::css::property::MaskClipValue) -> Self {
        use crate::css::property::MaskClipValue as V;
        match value {
            V::NoClip => Self::NoClip,
            V::MarginBox => Self::Box(MaskBox::MarginBox),
            // `stroke-box` / `view-box` → `border-box` (§4.7).
            V::BorderBox | V::StrokeBox | V::ViewBox => Self::Box(MaskBox::BorderBox),
            V::PaddingBox => Self::Box(MaskBox::PaddingBox),
            // `fill-box` → `content-box` (§4.7).
            V::ContentBox | V::FillBox => Self::Box(MaskBox::ContentBox),
        }
    }

    /// The equivalent `background-clip` keyword, or `None` when no
    /// `background-clip` value means the same thing (`margin-box`,
    /// `no-clip`). See [`MaskBox::as_background_clip`].
    #[must_use]
    pub fn as_background_clip(self) -> Option<crate::css::property::BackgroundClipValue> {
        match self {
            Self::Box(b) => b.as_background_clip(),
            Self::NoClip => None,
        }
    }
}

/// Resolved value for `flex-basis`. `Auto` defers to the item's
/// computed `width` / `height` (depending on the container's main
/// axis). `Length` is a resolved point value; `Percent` is the raw
/// percent the author wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FlexBasis {
    #[default]
    Auto,
    /// Resolved length in points.
    Length(f32),
    /// Unresolved percentage — `50.0` for `50%`. Layout (taffy) accepts
    /// the value directly via `Dimension::Percent`.
    Percent(f32),
}

/// Fully-resolved style for one element.
///
/// Every Phase 1 property has exactly one field here. Defaults match the
/// CSS initial values:
///
/// * `font_size`: 12pt (the spec's default body font; UA stylesheet may
///   override per element via `font-size: 2em` on `<h1>` etc).
/// * `font_family`: empty list — Issue 18 picks the platform fallback.
/// * `font_weight`: 400 (`normal`).
/// * `color`: black.
/// * `padding` / `margin`: zero on all four sides.
/// * `width` / `height`: [`SizeValue::Auto`].
/// * `background_color`: `None` (transparent — distinct from white).
/// * `border`: zero-width, `None` style on every side.
/// * `display`: [`Display::Inline`] (CSS Display Level 3 §2 initial value).
///
/// The struct intentionally derives `Clone` but **not** `Copy` because
/// `font_family` is a heap-allocated `Vec`. Sharing across the box tree
/// uses [`Arc<ComputedStyle>`] — see `tree.rs`.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    /// Issue 463 — the element's resolved custom properties (`--name` →
    /// declared token text), the map every `var()` on this element and its
    /// descendants resolves against.
    ///
    /// Custom properties are *inherited* properties (CSS Variables 1 §2),
    /// so this is the parent's map with the element's own `--*`
    /// declarations layered on top in cascade order. `Arc` because
    /// inheritance is then a refcount bump: the overwhelmingly common case
    /// is a document that declares its variables once on `:root` and never
    /// shadows them, and that case must not clone a map per element.
    ///
    /// Values are stored **unsubstituted** — a `--a: var(--b)` keeps its
    /// `var(--b)` text and resolves lazily at use, which is what makes
    /// redefinition-in-a-subtree work.
    pub custom_properties: Arc<std::collections::BTreeMap<String, String>>,
    /// Resolved `font-size` in points. Always non-negative and finite
    /// (`font-size: 0` is valid per CSS Fonts 4 §3.5; negative
    /// declarations are dropped at parse time — Issue 408).
    pub font_size: f32,
    /// Ordered fallback chain. Phase 1's parser pushes the single raw
    /// source string in as one entry; Issue 18 will split it on commas.
    ///
    /// `Arc`-wrapped because `font-family` is inherited and reliably
    /// non-empty, so it is the one inherited collection that would
    /// otherwise re-heap-allocate on *every* per-element cascade clone
    /// (empty inherited `Vec`s don't allocate on clone). Sharing it makes
    /// inheritance a refcount bump. Reads are unaffected — the
    /// `Arc → Vec → [_]` deref chain still coerces `&style.font_family` to
    /// both `&[AtomString]` and `&Vec<AtomString>`.
    pub font_family: Arc<Vec<AtomString>>,
    /// `font-weight` numeric form, 1..=1000 per CSS Fonts 4 §2.3. `normal`
    /// maps to 400, `bold` to 700.
    pub font_weight: u16,
    /// Resolved `color` for text painting.
    ///
    /// Issue 96 (Phase 5 — closes DEVIATIONS 73.A + 74.A) widened this
    /// from the Phase 1 `Rgb` byte triple to the typed [`Color`] enum so
    /// `cmyk(...)` / `device-cmyk(...)` / `color(--name …)` declarations
    /// survive end-to-end down to the PDF emit pass instead of being
    /// double-converted through sRGB. Authors writing
    /// `color: cmyk(0.2, 0.4, 0.6, 0)` now see those literal values land
    /// in the content stream under [`crate::pdf::emit::OutputIntent::Fogra39`]
    /// rather than the previous sRGB round-trip drift (≤ 2 / 255 per
    /// channel).
    ///
    /// The default is `Color::Rgb(Rgb::new(0, 0, 0))` — opaque sRGB
    /// black. Consumers that only need a byte triple should call
    /// [`ComputedStyle::color_as_rgb`] (registry-aware) or the bare
    /// [`Color::to_rgb_fallback`] for the pre-Issue-73 naïve path.
    pub color: Color,
    /// Resolved `padding-*`. Always non-negative, in points. A side
    /// declared as a percentage holds `0.0` here — see
    /// [`Self::padding_percent`] (Issue 357).
    pub padding: Edges,
    /// Resolved `margin-*`. May be negative (CSS allows it) but Phase 1
    /// emits a TODO for negative margins. A side declared as a
    /// percentage holds `0.0` here — see [`Self::margin_percent`]
    /// (Issue 357).
    pub margin: Edges,
    /// Issue 357 — percent declarations for `padding-*`. Resolved
    /// against the containing block **width** (CSS 2.1 §8.4) at layout
    /// time; the corresponding [`Self::padding`] side carries `0.0`.
    pub padding_percent: PercentEdges,
    /// Issue 357 — percent declarations for `margin-*`. Resolved
    /// against the containing block **width** (CSS 2.1 §8.3 — the
    /// vertical sides too) at layout time; the corresponding
    /// [`Self::margin`] side carries `0.0`.
    pub margin_percent: PercentEdges,
    /// Issue 301 — `margin-left: auto`. The numeric [`Self::margin`]
    /// `.left` resolves to `0.0` for `auto` (per [`resolve_pt`]), losing
    /// the keyword; this flag preserves the auto-ness so the block
    /// horizontal-margin resolver (CSS 2.1 §10.3.3) can centre / align a
    /// definite-width block in normal flow instead of pinning it left.
    pub margin_left_auto: bool,
    /// Issue 301 — `margin-right: auto`. See [`Self::margin_left_auto`].
    pub margin_right_auto: bool,
    /// GH issue #99: `margin-top: auto`. Block layout ignores it (CSS 2.1
    /// §10.6.3 computes vertical auto margins to `0`), but a flex item
    /// hands it to taffy so it absorbs free space (Flexbox §8.1).
    pub margin_top_auto: bool,
    /// GH issue #99: `margin-bottom: auto`. See [`Self::margin_top_auto`].
    pub margin_bottom_auto: bool,
    /// `width` — `Auto`, resolved length, or unresolved percent.
    pub width: SizeValue,
    /// `height` — same shape as [`Self::width`].
    pub height: SizeValue,
    /// `background-color` — `None` means the box is transparent (the CSS
    /// initial value), not "white".
    ///
    /// Issue 97 (Phase 5 — closes DEVIATIONS 73.B) widened this from the
    /// Phase 1 `Rgb` byte triple to the typed [`Color`] enum so
    /// `background-color: cmyk(...)` / `device-cmyk(...)` /
    /// `color(--name …)` declarations survive end-to-end down to the PDF
    /// emit pass instead of being double-converted through sRGB. Authors
    /// writing `background-color: cmyk(0.0, 1.0, 1.0, 0.0)` now see the
    /// four literal components land in the content stream under
    /// [`crate::pdf::emit::OutputIntent::Fogra39`] rather than the
    /// previous sRGB round-trip drift.
    ///
    /// Consumers that only need a byte triple should call
    /// [`ComputedStyle::background_color_as_rgb`] (registry-agnostic
    /// fallback path); the pre-Issue-73 naïve `(1-c)·(1-k)` inversion is
    /// the only fallback available without a [`otisk_color::IccProfileRegistry`]
    /// in scope, which is sufficient for the legacy debug / determinism /
    /// overprint-heuristic seams that consume this helper today.
    pub background_color: Option<Color>,
    /// Issue 76 — when the cascaded `background-color` is a
    /// `spot-color(--name [, tint])` reference AND the document
    /// registers a matching `@spot-color`, this field carries the
    /// resolved [`SpotPaint`] (ink name, effective tint, fallback
    /// CMYK). The page assembler threads it into the emitted
    /// [`otisk_geom::fragment::RectFragment::spot`] so the PDF
    /// content stream switches to a `/Separation` color space.
    ///
    /// `None` when the background isn't a spot reference, when the
    /// referenced spot is unknown to the registry, or when the
    /// cascade pass had no spot registry threaded in (the
    /// pre-Issue-76 invariant). Documents without `@spot-color`
    /// rules hit the `None` branch on every box and the PDF output
    /// stays byte-identical to the pre-Issue-76 baseline.
    pub background_spot: Option<SpotPaint>,
    /// All four border sides.
    pub border: Border,
    /// Per-corner border radii in points (Issue 40 — CSS Backgrounds 3
    /// §5.5). Initial value: zero on every corner — every box paints
    /// straight-edge borders. The PDF emitter dispatches a rounded-rect
    /// path when any corner is positive.
    pub border_radii: BorderRadii,
    /// Resolved `outline` (Issue 208 — CSS UI 4 §3). Non-inherited.
    /// Initial value is invisible (`style: None`, painted width zeroed
    /// in [`crate::computed::compute::fixup_outline_width`]) so
    /// the WASM-parity baseline fixtures stay byte-identical — no
    /// fixture declares an outline, so the page assembler short-circuits
    /// past the outline-emit branch on every box.
    pub outline: ComputedOutline,
    /// Resolved `border-image-source` (Issue 228 — CSS Backgrounds 4
    /// §6.1). Non-inherited. Initial value
    /// [`crate::css::property::BorderImageSourceValue::None_`].
    /// v1 ships parser + cascade only; the 9-slice rasterising emit is
    /// deferred so the WASM-parity baseline stays byte-identical
    /// (no fixture declares a border-image, so the cascade writes the
    /// resolved value but no emit-side consumer reads it).
    pub border_image_source: crate::css::property::BorderImageSourceValue,
    /// Resolved `border-image-slice` (Issue 228 — §6.2). Non-inherited.
    /// Initial value `100%` on every side; the raw value + `is_percent`
    /// flag survive verbatim because the spec defers resolution until
    /// the source image's dimensions are known.
    pub border_image_slice: crate::css::property::BorderImageSliceValue,
    /// Resolved `border-image-width` (Issue 228 — §6.3). Non-inherited.
    /// Initial value `1` on every side (one times the corresponding
    /// `border-*-width`).
    pub border_image_width: crate::css::property::BorderImageWidthValue,
    /// Resolved `border-image-outset` (Issue 228 — §6.4). Non-inherited.
    /// Initial value `0` on every side.
    pub border_image_outset: crate::css::property::BorderImageOutsetValue,
    /// Resolved `border-image-repeat` (Issue 228 — §6.5). Non-inherited.
    /// Initial value `stretch` on both axes.
    pub border_image_repeat: crate::css::property::BorderImageRepeatValue,
    /// Resolved `list-style-type` (Issue 218 — CSS Lists 3 §3.3).
    /// **Inherited** per §3.3. Initial value `Disc`. v1 ships parser +
    /// cascade only; the page-assembler marker-emit surface is
    /// deferred so the wasm_parity `nested_list_counters` fixture
    /// (which contains `<ol>` / `<li>`) stays byte-identical against
    /// the pre-Issue-218 baseline. Carries the enumerated keyword set
    /// from CSS Counter Styles 3 plus the `<string>` and `<custom-
    /// ident>` open-set variants.
    pub list_style_type: crate::css::property::ListStyleTypeValue,
    /// Resolved `list-style-position` (Issue 218 — CSS Lists 3 §3.2).
    /// **Inherited** per §3.2. Initial value `Outside`.
    pub list_style_position: crate::css::property::ListStylePositionValue,
    /// Resolved `list-style-image` (Issue 218 — CSS Lists 3 §3.1).
    /// **Inherited** per §3.1. Initial value `None_`. The cascade
    /// preserves the `url(...)` source verbatim; the asset-resolver
    /// hand-off and emit-side painting are deferred follow-ups.
    pub list_style_image: crate::css::property::ListStyleImageValue,
    /// CSS `display` keyword.
    pub display: Display,
    /// CSS Text 3 §3 — `white-space` keyword controlling collapse of
    /// internal whitespace, treatment of newlines, and soft-wrap
    /// opportunities. Inherited per CSS 2.1 §16.6. Initial value
    /// [`WhiteSpaceValue::Normal`] preserves the pre-Issue-175 byte-
    /// identical inline-shaping path the WASM-parity baseline keys off.
    pub white_space: WhiteSpaceValue,
    /// CSS Text Decoration 4 §2 — `text-decoration-line`. Inherited
    /// per §3. Default [`TextDecorationLine::None`] keeps the legacy
    /// no-underline byte stream byte-identical for fixtures that
    /// never declare the property.
    pub text_decoration: TextDecorationLine,
    /// Issue 206 — CSS Text Decoration 4 §2.3 `text-decoration-color`.
    /// `None` means "follow `currentColor`" — the PDF emitter uses the
    /// run's fill colour. An explicit `Some(...)` overrides it. The
    /// default `None` keeps the pre-Issue-206 emit path (which always
    /// took the run's fill colour) byte-identical for every fixture
    /// that doesn't declare the longhand.
    pub text_decoration_color: Option<crate::css::value::Color>,
    /// Issue 206 — CSS Text Decoration 4 §2.2 `text-decoration-style`.
    /// Default [`TextDecorationStyleValue::Solid`] (the spec initial
    /// value) keeps the pre-Issue-206 single-stroke emit byte-identical.
    pub text_decoration_style: crate::css::property::TextDecorationStyleValue,
    /// Issue 206 — CSS Text Decoration 4 §3 `text-decoration-thickness`.
    /// `None` means "use the UA heuristic" (`font-size × 0.06`); an
    /// explicit `Some(pt)` overrides it. The default `None` keeps the
    /// pre-Issue-206 emit byte-identical.
    pub text_decoration_thickness: Option<f32>,
    /// Issue 227 — CSS Text Decoration 4 §5.1 `text-underline-offset`.
    /// `None` means `auto` (initial value) — the emitter falls back to
    /// the pre-Issue-227 UA heuristic (`font-size × 0.1` below the
    /// baseline). `Some(pt)` is an explicit resolved length (positive
    /// pushes the stroke further below the baseline). Inherited per
    /// §5.1.
    pub text_underline_offset: Option<f32>,
    /// Issue 227 — CSS Text Decoration 4 §5.2 `text-underline-position`.
    /// v1 carries the resolved keyword on the cascade but the emit
    /// pass still paints every variant at the `Auto` position;
    /// `from-font` / `under` are forward-compat placeholders. Inherited
    /// per §5.2.
    pub text_underline_position: crate::css::property::TextUnderlinePositionValue,
    /// Issue 227 — CSS Text Decoration 4 §5.3 `text-decoration-skip-ink`.
    /// v1 carries the resolved keyword on the cascade but the emit
    /// pass still paints a continuous stroke. Per-glyph descender
    /// detection is a follow-up. Inherited per §5.3.
    pub text_decoration_skip_ink: crate::css::property::TextDecorationSkipInkValue,
    /// Issue 233 — CSS Text Decoration 4 §6.2 `text-emphasis-style`.
    /// Inherited. Default `None_` (no marks drawn). v1 parser + cascade
    /// only; per-character mark placement + font-metric integration are
    /// deferred. The cascade carries the resolved style so a future
    /// emit pass can consume it without a stylesheet-side change.
    pub text_emphasis_style: crate::css::property::TextEmphasisStyleValue,
    /// Issue 233 — CSS Text Decoration 4 §6.2 `text-emphasis-color`.
    /// Inherited. Default `None` sentinel — emit falls back to the
    /// cascaded `color`, matching the spec initial value `currentColor`
    /// and the pre-Issue-233 byte stream. Non-`None` values carry the
    /// resolved colour for a future emit pass to consume.
    pub text_emphasis_color: Option<crate::css::value::Color>,
    /// Issue 233 — CSS Text Decoration 4 §6.3 `text-emphasis-position`.
    /// Inherited. Default `over right` matches the spec initial value.
    /// The horizontal axis only matters in vertical writing modes; the
    /// cascade carries it verbatim regardless.
    pub text_emphasis_position: crate::css::property::TextEmphasisPositionValue,
    /// Issue 183 — CSS Positioned Layout 3 §3 `top` / `right` /
    /// `bottom` / `left` insets. Honoured only when [`Self::position`]
    /// is `Absolute` / `Relative` / `Fixed`. Each axis is `Auto`, a
    /// length, or a percent of the containing block's matching axis.
    pub inset_top: SizeValue,
    pub inset_right: SizeValue,
    pub inset_bottom: SizeValue,
    pub inset_left: SizeValue,
    /// Issue 184 — CSS 2.1 §10.4 / §10.7 `min-width` / `min-height` /
    /// `max-width` / `max-height` clamps. Threaded to taffy's
    /// `min_size` / `max_size`; the layout engine clamps the
    /// computed block / flex sizes to the [min, max] window. Default
    /// is `Auto` on every axis (no constraint).
    pub min_width: SizeValue,
    pub min_height: SizeValue,
    pub max_width: SizeValue,
    pub max_height: SizeValue,
    /// Issue 185 — CSS 2.1 §16.1 `text-indent`. Resolved length /
    /// percentage applied to the first line of every block-level box.
    /// Inherited (per the spec). Default `0` (no indent).
    pub text_indent: SizeValue,
    /// Issue 189 — CSS Basic UI 3 §6.1 `box-sizing`. The taffy bridge
    /// dispatches on this to set `taffy::BoxSizing::ContentBox` vs
    /// `BorderBox`. Default `ContentBox` matches the CSS spec initial
    /// value (and the engine's pre-Issue-189 hardcoded behaviour).
    pub box_sizing: crate::css::property::BoxSizingValue,
    /// Issue 230 — CSS Fragmentation 3 §6.2 `box-decoration-break`.
    /// Non-inherited. Default `Slice` matches the spec initial value
    /// and the engine's pre-Issue-230 emit path (one border per box
    /// across fragments). `Clone_` records cleanly on the cascade
    /// but emit treats it identically to `Slice` in v1 — wiring the
    /// per-fragment border + padding + background-tile repeat is a
    /// follow-up issue.
    pub box_decoration_break: crate::css::property::BoxDecorationBreakValue,
    /// Issue 243 — CSS Text 4 §10 `text-wrap`. Inherited per §10
    /// ("Computed value: as specified"). Default `Wrap` matches the
    /// spec initial value. v1 ships parser + cascade only — `wrap` /
    /// `nowrap` is wired into the K-P line-breaker via the existing
    /// `white-space` path; `balance` / `pretty` / `stable` cascade
    /// cleanly but emit treats them identically to `Wrap` until a
    /// follow-up wires the best-fit cost function variants.
    pub text_wrap: crate::css::property::TextWrapValue,
    /// Issue 243 — CSS Writing Modes 4 §5.1 `text-orientation`.
    /// Inherited per §5.1. Default `Mixed`. v1 records the declared
    /// keyword for a future vertical-typography per-glyph rotation
    /// pass — the inline shaper does not yet rotate glyphs based on
    /// this value.
    pub text_orientation: crate::css::property::TextOrientationValue,
    /// Issue 243 — CSS Generated Content 3 §3 `quotes`. Inherited
    /// per §3. Default `Auto` (UA selects pairs from the
    /// content-language). v1 ships parser + cascade only — the
    /// `content: open-quote` / `close-quote` substitution pass that
    /// consults this list is a deferred follow-up.
    pub quotes: crate::css::property::QuotesValue,
    /// Issue 244 — CSS Color 5 §6 `print-color-adjust`. Inherited per
    /// §6. Default `Economy` matches the spec initial value. v1 ships
    /// parser + cascade only — the PDF emit path already paints every
    /// declared `background-color` / `background-image` byte-for-
    /// byte (the engine has no built-in economy heuristic), so
    /// `Economy` is byte-identical to `Exact` in v1.
    pub print_color_adjust: crate::css::property::PrintColorAdjustValue,
    /// Issue 244 — CSS Fonts 4 §6.5 `font-variation-settings`.
    /// Inherited per §6.5. Default empty list (matches the spec
    /// initial value `normal`). The raw author-declared list is kept
    /// verbatim for round-trip / introspection; Issue 155 consolidates
    /// the effective set of axes (this list **plus** the §3.1/3.2/3.3
    /// implied axes from `font-weight` / `font-stretch` / `font-style:
    /// oblique <angle>`) into [`Self::font_variation_axes`] at
    /// compute time.
    pub font_variation_settings: Vec<crate::css::property::FontVariationAxis>,
    /// Issue 155 — CSS Fonts 4 §6 **resolved** OpenType variation
    /// axes, consolidated across:
    ///
    /// * `font-weight: <number>` (§3.1) → `wght` axis
    /// * `font-stretch: <percentage>` (§3.2) → `wdth` axis
    /// * `font-style: oblique <angle>` (§3.3) → `slnt` axis
    /// * `font-variation-settings: "tag" <number>, …` (§6.5) — per-tag
    ///   overrides applied LAST per §6.5's "the descriptors set on
    ///   `font-variation-settings` always win"
    ///
    /// The map is keyed by the OpenType 4-byte tag (case-preserved
    /// per OT — registered axes are lowercase, custom axes
    /// uppercase). `BTreeMap` keeps shape-cache + PDF-emit dispatch
    /// deterministic. Empty map (the default) means "no variations
    /// requested"; the shape path and PDF emit path both skip the
    /// variable-font codepath in that case, preserving the
    /// pre-Issue-155 wasm-parity baseline.
    pub font_variation_axes: std::collections::BTreeMap<[u8; 4], f32>,
    /// Issue 244 — CSS Paged Media 3 §3.4 `page`. Non-inherited per
    /// §3.4. Default `Auto` matches the spec initial value. v1 ships
    /// parser + cascade only — the paginator does not yet route
    /// fragments to named `@page` contexts.
    pub page: crate::css::property::PageValue,
    /// Issue 245 — CSS Shapes 2 §3.1 `shape-margin`. Non-inherited.
    /// Default `0px` matches the spec initial value. v1 ships parser +
    /// cascade only — the float-wrap geometry pass that consumes the
    /// inflation is a deferred follow-up.
    pub shape_margin: crate::css::value::CssValue,
    /// Issue 245 — CSS Shapes 2 §3.2 `shape-image-threshold`.
    /// Non-inherited. Default `0.0` matches the spec initial value.
    /// v1 ships parser + cascade only — the image-derived
    /// `shape-outside` rasterisation pass is deferred.
    pub shape_image_threshold: crate::css::property::ShapeImageThresholdValue,
    /// Issue 245 — CSS Fonts 4 §6.6 `font-language-override`.
    /// Inherited. Default `Normal`. v1 ships parser + cascade only.
    pub font_language_override: crate::css::property::FontLanguageOverrideValue,
    /// Issue 245 — CSS Fonts 4 §6.7 `font-optical-sizing`. Inherited.
    /// Default `Auto`. v1 ships parser + cascade only.
    pub font_optical_sizing: crate::css::property::FontOpticalSizingValue,
    /// Issue 245 — CSS Fonts 4 §11.4 `font-palette`. Inherited.
    /// Default `Normal`. v1 ships parser + cascade only.
    pub font_palette: crate::css::property::FontPaletteValue,
    /// Issue 245 — CSS Fonts 4 §6.4 `font-variant-emoji`. Inherited.
    /// Default `Auto`. v1 ships parser + cascade only.
    pub font_variant_emoji: crate::css::property::FontVariantEmojiValue,
    /// Issue 245 — CSS Text 4 (draft) `text-spacing`. Inherited.
    /// Default `Normal`. v1 ships parser + cascade only.
    pub text_spacing: crate::css::property::TextSpacingValue,
    /// Issue 245 — CSS Text 4 (draft) `text-spacing-trim`. Inherited.
    /// Default `SpaceAll`. v1 ships parser + cascade only.
    pub text_spacing_trim: crate::css::property::TextSpacingTrimValue,
    /// Issue 245 — CSS Text 4 §6 `line-break`. Inherited. Default
    /// `Auto`. v1 ships parser + cascade only.
    pub line_break: crate::css::property::LineBreakValue,
    /// Issue 245 — CSS Writing Modes 4 §9.1 `text-combine-upright`.
    /// Inherited. Default `None_`. v1 ships parser + cascade only.
    pub text_combine_upright: crate::css::property::TextCombineUprightValue,

    // Issue 246 — final P2/P3 properties sweep (27 properties).
    /// Issue 246 — CSS Backgrounds 3 §3.5 `background-attachment`.
    /// Non-inherited. Default single-entry `[Scroll]`.
    pub background_attachment: Vec<crate::css::property::BackgroundAttachmentValue>,
    /// Issue 246 — CSS Text 4 §7.1 `text-align-all`. Inherited.
    /// Default `Start`.
    pub text_align_all: crate::css::property::TextAlignValue,
    /// Issue 246 — CSS Text 4 §4 `white-space-collapse`. Inherited.
    /// Default `Collapse`.
    pub white_space_collapse: crate::css::property::WhiteSpaceCollapseValue,
    /// Issue 246 — CSS Inline 3 §3.2 `baseline-shift`. Non-inherited.
    /// Default `Length(0px)`.
    pub baseline_shift: crate::css::property::BaselineShiftValue,
    /// Issue 246 — CSS Inline 3 §4 `dominant-baseline`. Inherited.
    /// Default `Auto`.
    pub dominant_baseline: crate::css::property::DominantBaselineValue,
    /// Issue 246 — CSS Inline 3 §5.1 `initial-letter`. Non-inherited.
    /// Default `Normal`.
    pub initial_letter: crate::css::property::InitialLetterValue,
    /// Issue 246 — CSS Inline 3 §5.2 `initial-letter-align`.
    /// Inherited. Default `BorderBox`.
    pub initial_letter_align: crate::css::property::InitialLetterAlignValue,
    /// Issue 246 — CSS Inline 3 §5.3 `initial-letter-wrap`. Inherited.
    /// Default `None_`.
    pub initial_letter_wrap: crate::css::property::InitialLetterWrapValue,
    /// Issue 246 — CSS Line Grid (draft) `line-height-step`.
    /// Inherited. Default `0px`.
    ///
    /// Issue 313 — absolutized to `pt` at compute time (see
    /// [`ComputedStyle::line_height_step_pt`]); layout consumes it to
    /// quantize line-box heights onto the baseline grid.
    pub line_height_step: crate::css::property::LineHeightStepValue,
    /// Issue 246 — CSS Fonts 4 §3.7 `font-size-adjust`. Inherited.
    /// Default `None_`.
    pub font_size_adjust: crate::css::property::FontSizeAdjustValue,
    /// Issue 246 — CSS Fonts 4 §6.10 `font-variant-east-asian`.
    /// Inherited. Default `Normal`.
    pub font_variant_east_asian: crate::css::property::FontVariantEastAsianValue,
    /// Issue 246 — CSS Lists 3 §3.1 `marker-side`. Inherited.
    /// Default `MatchSelf`. P3.
    pub marker_side: crate::css::property::MarkerSideValue,
    /// Issue 246 — CSS GCPM 4 §3.2 `footnote-display`. Non-inherited.
    /// Default `Block`.
    pub footnote_display: crate::css::property::FootnoteDisplayValue,
    /// Issue 246 — CSS GCPM 4 §3.3 `footnote-policy`. Non-inherited.
    /// Default `Auto`.
    pub footnote_policy: crate::css::property::FootnotePolicyValue,
    /// Issue 246 — CSS Paged Media 3 §3.3 `marks` (property surface).
    /// Non-inherited. Default `{crop: false, cross: false}`.
    pub marks: crate::css::property::MarksPropertyValue,
    /// Issue 246 — CSS Paged Media 3 §3.4 `bleed` (property surface).
    /// Non-inherited. Default `Auto`.
    pub bleed: crate::css::property::BleedPropertyValue,
    /// Issue 246 — CSS Transforms 1 §5.2 `transform-box`.
    /// Non-inherited. Default `ViewBox`.
    pub transform_box: crate::css::property::TransformBoxValue,
    /// Issue 246 — CSS Transforms 2 §5 `transform-style`.
    /// Non-inherited. Default `Flat`. P3.
    pub transform_style: crate::css::property::TransformStyleValue,
    /// Issue 246 — CSS Transforms 2 §6 `perspective`. Non-inherited.
    /// Default `None_`. P3.
    pub perspective: crate::css::property::PerspectiveValue,
    /// Issue 246 — CSS Transforms 2 §6.2 `perspective-origin`.
    /// Non-inherited. Default `50% 50%`. P3.
    pub perspective_origin: crate::css::property::PerspectiveOriginValue,
    /// Issue 246 — CSS Transforms 2 §5.3 `backface-visibility`.
    /// Non-inherited. Default `Visible`. P3.
    pub backface_visibility: crate::css::property::BackfaceVisibilityValue,
    /// Issue 246 — CSS Overflow 3 §3.3 `overflow-clip-margin`.
    /// Non-inherited. Default `padding-box 0px`.
    pub overflow_clip_margin: crate::css::property::OverflowClipMarginValue,
    /// CSS Cascade 5 §3.1 `all`: the keyword `all` was last given on
    /// this element (see [`crate::css::property::AllValue`]). Default
    /// `Initial`.
    pub all: crate::css::property::AllValue,

    /// Issue 231 — CSS Compositing 1 §2.2 `isolation`. Non-inherited.
    /// Default `Auto` matches the spec initial value and stays
    /// byte-identical to the pre-Issue-231 paint path (no forced
    /// stacking context, no transparency group). `Isolate` records
    /// cleanly on the cascade but emit treats it identically until a
    /// follow-up wires the Form XObject `/Group /S /Transparency`
    /// envelope.
    pub isolation: crate::css::property::IsolationValue,
    /// Issue 231 — CSS Compositing 1 §3.2 `background-blend-mode`.
    /// Non-inherited. One [`BlendMode`] per background layer; the
    /// initial value is a single-entry `[Normal]` (no blending).
    /// v1 ships parser + cascade only — the per-layer paint pass
    /// that consults this list is a deferred follow-up.
    pub background_blend_mode: Vec<BlendMode>,
    /// Issue 194 — CSS Fonts 4 §1.3 `font-style`. Inherited per
    /// §1.3 ("Computed value: as specified"). Threaded into the
    /// `text/cache.rs::FontMatcher` key alongside `(family, weight)`
    /// so an `@font-face` with `font-style: italic` registers under
    /// the matching key and italic requests find it.
    pub font_style: crate::css::property::FontStyleValue,
    /// Issue 226 — CSS Fonts 4 §1.5 `font-stretch`. Inherited per
    /// §1.5. Default 100% (`normal`). v1 records the percentage but
    /// the font cache only ships a single-width face; consumers
    /// (layout, PDF emit) leave the value untouched today. A future
    /// variable-font / multi-width-face pass can light up width
    /// selection without a stylesheet-side change.
    pub font_stretch: crate::css::property::FontStretchValue,
    /// Issue 226 — CSS Fonts 4 §6.5 `font-kerning`. Inherited per
    /// §6.5. Default `Auto`. `None_` lowers to a `kern=0` entry in
    /// the rustybuzz feature array at shape time (see `build_features`
    /// in `layout/inline.rs`); `Auto` / `Normal` keep the default
    /// kerning behaviour and emit no override.
    pub font_kerning: crate::css::property::FontKerningValue,
    /// Issue 226 — CSS Fonts 4 §6.6 `font-synthesis-weight`. Default
    /// `true` (synthesis enabled). Inherited. The engine's font
    /// matcher does not currently synthesise bold from regular when
    /// missing (DEVIATIONS 171.A); the field is recorded for
    /// forward-compat with a future synthesis pass.
    pub font_synthesis_weight: bool,
    /// Issue 226 — CSS Fonts 4 §6.6 `font-synthesis-style`. Default
    /// `true`. Inherited. The engine's font matcher does not currently
    /// slant the regular face when an italic / oblique cut is missing
    /// (DEVIATIONS 171.A); the field is recorded for forward-compat.
    pub font_synthesis_style: bool,
    /// Issue 226 — CSS Fonts 4 §6.6 `font-synthesis-small-caps`.
    /// Default `true`. Inherited. The engine does not currently
    /// synthesise `smcp` lookups when missing; recorded for
    /// forward-compat.
    pub font_synthesis_small_caps: bool,
    /// Issue 192 — CSS Transforms 1 `transform`. Default empty list
    /// (identity); non-empty lists wrap the box's emitted fragments
    /// in a `q ... cm ... Q` envelope at PDF emit time.
    pub transform: crate::css::property::TransformList,
    /// Issue 220 — CSS Transforms 1 §3 `transform-origin`. Default
    /// `50% 50%` (the box centre). The page assembler resolves the
    /// length-or-percent against the box's border-box rect before
    /// passing the absolute (x, y) to `compose_transform_matrix`.
    pub transform_origin: crate::css::property::TransformOrigin,
    /// Issue 220 — CSS Transforms 2 §3.1 individual `translate`.
    /// Default `none`. Non-inherited. Collapsed into [`Self::transform`]
    /// at the tail of the cascade when `transform` is identity so the
    /// emit path stays unaware of the individual properties.
    pub translate: crate::css::property::TranslateValue,
    /// Issue 220 — CSS Transforms 2 §3.2 individual `rotate`.
    /// Default `none`. Same fold-into-`transform` mechanism as
    /// [`Self::translate`].
    pub rotate: crate::css::property::RotateValue,
    /// Issue 220 — CSS Transforms 2 §3.3 individual `scale`.
    /// Default `none`. Same fold-into-`transform` mechanism as
    /// [`Self::translate`].
    pub scale: crate::css::property::ScaleValue,
    /// Issue 191 — CSS Multi-column 1 `column-span`. Default
    /// `None_`. The multi-column layout splitter dispatches on this
    /// to break the column flow around `All`-marked elements and
    /// place them at the containing block's full content width.
    pub column_span: crate::css::property::ColumnSpanValue,
    /// Issue 383 — CSS Multi-column 1 `column-fill`. Default
    /// `Balance`. The multi-column splitter reads this for a
    /// definite-height container: `Balance` balances content within
    /// the authored height; `Auto` fills each column sequentially to
    /// the authored height before advancing.
    pub column_fill: crate::css::property::ColumnFillValue,
    /// Issue 196 — CSS Overflow 3 `overflow`. Default `Visible`.
    /// `Hidden` clips descendant content to the box's padding edge
    /// at PDF emit time (via a `q ... re W n ... Q` envelope).
    pub overflow: crate::css::property::OverflowValue,
    /// Issue 229 — CSS Masking 1 §3 `clip-path`. Default `None_`.
    /// Non-inherited per spec. When the value resolves to an
    /// `inset()` or `polygon()` basic shape the page assembler wraps
    /// THIS box's emit (and its descendant subtree) in a
    /// `ClipBeginInset` / `ClipBeginPolygon` envelope. `circle()`,
    /// `ellipse()`, `path()`, `url(...)`, and the bare
    /// `<geometry-box>` form parse + cascade but are not yet wired
    /// to the emit pass.
    pub clip_path: crate::css::property::ClipPathValue,
    /// Issue 205 — CSS Box 3 / CSS Display 3 §11 `visibility`.
    /// Default `Visible`. Inherited per spec — descendants of a
    /// `Hidden` box inherit `Hidden` and may opt back in with their
    /// own `visibility: visible` declaration. The page assembler
    /// suppresses every paint fragment (background, border, glyphs,
    /// image, shadow) emitted for THIS box when the resolved value is
    /// `Hidden` or `Collapse`; layout still runs so the box keeps its
    /// reserved space in the flow.
    pub visibility: crate::css::property::VisibilityValue,
    /// Resolved `contain-intrinsic-width` axis value (Issue 237 — CSS
    /// Containment 2 §6). Non-inherited. Initial value `None_`. Both
    /// `contain-intrinsic-size` (shorthand) and `contain-intrinsic-
    /// inline-size` (horizontal-tb LTR) lower into this field.
    pub contain_intrinsic_width: crate::css::property::ContainIntrinsicAxis,
    /// Resolved `contain-intrinsic-height` axis value (Issue 237 — CSS
    /// Containment 2 §6). Non-inherited. Initial value `None_`. Both
    /// `contain-intrinsic-size` (shorthand) and `contain-intrinsic-
    /// block-size` (horizontal-tb LTR) lower into this field.
    pub contain_intrinsic_height: crate::css::property::ContainIntrinsicAxis,
    /// Issue 209 — CSS Sizing 4 §5 `aspect-ratio`. Default `Auto`. Non-
    /// inherited per spec. When the box has one axis explicit (length
    /// or percentage) and the other axis `auto`, the taffy bridge
    /// passes the resolved ratio to `taffy::Style::aspect_ratio`, which
    /// computes the missing axis. For `AutoRatio` on non-replaced
    /// elements the bridge treats it identically to `Ratio` (CSS
    /// Sizing 4 §5 — the `auto` keyword only matters for replaced
    /// elements with an intrinsic ratio, i.e. `<img>`).
    pub aspect_ratio: crate::css::property::AspectRatioValue,
    /// Issue 211 — CSS Position 3 §6.4 `z-index`. Default `Auto`. Non-
    /// inherited per spec. Applies to positioned elements
    /// (`position != static`) and flex / grid items. `Integer(n)`
    /// names the stacking-context order within the parent stacking
    /// context — higher paints later (on top); negatives paint
    /// behind `auto` / `0` siblings.
    ///
    /// **v1 limitation:** parsed + cascaded but not yet honoured at
    /// paint time. The page assembler emits fragments in document
    /// order regardless of this value. A follow-up issue will sort
    /// per-page fragments by `(z-index, document-order)` to surface
    /// the spec's stacking-context order in the final PDF.
    pub z_index: crate::css::property::ZIndexValue,
    /// Issue 213 — CSS Fragmentation 3 §6.3 `orphans`. Minimum number
    /// of lines of a paragraph that must be left at the bottom of a
    /// page before a fragmentation break. Inherited per spec; initial
    /// value `2`. Parser clamps to `1..=255` (negative or zero falls
    /// back to `1` per §6.3's "use 1 if less than 1" recovery clause).
    ///
    /// **v1 limitation:** parsed + cascaded but not yet honoured at
    /// page-flow time. The page assembler in
    /// `crates/otisk/src/page/assemble.rs` breaks lines at the
    /// vertical page boundary without consulting this field. Honouring
    /// it requires (a) tagging each line fragment with its owning
    /// paragraph, (b) computing how many lines belong to the same
    /// paragraph on each side of a candidate break, and (c) pulling
    /// the break earlier or later when the constraint is violated. A
    /// follow-up issue will light up the emit-side honouring; the
    /// cascade-side plumbing landed here so author declarations
    /// already round-trip into ComputedStyle.
    pub orphans: u8,
    /// Issue 213 — CSS Fragmentation 3 §6.4 `widows`. Minimum number
    /// of lines of a paragraph that must remain at the top of a page
    /// after a fragmentation break. Inherited; initial value `2`.
    /// Same v1 deferral as [`Self::orphans`].
    pub widows: u8,
    /// Issue 198 — CSS Text 4 §6.4 `letter-spacing`. Resolved length
    /// in points (em / px / pc all resolved at cascade time).
    /// Inherited. Default `0pt` (the `normal` keyword's effective
    /// width). The inline shaper post-processes shaped clusters to
    /// add this between every typographic character unit.
    pub letter_spacing: f32,
    /// Issue 199 — CSS Color 4 §3 `opacity`. Number in [0, 1] that
    /// scales the alpha of every paint produced by the element AND
    /// its descendants. Default `1.0` (fully opaque). Non-inherited
    /// per §3, but the visual effect cascades because the wrap is
    /// applied per-box at PDF emit time.
    pub opacity: f32,
    /// Issue 200 — CSS Text 4 §4 `text-transform`. Inherited. Default
    /// `None_`. The inline shaper consults this to case-map source
    /// text codepoint-by-codepoint before passing the run to
    /// rustybuzz.
    pub text_transform: crate::css::property::TextTransformValue,
    /// Issue 201 — CSS Text 4 §6.3 `word-spacing`. Resolved length
    /// in points; the inline shaper post-processes each space cluster
    /// to widen its advance by this value. Inherited. Default `0pt`
    /// (the `normal` keyword's used value).
    pub word_spacing: f32,
    /// Issue 214: CSS Text 4 §13 `tab-size`. The inline shaper turns
    /// it into the literal tab width:
    ///
    ///   * [`TabSizeValue::Number(n)`] → `n × space_advance_pt`, against
    ///     the segment's actual font space-advance
    ///   * [`TabSizeValue::Length(len)`] → `len`, already resolved to
    ///     `pt` by the compute pass (`em` against the declaring
    ///     element's font-size, `rem` against the root's)
    ///
    /// Inherited; initial value [`TabSizeValue::Number(8.0)`]. Only
    /// observable when `white-space` preserves whitespace (`pre`,
    /// `pre-wrap`, `pre-line`, `break-spaces`); tabs collapse under
    /// `normal` / `nowrap` so the field is dead there.
    pub tab_size: crate::css::property::TabSizeValue,
    /// Issue 223 — CSS Overflow 3 §3.2 `text-overflow`. Per-edge
    /// rule (start, end) for how content clipped by the box's
    /// `overflow != visible` envelope is presented. Non-inherited;
    /// initial value `clip clip`.
    ///
    /// v1 lands parser + cascade only — the emit-side ellipsis
    /// substitution is deferred because it requires (a) knowing the
    /// box's content-rect width at line-shaping time, (b)
    /// re-measuring the line with the ellipsis glyph appended so the
    /// trim point keeps the line inside the envelope, and (c)
    /// interlocking with the `overflow` clip rectangle. Recording
    /// the computed value here keeps the cascade gate clean and
    /// makes the property observable to the inline shaper once the
    /// emit work lands.
    pub text_overflow: crate::css::property::TextOverflowValue,
    /// `break-before` keyword (CSS Fragmentation Level 3 §3). The
    /// Issue 35 page-flow loop reads this on every block-level box
    /// to decide whether to close the current page before laying the
    /// box out. The initial value is [`BreakValue::Auto`] (no forced
    /// break); `Page` forces the box onto a new page, and Issue 318's
    /// `Recto` / `Verso` force it onto the next page of that side —
    /// inserting a blank page when the next available page is the wrong
    /// side.
    pub break_before: BreakValue,
    /// `break-after` keyword (CSS Fragmentation Level 3 §3). Mirror of
    /// [`Self::break_before`]; closes the current page immediately
    /// after the box.
    pub break_after: BreakValue,
    /// `break-inside` keyword (CSS Fragmentation Level 3 §3). Issue 37
    /// records the value but the Phase 2 flow loop does not yet honour
    /// `avoid` — Phase 3 widow/orphan work will.
    pub break_inside: BreakValue,
    /// Resolved `column-count` (Issue 37 — CSS Multi-column 1 §3.1).
    /// [`ColumnCountValue::Auto`] (the initial value) lays out the box
    /// as a single column, byte-identical to the Phase 2 single-column
    /// path. `Count(n)` requests `n` equal-width columns.
    pub column_count: ColumnCountValue,
    /// Resolved `column-gap` between columns in points (Issue 37 — CSS
    /// Multi-column 1 §4.1). Initial value is `1em` — resolved at
    /// compute time against the element's own `font-size`. The same
    /// field doubles as the flex container's `column-gap`; the layout
    /// pass reads it from the multi-column container when
    /// [`Self::column_count`] is `Count(_)` and from
    /// `flex.column_gap` (see [`FlexContainer::column_gap`]) when the
    /// box is a flex container.
    pub column_gap: f32,
    /// Resolved flex *container* properties (Issue 36). Only consulted
    /// when [`Self::display`] is [`Display::Flex`] / [`Display::InlineFlex`];
    /// otherwise the fields are populated to their CSS initial values but
    /// the layout pass ignores them.
    pub flex: FlexContainer,
    /// Resolved flex *item* properties (Issue 36). Only consulted when
    /// the parent box is a flex container.
    pub flex_item: FlexItem,
    /// Resolved CSS Grid 2 *container* properties (Issue 242). Parser +
    /// cascade only in v1 — the future taffy-grid integration consumes
    /// these fields. Initial values per CSS Grid 2 §7 — `none` on the
    /// track-list surfaces, `row` on `grid-auto-flow`, `start` on
    /// `justify-items` (Box Alignment 3 §6 collapses `legacy` /
    /// `normal` to `start` for the v1 keyword set).
    pub grid: GridContainer,
    /// Resolved CSS Grid 2 *item* properties (Issue 242). Carried on
    /// every element; the future layout pass only consults the fields
    /// when the parent is a grid container.
    pub grid_item: GridItem,
    /// Resolved table properties (Issue 38 — CSS 2.1 §17). Only
    /// consulted when [`Self::display`] is one of the table-related
    /// variants; otherwise the fields carry initial values and the
    /// layout pass ignores them. Issue 39 owns the layout consumption.
    pub table: Table,
    /// Resolved `box-shadow` (Issue 41 — CSS Backgrounds 3 §6.2). `None`
    /// is the initial value (no shadow); a `Some(_)` carries the four
    /// resolved lengths + the resolved colour. The PDF emit pass
    /// dispatches on the `blur_radius` field: zero blur uses the
    /// fast filled-rect path, positive blur rasterises a Gaussian
    /// bitmap. See [`BoxShadow`] for the field semantics.
    pub box_shadow: Option<BoxShadow>,
    /// Resolved `text-shadow` list (Issue 207 — CSS Text Decoration 4
    /// §10). Empty vec is the initial value (`text-shadow: none`).
    /// **Inherited** per §10 — a `body { text-shadow: ... }` declaration
    /// propagates to every text-bearing descendant unless overridden.
    /// Per spec, the **first** shadow in the list paints **on top**;
    /// the page assembler walks the list in reverse so the painters'
    /// algorithm stacks the shadows correctly.
    pub text_shadow: Vec<TextShadow>,
    /// Resolved `object-fit` (Issue 42 — CSS Images 3 §5.4). Carried on
    /// every element regardless of replacedness; the layout pass
    /// consults it only on `<img>` boxes (currently the only replaced
    /// element the engine supports). Initial value `Fill`.
    pub object_fit: crate::css::property::ObjectFitValue,
    /// Resolved `object-position` (Issue 224 — CSS Images 3 §5.6). The
    /// `<position>` pair the assembler uses to slide the painted image
    /// rect inside the residual letterbox / pillarbox area left by
    /// `object-fit`. Non-inherited per §5.6; initial value `50% 50%`
    /// (i.e. `center center`). Shares the `BackgroundPosition` shape
    /// with `background.position` so the same axis resolver / paint-
    /// time arithmetic applies to both surfaces.
    pub object_position: BackgroundPosition,
    /// Resolved `image-rendering` (Issue 224 — CSS Images 3 §5.5).
    /// Inherited per §5.5; initial value `auto`. Lowers to a
    /// `/Interpolate` boolean on each `<img>` Image XObject at PDF
    /// emit time.
    pub image_rendering: crate::css::property::ImageRenderingValue,
    /// Resolved `image-orientation` (Issue 224 — CSS Images 3 §6).
    /// Inherited per §6; initial value `from-image`. v1 records the
    /// value and the keyword arms (`from-image` / `none`) are identity
    /// at emit time because the decoder has no EXIF path yet; the
    /// explicit angle form parses + cascades but emit-side rotation is
    /// deferred.
    pub image_orientation: crate::css::property::ImageOrientationValue,
    /// Resolved background-image bundle (Issue 43 — CSS Backgrounds 3
    /// §3). When `background.image` is `None` the page assembler emits
    /// no background-image fragment and the PDF emit is byte-identical
    /// to the pre-Issue-43 baseline; the WASM-parity SHA-256 gate keys
    /// off this invariant.
    pub background: Background,
    /// Resolved `background-clip` list (Issue 219 — CSS Backgrounds 4
    /// §3.4). One entry per background layer; the initial value is the
    /// single-entry `[BorderBox]`. Non-inherited per spec.
    ///
    /// The `Text` variant is recorded but the page-assembler emit path
    /// treats it as `BorderBox` (glyph-shape clipping is a deferred
    /// follow-up — requires a glyph silhouette mask).
    pub background_clip: Vec<BackgroundClipValue>,
    /// Resolved `background-origin` list (Issue 219 — CSS Backgrounds 4
    /// §3.3). One entry per background layer; the initial value is the
    /// single-entry `[PaddingBox]` (the CSS Backgrounds 4 §3.3 default).
    /// Non-inherited per spec.
    pub background_origin: Vec<BackgroundBoxValue>,
    /// Resolved `mask-image` list (Issue 234 — CSS Masking 1 §4.2).
    /// One entry per mask layer; initial value `[None_]`. Non-inherited.
    /// v1 ships parser + cascade only; the PDF SMask group that lifts
    /// each layer onto a luminance / alpha mask is a deferred follow-up.
    pub mask_image: Vec<MaskImageValue>,
    /// Resolved `mask-mode` list (Issue 234 — CSS Masking 1 §4.3).
    /// Initial value `[MatchSource]`. Non-inherited.
    pub mask_mode: Vec<MaskModeValue>,
    /// Resolved `mask-position` list (Issue 234 — CSS Masking 1 §4.4).
    /// Initial value `[0% 0%]`. Non-inherited.
    pub mask_position: Vec<BackgroundPositionValue>,
    /// Resolved `mask-repeat` list (Issue 234 — CSS Masking 1 §4.8).
    /// Initial value `[Repeat]`. Non-inherited.
    pub mask_repeat: Vec<BackgroundRepeatValue>,
    /// Resolved `mask-clip` list (Issue 234 — CSS Masking 1 §4.7).
    /// Initial value `[BorderBox]`. Non-inherited.
    pub mask_clip: Vec<MaskClipValue>,
    /// Resolved `mask-origin` list (Issue 234 — CSS Masking 1 §4.6).
    /// Initial value `[BorderBox]` (CSS Masking 1 §4.6 — distinct from
    /// `background-origin`'s `padding-box` default). Non-inherited.
    pub mask_origin: Vec<MaskOriginValue>,
    /// Resolved `mask-size` list (Issue 234 — CSS Masking 1 §4.9).
    /// Initial value `[Auto]`. Non-inherited.
    pub mask_size: Vec<BackgroundSizeValue>,
    /// Resolved `mask-composite` list (Issue 234 — CSS Masking 1 §4.5).
    /// Initial value `[Add]`. Non-inherited.
    pub mask_composite: Vec<MaskCompositeValue>,
    /// Resolved `mask-type` keyword (Issue 234 — CSS Masking 1 §6.1).
    /// Applies to SVG `<mask>` elements; the cascade records it on every
    /// element so the future SVG-mask pipeline can read it without a
    /// re-cascade. Initial value `Luminance`. Non-inherited.
    pub mask_type: MaskTypeValue,
    /// Issue 234 (M2) — the mask family's **used-value** tier: the
    /// declared `mask-*` longhand lists above, cycled per CSS Masking 1
    /// §3.10 and resolved into one self-contained [`MaskLayer`] per
    /// layer.
    ///
    /// The longhand lists stay as the *declared* tier (they are what
    /// `inherit` / `initial` and the `mask` shorthand write); this is
    /// the tier every consumer should read. Empty for a document with
    /// no mask reference anywhere — see [`Mask`].
    pub mask: Mask,
    /// Resolved `filter` function list (Issue 241 — CSS Filter Effects 1
    /// §4). Initial value `none` (empty `FilterValue { functions: [] }`).
    /// Non-inherited per §4. v1 ships parser + cascade only — pixel-
    /// level filters and the `drop-shadow` / `opacity()` Fragment-side
    /// emit are deferred follow-ups; the declared list survives the
    /// cascade so future work picks it up without a stylesheet-side
    /// change.
    pub filter: FilterValue,
    /// Resolved `backdrop-filter` function list (Issue 241 — CSS Filter
    /// Effects 2 §6). Same grammar / shape as [`Self::filter`]; the
    /// difference is purely at paint time (the spec routes the function
    /// list onto the BACKDROP, not the element's pixels). Non-inherited.
    /// Print PDF has no live backdrop, so v1 is parser + cascade only —
    /// the cascade-side value is forward-compat for author CSS shared
    /// between screen and print.
    pub backdrop_filter: FilterValue,
    /// Resolved `hyphens` keyword (Issue 44 — CSS Text 3 §6.4). Initial
    /// value [`HyphensValue::Manual`]. Phase 2 only records the value;
    /// Issue 45's K-P pipeline is what reads it and dispatches into the
    /// dictionary layer in [`crate::text::hyphenation`]. Recorded on
    /// every element so the inline-layout pass can pick the value off
    /// the innermost inline run without re-walking the cascade.
    pub hyphens: HyphensValue,
    /// Resolved `text-justify` keyword (Issue 45 — CSS Text 3 §7.3).
    /// Initial value [`TextJustifyValue::Auto`]. Gates the K-P
    /// pipeline's tolerance selection: `None` falls back to greedy
    /// line breaking; `Auto` / `InterWord` use the per-script
    /// tolerance heuristic (Latin → 1.0, CJK → 2.0).
    pub text_justify: TextJustifyValue,
    /// Resolved `word-break` keyword (Issue 210 — CSS Text 4 §5.1).
    /// Initial value [`WordBreakValue::Normal`]. Inherited per spec.
    /// Issue 210 plumbs the cascade end-to-end; the inline-layout
    /// pipeline reads the field to decide whether to insert per-cluster
    /// break opportunities (`BreakAll`) or fall through to the legacy
    /// whitespace-only behaviour (`Normal` / `KeepAll`). The
    /// `BreakWord` value is the legacy synonym for
    /// `overflow-wrap: anywhere` per CSS Text 4 §5.1.
    pub word_break: WordBreakValue,
    /// Resolved `overflow-wrap` keyword (Issue 210 — CSS Text 4 §5.2).
    /// Initial value [`OverflowWrapValue::Normal`]. Inherited per spec.
    /// Controls the **last-resort** intra-word break the line-breaker
    /// is allowed to emit. The legacy `word-wrap` property is parsed
    /// into this same field per CSS Text 4 §5.2.
    pub overflow_wrap: OverflowWrapValue,
    /// Resolved `text-align` keyword (Issue 165 — CSS Text 3 §7.1).
    /// Initial value [`TextAlignValue::Start`] — left-aligned ragged-
    /// right in LTR, matching Chrome's default. Inherited per spec.
    /// The inline-layout pipeline reads this field to decide whether
    /// to stretch K-P glue (only when [`TextAlignValue::Justify`]) or
    /// emit the line with natural inter-word spacing + an optional
    /// line-start offset for centre / end alignment.
    ///
    /// Pre-Issue-165 the engine had no `text-align` property at all
    /// and unconditionally stretched glue (equivalent to
    /// `text-align: justify`). Issue 165 introduces the property so
    /// the default `<p>` emit matches Chrome.
    pub text_align: TextAlignValue,
    /// Resolved `text-align-last` keyword (Issue 215 — CSS Text 4
    /// §7.2). Initial value [`TextAlignLastValue::Auto`] — the
    /// pre-Issue-215 fallback ("the last line of a justified
    /// paragraph is start-aligned"). Inherited per spec. The
    /// inline-layout pipeline reads this field at line-emit time
    /// (the **last** line only) to override the per-paragraph
    /// `text_align`. `MatchParent` is folded into a concrete align
    /// at cascade time, so the layout-side branch sees one of the
    /// seven non-`MatchParent` variants.
    ///
    /// Pre-Issue-215 the engine had no `text-align-last` property
    /// at all; the inline emit path's last-line behaviour matched
    /// `Auto`.
    pub text_align_last: TextAlignLastValue,
    /// Resolved `hanging-punctuation` flags (Issue 308 — CSS Text 4
    /// §9.2). Initial value [`HangingPunctuationValue::default`]
    /// (`none`). Inherited per spec. The inline-layout pipeline reads
    /// this at line-emit time to hang opening punctuation into the
    /// start margin (`first`) and stops / closing punctuation into the
    /// end margin (`last` / `force-end` / `allow-end`). The whole
    /// feature is gated on `!is_none()` so the default keeps the
    /// WASM-parity byte stream byte-identical.
    pub hanging_punctuation: HangingPunctuationValue,
    /// Resolved `line-height` value (Issue 167 — CSS 2.1 §10.8).
    /// Initial value [`LineHeightValue::Normal`] — the engine resolves
    /// `Normal` to `font-size * 1.2` at layout time (the CSS 2.1
    /// §10.8.1 "approximation"; a font-metrics-driven `Normal` is
    /// deferred to Issue 167.A). Inherited per spec — authors set it
    /// once on a block-level ancestor and every descendant paragraph
    /// follows. The inline-layout pipeline reads this field via
    /// [`crate::layout::inline::line_height_for`] to size every
    /// line-box.
    ///
    /// Pre-Issue-167 the engine had no `line-height` property at all
    /// and hard-coded the line-box height at `font-size * 1.25` in the
    /// `line_height_for` helper. Issue 167 wires the cascade
    /// end-to-end and flips the `Normal` multiplier from `1.25` to
    /// `1.2` so the default `<p>` emit matches the CSS 2.1 reference.
    pub line_height: LineHeightValue,
    /// Resolved `content` value (Issue 47 — CSS Generated Content 3
    /// §2). Carried on every computed style so the cascade is uniform
    /// across regular elements and pseudo-elements; on a regular
    /// element the field is recorded but has no rendered effect. On a
    /// pseudo-element computed style (see
    /// [`crate::computed::tree::PseudoStyleMap`]) the value
    /// drives the box-tree builder's decision to insert a synthetic
    /// inline-text box.
    pub content: ContentValue,
    /// Resolved `counter-reset` declaration (Issue 48 — CSS Lists 3
    /// §3.2). Empty when the property is at its initial value (`none`).
    /// The pre-box-tree counter resolver consults this field in
    /// document order to seed new counters at element scope; on
    /// pseudo-element styles the field is recorded but ignored (the
    /// counter resolver walks the originating-element styles only).
    pub counter_reset: Vec<CounterDecl>,
    /// Resolved `counter-increment` declaration (Issue 48 — CSS Lists
    /// 3 §3.2). Empty when at the initial value. The counter resolver
    /// applies the increment(s) per element in document order before
    /// reading the pseudo-element's `content` value.
    pub counter_increment: Vec<CounterDecl>,
    /// Resolved `counter-set` declaration (Issue 232 — CSS Counters 3
    /// §3). Empty when at the initial value (`none`). Non-inherited.
    /// The pre-box-tree counter resolver applies each entry by updating
    /// the innermost ancestor frame that defines the counter; if none
    /// exists, the counter is created on the element's own frame so the
    /// new value is still visible to its descendants (CSS Counters 3 §3
    /// fallback paragraph).
    pub counter_set: Vec<CounterDecl>,
    /// Resolved `string-set` declaration (Issue 52 — CSS GCPM 3 §6.1).
    /// Empty when at the initial value (`none`). The box-tree builder
    /// consults this list per element in document order: each entry
    /// captures the element's text content into the named string via
    /// [`crate::running`].
    pub string_set: Vec<StringSetDecl>,
    /// Resolved `position` keyword (Issue 52). Initial value is
    /// [`PositionValue::Static`]. The box-tree builder consults this
    /// field: a [`PositionValue::Running`] element is removed from body
    /// flow and registered as a running element available to margin
    /// boxes via `content: element(<name>)`.
    pub position: PositionValue,
    /// Resolved `float` keyword (Issue 56). Initial value is
    /// [`FloatValue::None_`]. The box-tree builder consults this field:
    /// a [`FloatValue::Footnote`] element is removed from inline flow
    /// at its source position; a synthetic `::footnote-call` is emitted
    /// in its place and the element's content (prefixed by
    /// `::footnote-marker`) is collected into a sidecar
    /// [`crate::box_tree::build::BuildResult::footnotes`] vec for the
    /// page-flow loop to render at the bottom of the page.
    pub float: FloatValue,
    /// Resolved `clear` keyword (Issue 57). Initial value is
    /// [`ClearValue::None_`]. The page assembler reads this field on
    /// block boxes: a non-`None_` value forces the block's top edge
    /// down to at least the bottom of every preceding same-side float
    /// active when the block is laid out.
    pub clear: ClearValue,
    /// Resolved `shape-outside` value (Issue 110 — CSS Shapes 1 §3 —
    /// closes deviation 93.A). Initial value is [`ShapeOutside::None`]
    /// (wrap contour is the float's axis-aligned border box, the
    /// pre-Issue-110 behaviour). The page assembler reads this on
    /// `float: left | right` elements: per-line narrowing intersects
    /// the line's y-range against the shape geometry instead of the
    /// float's border-box rect when the resolved value is not
    /// [`ShapeOutside::None`]. Non-inherited per CSS Shapes 1 §3.
    pub shape_outside: ShapeOutside,
    /// Resolved `flow-into` keyword (Issue 109). Initial value is
    /// [`FlowIntoValue::None_`]. The box-tree builder consults this
    /// field: a [`FlowIntoValue::Endnotes`] element is removed from
    /// normal flow and the element's content (prefixed by a synthetic
    /// `endnote` counter marker) is collected into a sidecar
    /// [`crate::box_tree::build::BuildResult::endnotes`] vec for the
    /// page-flow loop to render in a document-end endnotes section.
    pub flow_into: FlowIntoValue,
    /// Resolved `bookmark-label` content list (Issue 240 — CSS GCPM 4
    /// §6.1). Empty vec is the typed initial value; the implicit
    /// `content(text)` initial is materialised by the (deferred)
    /// outline-emit pass at resolve time. Non-inherited per spec.
    /// Parser + cascade only — outline emission is a post-layout pass
    /// over the box tree that has not landed yet.
    pub bookmark_label: Vec<crate::css::property::ContentItem>,
    /// Resolved `bookmark-level` value (Issue 240 — CSS GCPM 4 §6.1).
    /// Initial value [`BookmarkLevelValue::None_`] (the element
    /// contributes no outline node). Non-inherited. Parser + cascade
    /// only.
    pub bookmark_level: crate::css::property::BookmarkLevelValue,
    /// Resolved `bookmark-state` value (Issue 240 — CSS GCPM 4 §6.1).
    /// Initial value [`BookmarkStateValue::Open`] (the outline node is
    /// expanded in the viewer). Non-inherited. Parser + cascade only.
    pub bookmark_state: crate::css::property::BookmarkStateValue,
    /// Resolved `running` value (Issue 240 — CSS GCPM 4 §8). Initial
    /// value [`RunningValue::None_`] (element renders in normal flow).
    /// Non-inherited. Parser + cascade only — margin-box resolution of
    /// `element(<name>)` already exists for `position: running(<name>)`
    /// and a future follow-up converges both declaration surfaces into
    /// one resolver pass.
    pub running: crate::css::property::RunningValue,
    /// Resolved `font-feature-settings` list (Issue 58 — CSS Fonts 4
    /// §6.4). Empty when the property is at its initial value
    /// (`normal`). The inline-layout pipeline ([`crate::layout::inline`])
    /// consults this field per shaped run and converts the entries to
    /// rustybuzz [`rustybuzz::Feature`] structs at shape time. The
    /// property is *inherited* per CSS Fonts 4 §6.4 ("Computed value:
    /// as specified"), so a `<html>{font-feature-settings:"liga" 0}`
    /// rule disables ligatures across the whole document.
    pub font_feature_settings: Vec<crate::css::property::FontFeatureSetting>,
    /// Resolved `font-variant-alternates` list (Issue 83 — CSS Fonts 4
    /// §6.2). Empty when the property is at its initial value
    /// (`normal`). Inherited per CSS Fonts 4 §6.2 ("Computed value: as
    /// specified"). The inline-layout pipeline concatenates this list
    /// with [`Self::font_feature_settings`] before handing it to
    /// rustybuzz, so authors can mix the two surfaces. Phase 4 ships
    /// numeric `stylistic()` / `styleset()` / `character-variant()` +
    /// the bare `historical-forms` keyword; `@font-feature-values`
    /// named lookups are DEVIATIONS 83.X.
    pub font_variant_alternates: Vec<crate::css::property::FontFeatureSetting>,
    /// Resolved `font-variant-caps` keyword (Issue 221 — CSS Fonts 4
    /// §4.4). Initial value [`FontVariantCapsValue::Normal`]. Inherited
    /// per spec ("Computed value: as specified"). The inline-layout
    /// pipeline reads this field per shaped run and pushes the
    /// keyword's implied OpenType feature tags (e.g. `small-caps` →
    /// `smcp`; `all-small-caps` → `c2sc smcp`) into the rustybuzz
    /// `Feature` array before shaping.
    pub font_variant_caps: FontVariantCapsValue,
    /// Resolved `font-variant-ligatures` value (Issue 221 — CSS Fonts 4
    /// §4.5). Initial value = every flag `Unspecified` (no feature
    /// toggles emitted; rustybuzz's per-script default-on set fires).
    /// Inherited per spec. The shaper emits one OT feature per
    /// non-`Unspecified` flag; `none = true` forces `liga clig dlig
    /// hlig calt` all to 0 regardless of the per-axis flags.
    pub font_variant_ligatures: FontVariantLigatures,
    /// Resolved `font-variant-numeric` value (Issue 221 — CSS Fonts 4
    /// §4.7). Initial value = every sub-axis at its initial value (no
    /// feature toggles emitted). Inherited per spec. The shaper maps
    /// each sub-axis to one OT feature tag: figure → `lnum` / `onum`;
    /// spacing → `pnum` / `tnum`; fraction → `frac` / `afrc`; ordinal
    /// → `ordn`; slashed-zero → `zero`.
    pub font_variant_numeric: FontVariantNumeric,
    /// Resolved `font-variant-position` keyword (Issue 221 — CSS Fonts
    /// 4 §4.3). Initial value [`FontVariantPositionValue::Normal`].
    /// Inherited per spec. `Sub` → OT `subs`; `Super` → OT `sups`.
    pub font_variant_position: FontVariantPositionValue,
    /// Resolved `-gs-print-color-black-policy` keyword (Issue 75 — otisk
    /// namespaced extension). Initial value
    /// [`BlackPolicyValue::True`]. The PDF emit pass consults the root
    /// element's resolved value when emitting against a CMYK
    /// [`crate::pdf::emit::OutputIntent`]: `True` bypasses the ICC
    /// transform for pure-black source colours and emits `0 0 0 1 k`
    /// directly; `Rich` keeps the ICC transform on non-text fragments
    /// (text always uses the bypass). Outside CMYK output intents the
    /// field is recorded but has no rendered effect.
    pub print_color_black_policy: BlackPolicyValue,
    /// Resolved `-gs-overprint-fill` keyword (Issue 77 — otisk
    /// namespaced extension; not in any CSS standard). Initial value
    /// [`OverprintPolicyValue::Auto`]. The PDF emit pass reads this on
    /// every fragment and either: (a) for `Auto`, runs the heuristic
    /// (pure-black text + non-white ancestor background → overprint =
    /// true; everything else → overprint = false); or (b) for
    /// `Overprint` / `Knockout`, emits the corresponding ExtGState `/op`
    /// entry verbatim. Inherited so a single declaration on
    /// `:root` / `body` propagates the policy document-wide.
    pub overprint_fill: OverprintPolicyValue,
    /// Resolved `-gs-overprint-stroke` keyword (Issue 77). Mirror of
    /// [`Self::overprint_fill`] for the PDF 1.7 `/OP` (stroke
    /// overprint) ExtGState entry. Initial value
    /// [`OverprintPolicyValue::Auto`]. Inherited.
    pub overprint_stroke: OverprintPolicyValue,
    /// Resolved `-gs-overprint-mode` (Issue 77). Maps onto the PDF 1.7
    /// `/OPM` ExtGState entry. Initial value
    /// [`OverprintModeValue::Zero`]; PDF/X-4 recommends `One` to get
    /// the Adobe-compliant nonzero overprint semantics. Inherited.
    pub overprint_mode: OverprintModeValue,
    /// Resolved `-gs-inline-decoration-layer`: whether the inline-box
    /// backgrounds and borders of this block's lines paint line by line
    /// (initial, CSS order) or all under the block's text. Inherited.
    pub inline_decoration_layer: crate::css::property::InlineDecorationLayerValue,
    /// Resolved `text-box-trim` (CSS Inline 3 §5.1). Initial `none`;
    /// not inherited. Read by the inline layout of the block's first and
    /// last formatted lines.
    pub text_box_trim: crate::css::property::TextBoxTrimValue,
    /// Resolved `text-box-edge` (CSS Inline 3 §5.2). Initial `auto`
    /// (`text text`); inherited.
    pub text_box_edge: crate::css::property::TextBoxEdgeValue,
    /// Resolved `mix-blend-mode` keyword (Issue 80 — CSS Compositing &
    /// Blending Level 1 §2.1). Initial value [`BlendMode::Normal`].
    /// **Non-inherited** per the spec. The page assembler stamps the
    /// chain of non-`Normal` ancestor blend modes onto every fragment
    /// emitted by a descendant; the PDF emit pass folds each
    /// non-`Normal` element into an isolated transparency group (form
    /// XObject with `/Group /S /Transparency /CS … /I true /K false`)
    /// invoked via `q /BM_<mode> gs /BG<n> Do Q`.
    pub mix_blend_mode: BlendMode,

    /// Resolved `vertical-align` value (Issue 92 — CSS 2.1 §10.8.1).
    /// Initial value [`VerticalAlignValue::Baseline`]. **Non-inherited**
    /// per the spec. The inline-layout pass converts the resolved value
    /// into a per-run baseline shift (in points): `Sub` / `Super` →
    /// the font's OS/2 `ySubscriptYOffset` / `ySuperscriptYOffset` when
    /// present, em-ratio fallback (`-0.20` / `+0.33 × font-size`)
    /// otherwise (Issue 338 / DEVIATIONS 56.3); `Middle` / `TextTop` /
    /// `TextBottom` → parent-font-metric alignment (Issue 338);
    /// `Length(l)` → literal pt offset (positive = raise);
    /// `Percent(p)` → `p / 100 * line-height` (positive = raise). The
    /// shift is added to the glyph's `y` at placement time so the PDF
    /// emitter sees an already-shifted baseline.
    pub vertical_align: VerticalAlignValue,

    /// Resolved `writing-mode` value (Issue 111 — CSS Writing Modes 3
    /// §3.1). Initial value [`WritingModeValue::HorizontalTb`].
    /// **Inherited** per spec — a single declaration on `:root` /
    /// `<html>` / `<body>` propagates the writing mode through every
    /// descendant.
    ///
    /// Phase 5 honours the resolved value on the document root only:
    /// when the root computed style is `vertical-rl` / `vertical-lr`
    /// the PDF emit pass wraps each page's content stream in a 90°
    /// rotation + translation transform so the inline content paints
    /// top-to-bottom. Mid-document writing-mode changes parse and
    /// cascade correctly but do not currently rotate sub-regions; per-
    /// element rotation is DEVIATIONS 111.A (Phase 6 follow-up).
    ///
    /// Issue 112 consumes this field to resolve `float: inline-start /
    /// inline-end` against the writing mode in effect on the floated
    /// element's containing block.
    pub writing_mode: WritingModeValue,

    /// Resolved `direction` value (Issue 112 — CSS Writing Modes 3 §2.1).
    /// Initial value [`DirectionValue::Ltr`]. **Inherited** per spec —
    /// a single declaration on `:root` / `<html>` / `<body>` propagates
    /// the inline-base direction through every descendant.
    ///
    /// Phase 5's only consumer is Issue 112's logical-direction-float
    /// resolver — `float: inline-start` / `inline-end` collapse to
    /// physical `Left` / `Right` based on this field combined with
    /// [`Self::writing_mode`]. The inline-layout pipeline still
    /// detects per-run direction via UAX #9; wiring the cascaded
    /// `direction` into the bidi paragraph-level direction is a future
    /// Phase 6 follow-up.
    pub direction: DirectionValue,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            // Issue 463 — no variables declared. The empty `BTreeMap`
            // allocates nothing, and every element that declares no `--*`
            // shares its parent's `Arc` rather than cloning.
            custom_properties: Arc::new(std::collections::BTreeMap::new()),
            font_size: DEFAULT_FONT_SIZE_PT,
            font_family: Arc::new(Vec::new()),
            font_weight: 400,
            color: Color::Rgb(Rgb::new(0, 0, 0)),
            padding: Edges::default(),
            margin: Edges::default(),
            padding_percent: PercentEdges::default(),
            margin_percent: PercentEdges::default(),
            margin_left_auto: false,
            margin_right_auto: false,
            margin_top_auto: false,
            margin_bottom_auto: false,
            width: SizeValue::Auto,
            height: SizeValue::Auto,
            background_color: None,
            background_spot: None,
            border: Border::default(),
            border_radii: BorderRadii::default(),
            // Issue 208 — initial value of every `outline` longhand is
            // either zero (offset / width-after-fixup) or invisible
            // (style = none / colour = currentColor). The `Default`
            // impl encodes these so a future spec change flows here.
            outline: ComputedOutline::default(),
            // Issue 228 — initial values per CSS Backgrounds 4 §6:
            //   source: `none`     (§6.1)
            //   slice:  `100%`     (§6.2) on every side, no fill
            //   width:  `1`        (§6.3) on every side (× border-width)
            //   outset: `0`        (§6.4) on every side
            //   repeat: `stretch`  (§6.5) on both axes
            // v1 ships parser + cascade only; the rasterising emit is
            // deferred. Reading off `Default` keeps a future spec
            // tweak flowing here automatically.
            border_image_source: crate::css::property::BorderImageSourceValue::default(),
            border_image_slice: crate::css::property::BorderImageSliceValue::default(),
            border_image_width: crate::css::property::BorderImageWidthValue::default(),
            border_image_outset: crate::css::property::BorderImageOutsetValue::default(),
            border_image_repeat: crate::css::property::BorderImageRepeatValue::default(),
            // Issue 218 — initial values per CSS Lists 3 §3:
            //   type:     `disc`    (§3.3)
            //   position: `outside` (§3.2)
            //   image:    `none`    (§3.1)
            // All three are inherited; the seed in `compute.rs` copies
            // them from the parent for the no-declaration case.
            list_style_type: crate::css::property::ListStyleTypeValue::Disc,
            list_style_position: crate::css::property::ListStylePositionValue::Outside,
            list_style_image: crate::css::property::ListStyleImageValue::None_,
            display: Display::Inline,
            white_space: WhiteSpaceValue::Normal,
            text_decoration: TextDecorationLine::None,
            // Issue 206 — initial values for the four CSS Text Decoration
            // 4 longhands. `None` color / thickness collapse to the
            // pre-Issue-206 emit defaults (run fill colour, `font_size
            // × 0.06` stroke), keeping the WASM-parity byte stream
            // unchanged for fixtures that don't declare any longhand.
            text_decoration_color: None,
            text_decoration_style: crate::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            // Issue 227 — initial values for the three CSS Text
            // Decoration 4 §5 longhands. `None` offset collapses to
            // the pre-Issue-227 UA heuristic (`font-size × 0.1`
            // below baseline); `Auto` keyword on the other two
            // matches the spec initial and the v1 emit baseline.
            text_underline_offset: None,
            text_underline_position: crate::css::property::TextUnderlinePositionValue::Auto,
            text_decoration_skip_ink: crate::css::property::TextDecorationSkipInkValue::Auto,
            // Issue 233 — initial values for the CSS Text Decoration 4
            // §6 emphasis longhands: style is `none` (no marks); color
            // is `currentColor` (the `None` sentinel; emit falls back
            // to the cascaded `color`, matching the pre-Issue-233 byte
            // stream); position is `over right`.
            text_emphasis_style: crate::css::property::TextEmphasisStyleValue::None_,
            text_emphasis_color: None,
            text_emphasis_position: crate::css::property::TextEmphasisPositionValue {
                over: true,
                right: true,
            },
            inset_top: SizeValue::Auto,
            inset_right: SizeValue::Auto,
            inset_bottom: SizeValue::Auto,
            inset_left: SizeValue::Auto,
            min_width: SizeValue::Auto,
            min_height: SizeValue::Auto,
            max_width: SizeValue::Auto,
            max_height: SizeValue::Auto,
            text_indent: SizeValue::Length(0.0),
            box_sizing: crate::css::property::BoxSizingValue::ContentBox,
            box_decoration_break: crate::css::property::BoxDecorationBreakValue::Slice,
            text_wrap: crate::css::property::TextWrapValue::Wrap,
            text_orientation: crate::css::property::TextOrientationValue::Mixed,
            quotes: crate::css::property::QuotesValue::Auto,
            print_color_adjust: crate::css::property::PrintColorAdjustValue::Economy,
            font_variation_settings: Vec::new(),
            font_variation_axes: std::collections::BTreeMap::new(),
            page: crate::css::property::PageValue::Auto,
            shape_margin: crate::css::value::CssValue::Length(crate::css::value::LengthValue::new(
                0.0,
                crate::css::value::LengthUnit::Px,
            )),
            shape_image_threshold: crate::css::property::ShapeImageThresholdValue(0.0),
            font_language_override: crate::css::property::FontLanguageOverrideValue::Normal,
            font_optical_sizing: crate::css::property::FontOpticalSizingValue::Auto,
            font_palette: crate::css::property::FontPaletteValue::Normal,
            font_variant_emoji: crate::css::property::FontVariantEmojiValue::Auto,
            text_spacing: crate::css::property::TextSpacingValue::Normal,
            text_spacing_trim: crate::css::property::TextSpacingTrimValue::SpaceAll,
            line_break: crate::css::property::LineBreakValue::Auto,
            text_combine_upright: crate::css::property::TextCombineUprightValue::None_,
            // Issue 246 — final P2/P3 properties sweep initial values.
            background_attachment: vec![crate::css::property::BackgroundAttachmentValue::Scroll],
            text_align_all: crate::css::property::TextAlignValue::Start,
            white_space_collapse: crate::css::property::WhiteSpaceCollapseValue::Collapse,
            baseline_shift: crate::css::property::BaselineShiftValue::default(),
            dominant_baseline: crate::css::property::DominantBaselineValue::Auto,
            initial_letter: crate::css::property::InitialLetterValue::Normal,
            initial_letter_align: crate::css::property::InitialLetterAlignValue::BorderBox,
            initial_letter_wrap: crate::css::property::InitialLetterWrapValue::None_,
            line_height_step: crate::css::property::LineHeightStepValue::default(),
            font_size_adjust: crate::css::property::FontSizeAdjustValue::None_,
            font_variant_east_asian: crate::css::property::FontVariantEastAsianValue::Normal,
            marker_side: crate::css::property::MarkerSideValue::MatchSelf,
            footnote_display: crate::css::property::FootnoteDisplayValue::Block,
            footnote_policy: crate::css::property::FootnotePolicyValue::Auto,
            marks: crate::css::property::MarksPropertyValue::default(),
            bleed: crate::css::property::BleedPropertyValue::Auto,
            transform_box: crate::css::property::TransformBoxValue::ViewBox,
            transform_style: crate::css::property::TransformStyleValue::Flat,
            perspective: crate::css::property::PerspectiveValue::None_,
            perspective_origin: crate::css::property::PerspectiveOriginValue::default(),
            backface_visibility: crate::css::property::BackfaceVisibilityValue::Visible,
            overflow_clip_margin: crate::css::property::OverflowClipMarginValue::default(),
            all: crate::css::property::AllValue::Initial,
            // Issue 231 — initial value of `isolation` is `auto`
            // (CSS Compositing 1 §2.2). The PDF emit pass treats
            // `Auto` identically to the pre-Issue-231 paint path, so
            // the WASM-parity baseline fixtures stay byte-identical.
            isolation: crate::css::property::IsolationValue::Auto,
            // Issue 231 — initial value of `background-blend-mode`
            // is `normal` (CSS Compositing 1 §3.2). A single-entry
            // `[Normal]` matches the typical single-layer background
            // case; layers with more entries pad against the actual
            // `background-image` layer count when the per-layer paint
            // pass lands.
            background_blend_mode: vec![BlendMode::Normal],
            font_style: crate::css::property::FontStyleValue::Normal,
            // Issue 226 — initial value `normal` = 100% for
            // `font-stretch`; `auto` for `font-kerning`; all three
            // synthesis axes enabled for `font-synthesis-*`.
            font_stretch: crate::css::property::FontStretchValue::default(),
            font_kerning: crate::css::property::FontKerningValue::Auto,
            font_synthesis_weight: true,
            font_synthesis_style: true,
            font_synthesis_small_caps: true,
            transform: crate::css::property::TransformList::default(),
            transform_origin: crate::css::property::TransformOrigin::default(),
            translate: crate::css::property::TranslateValue::default(),
            rotate: crate::css::property::RotateValue::default(),
            scale: crate::css::property::ScaleValue::default(),
            column_span: crate::css::property::ColumnSpanValue::None_,
            column_fill: crate::css::property::ColumnFillValue::Balance,
            overflow: crate::css::property::OverflowValue::Visible,
            clip_path: crate::css::property::ClipPathValue::None_,
            visibility: crate::css::property::VisibilityValue::Visible,
            contain_intrinsic_width: crate::css::property::ContainIntrinsicAxis::None_,
            contain_intrinsic_height: crate::css::property::ContainIntrinsicAxis::None_,
            aspect_ratio: crate::css::property::AspectRatioValue::Auto,
            z_index: crate::css::property::ZIndexValue::Auto,
            // Issue 213 — initial value `2` for both, per CSS
            // Fragmentation 3 §6.3-6.4.
            orphans: 2,
            widows: 2,
            letter_spacing: 0.0,
            opacity: 1.0,
            text_transform: crate::css::property::TextTransformValue::None_,
            word_spacing: 0.0,
            tab_size: crate::css::property::TabSizeValue::default(),
            text_overflow: crate::css::property::TextOverflowValue::default(),
            break_before: BreakValue::Auto,
            break_after: BreakValue::Auto,
            break_inside: BreakValue::Auto,
            column_count: ColumnCountValue::Auto,
            // CSS Multi-column 1 §4.1 — `column-gap: normal` is defined
            // as `1em`. Compute pass overwrites this with the resolved
            // value once `font-size` is known; the default-init value
            // is the spec-equivalent for the default 12pt body
            // (`1em = 12pt`).
            column_gap: DEFAULT_FONT_SIZE_PT,
            flex: FlexContainer::default(),
            flex_item: FlexItem::default(),
            // CSS Grid 2 §7 initial values — `none` on every track-list
            // surface, `row` on `grid-auto-flow`, `start` on
            // `justify-items` (the v1 collapse of `legacy` / `normal`).
            // Issue 242.
            grid: GridContainer::default(),
            grid_item: GridItem::default(),
            table: Table::default(),
            box_shadow: None,
            // CSS Text Decoration 4 §10 initial value: `none` (empty
            // list). Inherited. Issue 207.
            text_shadow: Vec::new(),
            object_fit: crate::css::property::ObjectFitValue::Fill,
            // CSS Images 3 §5.6 initial value: `50% 50%` (center).
            // `BackgroundPosition::Default` is `(0%, 0%)` (top-left)
            // for the background surface, so spell the center literal
            // out here. Issue 224.
            object_position: BackgroundPosition {
                x: BackgroundLength::Percent(50.0),
                y: BackgroundLength::Percent(50.0),
            },
            image_rendering: crate::css::property::ImageRenderingValue::Auto,
            image_orientation: crate::css::property::ImageOrientationValue::FromImage,
            background: Background::default(),
            // CSS Backgrounds 4 §3.4 / §3.3 initial values — `background-
            // clip: border-box`, `background-origin: padding-box`. One
            // entry per layer (single-layer default).
            background_clip: vec![BackgroundClipValue::BorderBox],
            background_origin: vec![BackgroundBoxValue::PaddingBox],
            // CSS Masking 1 §4 initial values — single-entry layer lists
            // per the spec's "first layer dominates" default (Issue 234).
            // `mask-origin` defaults to `border-box` (distinct from
            // `background-origin`'s `padding-box`).
            mask_image: vec![MaskImageValue::None_],
            mask_mode: vec![MaskModeValue::MatchSource],
            mask_position: vec![BackgroundPositionValue::default()],
            mask_repeat: vec![BackgroundRepeatValue::Repeat],
            mask_clip: vec![MaskClipValue::BorderBox],
            mask_origin: vec![MaskOriginValue::BorderBox],
            mask_size: vec![BackgroundSizeValue::Auto],
            mask_composite: vec![MaskCompositeValue::Add],
            mask_type: MaskTypeValue::Luminance,
            mask: Mask::default(),
            // CSS Filter Effects 1 §4 / Filter Effects 2 §6 initial value
            // `none` — empty function list. Issue 241.
            filter: FilterValue::default(),
            backdrop_filter: FilterValue::default(),
            // CSS Text 3 §6.4 initial value: `manual`. Phase 2 layout
            // is byte-identical to pre-Issue-44 behaviour while this
            // field is at its default — the K-P pipeline only branches
            // on `Auto` once Issue 45 lights it up.
            hyphens: HyphensValue::Manual,
            // CSS Text 3 §7.3 initial value: `auto`. Issue 45 gates the
            // K-P tolerance heuristic on this. `Auto` selects the
            // per-script default (Latin / Cyrillic / Greek = 1.0,
            // CJK = 2.0). `None` falls back to greedy line breaking.
            text_justify: TextJustifyValue::Auto,
            // CSS Text 4 §5.1 / §5.2 initial values: `normal` for both.
            // Issue 210 — the pre-Issue-210 line-breaker honoured only
            // Unicode break points (whitespace + soft hyphens); the
            // initial keyword on both fields preserves that behaviour
            // byte-identically.
            word_break: WordBreakValue::Normal,
            overflow_wrap: OverflowWrapValue::Normal,
            // CSS Text 3 §7.1 initial value: `start`. Issue 165 wires
            // this into the inline-layout pipeline; `Start` (the
            // default) emits with natural inter-word spacing and a
            // ragged-right edge — matching Chrome. The pre-Issue-165
            // engine had no `text-align` and implicitly stretched
            // every paragraph's glue (i.e. `justify`).
            text_align: TextAlignValue::Start,
            // CSS Text 4 §7.2 initial value: `auto`. Issue 215 wires
            // this through the cascade; the layout-side last-line
            // override is also lit (justify last line falls back to
            // `Start` under `Auto`, otherwise mirrors `text_align`).
            text_align_last: TextAlignLastValue::Auto,
            // CSS Text 4 §9.2 initial value: `none` (Issue 308). The
            // all-false struct; the layout pipeline gates the entire
            // hanging-punctuation feature on `!is_none()`.
            hanging_punctuation: HangingPunctuationValue::default(),
            // CSS 2.1 §10.8 initial value: `normal`. Issue 167 wires
            // the line-box height through the cascade; the engine
            // resolves `Normal` to `font-size * 1.2` at layout time
            // (pre-Issue-167 the helper hard-coded `font-size * 1.25`).
            line_height: LineHeightValue::Normal,
            // CSS Generated Content 3 §2 initial value: `normal`. On
            // pseudo-elements `normal` computes to `none`; on regular
            // elements the property is inert. Issue 47.
            content: ContentValue::Normal,
            // CSS Lists 3 §3.2 initial value: `none` (empty list).
            // Counter declarations are non-inherited — they only fire on
            // the element that bears the declaration. Issue 48.
            counter_reset: Vec::new(),
            counter_increment: Vec::new(),
            // CSS Counters 3 §3 initial value: `none` (empty list).
            // Non-inherited — only fires on the element bearing the
            // declaration. Issue 232.
            counter_set: Vec::new(),
            // CSS GCPM 3 §6.1 initial value: `none` (empty list). Issue 52.
            string_set: Vec::new(),
            // CSS Positioned Layout 3 §2 initial value: `static`. Issue 52.
            position: PositionValue::Static,
            // CSS GCPM 3 §3 initial value: `none`. Issue 56.
            float: FloatValue::None_,
            // CSS 2.1 §9.5.2 initial value: `none`. Issue 57.
            clear: ClearValue::None_,
            // CSS Shapes 1 §3 initial value: `none`. Issue 110 (closes 93.A).
            shape_outside: ShapeOutside::None,
            // CSS GCPM 3 §6 initial value: `none`. Issue 109.
            flow_into: FlowIntoValue::None_,
            // CSS GCPM 4 §6.1 — `bookmark-label` initial is
            // `content(text)`; the resolver materialises that at
            // outline-emit time, so the cascade-side initial is an
            // empty content list. Issue 240.
            bookmark_label: Vec::new(),
            // CSS GCPM 4 §6.1 — `bookmark-level: none` initial. Issue 240.
            bookmark_level: crate::css::property::BookmarkLevelValue::None_,
            // CSS GCPM 4 §6.1 — `bookmark-state: open` initial. Issue 240.
            bookmark_state: crate::css::property::BookmarkStateValue::Open,
            // CSS GCPM 4 §8 — `running: none` initial. Issue 240.
            running: crate::css::property::RunningValue::None_,
            // CSS Fonts 4 §6.4 initial value: `normal` (empty list). Issue 58.
            font_feature_settings: Vec::new(),
            // CSS Fonts 4 §6.2 initial value: `normal` (empty list). Issue 83.
            font_variant_alternates: Vec::new(),
            // Issue 221 — initial values of the four font-variant
            // longhands. Every longhand's `normal` keyword maps to the
            // type's `Default::default()`, which emits NO OpenType
            // feature toggle at shape time — the WASM-parity baseline
            // (no fixture declares any font-variant-* property) stays
            // byte-identical against the pre-Issue-221 baseline because
            // `build_features` short-circuits the no-toggle case.
            font_variant_caps: FontVariantCapsValue::Normal,
            font_variant_ligatures: FontVariantLigatures::default(),
            font_variant_numeric: FontVariantNumeric::default(),
            font_variant_position: FontVariantPositionValue::Normal,
            // Issue 75 — initial value of `-gs-print-color-black-policy` is
            // `true` (pure-black bypass enabled).
            print_color_black_policy: BlackPolicyValue::True,
            // Issue 77 — initial value of `-gs-overprint-fill` /
            // `-gs-overprint-stroke` is `auto` (engine decides
            // per-fragment); `-gs-overprint-mode` is `0` (the PDF
            // spec's default when the entry is absent).
            overprint_fill: OverprintPolicyValue::Auto,
            overprint_stroke: OverprintPolicyValue::Auto,
            overprint_mode: OverprintModeValue::Zero,
            inline_decoration_layer: crate::css::property::InlineDecorationLayerValue::Line,
            text_box_trim: crate::css::property::TextBoxTrimValue::None,
            text_box_edge: crate::css::property::TextBoxEdgeValue::default(),
            // Issue 80 — initial value of `mix-blend-mode` is `normal`
            // (CSS Compositing & Blending Level 1 §2.1). The PDF emit
            // pass short-circuits when the resolved value is `Normal`
            // — no transparency group, no ExtGState entry — so the five
            // WASM-parity baseline fixtures stay byte-identical.
            mix_blend_mode: BlendMode::Normal,
            // Issue 92 — initial value of `vertical-align` is `baseline`
            // (CSS 2.1 §10.8.1). The inline-layout pass short-circuits
            // when the resolved value is `Baseline` — no shift is
            // applied — so the WASM-parity baseline fixtures (none of
            // which declare the property) stay byte-identical.
            vertical_align: VerticalAlignValue::Baseline,
            // Issue 111 — initial value of `writing-mode` is
            // `horizontal-tb` (CSS Writing Modes 3 §3.1). The PDF emit
            // pass short-circuits when the root's resolved value is
            // `HorizontalTb` — no rotation transform is emitted — so
            // the WASM-parity baseline fixtures (none of which declare
            // the property) stay byte-identical.
            writing_mode: WritingModeValue::HorizontalTb,
            // Issue 112 — initial value of `direction` is `ltr`
            // (CSS Writing Modes 3 §2.1). The logical-direction-float
            // resolver short-circuits when both `writing_mode` and
            // `direction` are at their initial values (no logical
            // floats declared on the element) so the WASM-parity
            // baseline fixtures stay byte-identical.
            direction: DirectionValue::Ltr,
        }
    }
}

impl ComputedStyle {
    /// Issue 313 — the resolved baseline-grid step in **points**, or
    /// `0.0` when the element does not participate in a baseline grid.
    ///
    /// `line-height-step` is absolutized to `pt` by the cascade (see
    /// `compute.rs`, mirroring the Issue 403 `line-height` treatment), so
    /// this is a straight read of the stored length plus the "is it a
    /// usable step?" guard every consumer needs:
    ///
    /// * the initial value (`0`) → `0.0` (a strict no-op — the whole
    ///   byte-identity gate of Issue 313 rests on this);
    /// * a negative or non-finite step → `0.0` (nothing sensible to
    ///   quantize onto);
    /// * a percentage (which the property does not accept, but which a
    ///   hand-built [`ComputedStyle`] could carry) → `0.0`.
    #[must_use]
    pub fn line_height_step_pt(&self) -> f32 {
        let l = self.line_height_step.0;
        if l.unit != crate::css::value::LengthUnit::Pt {
            return 0.0;
        }
        if l.value.is_finite() && l.value > 0.0 {
            l.value
        } else {
            0.0
        }
    }

    /// Issue 96 — collapse the typed [`ComputedStyle::color`] to an [`Rgb`]
    /// byte triple for legacy callers that still need a sRGB snapshot
    /// (border-colour `currentColor` fallback, the box-shadow paint
    /// resolver, debug formatters, integration tests reading the cascade
    /// without an ICC registry). Pure-Rust pure-function — bit-stable
    /// across native + WASM.
    ///
    /// Uses the pre-Issue-73 naïve `(1-c)·(1-k)` inversion via
    /// [`Color::to_rgb_fallback`]; registry-aware callers should plumb a
    /// [`otisk_color::IccProfileRegistry`] in and use
    /// [`otisk_color::collapse_to_rgb`] instead. The fallback is sufficient
    /// for the currentColor / border-fill / shadow seams that consume
    /// this helper today — those paint paths already lived under the
    /// pre-Issue-96 `Rgb` carrier.
    #[must_use]
    pub fn color_as_rgb(&self) -> Rgb {
        self.color.to_rgb_fallback()
    }

    /// Issue 97 — collapse the typed [`ComputedStyle::background_color`]
    /// to an `Option<Rgb>` byte triple for legacy callers that still need
    /// a sRGB snapshot (the overprint-heuristic `is_box_background_colored`
    /// probe, debug formatters, pre-Issue-97 integration tests reading the
    /// cascade without an ICC registry). Pure-Rust pure-function —
    /// bit-stable across native + WASM.
    ///
    /// Mirrors [`Self::color_as_rgb`] for the background-colour carrier:
    /// uses the naïve `(1-c)·(1-k)` inversion via
    /// [`Color::to_rgb_fallback`]. Registry-aware callers (the PDF emit
    /// pass) read [`Self::background_color`] directly and dispatch via
    /// the Issue 96 typed-`Color` helper
    /// `set_fill_for_intent_color` (private to `crate::pdf::content`).
    #[must_use]
    pub fn background_color_as_rgb(&self) -> Option<Rgb> {
        self.background_color.as_ref().map(Color::to_rgb_fallback)
    }
}

/// Spec default body font size. Browsers conventionally use 16px ≈ 12pt;
/// we hard-code 12pt because the Phase 1 deliverable is print-oriented and
/// 12pt is the canonical print body size.
pub const DEFAULT_FONT_SIZE_PT: f32 = 12.0;

/// Compact, stable snapshot of a [`ComputedStyle`] for use in the
/// determinism test.
///
/// Format mirrors `format_matched` (terse, key=value, sorted). Only fields
/// that are non-default are printed, keeping snapshots short.
#[must_use]
pub fn format_computed(style: &ComputedStyle) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = write!(out, "fs={:.4}pt", style.font_size);
    let _ = write!(out, " fw={}", style.font_weight);
    // Issue 96 — `color` is now a typed [`Color`]. The format mirrors the
    // pre-Issue-96 sRGB hex form for `Color::Rgb` (so determinism snapshots
    // and existing tests don't churn) and falls back to the parser-stable
    // CMYK / Named representation for the wider variants.
    match &style.color {
        Color::Rgb(rgb) => {
            let _ = write!(out, " color=#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b);
        }
        Color::Cmyk { c, m, y, k, mode } => {
            let _ = write!(
                out,
                " color={:?}({:.3},{:.3},{:.3},{:.3})",
                mode, c, m, y, k
            );
        }
        Color::Named { name, .. } => {
            let _ = write!(out, " color=named({})", name);
        }
        Color::Spot { name, .. } => {
            let _ = write!(out, " color=spot({})", name);
        }
        // Issue 99 — parse-time sentinel; should be resolved by the
        // cascade before the format pass. Emit a stable token so a
        // leak is visible in determinism snapshots.
        Color::CurrentColor => {
            let _ = write!(out, " color=currentColor");
        }
        // Issue 99 — same leak surface as CurrentColor.
        Color::Mix { space, .. } => {
            let _ = write!(out, " color=color-mix(in {space})");
        }
    }
    let _ = write!(out, " display={:?}", style.display);
    let _ = write!(
        out,
        " padding=[{:.2},{:.2},{:.2},{:.2}]",
        style.padding.top, style.padding.right, style.padding.bottom, style.padding.left
    );
    let _ = write!(
        out,
        " margin=[{:.2},{:.2},{:.2},{:.2}]",
        style.margin.top, style.margin.right, style.margin.bottom, style.margin.left
    );
    // Issue 357 — percent margin/padding sidecars. Only emitted when a
    // side actually carries a percent so pre-357 snapshots stay
    // byte-identical.
    if style.padding_percent.any() {
        let _ = write!(out, " padding%={:?}", style.padding_percent);
    }
    if style.margin_percent.any() {
        let _ = write!(out, " margin%={:?}", style.margin_percent);
    }
    let _ = write!(out, " width={:?}", style.width);
    let _ = write!(out, " height={:?}", style.height);
    // Issue 97 — `background_color` is now typed [`Color`]. Mirror the
    // pre-Issue-97 sRGB hex form for `Color::Rgb` (so determinism
    // snapshots and existing tests don't churn) and fall back to the
    // parser-stable CMYK / Named representation for the wider variants.
    if let Some(bg) = &style.background_color {
        match bg {
            Color::Rgb(rgb) => {
                let _ = write!(out, " bg=#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b);
            }
            Color::Cmyk { c, m, y, k, mode } => {
                let _ = write!(out, " bg={:?}({:.3},{:.3},{:.3},{:.3})", mode, c, m, y, k);
            }
            Color::Named { name, .. } => {
                let _ = write!(out, " bg=named({})", name);
            }
            Color::Spot { name, .. } => {
                let _ = write!(out, " bg=spot({})", name);
            }
            // Issue 99 — parse-time sentinel; debug surface only.
            Color::CurrentColor => {
                let _ = write!(out, " bg=currentColor");
            }
            // Issue 99 — same leak surface as CurrentColor.
            Color::Mix { space, .. } => {
                let _ = write!(out, " bg=color-mix(in {space})");
            }
        }
    }
    if !style.font_family.is_empty() {
        let _ = write!(
            out,
            " family=[{}]",
            style
                .font_family
                .iter()
                .map(|a| a.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    out
}

/// `Arc`-wrapped computed style for cheap sharing across the box tree.
///
/// The compute pass produces an `Arc<ComputedStyle>` per element. Issue 15
/// stores those `Arc`s on box fragments without cloning the underlying
/// data; two siblings can point at the same style if their cascade output
/// happens to be identical (cheaper for runs of identically-styled spans).
pub type SharedStyle = Arc<ComputedStyle>;
