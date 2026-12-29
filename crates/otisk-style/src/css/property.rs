//! Phase 1 property enum + whitelist policy.
//!
//! SPECIFICATION.md §7 Fáze 1 caps the v1 CSS subset at: `color`,
//! `font-size`, `font-family`, `font-weight`, `padding` (+ longhands),
//! `margin` (+ longhands), `width`, `height`, `background-color`, and
//! `border` (+ longhands). Every other property name parses to
//! [`Property::Unknown`] so the cascade can still record source order /
//! specificity for it; Issue 14's computed-style pass is what filters
//! unknowns out and emits the `E0003 UnknownProperty` diagnostic.
//!
//! This module deliberately knows *nothing* about parsing — it only
//! enumerates the variants and the per-variant value type. The grammar
//! lives in `parse.rs`.

use crate::atom::AtomString;
use crate::css::value::{CalcLength, Color, CssValue, KeywordValue, LengthValue, Rgb};

/// Declared `break-before` / `break-after` / `break-inside` keyword.
///
/// CSS Fragmentation Level 3 §3 lists a dozen values (`auto`, `avoid`,
/// `always`, `page`, `column`, `region`, `recto`, `verso`, …). The
/// engine honours six that drive the multi-page page-break loop and the
/// Issue 37 multi-column layout: [`BreakValue::Auto`] (the initial
/// value, no forced break), [`BreakValue::Page`] (force a page break),
/// [`BreakValue::Column`] (force a column break when inside a
/// multi-column container — Issue 37), [`BreakValue::Avoid`]
/// (designer-supplied hint that the engine should avoid breaking
/// here), and Issue 318's [`BreakValue::Recto`] / [`BreakValue::Verso`]
/// (force one *or two* page breaks so the box opens on a page of the
/// requested side, inserting a blank page when the next available page
/// is the wrong side). Anything outside the set parses as
/// [`BreakValue::Auto`] with no diagnostic — the remaining values are
/// reserved for richer fragmentation phases (region-aware) and silently
/// degrade to the default today. `Avoid` is parsed and recorded for
/// completeness but has no effect on the Phase 2 page/column flow yet
/// (Issue 37 logs the reduction in DEVIATIONS.md).
///
/// ## Binding direction (Issue 318) — a house convention, not a constant
///
/// `recto` is the **right-hand page of an open left-to-right book**, and
/// in such a book page 1 is a recto, so **recto ⇔ odd folio** (1-based)
/// ⇔ **even 0-based page index**. `verso` is its mirror. This is the
/// same parity `@page :right` (odd) / `@page :left` (even) already
/// resolves with, and it is pinned in one place —
/// `otisk_page::assemble::breaks::page_is_recto` — so a
/// right-to-left binding would be a single-function change rather than a
/// scattered edit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BreakValue {
    /// Initial value — no forced break before / after this box. The page
    /// flow loop is free to break at line granularity if the content
    /// overflows.
    #[default]
    Auto,
    /// Force a page break before / after this box. The page flow loop
    /// closes the current page (after-break) or opens a new one
    /// (before-break) regardless of the remaining vertical space.
    Page,
    /// Force a column break before / after this box (Issue 37 — CSS
    /// Multi-column Layout 1 §6.1). Only meaningful when the box is the
    /// child of a multi-column container; outside one the value parses
    /// cleanly but is treated as [`BreakValue::Auto`] by the flow loop.
    Column,
    /// `avoid` — designer-supplied hint to avoid breaking at this box.
    /// Phase 2 records the value but the page/column flow loop ignores
    /// it; widow/orphan handling lands in Phase 3.
    Avoid,
    /// Issue 318 — `recto` (CSS Paged Media 3 §3.2 / CSS Fragmentation 3
    /// §3). Force one or two page breaks so the box opens on a **recto**
    /// page: the right-hand page of a left-to-right book, which carries
    /// an **odd** folio. When the next available page is a verso the
    /// flow loop skips it, and that skipped page is emitted as a
    /// genuinely blank page that still counts for numbering.
    Recto,
    /// Issue 318 — `verso`, the mirror of [`BreakValue::Recto`]: the
    /// left-hand page of a left-to-right book, carrying an **even**
    /// folio.
    Verso,
}

/// Declared `display` keyword, narrowed to the values the engine
/// actually honours.
///
/// CSS Display Level 3 §2 enumerates dozens of values; Phase 1 supported
/// `block`, `inline`, `inline-block`, and `none`. Issue 36 (Phase 2)
/// added [`DisplayValue::Flex`] and [`DisplayValue::InlineFlex`] for the
/// flexbox surface; the box-tree builder dispatches the new variants to
/// a [`crate::box_tree::tree::Box::Flex`] node. Issue 38 (Phase 2) added
/// the nine `display: table-*` values — `Table`, `InlineTable`,
/// `TableRowGroup`, `TableHeaderGroup`, `TableFooterGroup`, `TableRow`,
/// `TableCell`, `TableColumnGroup`, `TableColumn`, `TableCaption` — so
/// the cascade can carry CSS 2.1 §17.2.1 HTML-table defaults to the
/// box-tree builder; layout for those variants lands in Issue 39.
///
/// Anything else parses as [`DisplayValue::Other`] so the cascade still
/// records the declaration (for source-order tie-breaking) but the
/// compute pass falls back to [`crate::computed::style::Display::Block`]
/// with a TODO — Issue 26 owns the "unknown value" diagnostic.
///
/// `None_` carries a trailing underscore because plain `None` would
/// clash with [`Option::None`] in `match` arms and confuse downstream
/// readers.
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayValue {
    Block,
    Inline,
    InlineBlock,
    None_,
    /// `display: flex` — block-level flex container (Issue 36).
    Flex,
    /// `display: inline-flex` — inline-level flex container (Issue 36).
    /// Phase 2 collapses this to the same layout path as `Flex`; the
    /// distinction shows up only in the computed-style enum so future
    /// inline-flow integration can dispatch on it without an API break.
    InlineFlex,
    /// `display: grid` — block-level grid container (Issue 438).
    Grid,
    /// `display: inline-grid` — inline-level grid container (Issue 438).
    /// Routed through the same layout path as `Grid` (the inline-level
    /// outside axis is not yet honoured in flow, matching `InlineFlex`).
    InlineGrid,
    /// `display: table` — block-level table wrapper box (Issue 38 / CSS
    /// 2.1 §17.2.1). Layout pass is Issue 39.
    Table,
    /// `display: inline-table` — inline-level table wrapper. Phase 2
    /// routes this through the same box-tree node as `Table`.
    InlineTable,
    /// `display: table-row-group` (CSS 2.1 §17.2.1) — wraps a sequence
    /// of `table-row` boxes. Defaulted onto `<tbody>` by the UA sheet.
    TableRowGroup,
    /// `display: table-header-group` — defaulted onto `<thead>`.
    TableHeaderGroup,
    /// `display: table-footer-group` — defaulted onto `<tfoot>`.
    TableFooterGroup,
    /// `display: table-row` (CSS 2.1 §17.2.1) — defaulted onto `<tr>`.
    TableRow,
    /// `display: table-cell` (CSS 2.1 §17.2.1) — defaulted onto
    /// `<td>` / `<th>`.
    TableCell,
    /// `display: table-column-group` — defaulted onto `<colgroup>`.
    TableColumnGroup,
    /// `display: table-column` — defaulted onto `<col>`.
    TableColumn,
    /// `display: table-caption` — defaulted onto `<caption>`.
    TableCaption,
    /// Any other identifier accepted by the grammar but outside the
    /// recognised set (e.g. `grid`, vendor prefixes). Kept verbatim so
    /// the diagnostic surface can echo the source text back.
    Other(AtomString),
}

/// CSS Fonts 4 §2.8 `font` shorthand payload. Each optional field maps
/// to a longhand the engine resolves; `None` means the author left it
/// out, and the compute pass then resets that longhand to its initial
/// value, as it does every reset-only longhand of the shorthand.
///
/// Issue 404 — `line_height` carries a parsed [`LineHeightValue`]
/// (not a raw [`CssValue`]) so the `<number>` / `<percentage>` /
/// `<length>` distinction survives into the apply site: a unitless
/// `1.5` must stay a symbolic multiplier and `150%` must resolve as a
/// percentage of the element's own font-size, exactly like the
/// `line-height` longhand. `None` means the author omitted the
/// `/line-height` slot — per CSS Fonts 4 §10.1 the shorthand still
/// resets `line-height` to its initial value (`normal`) in that case.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontShorthand {
    pub font_size: Option<CssValue>,
    pub line_height: Option<LineHeightValue>,
    pub font_family: Option<CssValue>,
    pub font_weight: Option<CssValue>,
    pub font_style: Option<AtomString>,
    /// `small-caps`, the one `font-variant-caps` value the shorthand
    /// accepts.
    pub font_variant_caps: Option<FontVariantCapsValue>,
    /// A `font-stretch` keyword (`condensed`, `expanded`, ...).
    pub font_stretch: Option<FontStretchValue>,
}

/// `white-space` keyword (CSS Text 3 §3). See
/// [`crate::computed::style::WhiteSpaceValue`] for the resolved
/// computed-style variant; the parser lowers to it via a 1:1 mapping.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WhiteSpaceValueRaw {
    #[default]
    Normal,
    Pre,
    PreWrap,
    PreLine,
    Nowrap,
}

/// `text-decoration-line` value (CSS Text Decoration 4 §2). The
/// shorthand `text-decoration` accepts a space-separated list of these
/// keywords (e.g. `text-decoration: underline overline`), but v1
/// supports a single line at a time — Underline wins if multiple are
/// specified.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextDecorationLineRaw {
    #[default]
    None_,
    Underline,
    LineThrough,
    Overline,
}

/// CSS Text Decoration 4 §2.2 — `text-decoration-style` keyword.
///
/// `Solid` (the spec initial value) paints a single continuous stroke;
/// `Double` doubles the stroke; `Dotted` / `Dashed` are the patterned
/// variants. `Wavy` parses but collapses to `Solid` for v1 — emitting a
/// wavy stroke requires a per-glyph path command sequence the PDF emit
/// pass doesn't yet generate, and the v1 spec coverage explicitly
/// flags wavy as a parse-but-fall-back behaviour (Issue 206).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextDecorationStyleValue {
    /// `text-decoration-style: solid` (initial value).
    #[default]
    Solid,
    /// `text-decoration-style: double` — two parallel stroked lines.
    Double,
    /// `text-decoration-style: dotted` — repeating dot pattern.
    Dotted,
    /// `text-decoration-style: dashed` — repeating dash pattern.
    Dashed,
    /// `text-decoration-style: wavy` — parses successfully but the
    /// PDF emitter currently paints it as `Solid`. The variant survives
    /// the cascade so a future emit pass can light it up without a
    /// stylesheet-side change.
    Wavy,
}

/// CSS Text Decoration 4 §3 — `text-decoration-thickness` value.
///
/// `Auto` (the spec initial value) hands thickness selection to the
/// UA — the v1 emitter resolves it to `font-size × 0.06` (the legacy
/// pre-Issue-206 heuristic). `FromFont` would read the OpenType
/// underlineThickness metric; v1 collapses it to the same UA heuristic
/// as `Auto` until the font cache surfaces that metric. An explicit
/// `<length>` is honoured verbatim. A `<percentage>` resolves against
/// `1em` (the font-size at compute time) per the spec.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TextDecorationThicknessValue {
    /// `text-decoration-thickness: auto` (initial value). Emit-time
    /// fallback to the UA heuristic.
    #[default]
    Auto,
    /// `text-decoration-thickness: from-font` — read the font's
    /// underlineThickness metric. v1 falls back to the same UA
    /// heuristic as `Auto` (font-cache exposure pending).
    FromFont,
    /// Resolved length in points. Either an author-supplied `<length>`
    /// or a `<percentage>` resolved against the cascaded `font-size`.
    Length(f32),
}

/// CSS Text Decoration 4 §5.2 — `text-underline-position` keyword
/// (Issue 227).
///
/// Inherited per the spec. `Auto` (initial) lets the UA pick the
/// underline position; the v1 emitter draws the underline a tenth of
/// `font-size` below the baseline. `FromFont` reads the OpenType
/// underlinePosition metric. `Under` shifts the stroke below the
/// glyph descenders. `Left` / `Right` apply only in vertical writing
/// modes (CSS Writing Modes 4) and pick which side the underline
/// hangs off.
///
/// v1 parses every keyword for forward-compat with a future emit
/// pass; only `Auto` actually changes any emit behaviour today. The
/// non-`Auto` variants survive the cascade so a layout pass can light
/// them up later without a stylesheet-side change.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextUnderlinePositionValue {
    /// `text-underline-position: auto` (initial value). The UA picks
    /// the underline position; the v1 emitter uses `font-size × 0.1`
    /// below the baseline.
    #[default]
    Auto,
    /// `text-underline-position: from-font` — read the OpenType
    /// `underlinePosition` metric. v1 falls back to the same UA
    /// position as `Auto` (font-cache exposure pending).
    FromFont,
    /// `text-underline-position: under` — draw the underline below
    /// the glyph descenders rather than near the baseline. v1 still
    /// emits the `Auto` position (the descender-aware path is a
    /// follow-up).
    Under,
    /// `text-underline-position: left` — vertical-writing-mode-only
    /// keyword. Parses but does not change emit in v1.
    Left,
    /// `text-underline-position: right` — vertical-writing-mode-only
    /// keyword. Parses but does not change emit in v1.
    Right,
}

/// CSS Text Decoration 4 §5.3 — `text-decoration-skip-ink` keyword
/// (Issue 227).
///
/// Inherited per the spec. Controls whether underline / overline
/// strokes "skip over" the descenders / ascenders of glyphs they
/// intersect. `Auto` (initial) lets the UA decide (Chrome / Firefox
/// default to skipping); `All` forces skip-ink on; `None_` paints a
/// continuous stroke.
///
/// v1 parses every keyword and stores the resolved value on the
/// computed style, but the PDF emitter still paints a continuous
/// stroke regardless — per-glyph descender intersection requires
/// path data the emitter doesn't yet expose. The cascade carries the
/// value through so a future emit pass can light it up without a
/// stylesheet-side change.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextDecorationSkipInkValue {
    /// `text-decoration-skip-ink: auto` (initial value). UA decides;
    /// v1 emit paints a continuous stroke.
    #[default]
    Auto,
    /// `text-decoration-skip-ink: all` — force skip-ink on every
    /// glyph intersection. v1 emit still paints a continuous stroke.
    All,
    /// `text-decoration-skip-ink: none` — never skip; paint a
    /// continuous stroke (the v1 emit baseline).
    None_,
}

/// CSS Basic UI 3 §6.1 — `box-sizing` keyword.
///
/// `ContentBox` (the spec initial value) computes `width` / `height`
/// as the content-box dimensions; padding + border extend the outer
/// box. `BorderBox` treats the declared `width` / `height` as the
/// **border-box** dimensions, so padding + border are subtracted from
/// the content area instead of added on top.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BoxSizingValue {
    #[default]
    ContentBox,
    BorderBox,
}

/// CSS Fragmentation 3 §6.2 — `box-decoration-break` keyword.
///
/// Controls how borders, padding, and backgrounds render at
/// fragmentation boundaries: a block box cut by a page break, and an
/// inline box wrapped across lines. The distinction only manifests on a
/// box that actually fragments — non-fragmented boxes render
/// identically under either keyword.
///
/// `Slice` (the spec initial value) treats the box as a single
/// continuous flow: borders, padding and `border-radius` corners only
/// paint at the OUTER edges (a block's top edge on its first fragment
/// and bottom edge on its last; an inline box's left side on its first
/// line and right side on its last), and the background runs on across
/// the cut.
///
/// `Clone` paints every fragment as a complete self-contained box: all
/// four borders and rounded corners on each fragment. On an inline box
/// the left and right padding are repeated on every line too, and the
/// line breaker leaves room for them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BoxDecorationBreakValue {
    /// `box-decoration-break: slice` (initial value). Borders +
    /// padding paint only at outer fragment edges; background
    /// extends continuously across the cut.
    #[default]
    Slice,
    /// `box-decoration-break: clone`. Every fragment paints a full
    /// border + padding + background tile origin.
    Clone_,
}

/// `-gs-inline-decoration-layer: line | block` (otisk extension, not in
/// any CSS spec): when the backgrounds and borders of a block's inline
/// boxes (`<span style="background: …">`) paint relative to its text.
///
/// CSS 2.1 Appendix E paints line by line, each line's inline
/// decorations right before that line's text, so a decoration that
/// reaches up into the line above (vertical padding on an inline does not
/// grow the line box) covers that line's descenders. `block` paints every
/// inline decoration of the block before any of its text: highlight
/// strips that overlap from line to line merge into one shape under the
/// text. Read from the block that holds the lines; inherited, so it can
/// be set on any ancestor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InlineDecorationLayerValue {
    /// `line` (initial value): CSS order, line by line.
    #[default]
    Line,
    /// `block`: all of the block's inline decorations under all of its
    /// text.
    Block,
}

/// `text-box-trim: none | trim-start | trim-end | trim-both` (CSS Inline
/// 3 §5.1). On a block container it trims the block-start side of the
/// first formatted line and / or the block-end side of the last one to
/// the [`TextBoxEdgeValue`] metrics of the line's root inline box, so the
/// box's edge sits on the cap height or the baseline instead of on the
/// line's half-leading. Not inherited.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextBoxTrimValue {
    /// `none` (initial value): no trimming.
    #[default]
    None,
    /// `trim-start`: trim the over side of the first line.
    TrimStart,
    /// `trim-end`: trim the under side of the last line.
    TrimEnd,
    /// `trim-both`: both.
    TrimBoth,
}

impl TextBoxTrimValue {
    /// Trims the block-start side of the first line.
    #[must_use]
    pub fn trims_start(self) -> bool {
        matches!(self, Self::TrimStart | Self::TrimBoth)
    }
    /// Trims the block-end side of the last line.
    #[must_use]
    pub fn trims_end(self) -> bool {
        matches!(self, Self::TrimEnd | Self::TrimBoth)
    }
}

/// The over (block-start) edge `text-box-edge` trims to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextBoxOverEdge {
    /// `text`: the font's ascent (the top of the content area).
    /// `ideographic` / `ideographic-ink` parse to this as well: the
    /// engine has no ideographic em-box metric yet.
    #[default]
    Text,
    /// `cap`: the cap height above the baseline.
    Cap,
    /// `ex`: the x-height above the baseline.
    Ex,
}

/// The under (block-end) edge `text-box-edge` trims to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextBoxUnderEdge {
    /// `text`: the font's descent (the bottom of the content area).
    /// `ideographic` / `ideographic-ink` parse to this as well.
    #[default]
    Text,
    /// `alphabetic`: the alphabetic baseline.
    Alphabetic,
}

/// `text-box-edge: auto | <text-edge>` (CSS Inline 3 §5.2): the metrics
/// `text-box-trim` trims to. `auto` (initial) and `text` are both
/// `text text`; one keyword sets both edges where it can (`cap` and `ex`
/// are over-only, so their under edge is `text`). Inherited.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextBoxEdgeValue {
    /// Over edge, used by a start trim.
    pub over: TextBoxOverEdge,
    /// Under edge, used by an end trim.
    pub under: TextBoxUnderEdge,
}

/// CSS Text 4 §10 — `text-wrap` keyword.
///
/// Controls whether the line-breaker is allowed to introduce
/// soft-wrap opportunities at all, and which optimisation strategy
/// the K-P pass applies if it is. Inherited per §10 ("Computed value:
/// as specified"). Issue 491 — `balance` and `pretty` re-break the
/// paragraph after the K-P pass (`otisk_layout::knuth_plass`'s
/// `rebreak_for_wrap_style`); `stable` sets like `wrap`. `nowrap` is
/// cascaded but not read yet (Issue 493).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextWrapValue {
    /// `text-wrap: wrap` (initial value). Soft-wrap allowed; K-P
    /// greedy / best-fit picks line breaks.
    #[default]
    Wrap,
    /// `text-wrap: nowrap`. No soft-wrap opportunities — equivalent
    /// to `white-space: nowrap` for the wrapping axis.
    NoWrap,
    /// `text-wrap: balance`. Even out the slack across the lines of
    /// each forced-break run of up to six lines, keeping the line count.
    Balance,
    /// `text-wrap: pretty`. Repair a last line that is a single word
    /// or shorter than a third of the measure, re-breaking at most the
    /// last four lines and keeping the line count.
    Pretty,
    /// `text-wrap: stable`. Keep break points stable across edits
    /// (incremental-edit hint for live editors). Falls through to
    /// `Wrap` in v1 emit — the printer is non-incremental.
    Stable,
}

/// CSS Writing Modes 4 §5.1 — `text-orientation` keyword.
///
/// Controls glyph orientation inside a vertical `writing-mode`.
/// Inherited per §5.1 ("Computed value: as specified"). v1 ships
/// parser + cascade only — the inline shaper honours the resolved
/// `writing-mode` already but does not yet rotate per-glyph based
/// on this property; the cascade carries the declared value so a
/// future vertical-typography pass lights up without a
/// stylesheet-side change.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextOrientationValue {
    /// `text-orientation: mixed` (initial value). Horizontal-script
    /// glyphs rotate 90° clockwise; vertical-script glyphs stay
    /// upright.
    #[default]
    Mixed,
    /// `text-orientation: upright`. Every glyph stays upright in
    /// the vertical line box (typewriter-style stacked text).
    Upright,
    /// `text-orientation: sideways`. Every glyph rotates 90°
    /// clockwise (alias of `sideways-right` per §5.1).
    Sideways,
    /// `text-orientation: sideways-right`. Same as `Sideways`;
    /// retained as a distinct keyword for round-trip fidelity with
    /// the original declaration.
    SidewaysRight,
}

/// CSS Generated Content 3 §3 — `quotes` value.
///
/// Defines the open/close glyph pairs that `content: open-quote`,
/// `content: close-quote`, `content: no-open-quote`, and
/// `content: no-close-quote` (CSS GCPM 3 §4.1.4) consume at each
/// nesting depth. Inherited per §3 — a single `body { quotes: ... }`
/// propagates the typographic pairs to every nested `<q>` /
/// `<blockquote>`.
///
/// `Auto` (the spec initial value) leaves selection to the UA,
/// which keys off the element's content-language. `None_` disables
/// quote substitution — `open-quote` / `close-quote` evaluate to
/// the empty string. A non-empty pair list carries `[open close]+`
/// pairs (CSS Values 3 §3) so the cascade records the full nesting
/// stack.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum QuotesValue {
    /// `quotes: auto` (initial value). UA selects pairs from the
    /// content-language; v1 falls back to the typographer's
    /// double-/single-quote stack.
    #[default]
    Auto,
    /// `quotes: none`. `open-quote` / `close-quote` evaluate to the
    /// empty string; `no-open-quote` / `no-close-quote` still bump
    /// the depth counter.
    None_,
    /// `quotes: "<open>" "<close>" ...`. One pair per nesting depth;
    /// depths beyond the list length reuse the last pair per §3.
    Pairs(Vec<(String, String)>),
}

impl QuotesValue {
    /// Resolve the (open, close) pair for a given nesting depth (0
    /// = outermost). Returns `None` when the value is `None_`
    /// (substitution disabled), or `Auto` (caller falls back to the
    /// UA defaults), or when [`QuotesValue::Pairs`] is empty.
    ///
    /// For a non-empty [`QuotesValue::Pairs`] the index saturates at
    /// the last pair per CSS GCP 3 §3 — depths deeper than the
    /// declared list keep reusing the innermost declared pair.
    #[must_use]
    pub fn pair_at(&self, depth: usize) -> Option<(&str, &str)> {
        match self {
            QuotesValue::Pairs(list) if !list.is_empty() => {
                let idx = depth.min(list.len() - 1);
                Some((list[idx].0.as_str(), list[idx].1.as_str()))
            }
            _ => None,
        }
    }
}

/// CSS Color 5 §6 — `print-color-adjust` keyword.
///
/// Controls the UA's freedom to elide author-specified background
/// fills and decorative colours in print output. `Economy` (the spec
/// initial value) lets the UA suppress backgrounds the user did not
/// declare as essential — the historical "save ink in print"
/// behaviour. `Exact` instructs the UA to honour every declared
/// colour byte-for-byte, including background fills.
///
/// Issue 244 ships parser + cascade only. The downstream PDF emit
/// path already paints every declared `background-color` /
/// `background-image` byte-for-byte (the engine has no built-in
/// economy heuristic), so `Economy` is byte-identical to `Exact`
/// in v1; the cascade still records the keyword so a future
/// background-suppression pass lights up without a stylesheet-side
/// change.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrintColorAdjustValue {
    /// `print-color-adjust: economy` (initial value). UA is free to
    /// elide non-essential background fills. v1 emit treats this
    /// identically to `Exact` (no built-in economy heuristic).
    #[default]
    Economy,
    /// `print-color-adjust: exact`. UA must honour every declared
    /// colour byte-for-byte; backgrounds are not elided.
    Exact,
}

/// CSS Fonts 4 §6.5 — one axis entry inside
/// `font-variation-settings`. The OpenType variation tag is an
/// arbitrary 4-character ASCII string per the spec (registered axes
/// are lowercase like `"wght"` / `"wdth"`; custom axes use uppercase
/// like `"XHGT"`), and the axis value is an `f32` (the OpenType
/// `fixed16.16` representation collapsed to native float for v1).
///
/// The tag is stored as the raw declared `String` so the cascade
/// preserves OT case (registered axes are lowercase, custom axes
/// uppercase per OpenType § Font Variations Common Table Formats).
#[derive(Clone, Debug, PartialEq)]
pub struct FontVariationAxis {
    /// OpenType variation tag — 4 ASCII characters. The parser
    /// rejects strings of any other length.
    pub tag: String,
    /// Axis value in OpenType units (no spec-side clamping; the
    /// font's `fvar` table defines the legal axis range).
    pub value: f32,
}

/// CSS Paged Media 3 §3.4 — `page` value.
///
/// Marks an element as belonging to a named `@page` rule. The
/// cascade records the declared identifier verbatim; the paginator
/// consults this value at fragmentation time to switch
/// `@page <name>` context for the box.
///
/// Issue 244 ships parser + cascade only — the paginator does not
/// yet route boxes to named page contexts; the cascade carries the
/// resolved identifier so a future @page-lookup pass lights up
/// without a stylesheet-side change.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PageValue {
    /// `page: auto` (initial value). Element inherits the page
    /// context of its containing block.
    #[default]
    Auto,
    /// `page: <custom-ident>`. Routes the element's fragments to
    /// the `@page <name>` rule of the same identifier.
    Named(String),
}

/// CSS Shapes 2 §3.2 — `shape-image-threshold`.
///
/// Alpha cutoff for image-derived `shape-outside` extraction. Pixels
/// with alpha strictly greater than the threshold are inside the
/// shape; pixels at or below are outside. Spec range is `[0, 1]`;
/// out-of-range numbers clamp at parse time.
///
/// Issue 245 ships parser + cascade only — the image-derived
/// `shape-outside` rasterisation pass is deferred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeImageThresholdValue(pub f32);

impl Default for ShapeImageThresholdValue {
    fn default() -> Self {
        ShapeImageThresholdValue(0.0)
    }
}

impl Eq for ShapeImageThresholdValue {}

/// CSS Fonts 4 §6.6 — `font-language-override` value.
///
/// Overrides the language tag the OpenType layout engine uses to
/// resolve `locl` substitutions, independent of the
/// `lang` attribute. Initial value `normal` (no override). Inherited
/// per §6.6.
///
/// Issue 245 ships parser + cascade only — the rustybuzz / Skia
/// shaper integration that consumes the override is deferred.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum FontLanguageOverrideValue {
    /// `font-language-override: normal` (initial value). Shaper uses
    /// the `lang` attribute / document language to drive `locl`.
    #[default]
    Normal,
    /// `font-language-override: <string>`. Author-supplied OpenType
    /// language system tag (e.g. `"DEU"` for German). The cascade
    /// records the raw declared string verbatim.
    Tag(String),
}

/// CSS Fonts 4 §6.7 — `font-optical-sizing` keyword.
///
/// Controls whether the UA passes the resolved `font-size` through
/// to the variable-font `opsz` axis. `Auto` (initial) opts in;
/// `None` opts out so the axis stays at the font's default.
///
/// Issue 245 ships parser + cascade only — the shaper integration
/// that consumes the resolved keyword is deferred.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontOpticalSizingValue {
    /// `font-optical-sizing: auto` (initial value). UA threads
    /// `font-size` into the `opsz` axis automatically.
    #[default]
    Auto,
    /// `font-optical-sizing: none`. UA leaves the `opsz` axis at the
    /// font's default value.
    None_,
}

/// CSS Fonts 4 §11.4 — `font-palette` value.
///
/// Selects a colour palette from a colour font (`COLR`/`CPAL`).
/// `Normal` is the font's default palette; `Light` / `Dark` pick the
/// font-declared light / dark variants; `Named` references an
/// `@font-palette-values` rule by `<dashed-ident>`. Initial value
/// `normal`. Inherited per §11.4.
///
/// Issue 245 ships parser + cascade only — the COLR/CPAL palette
/// switch at emit time is deferred.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum FontPaletteValue {
    /// `font-palette: normal` (initial value).
    #[default]
    Normal,
    /// `font-palette: light`.
    Light,
    /// `font-palette: dark`.
    Dark,
    /// `font-palette: --<dashed-ident>` referencing an
    /// `@font-palette-values` rule.
    Named(String),
}

/// CSS Fonts 4 §6.4 — `font-variant-emoji` keyword.
///
/// Selects which emoji presentation the shaper should request:
/// `Auto` (initial) lets the font / Unicode Emoji Variation Sequences
/// table decide, `Text` forces the text presentation, `Emoji` forces
/// the colour-glyph presentation, `Unicode` defers to Unicode
/// defaults. Inherited per §6.4.
///
/// Issue 245 ships parser + cascade only — the shaper integration
/// that consumes the keyword is deferred.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontVariantEmojiValue {
    /// `font-variant-emoji: auto` (initial value).
    #[default]
    Auto,
    /// `font-variant-emoji: text`.
    Text,
    /// `font-variant-emoji: emoji`.
    Emoji,
    /// `font-variant-emoji: unicode`.
    Unicode,
}

/// CSS Text 4 (draft) — `text-spacing-trim` keyword.
///
/// Controls CJK punctuation half-width trimming at line / paragraph
/// boundaries. `SpaceAll` (initial) leaves full-width punctuation
/// fully spaced; `Normal` / `SpaceFirst` / `TrimStart` express the
/// three draft trimming variants. Inherited.
///
/// Issue 245 ships parser + cascade only — the CJK punctuation
/// trimming pass is deferred.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextSpacingTrimValue {
    /// `text-spacing-trim: space-all` (initial value).
    #[default]
    SpaceAll,
    /// `text-spacing-trim: normal`.
    Normal,
    /// `text-spacing-trim: space-first`.
    SpaceFirst,
    /// `text-spacing-trim: trim-start`.
    TrimStart,
}

/// CSS Text 4 (draft) — `text-spacing` shorthand value.
///
/// `Normal` is the shorthand expansion to `space-all` trim + the
/// default autospace; `Auto` / `None` are the shorthand-only
/// keywords that suppress / enable all spacing adjustments. The
/// draft also permits a `<text-spacing-trim> || <text-autospace>`
/// component pair which Issue 245 lowers verbatim as the
/// `Components { trim }` variant (the autospace half is parser-
/// recognised but discarded — the draft surface is still moving).
/// Inherited.
///
/// Issue 245 ships parser + cascade only — the per-axis spacing
/// pass is deferred.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum TextSpacingValue {
    /// `text-spacing: normal` (initial value).
    #[default]
    Normal,
    /// `text-spacing: auto`.
    Auto,
    /// `text-spacing: none`.
    None_,
    /// `text-spacing: <text-spacing-trim>`. The autospace half of the
    /// draft grammar is parser-recognised but not retained — only the
    /// resolved trim keyword is carried.
    Components(TextSpacingTrimValue),
}

/// CSS Text 4 §6 — `line-break` keyword.
///
/// Controls CJK line-break strictness. `Auto` (initial) leaves the
/// decision to the UA; `Loose` / `Normal` / `Strict` are the three
/// CJK strictness levels; `Anywhere` permits a break between any two
/// typographic character units. Inherited per §6.
///
/// Issue 245 ships parser + cascade only — the K-P line-breaker
/// does not yet branch on the resolved value.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineBreakValue {
    /// `line-break: auto` (initial value).
    #[default]
    Auto,
    /// `line-break: loose`.
    Loose,
    /// `line-break: normal`.
    Normal,
    /// `line-break: strict`.
    Strict,
    /// `line-break: anywhere`.
    Anywhere,
}

/// CSS Writing Modes 4 §9.1 — `text-combine-upright` value.
///
/// Combines (tate-chu-yoko) the run of digits into a single upright
/// glyph cluster when typesetting vertical CJK. `None_` (initial)
/// is the pass-through; `All` combines every run of any length;
/// `Digits(N)` combines runs of up to N consecutive digits (default
/// N = 2). Inherited per §9.1.
///
/// Issue 245 ships parser + cascade only — the vertical-shaper
/// glyph-cluster combining pass is deferred.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextCombineUprightValue {
    /// `text-combine-upright: none` (initial value).
    #[default]
    None_,
    /// `text-combine-upright: all`.
    All,
    /// `text-combine-upright: digits <integer>?`. Integer is the
    /// maximum run length; `digits` without an argument resolves to
    /// the spec default of `2`.
    Digits(u8),
}

// =============================================================================
// Issue 246 — Final P2/P3 properties sweep (27 properties)
// =============================================================================

/// CSS Backgrounds 3 §3.5 — `background-attachment` per-layer keyword.
/// Issue 246.
///
/// Controls how a background painting attaches to the box. Non-
/// inherited per §3.5. Initial value `Scroll`. Parser + cascade only
/// — print PDF has no scroll/viewport surface so the resolved per-
/// layer keyword survives end-to-end for forward-compat.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundAttachmentValue {
    /// `background-attachment: scroll` (initial value).
    #[default]
    Scroll,
    /// `background-attachment: fixed`.
    Fixed,
    /// `background-attachment: local`.
    Local,
}

/// CSS Text 4 §4 — `white-space-collapse` keyword. Issue 246.
///
/// Longhand of the `white-space` shorthand. Inherited per §4. Initial
/// `Collapse`. Parser + cascade only — v1 honours only the existing
/// `white-space` shorthand on the inline shaper; this longhand
/// carries the resolved value for a future shaper integration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WhiteSpaceCollapseValue {
    /// `white-space-collapse: collapse` (initial value).
    #[default]
    Collapse,
    /// `white-space-collapse: discard`.
    Discard,
    /// `white-space-collapse: preserve`.
    Preserve,
    /// `white-space-collapse: preserve-breaks`.
    PreserveBreaks,
    /// `white-space-collapse: preserve-spaces`.
    PreserveSpaces,
    /// `white-space-collapse: break-spaces`.
    BreakSpaces,
}

/// CSS Inline 3 §3.2 — `baseline-shift` value. Issue 246.
///
/// Controls inline-axis baseline offset for sub/super script. Non-
/// inherited per §3.2. Initial value `Length(0)`. Parser + cascade
/// only — per-glyph baseline shifting in the shaper is deferred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BaselineShiftValue {
    /// `baseline-shift: sub`.
    Sub,
    /// `baseline-shift: super`.
    Super,
    /// `baseline-shift: <length-percentage>`. Value is in points for
    /// length forms (px/pt/em/rem already resolved at parse time
    /// where the length parser does it) — but here we carry the
    /// LengthValue verbatim to defer unit resolution to compute time.
    Length(LengthValue),
}

impl Default for BaselineShiftValue {
    fn default() -> Self {
        BaselineShiftValue::Length(LengthValue::new(0.0, crate::css::value::LengthUnit::Px))
    }
}

impl Eq for BaselineShiftValue {}

/// CSS Inline 3 §4 — `dominant-baseline` keyword. Issue 246.
///
/// Selects which baseline of the box is used to align its inline-
/// level descendants. Inherited per §4. Initial `Auto`. Parser +
/// cascade only — v1 vertical shaper anchors on the alphabetic
/// baseline regardless of the resolved value.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DominantBaselineValue {
    /// `dominant-baseline: auto` (initial value).
    #[default]
    Auto,
    /// `dominant-baseline: text-bottom`.
    TextBottom,
    /// `dominant-baseline: alphabetic`.
    Alphabetic,
    /// `dominant-baseline: ideographic`.
    Ideographic,
    /// `dominant-baseline: middle`.
    Middle,
    /// `dominant-baseline: central`.
    Central,
    /// `dominant-baseline: mathematical`.
    Mathematical,
    /// `dominant-baseline: hanging`.
    Hanging,
    /// `dominant-baseline: text-top`.
    TextTop,
}

/// CSS Inline 3 §5.1 — `initial-letter` value. Issue 246.
///
/// Configures drop-caps / initial letters for inline-start of the
/// block. Non-inherited per §5.1. Initial `Normal`. Parser + cascade
/// only — the drop-cap layout pass is a deferred follow-up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum InitialLetterValue {
    /// `initial-letter: normal` (initial value).
    #[default]
    Normal,
    /// `initial-letter: <number> <integer>?`. First number is the
    /// scaling factor (number of lines tall); the optional integer
    /// is the sink (number of lines the letter sinks into). `sink`
    /// defaults to the rounded-down scale if omitted per §5.1.
    Sized { size: f32, sink: u8 },
}

impl Eq for InitialLetterValue {}

/// CSS Inline 3 §5.2 — `initial-letter-align` keyword. Issue 246.
///
/// Pick which baseline anchors the drop-cap to the surrounding
/// lines. Inherited per §5.2. Initial `BorderBox` (the spec's
/// `border-box` default — UA picks the baseline that matches the
/// text's writing mode). Parser + cascade only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InitialLetterAlignValue {
    /// `initial-letter-align: border-box` (initial value).
    #[default]
    BorderBox,
    /// `initial-letter-align: alphabetic`.
    Alphabetic,
    /// `initial-letter-align: hanging`.
    Hanging,
    /// `initial-letter-align: ideographic`.
    Ideographic,
    /// `initial-letter-align: safe-margin`.
    SafeMargin,
}

/// CSS Inline 3 §5.3 — `initial-letter-wrap` value. Issue 246.
///
/// Controls drop-cap text wrapping. Inherited per §5.3. Initial
/// `None_`. Parser + cascade only.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum InitialLetterWrapValue {
    /// `initial-letter-wrap: none` (initial value).
    #[default]
    None_,
    /// `initial-letter-wrap: first`.
    First,
    /// `initial-letter-wrap: all`.
    All,
    /// `initial-letter-wrap: grid`.
    Grid,
    /// `initial-letter-wrap: <length-percentage>`.
    Length(LengthValue),
}

impl Eq for InitialLetterWrapValue {}

/// CSS Line Grid (draft) — `line-height-step` value. Issue 246. P3.
///
/// Snap line-height to a fixed grid. Inherited. Initial value `0`.
/// Parser + cascade only — the line-grid pass is deferred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineHeightStepValue(pub LengthValue);

impl Default for LineHeightStepValue {
    fn default() -> Self {
        LineHeightStepValue(LengthValue::new(0.0, crate::css::value::LengthUnit::Px))
    }
}

impl Eq for LineHeightStepValue {}

/// CSS Fonts 4 §3.7 — `font-size-adjust` value. Issue 246.
///
/// Normalises the visual size of fonts by anchoring on a specific
/// font metric. Inherited per §3.7. Initial `None_`. Parser + cascade
/// only — the shaper integration that scales fonts is deferred.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FontSizeAdjustValue {
    /// `font-size-adjust: none` (initial value).
    #[default]
    None_,
    /// `font-size-adjust: <number>` — number form uses the default
    /// `ex-height` metric.
    Number(f32),
    /// `font-size-adjust: <metric> <number>`. The metric ident is
    /// one of `ex-height | cap-height | ch-width | ic-width |
    /// ic-height` per §3.7.
    Metric {
        metric: FontSizeAdjustMetric,
        number: f32,
    },
}

impl Eq for FontSizeAdjustValue {}

/// CSS Fonts 4 §3.7 — `font-size-adjust` metric keyword. Issue 246.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontSizeAdjustMetric {
    #[default]
    ExHeight,
    CapHeight,
    ChWidth,
    IcWidth,
    IcHeight,
}

/// CSS Fonts 4 §6.10 — `font-variant-east-asian` value. Issue 246.
///
/// Selects CJK glyph variants and widths. Inherited per §6.10.
/// Initial `Normal`. Parser + cascade only — the shaper integration
/// that consumes the resolved features is deferred.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum FontVariantEastAsianValue {
    /// `font-variant-east-asian: normal` (initial value).
    #[default]
    Normal,
    /// `[<east-asian-variant-values> || <east-asian-width-values> ||
    /// ruby]`. Component idents are recorded verbatim in declaration
    /// order; the shaper integration is the consumer.
    Components(Vec<String>),
}

/// CSS Lists 3 §3.1 — `marker-side` keyword. Issue 246. P3.
///
/// Whether the list marker sits inside or outside the list-item box
/// content (`match-self`) or the parent list element
/// (`match-parent`). Inherited. Initial `MatchSelf`.
/// Parser + cascade only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MarkerSideValue {
    /// `marker-side: match-self` (initial value).
    #[default]
    MatchSelf,
    /// `marker-side: match-parent`.
    MatchParent,
}

/// CSS GCPM 4 §3.2 — `footnote-display` keyword. Issue 246.
///
/// How footnotes flow in their footnote area. Non-inherited per §3.2.
/// Initial `Block`. Parser + cascade only — the footnote flow pass
/// is a deferred follow-up.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FootnoteDisplayValue {
    /// `footnote-display: block` (initial value).
    #[default]
    Block,
    /// `footnote-display: inline`.
    Inline,
    /// `footnote-display: compact`.
    Compact,
}

/// CSS GCPM 4 §3.3 — `footnote-policy` keyword. Issue 246.
///
/// Whether short footnotes can break to a later page. Non-inherited
/// per §3.3. Initial `Auto`. Parser + cascade only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FootnotePolicyValue {
    /// `footnote-policy: auto` (initial value).
    #[default]
    Auto,
    /// `footnote-policy: line`.
    Line,
    /// `footnote-policy: block`.
    Block,
}

/// CSS Paged Media 3 §3.3 — `marks` *property* value (used outside
/// `@page`). Issue 246.
///
/// Printer's marks (crop / cross) printed in the bleed area. Non-
/// inherited per §3.3. Initial value `crop: false, cross: false`
/// (the spec's `none`). Parser + cascade only — the paginator does
/// not yet emit printer's marks from the property surface (the
/// existing `MarksSpec` reads the descriptor inside `@page`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarksPropertyValue {
    /// `crop` mark flag.
    pub crop: bool,
    /// `cross` mark flag.
    pub cross: bool,
}

/// CSS Paged Media 3 §3.4 — `bleed` *property* value (used outside
/// `@page`). Issue 246.
///
/// Distinct from the `@page` descriptor [`BleedValue`] which carries
/// pre-resolved points; the property carries the declared
/// `LengthValue` so a future emit-time resolver can interpret
/// non-absolute units. Non-inherited. Initial `Auto`. Parser +
/// cascade only.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BleedPropertyValue {
    /// `bleed: auto` (initial value).
    #[default]
    Auto,
    /// `bleed: <length>`.
    Length(LengthValue),
}

impl Eq for BleedPropertyValue {}

/// CSS Transforms 1 §5.2 — `transform-box` keyword. Issue 246.
///
/// Selects the reference box `transform-origin` resolves against.
/// Non-inherited per §5.2. Initial `ViewBox`. Parser + cascade only
/// — v1 transform-origin always resolves against the border-box.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TransformBoxValue {
    /// `transform-box: content-box`.
    ContentBox,
    /// `transform-box: border-box`.
    BorderBox,
    /// `transform-box: fill-box`.
    FillBox,
    /// `transform-box: stroke-box`.
    StrokeBox,
    /// `transform-box: view-box` (initial value per CSS Transforms 1).
    #[default]
    ViewBox,
}

/// CSS Transforms 2 §5 — `transform-style` keyword. Issue 246. P3.
///
/// 3D nesting model. Non-inherited per §5. Initial `Flat`. Parser +
/// cascade only — print PDF has no 3D.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TransformStyleValue {
    /// `transform-style: flat` (initial value).
    #[default]
    Flat,
    /// `transform-style: preserve-3d`.
    Preserve3d,
}

/// CSS Transforms 2 §6 — `perspective` value. Issue 246. P3.
///
/// Sets a perspective for 3D-positioned descendants. Non-inherited
/// per §6. Initial `None_`. Parser + cascade only — print PDF has
/// no 3D.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PerspectiveValue {
    /// `perspective: none` (initial value).
    #[default]
    None_,
    /// `perspective: <length>`.
    Length(LengthValue),
}

impl Eq for PerspectiveValue {}

/// CSS Transforms 2 §6.2 — `perspective-origin` value. Issue 246. P3.
///
/// Vanishing point for the perspective transform. Non-inherited per
/// §6.2. Initial `50% 50%`. Parser + cascade only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerspectiveOriginValue {
    pub horizontal: LengthValue,
    pub vertical: LengthValue,
}

impl Default for PerspectiveOriginValue {
    fn default() -> Self {
        Self {
            horizontal: LengthValue::new(50.0, crate::css::value::LengthUnit::Percent),
            vertical: LengthValue::new(50.0, crate::css::value::LengthUnit::Percent),
        }
    }
}

impl Eq for PerspectiveOriginValue {}

/// CSS Transforms 2 §5.3 — `backface-visibility` keyword. Issue 246.
/// P3.
///
/// Visibility of the back face of a 3D element. Non-inherited per
/// §5.3. Initial `Visible`. Parser + cascade only — print PDF has
/// no 3D.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackfaceVisibilityValue {
    /// `backface-visibility: visible` (initial value).
    #[default]
    Visible,
    /// `backface-visibility: hidden`.
    Hidden,
}

/// CSS Overflow 3 §3.3 — `overflow-clip-margin` value. Issue 246.
///
/// Visual extent past the overflow-clip edge. Non-inherited per
/// §3.3. Initial `0px` from the `padding-box` reference. Parser +
/// cascade only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverflowClipMarginValue {
    pub reference_box: OverflowClipMarginRef,
    pub margin: LengthValue,
}

impl Default for OverflowClipMarginValue {
    fn default() -> Self {
        Self {
            reference_box: OverflowClipMarginRef::PaddingBox,
            margin: LengthValue::new(0.0, crate::css::value::LengthUnit::Px),
        }
    }
}

impl Eq for OverflowClipMarginValue {}

/// CSS Overflow 3 §3.3 — `<visual-box>` keyword for
/// `overflow-clip-margin`. Issue 246.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverflowClipMarginRef {
    /// `content-box`.
    ContentBox,
    /// `padding-box` (initial value per §3.3).
    #[default]
    PaddingBox,
    /// `border-box`.
    BorderBox,
}

/// CSS Cascade 5 §3.1 — `all` shorthand value. Issue 246.
///
/// The keyword `all` was last given on an element. `inherit`, `initial`
/// and `unset` parse to [`Property::CssWide`] and reset every property
/// but `direction` in the compute pass; `revert` and `revert-layer` parse
/// to [`Property::All`] and are only recorded (there is no user origin to
/// roll back to).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AllValue {
    /// `all: initial` (the most common form).
    #[default]
    Initial,
    /// `all: inherit`.
    Inherit,
    /// `all: unset`.
    Unset,
    /// `all: revert`.
    Revert,
    /// `all: revert-layer`.
    RevertLayer,
}

/// CSS Compositing 1 §2.2 — `isolation` keyword.
///
/// `Auto` (the spec initial value) does not force the element to
/// form a stacking context: ancestor blend / opacity operations
/// reach through to the backdrop established by the element's
/// nearest stacking context. `Isolate` forces a new stacking
/// context AND a fresh transparency group so descendant
/// `mix-blend-mode` composites against the element's own backdrop
/// (not whatever sits below the element in the page).
///
/// Issue 231 ships parser + cascade only. The PDF emit pass would
/// wrap the box's paint in a Form XObject with `/Group /S
/// /Transparency` to honour `isolate` end-to-end; that envelope is
/// a deferred follow-up. `Auto` is byte-identical to the
/// pre-Issue-231 baseline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IsolationValue {
    /// `isolation: auto` (initial value). No forced stacking context.
    #[default]
    Auto,
    /// `isolation: isolate`. Forces a new stacking context + a new
    /// transparency group so descendant blend modes can't bleed
    /// through to the backdrop.
    Isolate,
}

/// CSS Text Decoration 4 §6.2 — `text-emphasis-style` shape keyword.
///
/// Defines which mark glyph the renderer draws above (or below) each
/// affected character. Inherited per spec. The six spec keywords below
/// pair with [`TextEmphasisFill`] to form the standard mark surface;
/// authors can alternatively supply an arbitrary `<string>` (carried on
/// [`TextEmphasisStyleValue::String`]) for a one-off custom glyph.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextEmphasisShape {
    /// `dot` — small filled / open dot. The spec's "most common" CJK
    /// choice and the value defaulted onto bare `filled` / `open`
    /// declarations (per §6.2: "If only fill is given, the shape
    /// keyword computes to dot").
    #[default]
    Dot,
    /// `circle` — hollow / solid circle, larger than `dot`.
    Circle,
    /// `double-circle` — bull's-eye double-ring.
    DoubleCircle,
    /// `triangle` — upward-pointing triangle.
    Triangle,
    /// `sesame` — vertical sesame seed (◦ vertical lentil).
    Sesame,
}

/// CSS Text Decoration 4 §6.2 — `text-emphasis-style` fill keyword.
///
/// Pairs with [`TextEmphasisShape`] to select between filled (solid)
/// and open (outline-only) glyphs. The spec defaults the omitted fill
/// keyword to `filled`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextEmphasisFill {
    /// `filled` (initial when shape is given without fill) — solid mark.
    #[default]
    Filled,
    /// `open` — outline-only mark.
    Open,
}

/// CSS Text Decoration 4 §6.2 — `text-emphasis-style` value. Issue 233.
///
/// Initial value `none` (no marks drawn). The `Shape { fill, shape }`
/// variant carries the spec's shape+fill keyword pair; the `String`
/// variant carries a single author-supplied string used as the mark
/// glyph (per §6.2 the renderer should "compute to that string" — only
/// the first grapheme is drawn in practice, but the cascade keeps the
/// original string verbatim).
///
/// v1 ships parser + cascade only. Per-character mark placement and
/// font-metric integration for the actual paint pass are deferred —
/// the cascade carries the resolved value so a future emit pass can
/// consume it without a stylesheet-side change.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum TextEmphasisStyleValue {
    /// `none` (initial value) — no emphasis marks drawn.
    #[default]
    None_,
    /// `[filled | open] || [dot | circle | double-circle | triangle |
    /// sesame]` — the shape+fill keyword pair. A bare fill keyword
    /// lowers to `Shape { fill, shape: Dot }` (the spec's omitted-shape
    /// default); a bare shape keyword lowers to `Shape { fill: Filled,
    /// shape }`.
    Shape {
        fill: TextEmphasisFill,
        shape: TextEmphasisShape,
    },
    /// `<string>` — a one-off custom glyph string. The cascade carries
    /// the string verbatim (without surrounding quotes).
    String(AtomString),
}

/// CSS Text Decoration 4 §6.3 — `text-emphasis-position` value. Issue
/// 233.
///
/// Two orthogonal axes: `over` vs `under` (which side of the inline
/// the marks paint on) and `right` vs `left` (which side in vertical
/// writing modes). The spec initial value is `over right`; the
/// horizontal axis only matters when the writing mode is vertical and
/// the cascade carries it verbatim regardless.
///
/// Inherited per §6.3. v1 ships parser + cascade only — the emit pass
/// that actually places the marks is deferred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextEmphasisPositionValue {
    /// `over` (true) vs `under` (false). Initial: `over` (true).
    pub over: bool,
    /// `right` (true) vs `left` (false). Initial: `right` (true).
    pub right: bool,
}

impl Default for TextEmphasisPositionValue {
    fn default() -> Self {
        // CSS Text Decoration 4 §6.3 — initial value `over right`.
        Self {
            over: true,
            right: true,
        }
    }
}

/// CSS Text Decoration 4 §6 — `text-emphasis` shorthand payload. Issue
/// 233. Carries the two declared longhands; either or both may be
/// supplied (`<'text-emphasis-style'> || <'text-emphasis-color'>`).
/// The shorthand never sets `text-emphasis-position`; per §6 a missing
/// longhand resets to its own initial value (per CSS Cascade 4 §3.4.3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextEmphasisShorthand {
    /// The declared `text-emphasis-style` longhand, or `None` to reset
    /// to the initial value (`none`).
    pub style: Option<TextEmphasisStyleValue>,
    /// The declared `text-emphasis-color` longhand, or `None` to reset
    /// to the initial value (`currentColor`).
    pub color: Option<CssValue>,
}

/// CSS Transforms 1 §6 — one entry in the `<transform-list>`: every 2D
/// function. `rotate(angle)`, `translate(x [, y])` and `scale(x [, y])`
/// keep their own variants; `matrix(a, b, c, d, e, f)` and the `skew`
/// family lower to [`Self::Matrix`]. The 3D functions (`rotateX/Y/Z`,
/// `perspective`, …) parse but collapse to the identity to keep the
/// cascade unblocked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformFunction {
    /// Counter-clockwise rotation about `transform-origin`. Angle in
    /// radians (the parser converts deg / rad / turn / grad at parse
    /// time so the cascade carries a canonical unit).
    Rotate(f32),
    /// Translate by (tx, ty), each a `<length-percentage>`. The parser
    /// keeps the author's unit; the compute pass resolves every length
    /// to `pt` (`em` against the element's own font-size, `rem` against
    /// the root's). A percentage stays a percentage: per CSS Transforms 1
    /// §6 it resolves against the element's own border box (width for X,
    /// height for Y), which only the page assembler knows.
    Translate(LengthValue, LengthValue),
    /// Scale by (sx, sy). `scale(s)` lowers to `Scale(s, s)`.
    Scale(f32, f32),
    /// Raw 2D affine matrix `[a b c d e f]`, as CSS writes it: in y-down
    /// space, `e` / `f` in CSS pixels. Used by `matrix(...)` and as the
    /// lowered form of `skew()`.
    Matrix([f32; 6]),
}

/// CSS Text 4 §4 — `text-transform` keyword. Issue 200.
///
/// `None` (the spec initial value) leaves the source text unchanged.
/// `Uppercase` / `Lowercase` apply per-codepoint case mapping at
/// shape time. `Capitalize` uppercases the first cased codepoint of
/// each typographic word. Full-width / full-size-kana are out of
/// scope (Asian-script specifics not used by Prince samples).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextTransformValue {
    #[default]
    None_,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// CSS Overflow 3 §2.1 — `overflow` keyword.
///
/// `Visible` (the spec initial value) lets descendant content extend
/// past the box's padding edge unclipped. `Hidden` clips descendants
/// to the padding box. Other variants (`scroll`, `auto`, `clip`)
/// collapse to `Hidden` for v1 — none of them produce a scrollbar in
/// a paginated PDF target.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverflowValue {
    #[default]
    Visible,
    Hidden,
}

/// CSS Masking 1 §3 — `clip-path` length-or-percentage coordinate.
///
/// Issue 229. Used by every basic-shape parameter slot (`inset()`,
/// `circle()`, `ellipse()`, `polygon()`). The percent variant carries
/// the literal author-written percentage (so `50%` stores `50.0`, not
/// `0.5`); the length variant is already resolved to points by
/// `parse_shape_length_pt`. Resolution against the reference box
/// happens at PDF emit time when the box's geometry is known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipPathLengthOrPercent {
    /// Length in points (post-unit-conversion).
    Length(f32),
    /// Author-written percentage (e.g. `50%` → `50.0`).
    Percent(f32),
}

impl ClipPathLengthOrPercent {
    /// Resolve against a reference-box dimension. For `Length(pt)`
    /// the dimension is ignored; for `Percent(p)` the result is
    /// `p * dim / 100`.
    #[must_use]
    pub fn resolve(self, dim: f32) -> f32 {
        match self {
            Self::Length(v) => v,
            Self::Percent(p) => p * dim / 100.0,
        }
    }
}

/// CSS Masking 1 §3 — fill rule for `polygon()` / `path()`.
///
/// Issue 229. Maps to the PDF clipping operators `W` (nonzero) and
/// `W*` (even-odd) per ISO 32000-2 §8.5.4. CSS Shapes 1 §3.6 specifies
/// `nonzero` as the default when the prefix is omitted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FillRule {
    /// `nonzero` (initial value) — fill where the winding number is
    /// non-zero. PDF clip operator `W`.
    #[default]
    Nonzero,
    /// `evenodd` — fill where the winding number is odd. PDF clip
    /// operator `W*`.
    EvenOdd,
}

/// CSS Shapes 1 §3.4 — `<shape-radius>` for `circle()` and
/// `ellipse()`. Issue 229. `ClosestSide` and `FarthestSide` resolve
/// against the reference box at emit time; the length / percent forms
/// resolve like every other `<length-percentage>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeRadius {
    Length(f32),
    Percent(f32),
    ClosestSide,
    FarthestSide,
}

/// CSS Masking 1 §3.4 — `<geometry-box>` keyword. Issue 229. Selects
/// which reference box the basic-shape coordinates resolve against.
/// `border-box` is the CSS Shapes 1 default for `clip-path`; the v1
/// emit path resolves every coordinate against the box's border-box
/// regardless of the declared keyword (the keyword is recorded on the
/// computed style so a future pass can specialise without a parser
/// change).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GeometryBox {
    #[default]
    BorderBox,
    PaddingBox,
    ContentBox,
    MarginBox,
    FillBox,
    StrokeBox,
    ViewBox,
}

/// CSS Shapes 1 §3 — `<basic-shape>` for `clip-path`. Issue 229.
///
/// Each variant stores the author-declared parameters verbatim;
/// percentages stay as percentages, lengths are pre-resolved to
/// points. Reference-box resolution and the actual path emit happens
/// at PDF time (see `Fragment::ClipBeginInset` / `ClipBeginPolygon`).
#[derive(Clone, Debug, PartialEq)]
pub enum BasicShape {
    /// `inset(<top> <right> <bottom> <left> [ round <border-radius> ])`.
    /// Coordinates are insets from the reference-box edges. `radius`
    /// carries the four-corner radii from the optional `round` suffix
    /// (one value per corner, length-or-percent — percent resolves
    /// against the corresponding axis at emit time).
    Inset {
        top: ClipPathLengthOrPercent,
        right: ClipPathLengthOrPercent,
        bottom: ClipPathLengthOrPercent,
        left: ClipPathLengthOrPercent,
        radius: Option<ClipPathBorderRadii>,
    },
    /// `circle(<radius> at <position>)`.
    Circle {
        radius: ShapeRadius,
        cx: ClipPathLengthOrPercent,
        cy: ClipPathLengthOrPercent,
    },
    /// `ellipse(<rx> <ry> at <position>)`.
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        cx: ClipPathLengthOrPercent,
        cy: ClipPathLengthOrPercent,
    },
    /// `polygon([<fill-rule>,]? [<x> <y>]#)`. At least three points
    /// are required by the spec.
    Polygon {
        fill_rule: FillRule,
        points: Vec<(ClipPathLengthOrPercent, ClipPathLengthOrPercent)>,
    },
    /// `path([<fill-rule>,]? <string>)` — raw SVG path data. v1 stores
    /// the source string verbatim; emit-side parsing is deferred.
    Path {
        fill_rule: FillRule,
        svg_path: String,
    },
}

/// CSS Backgrounds 3 §5.3 `<border-radius>` suffix on `inset()`.
/// Issue 229. Local mirror of [`crate::computed::style::BorderRadii`]
/// kept here to avoid the property → computed → property cycle. Each
/// corner carries `(rx, ry)` length-or-percent pairs; the parser
/// expands the CSS `<border-radius>` 1-4-value notation (with optional
/// `/` for elliptical radii) into the four corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipPathBorderRadii {
    pub top_left: (ClipPathLengthOrPercent, ClipPathLengthOrPercent),
    pub top_right: (ClipPathLengthOrPercent, ClipPathLengthOrPercent),
    pub bottom_right: (ClipPathLengthOrPercent, ClipPathLengthOrPercent),
    pub bottom_left: (ClipPathLengthOrPercent, ClipPathLengthOrPercent),
}

/// CSS Masking 1 §3 — `clip-path` declared / computed value. Issue
/// 229.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ClipPathValue {
    /// `clip-path: none` (initial value).
    #[default]
    None_,
    /// `clip-path: <url>` — reference to an `<svg:clipPath>`. v1
    /// records the URL string; emit is deferred (no SVG renderer
    /// pipeline yet).
    Url(String),
    /// `clip-path: <basic-shape>` — bare shape, implicit
    /// `border-box` reference.
    BasicShape(BasicShape),
    /// `clip-path: <basic-shape> <geometry-box>`.
    BasicShapeWithBox(BasicShape, GeometryBox),
    /// `clip-path: <geometry-box>` — bare reference box (clips to
    /// the box). v1 records the keyword; emit is deferred.
    Box(GeometryBox),
}

/// CSS Masking 1 §4.2 — `mask-image` layer reference. Issue 234.
///
/// One entry per mask layer. `none` is the initial value per §4.2; the
/// `Url` variant carries the `<url>` form.
///
/// The `<image>` arm of `<mask-reference>` splits in two. A
/// `<gradient>` — the only `<image>` production this engine can already
/// turn into PDF (Issue 439 axial / Issue 440 radial / Issue 446 conic
/// shadings) — lands **typed** in [`Self::Gradient`], mirroring
/// [`BackgroundImageValue::Gradient`] so mask sources reuse that shading
/// emit rather than re-parsing a string at emit time. Every other
/// `<image>` function (`image-set()`, `cross-fade()`, `element()`, …)
/// still lands verbatim in [`Self::Image`]: the engine has no emit for
/// them either way, and keeping the declaration alive through the
/// cascade is what lets `W0037` tell the author their mask was ignored
/// instead of the declaration vanishing silently at parse time.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum MaskImageValue {
    /// `mask-image: none` (initial value, CSS Masking 1 §4.2).
    #[default]
    None_,
    /// `mask-image: url(...)` — fragment / external SVG reference.
    Url(String),
    /// `mask-image: <image>` — an author-supplied image function this
    /// engine has no typed model for. The string carries the un-parsed
    /// source so a future emit pass can hand it to the image decoder.
    Image(String),
    /// `mask-image: <gradient>` — a parsed CSS gradient, carried in the
    /// same [`crate::computed::style::Gradient`] shape the `background`
    /// family uses so the existing shading emit serves both.
    Gradient(crate::computed::style::Gradient),
}

/// CSS Masking 1 §4.3 — `mask-mode` keyword. Issue 234. Selects how the
/// mask source's pixel data is interpreted to produce the alpha mask.
/// Per-layer; the initial value `match-source` defers to the source's
/// own colourspace (alpha for `<image>` sources, luminance for SVG
/// `<mask>` references).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskModeValue {
    /// `mask-mode: alpha` — use the source's alpha channel.
    Alpha,
    /// `mask-mode: luminance` — convert the source's RGB to luminance.
    Luminance,
    /// `mask-mode: match-source` (initial value, CSS Masking 1 §4.3).
    #[default]
    MatchSource,
}

/// CSS Masking 1 §4.7 — `mask-clip` keyword. Issue 234. Selects the box
/// the painted mask is clipped to. Extends [`GeometryBox`] with the
/// spec-defined `no-clip` value (CSS Masking 1 §4.7 — "the painting
/// area is not clipped").
///
/// Initial value `border-box`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskClipValue {
    /// `mask-clip: border-box` (initial value, CSS Masking 1 §4.7).
    #[default]
    BorderBox,
    /// `mask-clip: padding-box`.
    PaddingBox,
    /// `mask-clip: content-box`.
    ContentBox,
    /// `mask-clip: margin-box` (CSS Masking 1 extension over the
    /// background's `<bg-clip>`).
    MarginBox,
    /// `mask-clip: fill-box` — SVG context only.
    FillBox,
    /// `mask-clip: stroke-box` — SVG context only.
    StrokeBox,
    /// `mask-clip: view-box` — SVG context only.
    ViewBox,
    /// `mask-clip: no-clip` — the spec-defined opt-out (CSS Masking 1 §4.7).
    NoClip,
}

/// CSS Masking 1 §4.6 — `mask-origin` keyword. Issue 234. Same grammar
/// as [`MaskClipValue`] minus the `no-clip` opt-out: the mask must
/// anchor to *some* box edge per §4.6.
///
/// Initial value `border-box` (CSS Masking 1 §4.6 — distinct from
/// `background-origin`'s `padding-box` default).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskOriginValue {
    /// `mask-origin: border-box` (initial value, CSS Masking 1 §4.6).
    #[default]
    BorderBox,
    /// `mask-origin: padding-box`.
    PaddingBox,
    /// `mask-origin: content-box`.
    ContentBox,
    /// `mask-origin: margin-box`.
    MarginBox,
    /// `mask-origin: fill-box` — SVG context only.
    FillBox,
    /// `mask-origin: stroke-box` — SVG context only.
    StrokeBox,
    /// `mask-origin: view-box` — SVG context only.
    ViewBox,
}

/// CSS Masking 1 §4.5 — `mask-composite` keyword. Issue 234. Selects
/// how the current layer composites into the cumulative mask buffer.
/// Initial value `add` (the per-layer Porter-Duff "source over" — the
/// new layer paints on top of the previous accumulation).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskCompositeValue {
    /// `mask-composite: add` (initial value, CSS Masking 1 §4.5).
    #[default]
    Add,
    /// `mask-composite: subtract` — new layer cuts out from the
    /// accumulator (Porter-Duff "out").
    Subtract,
    /// `mask-composite: intersect` — keep only the overlap (Porter-
    /// Duff "in").
    Intersect,
    /// `mask-composite: exclude` — symmetric-difference (Porter-Duff
    /// "xor").
    Exclude,
}

/// CSS Masking 1 §6.1 — `mask-type` keyword. Issue 234. Applies to SVG
/// `<mask>` elements (not to `mask-image` consumers); selects how the
/// mask's RGB data is interpreted. Distinct from [`MaskModeValue`],
/// which selects the same choice on the consumer side (the CSS box).
///
/// Initial value `luminance` (CSS Masking 1 §6.1 — distinct from
/// `mask-mode`'s `match-source` default).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskTypeValue {
    /// `mask-type: luminance` (initial value, CSS Masking 1 §6.1).
    #[default]
    Luminance,
    /// `mask-type: alpha`.
    Alpha,
}

/// CSS Masking 1 §4 — `mask` shorthand payload. Issue 234.
///
/// Mirrors [`BackgroundShorthand`] (Issue 43 / 219) — the parser pre-
/// expands the shorthand into the seven per-layer longhands plus the
/// `mask-composite` operator and writes them onto the computed style
/// at compute time. Per CSS Cascade 4 §3.4.3 each component that the
/// shorthand resets must fall back to its own initial value when the
/// author omits it.
///
/// The shorthand is a top-level comma list of layers (CSS Masking 1
/// §4.9). The first-listed layer is the **top** layer and rides the
/// scalar fields below; every lower layer rides [`Self::layers`], top-
/// to-bottom. A single-layer declaration leaves `layers` empty, which
/// keeps the one-layer cascade write byte-identical to the pre-layer
/// behaviour. Exactly the [`BackgroundShorthand`] split (Issue 441).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaskShorthand {
    /// `<mask-reference>` component (defaults to `MaskImageValue::None_`).
    pub image: MaskImageValue,
    /// `<masking-mode>` component (defaults to `MatchSource`).
    pub mode: MaskModeValue,
    /// `<position>` component (defaults to `0% 0%`).
    pub position: BackgroundPositionValue,
    /// `<bg-size>` component (defaults to `auto`).
    pub size: BackgroundSizeValue,
    /// `<repeat-style>` component (defaults to `repeat`).
    pub repeat: BackgroundRepeatValue,
    /// `<mask-clip>` component (defaults to `border-box`).
    pub clip: MaskClipValue,
    /// `<mask-origin>` component (defaults to `border-box`).
    pub origin: MaskOriginValue,
    /// `<compositing-operator>` component (defaults to `add`).
    pub composite: MaskCompositeValue,
    /// Mask layers **below** the top layer (which rides the scalar
    /// fields above), ordered top-to-bottom. Empty for a single-layer
    /// `mask:` shorthand — the byte-stable fast path.
    pub layers: Vec<MaskLayerShorthand>,
}

/// One parsed lower layer of the `mask` shorthand (the top layer rides
/// [`MaskShorthand`]'s scalar fields). Issue 234.
///
/// Mirrors [`BackgroundLayerShorthand`] (Issue 441). Unlike
/// `background`, every component of `<mask-layer>` is per-layer — there
/// is no `mask` analogue of the final-layer-only `background-color` —
/// so this carries the full component set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaskLayerShorthand {
    /// `<mask-reference>` component.
    pub image: MaskImageValue,
    /// `<masking-mode>` component.
    pub mode: MaskModeValue,
    /// `<position>` component.
    pub position: BackgroundPositionValue,
    /// `<bg-size>` component.
    pub size: BackgroundSizeValue,
    /// `<repeat-style>` component.
    pub repeat: BackgroundRepeatValue,
    /// `<mask-clip>` component.
    pub clip: MaskClipValue,
    /// `<mask-origin>` component.
    pub origin: MaskOriginValue,
    /// `<compositing-operator>` component.
    pub composite: MaskCompositeValue,
}

/// CSS Filter Effects 1 §4 — `filter` declared value. Issue 241.
///
/// Grammar: `none | <filter-function-list>`, where the list is one or
/// more space-separated `<filter-function>` calls (CSS Filter Effects 1
/// §4.1). The initial value `none` parses to an empty `functions` vec
/// so a downstream consumer can short-circuit on the empty case without
/// a separate keyword sentinel. Non-inherited per §4.
///
/// v1 ships parser + cascade only. Pixel-level filters (`blur`,
/// `brightness`, `contrast`, `grayscale`, `hue-rotate`, `invert`,
/// `saturate`, `sepia`, `url(#svg-filter)`) cannot be emitted without
/// a rasteriser-side image pipeline, which is out of scope for v1; the
/// declared values still survive the cascade so a future emit pass can
/// pick them up without a stylesheet-side change. `drop-shadow(...)`
/// and `opacity(...)` overlap with the already-emitted `box-shadow` /
/// `opacity` Fragment surface and can be wired in a follow-up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilterValue {
    /// Parsed filter functions in source order. Empty list = `none`.
    pub functions: Vec<FilterFunction>,
}

/// CSS Filter Effects 1 §4.1 — one `<filter-function>`. Issue 241.
///
/// Numeric `<number-percent>` args are normalised at parse time onto a
/// `1.0`-is-neutral scalar so the cascade carries a single shape: a
/// percentage like `120%` lowers to `1.2`, `50%` to `0.5`, and bare
/// numbers (`brightness(1.5)`) pass through. `<angle>` args
/// (`hue-rotate`) lower to radians via the shared
/// [`parse_angle_to_radians`] helper. Lengths (`blur` radius,
/// `drop-shadow` offsets / blur) lower to points using the parser's
/// `expect_signed_length` helper followed by point conversion at
/// compute time.
#[derive(Clone, Debug, PartialEq)]
pub enum FilterFunction {
    /// `blur(<length>)` — Gaussian blur radius in points.
    Blur(f32),
    /// `brightness(<number-percent>)` — `1.0` = pass-through, `0.0` =
    /// black, `>1` = brighter.
    Brightness(f32),
    /// `contrast(<number-percent>)` — `1.0` = pass-through.
    Contrast(f32),
    /// `drop-shadow(<offset-x> <offset-y> <blur>? <color>?)` — offsets +
    /// optional blur radius in points; `color` carries the typed declared
    /// colour (defaults to `currentColor` per §4.1).
    DropShadow {
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        color: Color,
    },
    /// `grayscale(<number-percent>)` — `0.0` = pass-through, `1.0` =
    /// fully grey.
    Grayscale(f32),
    /// `hue-rotate(<angle>)` — angle in radians.
    HueRotate(f32),
    /// `invert(<number-percent>)` — `0.0` = pass-through, `1.0` =
    /// inverted.
    Invert(f32),
    /// `opacity(<number-percent>)` — `1.0` = pass-through, `0.0` =
    /// transparent. Distinct from the `opacity` property (which the
    /// cascade resolves separately); the spec composes both.
    Opacity(f32),
    /// `saturate(<number-percent>)` — `1.0` = pass-through.
    Saturate(f32),
    /// `sepia(<number-percent>)` — `0.0` = pass-through, `1.0` =
    /// fully sepia.
    Sepia(f32),
    /// `url(<svg-filter-ref>)` — SVG filter reference (CSS Filter
    /// Effects 1 §4.1). Stored verbatim; v1 has no SVG filter pipeline
    /// so the cascade carries the URL for a future emit pass.
    Url(String),
}

/// CSS Containment 2 §6 — `contain-intrinsic-size` per-axis resolved
/// value. Issue 237.
///
/// Grammar per axis: `none | <length> | auto && <length>` where the
/// `auto` keyword tells the UA to remember the last-rendered size for
/// the `content-visibility: auto` sub-tree. Parser + cascade only —
/// print PDF doesn't lazy-render, so the resolved value rides the
/// cascade as informational state.
///
/// The `<length>` payload is stored in points. The parser resolves the
/// absolute-print units (`px | pt | mm | cm | in | pc`) at parse time;
/// `em` / `rem` collapse to `None_` since the cascade-side font-size
/// context is not available to a parser-only consumer. A future
/// follow-up issue can plumb the length through `CssValue` if an
/// emit-side consumer materialises and authors lean on `em` /  `rem`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ContainIntrinsicAxis {
    /// `contain-intrinsic-*: none` (initial value, CSS Containment 2
    /// §6).
    #[default]
    None_,
    /// `contain-intrinsic-*: <length>` — fixed placeholder size in
    /// points (parser resolves all length units to pt).
    Length(f32),
    /// `contain-intrinsic-*: auto <length>` — UA may remember the
    /// last-rendered size; the `<length>` is the fallback placeholder.
    AutoLength(f32),
}

/// CSS Containment 2 §6 — `contain-intrinsic-size` shorthand pair.
/// Issue 237.
///
/// One declaration sets both axes; two declarations split into
/// `width`-axis then `height`-axis values per the 1-or-2-value rule
/// (CSS Values 4 §3.2). The cascade lowers to the two single-axis
/// computed fields.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContainIntrinsicSizeValue {
    pub width: ContainIntrinsicAxis,
    pub height: ContainIntrinsicAxis,
}

/// CSS Box 3 / CSS Display 3 §11 — `visibility` keyword.
///
/// Controls whether the box is painted; layout is unaffected (CSS Box 3
/// §11 — "Boxes with `visibility: hidden` still occupy their layout
/// space"). Distinct from `display: none`, which removes the element
/// from the flow tree entirely.
///
/// The cascade is inherited (CSS Display 3 §11). Descendants therefore
/// see `Hidden` by default once an ancestor hides itself; a descendant
/// may opt back in with its own `visibility: visible` declaration and
/// the per-box emit suppression naturally consults the descendant's
/// own computed value.
///
/// `Collapse` is the table-row/column-removal variant (CSS Tables 3
/// §11.2). For non-table elements the spec defines it as `Hidden`; v1
/// collapses both to the same suppression path (full row/column removal
/// from layout is out of scope).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VisibilityValue {
    /// `visibility: visible` (initial value) — paint the box and its
    /// descendants normally.
    #[default]
    Visible,
    /// `visibility: hidden` — suppress the box's own paint fragments
    /// (background, border, glyphs, image, shadow). Layout space is
    /// preserved; descendants that re-declare `visibility: visible`
    /// paint normally.
    Hidden,
    /// `visibility: collapse` — for table rows/columns the spec
    /// removes the band from layout; for every other element the spec
    /// defines this as `Hidden`. v1 treats the value as `Hidden`
    /// uniformly (no row/column removal yet).
    Collapse,
}

/// CSS Sizing 4 §5 — `aspect-ratio` computed value.
///
/// Grammar: `auto | <ratio> | auto && <ratio>` where `<ratio>` is
/// `<number> [/ <number>]?`. The cascade resolves the parsed grammar to
/// one of three discriminants:
///
/// * `Auto` — no constraint. Layout uses the box's natural sizing.
/// * `Ratio(f32)` — explicit width / height ratio. For non-replaced
///   elements taffy uses this to compute the missing axis when exactly
///   one of `width` / `height` is `auto`.
/// * `AutoRatio(f32)` — the `auto <ratio>` (or `<ratio> auto`) form.
///   For replaced elements (img) the natural intrinsic ratio wins; the
///   explicit ratio is the fallback when intrinsic isn't known. For
///   non-replaced elements this is observationally identical to
///   `Ratio(_)` (CSS Sizing 4 §5 — "For non-replaced elements the
///   auto keyword has no effect"). Issue 209.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AspectRatioValue {
    /// `aspect-ratio: auto` (initial value) — no ratio constraint.
    #[default]
    Auto,
    /// `aspect-ratio: <ratio>` — explicit width / height ratio in
    /// points. The parser pre-divides `<number> / <number>` so the
    /// stored value is the final float taffy consumes.
    Ratio(f32),
    /// `aspect-ratio: auto <ratio>` — natural ratio preferred,
    /// explicit ratio is the fallback. For non-replaced elements the
    /// taffy bridge treats this identically to [`Ratio`] (CSS Sizing 4
    /// §5).
    AutoRatio(f32),
}

/// CSS Position 3 §6.4 — `z-index` computed value.
///
/// Grammar: `auto | <integer>`. Initial value `Auto`; non-inherited.
/// Applies to positioned elements (`position != static`) and flex /
/// grid items. The integer determines paint order within the parent
/// stacking context — higher values paint later (on top); negatives
/// paint behind boxes with `auto` / `0`.
///
/// v1 lands the parser + cascade only — the page assembler still
/// emits fragments in document order. A follow-up issue will sort
/// per-page fragments by `(z-index, document-order)` to honour the
/// spec's stacking-context order at paint time. See the issue body
/// for the architectural rationale (the assembler currently has no
/// per-box stacking-context awareness, so a half-implementation would
/// risk wasm_parity drift on every fixture that mixes positioned
/// boxes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZIndexValue {
    /// `z-index: auto` (initial value) — element does NOT create a
    /// new stacking context. Per CSS Position 3 §6.4 this is
    /// equivalent to `z-index: 0` for paint ordering within the
    /// parent stacking context, but distinct because it does not
    /// promote the element to a stacking-context root.
    #[default]
    Auto,
    /// `z-index: <integer>` — explicit stacking order within the
    /// parent stacking context. Can be negative.
    Integer(i32),
}

/// CSS Multi-column 1 §6 — `column-span` keyword.
///
/// `None_` (the initial value) keeps the element in normal column
/// flow. `All` breaks the column flow: the element renders at the
/// containing block's full content width and the columns above /
/// below split around it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColumnSpanValue {
    /// `column-span: none` (initial value).
    #[default]
    None_,
    /// `column-span: all` — element spans every column.
    All,
}

/// CSS Multi-column 1 §3.2 — `column-fill` keyword.
///
/// `Balance` (the initial value per css-multicol-1) balances content
/// equally across the columns of the last fragment. `Auto` fills
/// columns sequentially — column 0 to its full height before column 1
/// begins. `balance-all` (balance even non-last fragments) is accepted
/// and folded into `Balance`; the engine never paginates a single
/// container's columns across multiple "last fragments" within one
/// batch, so the two are observationally identical here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColumnFillValue {
    /// `column-fill: balance` (initial value) — and `balance-all`.
    #[default]
    Balance,
    /// `column-fill: auto` — fill columns sequentially to the
    /// container's height before advancing to the next column.
    Auto,
}

/// CSS Transforms 1 §6 — `<transform-list>` parsed value. Stored as
/// an `Option` so the default `None` keeps the `transform: none` (and
/// no-transform-at-all) byte path byte-identical for fixtures that
/// don't declare the property.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransformList(pub Vec<TransformFunction>);

impl TransformList {
    /// `true` if the list is the identity (no functions). The page
    /// assembler short-circuits on this — no `q ... cm ... Q` wrap
    /// gets emitted, preserving the pre-Issue-192 byte stream for
    /// fixtures that don't declare a transform.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.0.is_empty()
    }
}

/// CSS Transforms 1 §3 — `transform-origin` parsed value. Issue 220.
///
/// Both axes carry a [`LengthValue`] (length OR percentage). A length
/// keeps the author's unit while parsing and is in `pt` once computed
/// (`em` against the element's own font-size, `rem` against the
/// root's). Percentages resolve against the box's border-box dimensions
/// (CSS Transforms 1 §3: "Percentage values for the X and Y axes refer
/// to the size of the reference box"). The initial value `50% 50%` keeps the
/// pre-Issue-220 emit path byte-identical for fixtures that don't
/// declare the property (the assembler already used the box centre).
///
/// The grammar accepts a third length token for the Z axis (CSS
/// Transforms 2 §6.1 — 3D `transform-origin`); the parser absorbs it
/// and the emit path ignores it (the engine is 2D).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformOrigin {
    pub x: LengthValue,
    pub y: LengthValue,
}

impl Default for TransformOrigin {
    fn default() -> Self {
        // Spec initial value: `50% 50%` (the box centre).
        Self {
            x: LengthValue::new(50.0, crate::css::value::LengthUnit::Percent),
            y: LengthValue::new(50.0, crate::css::value::LengthUnit::Percent),
        }
    }
}

/// CSS Transforms 2 §3.1 — individual `translate` property. Issue 220.
///
/// Equivalent to `transform: translate(x, y)`. Per spec the individual
/// properties compose with the `transform` shorthand as
/// `translate · rotate · scale · transform`; v1 collapses the
/// individuals into `style.transform` at the end of the cascade when
/// `transform` itself is identity, so the emit path needs no change.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TranslateValue {
    /// `translate: none` (initial value).
    #[default]
    None_,
    /// `translate: <length-percentage> <length-percentage>?`. Each
    /// component is carried and resolved like a
    /// [`TransformFunction::Translate`] component: lengths reach `pt` at
    /// compute time, percentages resolve against the element's own
    /// border box (width for X, height for Y) at page assembly.
    Values { x: LengthValue, y: LengthValue },
}

/// CSS Transforms 2 §3.2 — individual `rotate` property. Issue 220.
///
/// Equivalent to `transform: rotate(<angle>)`. The 3D form
/// (`rotate: x 45deg`, axis vector + angle) is parsed and the axis
/// component is ignored (the engine is 2D — every rotation collapses to
/// the z-axis rotation).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum RotateValue {
    /// `rotate: none` (initial value).
    #[default]
    None_,
    /// `rotate: <angle>` — radians (parser converts deg/rad/turn/grad).
    Angle(f32),
}

/// CSS Transforms 2 §3.3 — individual `scale` property. Issue 220.
///
/// Equivalent to `transform: scale(sx, sy)`. The 3D form accepts a
/// third value; the parser absorbs it and the emit path ignores it
/// (2D engine).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ScaleValue {
    /// `scale: none` (initial value).
    #[default]
    None_,
    /// `scale: <number> [<number> <number>?]?` — one value =
    /// uniform scale; two values = (sx, sy); three values = z is
    /// ignored.
    Values { x: f32, y: f32 },
}

/// CSS Fonts 4 §1.3 — `font-style` keyword.
///
/// `Italic` and `Oblique` both request a slanted variant of the
/// matched font; the spec distinguishes them so an author can prefer
/// the family's true italic face (typically a separately drawn cursive
/// design) over a programmatically slanted oblique. v1 treats both
/// keywords as a single "slanted" request — the font cache matches a
/// face with `font-style: italic` OR `font-style: oblique`
/// indistinguishably. The `oblique <angle>` form (CSS Fonts 4 §1.3
/// "slope") is deferred; the discrete keyword form lands first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FontStyleValue {
    /// `font-style: normal` (initial value).
    #[default]
    Normal,
    /// `font-style: italic` — request the family's italic face.
    Italic,
    /// `font-style: oblique [<angle>]` — request the family's oblique
    /// face. The optional payload is the angle in degrees (CSS Fonts 4
    /// §3.3) clamped to `[-90.0, 90.0]`; `None` means "no explicit
    /// angle declared" and the cascade uses the spec default 14°. The
    /// font cache treats this variant identically to `Italic` for
    /// face selection; per the engine's `font-synthesis: none` policy
    /// (Issue 171.A) we do NOT slant the regular face when neither
    /// italic nor oblique is available, but Issue 155's variable-font
    /// path feeds the resolved angle into the `slnt` axis at shape
    /// time when a variable face IS resolved.
    Oblique(Option<f32>),
}

impl FontStyleValue {
    /// Issue 155 — true when this style requests a slanted face
    /// (italic or any oblique form, with or without explicit angle).
    /// The font cache's narrow [`crate::layout::inline::FontStyle`]
    /// matcher collapses both kinds into `FontStyle::Italic`; this
    /// helper centralises the predicate so future widenings (e.g. a
    /// dedicated oblique slot) only need to touch one site.
    #[must_use]
    pub fn is_slanted(self) -> bool {
        matches!(self, Self::Italic | Self::Oblique(_))
    }
}

/// CSS Fonts 4 §1.5 — `font-stretch` resolved value (Issue 226).
///
/// Grammar: `normal | ultra-condensed | extra-condensed | condensed |
/// semi-condensed | semi-expanded | expanded | extra-expanded |
/// ultra-expanded | <percentage>`. The nine named keywords map to the
/// fixed percentages spelled out in CSS Fonts 4 §1.5
/// (`ultra-condensed` = 50% → `ultra-expanded` = 200%; `normal` = 100%).
/// The parser canonicalises every form to a percentage so the cascade
/// carries a single dispatch shape.
///
/// v1 records the resolved percentage on the computed style but the
/// font cache only ships a single-width face, so neither the layout
/// pass nor the PDF emit pass consults the field — every fixture
/// renders against the bundled `normal` face. A future variable-font
/// or multi-width-face follow-up can light up width selection without
/// a stylesheet-side change. Inherited per CSS Fonts 4 §1.5.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontStretchValue {
    /// Resolved width as a percentage. The named-keyword table covers
    /// `[50.0, 200.0]` per CSS Fonts 4 §1.5; author percentages are
    /// honoured verbatim and clamped non-negative at parse time.
    pub percentage: f32,
}

impl Default for FontStretchValue {
    fn default() -> Self {
        // Initial value `normal` = 100% (CSS Fonts 4 §1.5).
        Self { percentage: 100.0 }
    }
}

/// CSS Fonts 4 §6.5 — `font-kerning` keyword (Issue 226).
///
/// `Auto` (initial value) and `Normal` both let the engine apply
/// kerning (OpenType `kern` feature stays on). `None_` disables
/// kerning by forcing `kern=0` into the rustybuzz feature array; the
/// shaper's LAST-WINS precedence (Issue 84) means the explicit
/// disable beats the script-default `kern` entry the matrix would
/// otherwise emit for the run.
///
/// Inherited per CSS Fonts 4 §6.5.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum FontKerningValue {
    /// `auto` (initial value) — UA decides; the engine keeps kerning on.
    #[default]
    Auto,
    /// `normal` — kerning enabled (same effective behaviour as `auto`
    /// in this engine).
    Normal,
    /// `none` — kerning disabled; the inline shaper emits `kern=0`.
    None_,
}

/// CSS Fonts 4 §6.6 — `font-synthesis` resolved value (Issue 226).
///
/// Three sub-axes the UA may use to synthesise a missing face when the
/// font family doesn't ship the requested weight / style / small-caps
/// variant. Initial value is "all three on" per the spec
/// (`font-synthesis: weight style small-caps`).
///
/// v1 records the resolved booleans but the synthesis path itself
/// isn't currently wired — the font cache simply falls back to the
/// regular face when an italic / bold face is missing (DEVIATIONS
/// 171.A). Recording the typed value here means a future synthesis
/// pass can consult the field without a parser change.
///
/// Inherited per CSS Fonts 4 §6.6 ("Computed value: as specified").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSynthesisValue {
    /// Whether bold may be synthesised from a regular face when the
    /// family lacks a bold cut. Toggles via `font-synthesis-weight`.
    pub weight: bool,
    /// Whether italic may be synthesised by slanting a regular face
    /// when the family lacks an italic cut. Toggles via
    /// `font-synthesis-style`.
    pub style: bool,
    /// Whether small-caps glyphs may be synthesised when the family
    /// has no `smcp` lookup. Toggles via `font-synthesis-small-caps`.
    pub small_caps: bool,
}

impl Default for FontSynthesisValue {
    fn default() -> Self {
        // CSS Fonts 4 §6.6 — initial value enables synthesis on all
        // three axes.
        Self {
            weight: true,
            style: true,
            small_caps: true,
        }
    }
}

/// `flex-direction` keyword (CSS Flexbox 1 §5.1). Maps 1:1 onto taffy's
/// [`taffy::FlexDirection`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FlexDirectionValue {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

/// `flex-wrap` keyword (CSS Flexbox 1 §5.2). Maps 1:1 onto taffy's
/// [`taffy::FlexWrap`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FlexWrapValue {
    #[default]
    Nowrap,
    Wrap,
    WrapReverse,
}

/// `justify-content` / `align-content` keyword (CSS Box Alignment 3 §4 / §6).
///
/// taffy collapses `JustifyContent` into the same enum as `AlignContent`;
/// the engine keeps a shared keyword type for the same reason. `Stretch`
/// is valid for `align-content` only — the parser allows it on both
/// properties and the compute pass leaves the cascade decide; taffy
/// honours it on the cross-axis path naturally.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JustifyContentValue {
    #[default]
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

/// Declared `column-count` value (CSS Multi-column Layout 1 §3.1).
///
/// `auto` is the initial value — no multi-column layout is performed
/// (Issue 37's assembler treats it as a single-column block, the same
/// behaviour as on every other element). `Count(n)` requests `n` equal-
/// width columns inside the block's content box. Phase 2 clamps `n` to
/// the range `1..=32` at parse time — `column-count: 1` is a legal
/// no-op (CSS §3.1) and the upper bound is a defensive cap against
/// hostile stylesheets; the spec itself imposes no hard maximum.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColumnCountValue {
    /// `auto` — no multi-column layout; the box flows as a single column.
    #[default]
    Auto,
    /// `<integer>` — number of columns; clamped to `1..=32` at parse time.
    Count(u32),
}

/// `border-collapse` keyword (CSS 2.1 §17.6). Issue 38 parses the
/// keyword and records it on the cascade so author rules cascade through
/// the source-order machinery; the basic table layout (Issue 39) honours
/// `Separate` (the initial value — every cell paints its own borders
/// with `border-spacing` between them) and treats `Collapse` as a TODO
/// (collapsed-border resolution is Phase 3 work).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderCollapseValue {
    /// `border-collapse: separate` (initial value) — adjacent cell
    /// borders are kept separate, with `border-spacing` between them.
    #[default]
    Separate,
    /// `border-collapse: collapse` — adjacent cell borders share a single
    /// painted edge. Phase 2 parses the value but the basic table layout
    /// (Issue 39) does not implement the collapsing resolution algorithm;
    /// Phase 3 will.
    Collapse,
}

/// `caption-side` keyword (CSS 2.1 §17.4.1). Drives where the
/// `<caption>` box sits relative to the table body.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaptionSideValue {
    /// `caption-side: top` (initial value) — caption above the table.
    #[default]
    Top,
    /// `caption-side: bottom` — caption below the table.
    Bottom,
}

/// `empty-cells` keyword (CSS 2.1 §17.6.1.1). When `Hide`, an empty
/// table cell paints no borders or background (only meaningful in the
/// `border-collapse: separate` mode).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EmptyCellsValue {
    /// `empty-cells: show` (initial value) — empty cells paint normally.
    #[default]
    Show,
    /// `empty-cells: hide` — empty cells render no borders / background.
    Hide,
}

/// `float` keyword (CSS 2.1 §9.5 + CSS GCPM 3 §3 — Issue 56 / Issue 57
/// / Issue 112).
///
/// Phase 5 ships six values:
///
/// * `none` (the initial value — element flows normally).
/// * `left` / `right` (Issue 57 — figure-float). Removes the element
///   from normal block flow and positions it against the left or right
///   margin of its containing block; subsequent inline lines wrap
///   around the float's vertical extent via a per-line exclusion-zone
///   narrowing.
/// * `footnote` (CSS GCPM 3 §3 — Issue 56) — the element is removed
///   from inline flow at its source position and placed at the bottom
///   of the page where its originating `::footnote-call` was laid out.
/// * `inline-start` / `inline-end` (CSS Logical Properties 1 §3 —
///   Issue 112). Logical-direction floats. The parser preserves the
///   declared variant on the cascaded `Property::Float`; the compute
///   pass' `fixup_logical_floats` resolver collapses each variant to
///   either [`Self::Left`] or [`Self::Right`] using the element's own
///   resolved `writing-mode` + `direction` so layout / page-assemble
///   never see a logical variant. The mapping is:
///   - `horizontal-tb` + `direction: ltr` →
///     `inline-start` = `Left`, `inline-end` = `Right`.
///   - `horizontal-tb` + `direction: rtl` → swap.
///   - `vertical-rl` / `vertical-lr` → both resolve to `Left` for the
///     start and `Right` for the end as a Phase 5 placeholder: the PDF
///     emit pass does not yet rotate sub-page regions (DEVIATIONS
///     111.A) so the logical-to-physical mapping for vertical writing
///     modes is honoured only for the property surface. See the
///     `fixup_logical_floats` function in
///     [`mod@crate::computed::compute`] for the exact resolution
///     table.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FloatValue {
    /// `float: none` (initial value) — element flows normally.
    #[default]
    None_,
    /// `float: left` — Issue 57. Removes the element from normal flow
    /// and positions it against the left margin of its containing
    /// block. Subsequent inline lines whose y-range overlaps the
    /// float's vertical extent narrow on the left.
    Left,
    /// `float: right` — Issue 57. Mirror image of [`Self::Left`].
    Right,
    /// `float: footnote` — CSS GCPM 3 §3 named-flow. Removes the
    /// element from inline flow at its source position; a synthetic
    /// `::footnote-call` is inserted at the source position carrying
    /// the auto-incremented `footnote` counter, and the element's
    /// content (prefixed by `::footnote-marker`) is rendered at the
    /// bottom of the page where the call was placed.
    Footnote,
    /// `float: inline-start` — CSS Logical Properties 1 §3 (Issue 112,
    /// closes DEVIATIONS 57.4). Author-side keyword resolved to a
    /// physical [`Self::Left`] / [`Self::Right`] by the compute pass'
    /// logical-float fixup, which consults the element's own resolved
    /// `writing-mode` + `direction`. Layout / page-assemble never see
    /// this variant — the fixup runs after the second cascade pass and
    /// before the computed style leaves the compute boundary.
    InlineStart,
    /// `float: inline-end` — CSS Logical Properties 1 §3 (Issue 112,
    /// closes DEVIATIONS 57.4). Mirror image of [`Self::InlineStart`].
    InlineEnd,
}

/// `clear` keyword (CSS 2.1 §9.5.2 + CSS Logical Properties 1 §3.1 —
/// Issue 57 + Issue 137).
///
/// Controls whether a block must start below all preceding floats on
/// the named side(s) of its containing block. Phase 3 ships the four
/// physical spec values; Issue 137 widens the surface with the two
/// logical-direction variants ([`Self::InlineStart`] /
/// [`Self::InlineEnd`]) mirroring [`FloatValue::InlineStart`] /
/// [`FloatValue::InlineEnd`]. The logical variants are resolved at the
/// tail of the compute pass by `fixup_logical_clears` (in
/// [`mod@crate::computed::compute`]) to a physical
/// [`Self::Left`] / [`Self::Right`] using the element's own resolved
/// `writing-mode` + `direction`; the page assembler only ever sees the
/// four physical values (or [`Self::None_`]).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClearValue {
    /// `clear: none` (initial value) — no clearance constraint.
    #[default]
    None_,
    /// `clear: left` — start at or below the bottom of every preceding
    /// `float: left` element in the same block formatting context.
    Left,
    /// `clear: right` — start at or below the bottom of every preceding
    /// `float: right` element in the same block formatting context.
    Right,
    /// `clear: both` — both [`Self::Left`] and [`Self::Right`].
    Both,
    /// `clear: inline-start` — CSS Logical Properties 1 §3.1 (Issue 137,
    /// closes DEVIATIONS 57.4 follow-up). Author-side keyword resolved
    /// to a physical [`Self::Left`] / [`Self::Right`] by the compute
    /// pass' logical-clear fixup, which consults the element's own
    /// resolved `writing-mode` + `direction`. The page assembler never
    /// sees this variant — the fixup runs after the second cascade pass
    /// and before the computed style leaves the compute boundary.
    InlineStart,
    /// `clear: inline-end` — CSS Logical Properties 1 §3.1 (Issue 137,
    /// closes DEVIATIONS 57.4 follow-up). Mirror image of
    /// [`Self::InlineStart`].
    InlineEnd,
}

/// `shape-outside` value (CSS Shapes 1 §3 — Issue 110, closes deviation 93.A).
///
/// Drives the per-line wrap geometry when an inline line intersects a
/// `float: left | right` element's vertical extent. The Phase 4 narrow-
/// ing path (Issue 93) treated every float's wrap contour as its axis-
/// aligned border box; Issue 110 lets authors substitute a basic shape
/// (`inset()`, `circle()`, `polygon()`) so text wraps around a circular
/// or polygonal silhouette instead of a rectangle.
///
/// Phase 5 ships three basic shapes:
///
/// * `inset(<length>)` — collapses to an axis-aligned rectangle inset
///   uniformly on all four sides from the float's border box.
/// * `circle(<radius> at <cx> <cy>)` — circular contour centered at the
///   declared `(cx, cy)` (lengths in points, defaulted to the float's
///   half-extent when `at` is omitted).
/// * `polygon([<x> <y>]*)` — explicit polygon vertices in points;
///   per-line intersection scans the edges and reports the leftmost +
///   rightmost crossing for the line's y-range.
///
/// `shape-outside: <image>` (silhouette extraction from an alpha mask)
/// is Phase 6 — the grammar parses-but-collapses to `None` today, no
/// implementation work needed.
///
/// All length values resolve to absolute points at parse time; the
/// `<position>` token in `circle()` is a Phase 5 simplification (CSS
/// Shapes 1 §3.5 declares the full `<position>` grammar). Authors who
/// supply only a radius get the float's center as the implicit center.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ShapeOutside {
    /// `shape-outside: none` (initial value) — wrap contour is the
    /// float's axis-aligned border box (the pre-Issue-110 behaviour).
    #[default]
    None,
    /// `shape-outside: inset(<length>)` — uniform inset (CSS Shapes 1
    /// §3.4). The carried `f32` is the inset distance in points; a
    /// non-zero value shrinks the wrap rectangle on all four sides.
    Inset(f32),
    /// `shape-outside: circle(<radius> at <cx> <cy>)` — circular contour
    /// (CSS Shapes 1 §3.5). `r` is the radius in points; `(cx, cy)` is
    /// the center expressed in the float's local content-box
    /// coordinates (origin = border-box top-left). When the author
    /// omits `at`, the parser fills in the float's geometric center
    /// post-layout via the `None` sentinels carried as `cx = f32::NAN`
    /// / `cy = f32::NAN`.
    Circle { r: f32, cx: f32, cy: f32 },
    /// `shape-outside: polygon([<x> <y>]+)` — explicit polygon vertices
    /// (CSS Shapes 1 §3.6). Vertices live in the float's local content-
    /// box coordinates; the per-line intersection scans every edge and
    /// reports the leftmost + rightmost crossing for the line's y-range.
    Polygon(Vec<(f32, f32)>),
}

/// `flow-into` keyword (CSS GCPM 3 §6 — Issue 109).
///
/// Reroutes an element from normal flow into a named region. Phase 5
/// ships exactly two values: the initial `none` and `endnotes` (which
/// routes the element to the document-scoped `@endnotes` section, laid
/// out as a new block after all body content + footnotes).
///
/// This is the strategy-notes-preferred surface over a hypothetical
/// `float: endnote` keyword — `flow-into` is CSS GCPM 3's canonical
/// generalisation of named-flow routing and the names this engine
/// supports for endnote routing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FlowIntoValue {
    /// `flow-into: none` (initial value) — element renders inline /
    /// block in its source position. Every WASM-parity baseline
    /// fixture hits this branch and the produced PDF bytes stay
    /// byte-identical to the pre-Issue-109 baseline.
    #[default]
    None_,
    /// `flow-into: endnotes` — Issue 109. Removes the element from
    /// normal flow; the box-tree builder collects the element's
    /// content into [`crate::box_tree::EndnoteEntry`] for the
    /// page-flow loop to render at the end of the document. A
    /// document-scoped `endnote` counter (separate from `footnote`)
    /// drives the synthetic marker prepended to each entry's body.
    Endnotes,
}

/// `bookmark-level` resolved value (CSS GCPM 4 §6.1 — Issue 240).
///
/// Drives the PDF outline tree hierarchy: `Integer(1)` is a top-level
/// bookmark, `Integer(2)` nests under the most recent level-1, and so
/// on. `None_` (initial value) excludes the element from the outline
/// entirely. Parser + cascade only in v1 — outline emission is a
/// post-layout pass over the box tree that has not landed yet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BookmarkLevelValue {
    /// `bookmark-level: none` (initial value, CSS GCPM 4 §6.1). The
    /// element contributes no outline node even if a label is set.
    #[default]
    None_,
    /// `bookmark-level: <integer>` — 1-based outline depth. Stored as
    /// `u8` because deeper-than-255 nesting is unreachable in practice
    /// and the spec doesn't require it; the parser clamps `> 255` to
    /// `255` rather than rejecting the declaration.
    Integer(u8),
}

/// `bookmark-state` resolved value (CSS GCPM 4 §6.1 — Issue 240).
///
/// Initial expansion state of the outline node in the PDF viewer.
/// Parser + cascade only in v1.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BookmarkStateValue {
    /// `bookmark-state: open` (initial value, CSS GCPM 4 §6.1). The
    /// outline node is expanded in the viewer; descendants are visible.
    #[default]
    Open,
    /// `bookmark-state: closed`. The outline node is collapsed; the
    /// viewer hides its descendants until the user expands it.
    Closed,
}

/// `running` resolved value (CSS GCPM 4 §8 — Issue 240).
///
/// Marks an element as the source for a named running header / footer.
/// A margin-box `content: element(<name>)` references this element by
/// name. `None_` is the initial value (element renders in normal
/// flow). Parser + cascade only in v1 — the margin-box pipeline already
/// has a separate `position: running(<name>)` surface and the two
/// converge to the same shape; wiring both into the same resolution
/// pass is a follow-up.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum RunningValue {
    /// `running: none` (initial value, CSS GCPM 4 §8). Element renders
    /// in normal flow.
    #[default]
    None_,
    /// `running: <custom-ident>`. The element is pulled out of normal
    /// flow and stored under `<custom-ident>` for resolution by
    /// `element(<custom-ident>)` references inside margin boxes.
    Name(String),
}

/// Pre-expanded per-side `border` shorthand (Issue 61 — CSS 2.1 §8.5
/// `border-top` / `border-right` / `border-bottom` / `border-left` and
/// the four-sided `border` itself).
///
/// CSS 2.1 §8.5.4 — "The 'border' shorthand property sets the same
/// width, color, and style for all four borders of a box." We use the
/// **same shape** for the four-sided `border` and the per-side
/// variants; the parser emits `BorderShorthand` with whichever
/// components the author supplied (omitted components are `None`).
///
/// Components:
///   * `width` — `<length>` or one of the four width keywords
///     (`thin = 1pt`, `medium = 3pt`, `thick = 5pt`). Initial value is
///     `medium` (3pt) per CSS Backgrounds 3 §3.5. Absent in the
///     shorthand means "reset to initial".
///   * `style` — `none | hidden | dotted | dashed | solid | double |
///     groove | ridge | inset | outset`. Initial value is `none`.
///   * `color` — `<color>` (we don't yet support `currentColor`).
///     Initial value is the cascaded `color` per Backgrounds 3 §3.5
///     `currentColor` semantics; the compute pass folds the cascaded
///     `color` in when the shorthand omits this component.
///
/// Issue 61 needs the per-side variants to test §17.6.2.1 conflict
/// resolution (a cell may set `border-bottom: 2pt solid red` only).
///
/// Issue 98 (closes DEVIATIONS 73.C) — `color` widened from `Option<Rgb>`
/// to `Option<crate::css::value::Color>` so the typed declaration
/// (`cmyk(...)` / `device-cmyk(...)` / `color(--name …)`) survives the
/// shorthand parse boundary verbatim. `Color::Named` / `Color::Spot`
/// carry owned `String`s, so `BorderShorthand` is no longer `Copy`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BorderShorthand {
    /// Declared width. `None` = reset to initial (medium = 3pt). The
    /// parser stores either a length value or a pre-resolved point
    /// quantity from a named width keyword; the compute pass resolves
    /// to points.
    pub width: Option<LengthValue>,
    /// Declared style. `None` = reset to initial (`none`).
    pub style: Option<BorderStyleValue>,
    /// Declared colour. `None` = reset to initial (`currentColor`, i.e.
    /// the cascaded `color`). Typed [`crate::css::value::Color`]
    /// since Issue 98.
    pub color: Option<crate::css::value::Color>,
}

/// Pre-expanded `outline` shorthand (Issue 208 — CSS UI 4 §3).
///
/// CSS UI 4 §3 grammar: `<outline-color> || <outline-style> ||
/// <outline-width>` — three optional components in any order, mirroring
/// the `border` shorthand. `outline-offset` is the **only** outline
/// longhand the shorthand does NOT touch (per §3 the shorthand resets
/// `outline-offset` to its initial `0`, exactly like other shorthands
/// in CSS Cascade 4 §3.4.3, but the OFFSET is not part of the
/// shorthand's value grammar).
///
/// `None` on a sub-field carries "shorthand omitted this component";
/// the apply pass resets the corresponding longhand to its initial
/// value (CSS Cascade 4 §3.4.3 — a shorthand always resets every
/// longhand it covers). Component shape mirrors [`BorderShorthand`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutlineShorthand {
    /// Declared width — `<length>` or named width (`thin = 1pt`,
    /// `medium = 3pt`, `thick = 5pt` per CSS 2.1 §8.5.1). `None`
    /// resets to the initial value (`medium`).
    pub width: Option<LengthValue>,
    /// Declared style — same keyword set as `border-style`. `None`
    /// resets to the initial value (`None`).
    pub style: Option<BorderStyleValue>,
    /// Declared colour. `None` resets to `currentColor`. v1 collapses
    /// `invert` to the cascaded `color` at apply time (see
    /// [`crate::computed::style::ComputedOutline::color`]).
    pub color: Option<crate::css::value::Color>,
}

/// `list-style-type` value (CSS Lists 3 §3.3 — Issue 218).
///
/// The eleven enumerated counter-style keywords this engine recognises
/// plus two open variants for richer values: `<string>` (CSS Lists 3 §3.3
/// permits a literal string as the marker) and a `Custom` variant that
/// carries any other unrecognised `<custom-ident>` (open-set per the
/// CSS Counter Styles 3 `@counter-style` mechanism — v1 doesn't resolve
/// these to a numbering algorithm but preserves the declared identifier
/// so a future `@counter-style` registry can hook in without a parser
/// change).
///
/// v1 ships parser + cascade only — the page-assembler marker emit is
/// deferred (see the issue commit body) so that the wasm_parity
/// `nested_list_counters` fixture stays byte-identical against the
/// pre-Issue-218 baseline.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ListStyleTypeValue {
    /// CSS Lists 3 §3.3 — `none` suppresses the marker entirely.
    None_,
    /// CSS Lists 3 §3.3 — initial value; renders as U+2022 BULLET.
    #[default]
    Disc,
    /// Renders as U+25CB WHITE CIRCLE.
    Circle,
    /// Renders as U+25AA BLACK SMALL SQUARE.
    Square,
    /// `1, 2, 3, …` (CSS Counter Styles 3 §6.1).
    Decimal,
    /// `01, 02, …, 09, 10, …` (CSS Counter Styles 3 §6.1 — pads with
    /// a leading zero up through 9).
    DecimalLeadingZero,
    /// `i, ii, iii, iv, v, …`. Range 1..=3999 per the standard
    /// Roman-numeral algorithm.
    LowerRoman,
    /// `I, II, III, IV, V, …`. Same range constraint as
    /// [`Self::LowerRoman`].
    UpperRoman,
    /// `α, β, γ, …` (CSS Counter Styles 3 §6.2).
    LowerGreek,
    /// `a, b, c, …, z, aa, ab, …`.
    LowerAlpha,
    /// `A, B, C, …, Z, AA, AB, …`.
    UpperAlpha,
    /// CSS Lists 3 §3.3 — literal `<string>` marker. Carries the
    /// unescaped string verbatim.
    String(String),
    /// Unrecognised `<custom-ident>` (CSS Counter Styles 3 — any
    /// `@counter-style` name the engine hasn't enumerated). Carries
    /// the source ident lower-cased.
    Custom(String),
}

/// `list-style-position` value (CSS Lists 3 §3.2 — Issue 218).
///
/// Initial value [`Self::Outside`] per §3.2 — the marker is painted
/// outside the principal block box, in the margin/padding area to the
/// left of the content edge (LTR / horizontal writing mode).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ListStylePositionValue {
    /// CSS Lists 3 §3.2 — marker outside the principal block box.
    #[default]
    Outside,
    /// CSS Lists 3 §3.2 — marker inline at the start of the first
    /// line of the principal block box's content.
    Inside,
}

/// `list-style-image` value (CSS Lists 3 §3.1 — Issue 218).
///
/// Initial value [`Self::None_`] per §3.1. When set, the image takes
/// precedence over `list-style-type` (the type value still cascades
/// through and acts as a fallback if the image fails to load — wired
/// by a future emit-side follow-up; v1 stores both values verbatim).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ListStyleImageValue {
    /// CSS Lists 3 §3.1 initial value — no marker image.
    #[default]
    None_,
    /// `url(...)` reference, captured verbatim; the asset resolver
    /// will be consulted at emit time once the marker-paint path lands.
    Url(String),
}

/// Pre-expanded `list-style` shorthand (CSS Lists 3 §3.4 — Issue 218).
///
/// Grammar: `<list-style-type> || <list-style-position> ||
/// <list-style-image>` — three optional components in any order. The
/// shorthand parser walks tokens classifying each as type / position /
/// image; CSS-wide keywords collapse to a default-init shorthand (the
/// apply pass resets each longhand to its initial value per CSS Cascade
/// 4 §3.4.3). The single-keyword `none` form is shorthand for "image:
/// none, type: none" (§3.4) — captured by setting both `type` to
/// `Some(None_)` and `image` to `Some(None_)`.
///
/// Component shape mirrors [`OutlineShorthand`] — `None` on a sub-field
/// carries "shorthand omitted this component"; the apply pass resets
/// the corresponding longhand to its initial value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListStyleShorthand {
    /// Declared `<list-style-type>`. `None` resets to the initial value
    /// (`Disc`).
    pub list_type: Option<ListStyleTypeValue>,
    /// Declared `<list-style-position>`. `None` resets to the initial
    /// value (`Outside`).
    pub position: Option<ListStylePositionValue>,
    /// Declared `<list-style-image>`. `None` resets to the initial
    /// value (`None_`).
    pub image: Option<ListStyleImageValue>,
}

/// Issue 228 — `border-image-source` value (CSS Backgrounds 4 §6.1).
///
/// Grammar: `none | <image>`. The spec admits the full `<image>`
/// production (URLs, gradients, `image()` references); v1 lands the
/// `url(...)` form only — gradient sources would require a paint
/// surface the 9-slice emit doesn't yet provide, and `none` is the
/// initial value. Authors using a gradient parse cleanly via the
/// `Property::Unknown` fallback path; the typed variant survives the
/// cascade so a future emit pass can light up gradient slicing without
/// a parser break.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum BorderImageSourceValue {
    /// `border-image-source: none` (initial value, §6.1). The renderer
    /// short-circuits past the 9-slice path entirely.
    #[default]
    None_,
    /// `url(...)` reference, captured verbatim. The asset resolver +
    /// 9-slice emit are deferred — v1 records the source string but
    /// the page assembler does not consume it.
    Url(String),
}

/// Issue 228 — `border-image-slice` value (CSS Backgrounds 4 §6.2).
///
/// Grammar: `[<number-percentage>{1,4} && fill?]`. The four offsets
/// (top / right / bottom / left) define the slice lines that carve
/// the source image into the nine 9-slice regions; `fill` keeps the
/// centre region instead of dropping it.
///
/// Per §6.2 a bare `<number>` is interpreted in **pixels of the source
/// image** (NOT CSS pixels) and a `<percentage>` resolves against the
/// source image's intrinsic dimensions — both must therefore wait
/// for the source image's dimensions before they can be resolved to a
/// concrete pixel offset. v1 carries the declared raw value plus a
/// per-side `is_percent` flag; the emit pass (deferred) consumes the
/// pair when it knows the source image.
///
/// Initial value `100%` on every side per §6.2 — the slice lines sit
/// exactly on the image's outer edges, which would leave every edge
/// region zero-width. The `fill` flag defaults to `false`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderImageSliceValue {
    /// Top slice offset. Raw value; consult `is_percent[0]` to learn
    /// whether to interpret as `%` of the source height or as source
    /// pixels.
    pub top: f32,
    /// Right slice offset (source width / pixels).
    pub right: f32,
    /// Bottom slice offset (source height / pixels).
    pub bottom: f32,
    /// Left slice offset (source width / pixels).
    pub left: f32,
    /// Per-side flag: `true` = percentage, `false` = raw number (source
    /// pixels). Order matches `[top, right, bottom, left]`.
    pub is_percent: [bool; 4],
    /// CSS Backgrounds 4 §6.2 — when `true`, the 9-slice centre region
    /// is painted as a stretched background; when `false` (the initial
    /// value) the centre is dropped.
    pub fill: bool,
}

impl Default for BorderImageSliceValue {
    fn default() -> Self {
        // CSS Backgrounds 4 §6.2 — initial value is `100%` on every
        // side, no `fill`. Every side flagged as percentage.
        Self {
            top: 100.0,
            right: 100.0,
            bottom: 100.0,
            left: 100.0,
            is_percent: [true; 4],
            fill: false,
        }
    }
}

/// Issue 228 — one component of [`BorderImageWidthValue`]
/// (CSS Backgrounds 4 §6.3).
///
/// Grammar: `<length-percentage> | <number> | auto`. The three forms
/// have distinct resolution rules:
///
/// * `Auto` — use the corresponding [`BorderImageSliceValue`] offset
///   (interpreted as source-pixel length) as the rendered border-image
///   width.
/// * `Length(<length-percentage>)` — resolved to points at compute time
///   (`em` / `rem` against the cascaded font-size; `%` against the
///   border-box dimension of the corresponding axis).
/// * `Number(<number>)` — multiple of the corresponding
///   `border-*-width` longhand. e.g. `border-image-width: 2` on an
///   element with `border-top-width: 3pt` paints a 6pt-wide
///   border-image strip on the top edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorderImageEdge {
    /// `border-image-width: auto` (§6.3) — defer to the
    /// `border-image-slice` offset on the same edge.
    Auto,
    /// `<length-percentage>` form — carried as a [`LengthValue`] so
    /// the compute pass resolves `em` / `%` / `rem` alongside every
    /// other length on the cascade.
    Length(LengthValue),
    /// `<number>` form — multiple of the corresponding
    /// `border-*-width`. The carried `f32` is non-negative (clamped at
    /// parse time per §6.3).
    Number(f32),
}

impl Default for BorderImageEdge {
    fn default() -> Self {
        // §6.3 — initial value `1` (one times the corresponding
        // border-width). We encode this as `Number(1.0)` so the
        // initial value flows uniformly through the resolve path.
        Self::Number(1.0)
    }
}

/// Issue 228 — `border-image-width` value (CSS Backgrounds 4 §6.3).
///
/// Grammar: `[<length-percentage> | <number> | auto]{1,4}`. The 1-/2-/
/// 3-/4-value expansion follows the same edge-mirroring rule as
/// `margin` / `padding`: 1 → all four, 2 → top=bottom, right=left, 3
/// → top, right=left, bottom, 4 → top, right, bottom, left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderImageWidthValue {
    pub top: BorderImageEdge,
    pub right: BorderImageEdge,
    pub bottom: BorderImageEdge,
    pub left: BorderImageEdge,
}

/// Issue 228 — one component of [`BorderImageOutsetValue`]
/// (CSS Backgrounds 4 §6.4).
///
/// Grammar: `<length> | <number>`. Unlike `border-image-width` the
/// outset does NOT accept the `auto` keyword and does NOT accept
/// percentages (§6.4). A bare `<number>` is interpreted as a multiple
/// of the corresponding `border-*-width`, mirroring
/// [`BorderImageEdge::Number`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorderImageEdgeOutset {
    /// `<length>` form — carried as a [`LengthValue`] (no percentage).
    Length(LengthValue),
    /// `<number>` form — multiple of the corresponding
    /// `border-*-width`. Clamped non-negative at parse time per §6.4.
    Number(f32),
}

impl Default for BorderImageEdgeOutset {
    fn default() -> Self {
        // §6.4 — initial value `0`. Stored as `Number(0.0)` so the
        // multiplier path resolves to zero regardless of border-width.
        Self::Number(0.0)
    }
}

/// Issue 228 — `border-image-outset` value (CSS Backgrounds 4 §6.4).
///
/// Grammar: `[<length> | <number>]{1,4}`. Same 1-/2-/3-/4-value
/// expansion as [`BorderImageWidthValue`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderImageOutsetValue {
    pub top: BorderImageEdgeOutset,
    pub right: BorderImageEdgeOutset,
    pub bottom: BorderImageEdgeOutset,
    pub left: BorderImageEdgeOutset,
}

/// Issue 228 — `border-image-repeat` mode keyword (CSS Backgrounds 4
/// §6.5).
///
/// Controls how an edge slice fills the rendered edge area:
///
/// * `Stretch` (initial value) — scale the slice to span the edge.
/// * `Repeat` — tile the slice, clipping any partial tile at the edges.
/// * `Round` — tile, scaling the slice so an integer number of tiles
///   fits exactly.
/// * `Space` — tile with even gaps distributed between tiles so no
///   clipping occurs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderImageRepeatMode {
    /// `stretch` (initial value, §6.5).
    #[default]
    Stretch,
    /// `repeat` — tile, clip overflow.
    Repeat,
    /// `round` — tile, scale to integer count.
    Round,
    /// `space` — tile, distribute even gaps.
    Space,
}

/// Issue 228 — `border-image-repeat` value (CSS Backgrounds 4 §6.5).
///
/// Grammar: `[stretch | repeat | round | space]{1,2}`. One value
/// applies to both axes; two values are `<horizontal> <vertical>`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BorderImageRepeatValue {
    /// Horizontal repeat mode (top + bottom edges).
    pub horizontal: BorderImageRepeatMode,
    /// Vertical repeat mode (left + right edges).
    pub vertical: BorderImageRepeatMode,
}

/// Issue 228 — pre-expanded `border-image` shorthand
/// (CSS Backgrounds 4 §6).
///
/// Grammar: `<'border-image-source'> || <'border-image-slice'>
///           [ / <'border-image-width'> |
///             / <'border-image-width'>? / <'border-image-outset'> ]?
///           || <'border-image-repeat'>`
///
/// The most complex shorthand in CSS. Tokens are divided into up to
/// three slash-separated groups: `slice [/ width [/ outset]]`. The
/// `source` and `repeat` components may appear anywhere outside the
/// slash chain (they're combined via `||`, not `&&`).
///
/// `None` on a sub-field carries "shorthand omitted this component";
/// the apply pass resets the corresponding longhand to its initial
/// value (CSS Cascade 4 §3.4.3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BorderImageShorthand {
    /// Declared `border-image-source`. `None` resets to initial
    /// `BorderImageSourceValue::None_`.
    pub source: Option<BorderImageSourceValue>,
    /// Declared `border-image-slice`. `None` resets to initial `100%`
    /// on every side.
    pub slice: Option<BorderImageSliceValue>,
    /// Declared `border-image-width`. `None` resets to initial `1`
    /// on every side.
    pub width: Option<BorderImageWidthValue>,
    /// Declared `border-image-outset`. `None` resets to initial `0`
    /// on every side.
    pub outset: Option<BorderImageOutsetValue>,
    /// Declared `border-image-repeat`. `None` resets to initial
    /// `stretch` on both axes.
    pub repeat: Option<BorderImageRepeatValue>,
}

/// Pre-expanded 2-value logical shorthand payload (Issue 216 — CSS
/// Logical Properties 1 §4). Carries the declared `start` / `end`
/// values for the block- or inline-axis pair (e.g. `margin-block: 1pt
/// 2pt` → `LogicalPair { start: 1pt, end: 2pt }`). 1-value form
/// duplicates the single value into both fields per §4 — same
/// shorthand-expansion rule as `padding: 5pt`.
///
/// v1 hardcodes the `writing-mode: horizontal-tb; direction: ltr`
/// mapping: `block-start → top`, `block-end → bottom`,
/// `inline-start → left`, `inline-end → right`. Dynamic resolution
/// against a per-element `writing-mode` / `direction` is a future
/// follow-up; until then, source declarations targeting the other
/// writing modes will land on the wrong physical edges. See the
/// parser dispatch comment near `"margin-block"`.
#[derive(Clone, Debug, PartialEq)]
pub struct LogicalPair {
    /// Block-start / inline-start edge value.
    pub start: CssValue,
    /// Block-end / inline-end edge value.
    pub end: CssValue,
}

/// Pre-expanded `inset` shorthand (Issue 216 — CSS Logical Properties
/// 1 §6.2). Author writes 1 / 2 / 3 / 4 `<length | percentage | auto>`
/// values, parsed per the same 1/2/3/4 expansion rule as
/// `margin` / `padding`: 1 → all four, 2 → top=bottom, right=left,
/// 3 → top, right=left, bottom, 4 → top, right, bottom, left. The
/// cascade writes `inset_top` / `inset_right` / `inset_bottom` /
/// `inset_left` (Issue 183 storage).
#[derive(Clone, Debug, PartialEq)]
pub struct InsetShorthand {
    pub top: CssValue,
    pub right: CssValue,
    pub bottom: CssValue,
    pub left: CssValue,
}

/// Wire-level border style value — mirrors
/// [`crate::computed::style::BorderStyle`] for use inside the
/// `Property` enum, which lives in the parser tree (a layer below the
/// computed-style types).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderStyleValue {
    /// Initial value.
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Hidden,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// Pre-expanded `background` shorthand (Issue 43 — CSS Backgrounds 3
/// §3.10).
///
/// Author writes e.g. `background: url(logo.png) no-repeat center /
/// cover #fff;`; the parser expands this into the longhand values
/// here. `None` on a field means "shorthand didn't mention this
/// longhand; reset to initial" (CSS Cascade 4 §3.4.3 — the shorthand
/// always resets every longhand it covers, even when omitted). The
/// computed style writes whichever fields the parser populated; the
/// cascade's later longhand declarations (`background-size: cover`)
/// then overwrite individual fields as usual.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundShorthand {
    /// `<image>` `url()` token of the **top** (first-listed) layer, or
    /// `None` for `none` / omitted. Issue 441 keeps this scalar field as
    /// the single-layer fast path; lower layers ride [`Self::layers`].
    pub image: Option<String>,
    /// Issue 441 — `<gradient>` `<image>` of the top layer (mutually
    /// exclusive with [`Self::image`]). `None` unless the shorthand's
    /// top layer declared a gradient. Pre-Issue-441 the `background`
    /// shorthand parsed only `url()`; this widens it so
    /// `background: linear-gradient(...) , #fff` paints.
    pub gradient: Option<crate::computed::style::Gradient>,
    /// `<bg-size>` component of the top layer.
    pub size: BackgroundSizeValue,
    /// `<position>` component of the top layer.
    pub position: BackgroundPositionValue,
    /// `<repeat-style>` component of the top layer.
    pub repeat: BackgroundRepeatValue,
    /// Optional `<color>` from the shorthand; the compute pass copies
    /// this onto `background-color` when present.
    ///
    /// Issue 125 (Phase 6 follow-up to Issue 97) — typed [`Color`]
    /// carrier so author-declared `background: cmyk(...)` /
    /// `background: device-cmyk(...)` / `background: color(--name ...)`
    /// survive into the cascade-apply seam without an sRGB collapse.
    /// Pre-Issue-125 this field was `Option<Rgb>`; the shorthand parser
    /// reached for a colour-only helper that downcast every typed
    /// variant to sRGB at the parse seam. The widening mirrors
    /// `BorderShorthand.color` (Issue 98) and the longhand
    /// `background-color` carrier (`ComputedStyle.background_color`
    /// → `Option<Color>` from Issue 97). sRGB callers
    /// (`background: #fff`, `background: rgb(...)`) keep their
    /// `Color::Rgb` variant byte-for-byte through the pipeline so
    /// existing visual-regression + WASM-parity fixtures stay
    /// byte-identical.
    pub color: Option<Color>,
    /// Issue 441 — `background-origin` `<box>` keyword of the top layer.
    /// `padding-box` (the initial value) for any shorthand that omits a
    /// box keyword — byte-stable with the pre-441 reset behaviour.
    pub origin: BackgroundBoxValue,
    /// Issue 441 — `background-clip` `<box>` keyword of the top layer.
    /// `border-box` (the initial value) when omitted.
    pub clip: BackgroundClipValue,
    /// Issue 441 — additional background layers **below** the top layer
    /// (held in the scalar fields above), ordered top-to-bottom. Empty
    /// for a single-layer `background:` shorthand (the byte-stable fast
    /// path). The shorthand `background-color` is permitted only in the
    /// final (bottommost) comma-separated layer per CSS Backgrounds 3
    /// §3.10; it lands in [`Self::color`].
    pub layers: Vec<BackgroundLayerShorthand>,
}

/// Issue 441 — one parsed lower layer of the `background` shorthand
/// (the top layer rides [`BackgroundShorthand`]'s scalar fields).
///
/// Mirrors the per-layer longhand subset the shorthand grammar accepts:
/// `<image>` (url or gradient), `<bg-size>`, `<position>`,
/// `<repeat-style>`, `<box>` (origin/clip). No `<color>` — that is
/// final-layer-only and rides [`BackgroundShorthand::color`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundLayerShorthand {
    /// `url()` `<image>` of this layer.
    pub image: Option<String>,
    /// `<gradient>` `<image>` of this layer (mutually exclusive with
    /// [`Self::image`]).
    pub gradient: Option<crate::computed::style::Gradient>,
    /// `<bg-size>` component.
    pub size: BackgroundSizeValue,
    /// `<position>` component.
    pub position: BackgroundPositionValue,
    /// `<repeat-style>` component.
    pub repeat: BackgroundRepeatValue,
    /// `background-origin` keyword.
    pub origin: BackgroundBoxValue,
    /// `background-clip` keyword.
    pub clip: BackgroundClipValue,
}

/// `background-origin` keyword (CSS Backgrounds 4 §3.3 — Issue 219).
///
/// Selects which of the three box edges anchors `background-position` for
/// a given background layer. Initial value is `padding-box` (the spec
/// default for `background-origin`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundBoxValue {
    /// `border-box` — `background-position` measured from the border edge.
    BorderBox,
    /// `padding-box` — initial value (CSS Backgrounds 4 §3.3).
    #[default]
    PaddingBox,
    /// `content-box` — `background-position` measured from the content
    /// edge (inside padding).
    ContentBox,
}

/// `background-clip` keyword (CSS Backgrounds 4 §3.4 — Issue 219).
///
/// Selects which box edge the layer's paint area is clipped to. Adds the
/// `text` value on top of the three [`BackgroundBoxValue`] keywords so the
/// shared enum stays valid for `background-origin` (which forbids `text`).
/// Initial value is `border-box`.
///
/// Per CSS Backgrounds 4 §3.4 `background-clip: text` clips the layer to
/// the glyph silhouettes of the box's text — a complex compositing path
/// (requires a glyph-shape clipping mask). v1 records the keyword through
/// parse + cascade but the page-assembler emit treats it as `border-box`;
/// glyph-shape clipping is a deferred follow-up.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundClipValue {
    /// `border-box` — initial value (CSS Backgrounds 4 §3.4).
    #[default]
    BorderBox,
    /// `padding-box` — clip the layer's paint to the padding edge.
    PaddingBox,
    /// `content-box` — clip the layer's paint to the content edge.
    ContentBox,
    /// `text` — clip the layer's paint to the box's glyph silhouettes.
    /// Parsed + cascaded only; emit falls back to `border-box` (deferred).
    Text,
}

/// `background-repeat` keyword (CSS Backgrounds 3 §3.6 — Issue 43,
/// extended by Issue 387).
///
/// The four legacy single-keyword forms (`no-repeat`, `repeat`,
/// `repeat-x`, `repeat-y`) keep their dedicated variants so the cascade,
/// paint, and PDF-emit paths that existed before Issue 387 stay
/// byte-identical. Issue 387 adds the CSS Backgrounds 3 §3.6 2-value
/// form and the `round` / `space` keywords:
///
/// * The parser normalises every 2-value spelling that is *equivalent*
///   to a legacy single-keyword form back onto that legacy variant
///   (`repeat repeat → Repeat`, `repeat no-repeat → RepeatX`,
///   `no-repeat repeat → RepeatY`, `no-repeat no-repeat → NoRepeat`), so
///   those declarations reach the existing paint path unchanged.
/// * Genuinely new combinations — anything involving `round` or `space`,
///   or a mixed per-axis pair that has no legacy single-keyword name —
///   surface through [`Self::Axes`] / [`Self::Round`] / [`Self::Space`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundRepeatValue {
    /// `background-repeat: repeat` (initial value) — tile on both axes.
    #[default]
    Repeat,
    /// `background-repeat: no-repeat` — paint once at the position.
    NoRepeat,
    /// `background-repeat: repeat-x` — tile horizontally only.
    RepeatX,
    /// `background-repeat: repeat-y` — tile vertically only.
    RepeatY,
    /// `background-repeat: round` — tile on both axes, rescaling the tile
    /// so a whole number fits per axis (CSS Backgrounds 3 §3.6).
    Round,
    /// `background-repeat: space` — tile on both axes with whole tiles
    /// and the leftover slack distributed as equal gaps (first / last
    /// tile flush to the edges).
    Space,
    /// 2-value form `<repetition>{2}` whose per-axis keywords do not
    /// collapse onto one of the legacy single-keyword variants above
    /// (e.g. `round no-repeat`, `space repeat`). Each axis carries its
    /// own [`BackgroundRepeatKeyword`].
    Axes {
        /// Horizontal axis repetition.
        x: BackgroundRepeatKeyword,
        /// Vertical axis repetition.
        y: BackgroundRepeatKeyword,
    },
}

/// One axis of the CSS Backgrounds 3 §3.6 `<repetition>` grammar, used by
/// [`BackgroundRepeatValue::Axes`] (Issue 387).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundRepeatKeyword {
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

/// Issue 439 — declared `background-image` value: a single layer that
/// is either a `url()`, a gradient, or `none`.
///
/// The parser resolves a gradient's angle (to radians) and stop
/// positions (to `[0, 1]` fractions) at parse time — neither depends on
/// font-size or viewport context — so the declared value already
/// carries the computed [`crate::computed::style::Gradient`]. The
/// compute pass simply routes the variant onto
/// [`crate::computed::style::Background`] (`image` for `Url`, `gradient`
/// for `Gradient`). `None` is the initial value and the CSS-wide-keyword
/// collapse target.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum BackgroundImageValue {
    /// `background-image: none` (initial) — no image layer.
    #[default]
    None,
    /// `background-image: url(...)` — the registered resource URL.
    Url(String),
    /// `background-image: linear-gradient(...)` /
    /// `repeating-linear-gradient(...)` (Issue 439). Radial follows in
    /// Issue 440 via a new [`crate::computed::style::Gradient`] variant.
    Gradient(crate::computed::style::Gradient),
}

/// Declared `background-size` value (CSS Backgrounds 3 §3.9 — Issue 43).
///
/// Phase 2 supports the four spec forms:
///
/// * [`Self::Auto`] (initial value) — render the image at its intrinsic
///   pixel dimensions (`1 px = 1 pt` at 72 DPI).
/// * [`Self::Cover`] — scale uniformly so the image fully covers the
///   background painting area; overflow is clipped to the box.
/// * [`Self::Contain`] — scale uniformly so the image fits entirely
///   inside the painting area; letterboxes / pillarboxes show the box's
///   own background colour through.
/// * [`Self::Lengths`] — author-supplied `<length-percentage>{1,2}`
///   width / height pair. A missing second value implies `auto` (CSS
///   Backgrounds 3 §3.9), which the compute pass resolves to the value
///   that preserves the image's intrinsic aspect ratio.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BackgroundSizeValue {
    /// `background-size: auto` (initial) — paint at intrinsic dimensions.
    #[default]
    Auto,
    /// `background-size: cover`.
    Cover,
    /// `background-size: contain`.
    Contain,
    /// `background-size: <w> <h>` — both components may be `auto`,
    /// `<length>`, or `<percentage>`. `auto` survives as a sentinel; the
    /// page assembler picks an axis-preserving fallback at paint time.
    Lengths {
        /// Width component. `auto` is `None`.
        width: Option<LengthValue>,
        /// Height component. `auto` is `None`.
        height: Option<LengthValue>,
    },
}

/// Declared `background-position` value (CSS Backgrounds 3 §3.7 —
/// Issue 43).
///
/// Phase 2 supports the two-value `<position>` grammar with keyword,
/// length, or percentage on each axis. The initial value is `0% 0%`
/// (top-left). Keywords (`left | center | right`, `top | center |
/// bottom`) get pre-resolved to a percentage at parse time so the
/// compute pass only ever sees the length / percent forms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackgroundPositionValue {
    /// Horizontal component.
    pub horizontal: BackgroundPositionAxis,
    /// Vertical component.
    pub vertical: BackgroundPositionAxis,
}

impl Default for BackgroundPositionValue {
    fn default() -> Self {
        Self {
            horizontal: BackgroundPositionAxis::Length(LengthValue::new(
                0.0,
                crate::css::value::LengthUnit::Percent,
            )),
            vertical: BackgroundPositionAxis::Length(LengthValue::new(
                0.0,
                crate::css::value::LengthUnit::Percent,
            )),
        }
    }
}

/// One axis of a [`BackgroundPositionValue`].
///
/// The bare `<length-percentage>` / single-keyword grammar folds into
/// [`Self::Length`] exactly as before Issue 387 (`left / top → 0%`,
/// `center → 50%`, `right / bottom → 100%`), so the common position
/// declarations reach the cascade and paint with their pre-Issue-387
/// representation untouched.
///
/// Issue 387 adds the CSS Backgrounds 3 §3.7 3/4-value form, where an
/// axis is written as an edge keyword followed by an offset
/// (`right 10pt`, `bottom 5pt`). That cannot be pre-folded to a fixed
/// percentage because the offset is measured *from* the named edge and
/// the slack (`box − tile`) is only known at paint time — it surfaces
/// as [`Self::Edge`] and the page assembler resolves it numerically
/// where the slack is in hand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackgroundPositionAxis {
    /// A length or percentage offset from the start edge (left / top).
    Length(LengthValue),
    /// An edge-relative offset: `<offset>` measured inward from the
    /// named edge. `from_far_edge` is `true` when the edge keyword is
    /// `right` / `bottom` (offset subtracted from the far edge) and
    /// `false` for `left` / `top` (offset added to the near edge, i.e.
    /// equivalent to a bare length but preserved as `Edge` only when the
    /// author used the explicit 3/4-value spelling on the *other* axis).
    Edge {
        /// `true` → offset measured from the right / bottom edge;
        /// `false` → from the left / top edge.
        from_far_edge: bool,
        /// The inward offset length / percentage.
        offset: LengthValue,
    },
}

/// `object-fit` keyword (CSS Images 3 §5.4 — Issue 42).
///
/// Controls how a replaced element's contents (currently only `<img>`)
/// fit inside the element's content box when the intrinsic aspect ratio
/// differs from the declared / computed `(width, height)`.
///
/// Phase 2 implements four values:
///
/// * [`Self::Fill`] (initial value, CSS Images 3 §5.4) — stretch the
///   image to fill the content box. The aspect ratio is ignored.
/// * [`Self::Contain`] — scale the image uniformly so it fits entirely
///   inside the content box. Letterboxes / pillarboxes show through the
///   box's background.
/// * [`Self::Cover`] — scale the image uniformly so it fully covers the
///   content box. Parts of the image that don't fit are clipped.
/// * [`Self::None`] — render at the intrinsic size (no scaling). Parts
///   of the image outside the content box are clipped.
///
/// `scale-down` (the fifth CSS Images 3 value) is deferred — see the
/// issue brief.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ObjectFitValue {
    /// `object-fit: fill` (initial value) — stretch to box dimensions.
    #[default]
    Fill,
    /// `object-fit: contain` — scale uniformly to fit inside the box.
    Contain,
    /// `object-fit: cover` — scale uniformly to cover the box.
    Cover,
    /// `object-fit: none` — render at intrinsic size, clip overflow.
    None,
}

/// `image-rendering` keyword (CSS Images 3 §5.5 — Issue 224).
///
/// Hints to the user agent how it should scale the image when the
/// declared paint rectangle differs from the source's pixel grid. The
/// keyword has no effect on the source bytes themselves; it lowers to a
/// `/Interpolate` flag on each `<img>` Image XObject so PDF readers can
/// pick between smooth (bilinear / bicubic) sampling and nearest-
/// neighbour sampling at render time.
///
/// We map the five CSS keywords onto the PDF boolean as:
///
/// * `auto` (initial), `smooth`, `high-quality` → `/Interpolate true`.
///   These are the spec-defined hints that "the user agent SHOULD
///   optimize for image quality"; smooth resampling is the PDF reader's
///   canonical answer.
/// * `crisp-edges`, `pixelated` → `/Interpolate false`. Authors choose
///   these when the image is pixel art / a screenshot / a barcode and
///   wants the integer-pixel scaling that nearest-neighbour delivers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImageRenderingValue {
    /// `image-rendering: auto` (initial value, CSS Images 3 §5.5). The
    /// UA picks an algorithm "appropriate for the rendering context";
    /// in the PDF target we emit `/Interpolate true` and let the reader
    /// pick its native filter.
    #[default]
    Auto,
    /// `image-rendering: smooth` — author asks for high-quality
    /// resampling. Emits `/Interpolate true`.
    Smooth,
    /// `image-rendering: high-quality` — synonym of `smooth` for our
    /// `/Interpolate` lowering. Recorded distinctly so the cascade
    /// roundtrip is observable for downstream tooling.
    HighQuality,
    /// `image-rendering: crisp-edges` — author asks for sharp edges /
    /// integer scaling. Emits `/Interpolate false`.
    CrispEdges,
    /// `image-rendering: pixelated` — author asks explicitly for
    /// nearest-neighbour sampling (pixel art). Emits `/Interpolate
    /// false`.
    Pixelated,
}

impl ImageRenderingValue {
    /// PDF `/Interpolate` boolean for this hint. `true` selects smooth
    /// resampling, `false` selects nearest-neighbour.
    #[must_use]
    pub fn interpolate(self) -> bool {
        match self {
            Self::Auto | Self::Smooth | Self::HighQuality => true,
            Self::CrispEdges | Self::Pixelated => false,
        }
    }
}

/// `image-orientation` declared value (CSS Images 3 §6 — Issue 224).
///
/// Controls whether and how a UA rotates an image before painting.
/// Recorded on every element so the cascade is testable today; the
/// engine has no EXIF decode path yet so both [`Self::FromImage`] (the
/// initial value) and [`Self::None_`] reach PDF emit as identity —
/// behaviourally equivalent until the decoder learns to read EXIF.
///
/// Grammar: `from-image | none | [ <angle> flip? ]`. The angle form
/// rounds to the nearest multiple of 90deg per §6 and is recorded as
/// an [`ImageOrientationRotation`]; v1 parses the angle but the emit
/// path leaves the image identity-oriented (the deferred follow-up
/// would apply a content-stream `cm` rotation around the image's
/// centre before the `Do` operator). The cascade gate is clean so
/// adding emit is a contained change.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImageOrientationValue {
    /// `image-orientation: from-image` (initial value, CSS Images 3
    /// §6). UA honours the source's EXIF Orientation tag. The engine
    /// has no EXIF decode path yet so this is identity in practice —
    /// matching what every modern browser does for EXIF-less sources.
    #[default]
    FromImage,
    /// `image-orientation: none` — explicitly ignore EXIF. Identity
    /// rotation, regardless of source metadata.
    None_,
    /// `image-orientation: <angle> [flip]?` — rotate by the declared
    /// angle (snapped to the nearest 90deg per §6) and optionally flip
    /// horizontally after the rotation. v1 parses + records; emit-side
    /// rotation is deferred.
    Rotation(ImageOrientationRotation),
}

/// The `<angle> [flip]?` form of `image-orientation` (CSS Images 3
/// §6 — Issue 224). The angle is snapped to a quarter-turn integer at
/// parse time so the emit path only ever sees `{0, 1, 2, 3}` quarter-
/// turns clockwise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageOrientationRotation {
    /// Number of 90deg clockwise quarter-turns applied to the image
    /// before paint. `0..=3` after parse-time normalisation.
    pub quarter_turns: u8,
    /// `flip` keyword: after rotating, flip the image horizontally.
    pub flip: bool,
}

/// `hyphens` keyword (CSS Text 3 §6.4 — Issue 44).
///
/// Controls whether the inline layout pipeline (Issue 45) is allowed to
/// break words at hyphenation opportunities found by the dictionary layer
/// in [`crate::text::hyphenation`].
///
/// * [`Self::Manual`] (initial value, CSS Text 3 §6.4) — only break at
///   author-inserted soft hyphens (U+00AD) and explicit `&shy;` markers.
///   Phase 2's K-P pipeline today only breaks at whitespace, so this
///   value is byte-identical to the pre-Issue-44 behaviour.
/// * [`Self::None`] — never break inside a word, even when a soft hyphen
///   is present. Useful for code spans / proper names.
/// * [`Self::Auto`] — the engine may use the dictionary-derived break
///   points returned by [`crate::text::hyphenation::Hyphenator::hyphenate`].
///   Issue 44 only parses + records the keyword; Issue 45 is what wires it
///   into the K-P item stream.
///
/// Phase 2 deliberately does not implement `hyphenate-character`,
/// `hyphenate-limit-chars`, `hyphenate-limit-lines`, or the
/// `&shy;`-prioritisation matrix (the dictionary layer already
/// prioritises soft hyphens internally — see
/// `hyphenation::hyphenator::soft_hyphen_indices`). Those are Phase 3
/// follow-ups.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HyphensValue {
    /// `hyphens: none` — never break inside a word.
    None,
    /// `hyphens: manual` (initial value) — break only at author-inserted
    /// soft hyphens. Phase 2's inline layout treats this as byte-identical
    /// to the pre-Issue-44 behaviour.
    #[default]
    Manual,
    /// `hyphens: auto` — use the dictionary layer. Issue 45 wires the
    /// break points into the K-P item stream; Issue 44 only records the
    /// keyword.
    Auto,
}

/// `word-break` keyword (CSS Text 4 §5.1 — Issue 210).
///
/// Controls the engine's choice of soft-break opportunities inside
/// otherwise unbreakable text. The four CSS Text 4 keywords map onto
/// the inline-layout pipeline as follows:
///
/// * [`Self::Normal`] (initial value) — break only at Unicode line-break
///   opportunities (mostly whitespace + soft hyphens), matching the
///   pre-Issue-210 behaviour. Byte-identical for every existing fixture.
/// * [`Self::BreakAll`] — emit a break opportunity at **every** typographic
///   character (the CJK "break anywhere within a word" semantics applied
///   universally). The Knuth-Plass item builder is expected to insert
///   per-cluster Penalties when this value is in effect.
/// * [`Self::KeepAll`] — suppress mid-CJK break opportunities (no effect
///   on Latin / Cyrillic / Greek runs — per CSS Text 4 §5.1 the value is
///   a no-op outside CJK). v1 collapses to `Normal` because the engine's
///   fixture corpus contains no CJK content; the field carries the value
///   so a future CJK shaping pass can branch on it.
/// * [`Self::BreakWord`] — legacy synonym for `overflow-wrap: anywhere`
///   per CSS Text 4 §5.1. The cascade reads the value verbatim;
///   downstream consumers should test for `word_break == BreakWord ||
///   overflow_wrap != Normal` when deciding whether to allow last-resort
///   intra-word breaks.
///
/// Inherited per CSS Text 4 §5.1.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WordBreakValue {
    /// `word-break: normal` (initial value) — default Unicode line breaks.
    #[default]
    Normal,
    /// `word-break: break-all` — break at every typographic character.
    BreakAll,
    /// `word-break: keep-all` — never break within a CJK word.
    KeepAll,
    /// `word-break: break-word` — legacy synonym for
    /// `overflow-wrap: anywhere` (CSS Text 4 §5.1).
    BreakWord,
}

/// `overflow-wrap` keyword (CSS Text 4 §5.2 — Issue 210).
///
/// Controls the **last-resort** intra-word break the engine is allowed to
/// emit when a word would otherwise overflow its line box.
///
/// * [`Self::Normal`] (initial value) — break only at allowed Unicode
///   break points; an unbreakable word overflows visibly. Byte-identical
///   to the pre-Issue-210 baseline.
/// * [`Self::BreakWord`] — allow breaking an otherwise-unbreakable word
///   at arbitrary positions to prevent overflow. Does **not** change the
///   min-content size used for intrinsic-sizing.
/// * [`Self::Anywhere`] — same effect on line breaking as `break-word`,
///   but the soft break opportunity is also counted when computing the
///   min-content size (so a flex / table item shrinks past the longest
///   word's width). v1 records the distinction in the cascade; the
///   layout pipeline treats `Anywhere` identically to `BreakWord` for
///   line breaking and only diverges if a future intrinsic-sizing pass
///   queries the field.
///
/// Inherited per CSS Text 4 §5.2.
///
/// Per CSS Text 4 §5.2 the legacy `word-wrap` property is a literal
/// synonym; the parser collapses `word-wrap` to a
/// `Property::OverflowWrap` declaration so one variant carries both
/// dispatch keys through the cascade.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OverflowWrapValue {
    /// `overflow-wrap: normal` (initial value) — only Unicode break points.
    #[default]
    Normal,
    /// `overflow-wrap: break-word` — last-resort intra-word break allowed.
    BreakWord,
    /// `overflow-wrap: anywhere` — same as `break-word` plus min-content
    /// shrinks past the longest word.
    Anywhere,
}

/// CSS Text 4 §13 — `tab-size` declared value. Either a unit-less
/// `<number>` (multiples of the space-glyph advance, resolved at shape
/// time when the font's space advance is known) or a `<length>` (a
/// literal width). Initial value is [`Self::Number(8.0)`]. Issue 214.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabSizeValue {
    /// `tab-size: <number>` — width of one tab is `n × space-advance`,
    /// where `space-advance` is resolved against the segment's font at
    /// shape time. Negative + non-finite values are clamped to `0` by
    /// the parser per CSS Text 4 §13 ("must be non-negative").
    Number(f32),
    /// `tab-size: <length>`: a literal width. The parser keeps the
    /// author's unit; the compute pass resolves it to `pt` (`em`
    /// against the element's own font-size, `rem` against the root's),
    /// and descendants inherit that absolute width.
    Length(LengthValue),
}

impl Default for TabSizeValue {
    fn default() -> Self {
        // CSS Text 4 §13 — initial value `8` (eight spaces).
        Self::Number(8.0)
    }
}

/// CSS Overflow 3 §3.2 — `text-overflow` per-edge value. Describes how
/// the user agent rewrites the inline content that would otherwise be
/// clipped by an `overflow != visible` block container at the named
/// edge. Issue 223.
///
/// Grammar (per side): `clip | ellipsis | <string>`. `clip` is the
/// initial value and is a no-op — content is left exactly as the
/// `overflow` clip envelope produced it. `ellipsis` substitutes the
/// platform ellipsis glyph (U+2026, HORIZONTAL ELLIPSIS); `<string>`
/// substitutes the author-supplied literal.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum TextOverflowSide {
    /// `text-overflow: clip` — initial value. "Clip inline content that
    /// overflows its block container at the box's edge." (§3.2)
    #[default]
    Clip,
    /// `text-overflow: ellipsis` — substitute the platform ellipsis
    /// glyph U+2026 at the edge in place of the clipped run.
    Ellipsis,
    /// `text-overflow: <string>` — substitute the author-supplied
    /// literal in place of the clipped run.
    String(String),
}

/// CSS Overflow 3 §3.2 — `text-overflow` declared value. Carries one
/// rule per inline edge of the block container so bidirectional content
/// can clip differently at the line start vs. line end. Issue 223.
///
/// Grammar: `[clip | ellipsis | <string>]{1,2}`. With one value, the
/// rule applies to the *end* edge of the line and the *start* edge
/// stays at the initial value (`clip`). With two values, the first
/// applies to the start and the second to the end (§3.2 — "two values:
/// the first specifies the … start edge, the second the end edge").
///
/// Both fields default to [`TextOverflowSide::Clip`], matching the
/// property's initial value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextOverflowValue {
    /// Rule for the line's logical *start* edge. Only declarations with
    /// two values can set this to anything other than the initial
    /// `clip`.
    pub start: TextOverflowSide,
    /// Rule for the line's logical *end* edge. This is the one-value
    /// form's target — typical authoring is `text-overflow: ellipsis`,
    /// which only affects the end edge.
    pub end: TextOverflowSide,
}

/// Declared `content` value (CSS Generated Content 3 §2 — Issue 47).
///
/// The `content` property is the surface that drives `::before` /
/// `::after` generated content. Phase 3 (Issue 47) parses three forms:
///
/// * [`Self::Normal`] — the initial value. On a `::before` / `::after`
///   pseudo-element this evaluates to [`Self::None_`] (CSS Generated
///   Content 3 §2 — `normal` computes to `none` on pseudo-elements);
///   the box-tree builder therefore emits no synthetic text box.
/// * [`Self::None_`] — explicit `content: none`. Same effect as `normal`
///   on a pseudo-element: no synthetic box.
/// * [`Self::Items`] — a sequence of [`ContentItem`]s. Issue 47 emits
///   only string fragments; functional items (`counter()`, `attr()`,
///   `url()`) parse cleanly but are recorded as
///   [`ContentItem::Other`] and the box-tree builder skips them. Issue
///   48 wires `counter()` / `counters()` through; Phase 4 lands
///   `attr()` and `url()` image content.
///
/// The trailing underscore on `None_` follows the [`DisplayValue`]
/// convention — plain `None` would clash with [`Option::None`] in match
/// arms.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ContentValue {
    /// `content: normal` (the initial value). On a pseudo-element this
    /// computes to `none` (CSS Generated Content 3 §2); on a regular
    /// element the property has no effect either way.
    #[default]
    Normal,
    /// `content: none`. Same effect as `normal` on a pseudo-element.
    None_,
    /// A list of content items, in source order. Each item is
    /// concatenated into the synthetic text box at emit time.
    Items(Vec<ContentItem>),
}

/// One item inside a [`ContentValue::Items`] list (CSS Generated Content
/// 3 §2.1 — `<content-list>`).
///
/// Issue 47 introduced [`Self::String`] and [`Self::Other`] (the catch-
/// all forward-compat sink). Issue 48 promotes `counter(name)` /
/// `counter(name, style)` out of the `Other` bucket into the typed
/// [`Self::Counter`] variant so the resolver doesn't have to re-parse
/// the raw text at evaluate time.
///
/// [`Self::Other`] continues to carry every other functional token
/// (`attr(...)`, `url(...)`, `counters(...)`, …) verbatim. The raw form
/// is the function name plus `(...)` body, e.g. `"attr(data-x)"`.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    /// A literal string fragment (`content: "Chapter "`).
    String(String),
    /// `counter(<name>)` or `counter(<name>, <style>)` (CSS Lists 3 §3.1
    /// — Issue 48). The counter `name` is an arbitrary author-chosen
    /// identifier; `style` selects the number-to-string mapping at
    /// evaluation time (default [`CounterStyle::Decimal`]).
    Counter {
        /// The author-chosen counter name (identifier).
        name: String,
        /// Number-formatting style. Issue 48 supports `decimal`,
        /// `lower-roman`, `upper-roman`, `lower-alpha`, `upper-alpha`.
        style: CounterStyle,
    },
    /// `counters(<name>, <separator>)` or
    /// `counters(<name>, <separator>, <style>)` (CSS Lists 3 §3.3 —
    /// Issue 85). Emits **all** active values of `<name>` along the
    /// ancestor chain joined by `separator`, oldest-to-newest. The
    /// canonical use case is nested ordered-list numbering — e.g.
    /// `li::before { content: counters(list-item, "."); " "; }`
    /// produces `1.`, `1.1.`, `1.1.1.` as the list nests deeper.
    Counters {
        /// The author-chosen counter name (identifier).
        name: String,
        /// Joiner inserted between every pair of consecutive level
        /// values when the counter exists at more than one level of
        /// nesting. Required (no implicit default per the spec).
        separator: String,
        /// Number-formatting style applied to every level
        /// independently. Defaults to [`CounterStyle::Decimal`] when
        /// the third argument is omitted.
        style: CounterStyle,
    },
    /// `string(<name>)` — CSS GCPM 3 §6.2 (Issue 52). Emits the
    /// per-page "current" value of the named string captured by a
    /// `string-set: <name> content()` declaration somewhere in the body
    /// flow. The value is page-scoped: the latest-seen string-set
    /// element at-or-before each page wins. Most commonly seen inside
    /// `@page { @top-left { content: string(chapter) } }`.
    StringRef {
        /// The author-chosen string identifier.
        name: String,
    },
    /// `element(<name>)` — CSS GCPM 3 §3.2 (Issue 52). Emits the
    /// rendered content of the body element marked with
    /// `position: running(<name>)`. Phase 3 ships the text-only
    /// disposition; styled running elements (color, bold, …) are a
    /// Phase 4 follow-up — the cascade carries the styled value but
    /// the margin-box emit currently renders the plain text.
    ElementRef {
        /// The author-chosen running-element identifier.
        name: String,
    },
    /// `attr(<name>)` — CSS Values 4 §10.7 (Issue 108 — closes Phase 4
    /// deviation 91.A). Resolves at content-emit time to the string
    /// value of the named attribute on the originating element of the
    /// pseudo-element. A missing attribute resolves to the empty
    /// string (the typed `attr()` fallback grammar `attr(name, <type>,
    /// <fallback>)` is not implemented; only the bare-name form lands
    /// in Issue 108). Phase 5 wires this for `::footnote-marker` /
    /// `::footnote-call` and the generic `::before` / `::after` path.
    Attr {
        /// The attribute name (identifier). Matched ignoring namespace
        /// against the originating element's local attribute names.
        name: String,
    },
    /// `url(<url>)` — CSS Generated Content 3 §2.1 `<image>` content
    /// arm (Issue 108 — closes Phase 4 deviation 91.A image-marker
    /// nice-to-have). The URL is captured verbatim from the
    /// stylesheet; the box-tree builder treats the item as a
    /// best-effort text fallback (the literal URL string) at content-
    /// resolution time. Inline-image emission of `url()` content is a
    /// Phase 6 follow-up — see DEVIATIONS.md.
    Url {
        /// Verbatim URL captured from the stylesheet (no resolution
        /// against `@base` or asset resolver — happens at emit time).
        url: String,
    },
    /// `target-counter(<target>, <name> [, <style>])` — CSS GCPM 4 §5
    /// cross-reference content (Issue 329 — auto TOC folios). Resolves
    /// at content-emit + post-layout time to the value of the named
    /// counter on the page the target fragment landed on. Issue 329
    /// resolves the `page` counter (the table-of-contents folio case);
    /// see [`TargetCounter`]. `target-counters()` / `target-text()`
    /// remain in [`Self::Other`] (out of scope for Issue 329).
    TargetCounter(TargetCounter),
    /// `leader(<string>)` / `leader(<keyword>)` — CSS GCPM 3 §8 dot
    /// leaders (Issue 377 — book table-of-contents fill). A leader is a
    /// repeating-pattern filler that expands to consume the available
    /// space on the line, so the canonical TOC idiom
    /// `content: leader('.') target-counter(attr(href), page)` renders
    /// the chapter title flush left, the folio flush right, and a row of
    /// aligned dots between them.
    ///
    /// The keyword forms map to fixed patterns:
    /// `dotted` → `". "`, `solid` → `"_"`, `space` → `" "`. A quoted
    /// `<string>` is taken verbatim. The optional second argument is a
    /// minimum width (`<length>`); when the available line space is
    /// narrower than the minimum the leader still reserves it (so the
    /// folio never collides with the title).
    Leader {
        /// The repeating fill pattern (one or more characters). Already
        /// keyword-resolved at parse time.
        pattern: String,
        /// Optional minimum leader width (the `<length>` second
        /// argument). The parser keeps the author's unit; the compute
        /// pass resolves it to `pt` (`em` against the element's own
        /// font-size, `rem` against the root's). `None` when omitted:
        /// the leader then reserves one pattern repeat as its natural
        /// width.
        min_width: Option<LengthValue>,
    },
    /// Any other content-list token Issue 48 doesn't materialise.
    /// Recorded as a single string for forward compatibility. Issue
    /// 108 promoted `attr(...)` and `url(...)` out of this bucket; the
    /// `Other` variant remains for forward-compat with the rest of the
    /// CSS Generated Content 3 grammar (`open-quote`, `close-quote`,
    /// `no-open-quote`, `no-close-quote`, future image functions, …).
    Other(String),
}

/// Page-counter kind for an in-text placeholder (Issue 49).
///
/// `counter(page)` / `counter(pages)` are CSS-Paged-Media implicit
/// counters whose value depends on the page-flow loop and is therefore
/// not known until *after* layout. The Issue 48 [`super::super::computed::counters`]
/// resolver skips these two names; the box-tree builder emits a literal
/// placeholder character in their place and records a
/// [`PageCounterRef`] on the synthesised [`super::super::super::box_tree::tree::Box::Text`]
/// so the post-layout re-resolve pass (Issue 49) can locate the
/// placeholder glyph(s) and substitute the resolved value at the same
/// pen position.
///
/// Reserved names per CSS Paged Media §6:
///
/// * `page` — 1-based index of the page the consuming element lands on.
/// * `pages` — total number of pages in the rendered [`super::super::super::page::Document`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageCounterKind {
    /// `counter(page)` — resolves to the 1-based page index of the
    /// fragment that emits the placeholder glyph.
    Page,
    /// `counter(pages)` — resolves to the total page count of the
    /// rendered document.
    Pages,
}

impl PageCounterKind {
    /// `true` for `counter(<name>)` references whose `name` is one of
    /// the page-flow reserved identifiers (`page` / `pages`).
    #[must_use]
    pub fn from_counter_name(name: &str) -> Option<Self> {
        match name {
            "page" => Some(Self::Page),
            "pages" => Some(Self::Pages),
            _ => None,
        }
    }
}

/// One page-counter placeholder recorded on a `Box::Text` (Issue 49).
///
/// Each entry pins a half-open byte range inside the box's `text`
/// field that the Issue 49 post-layout pass will substitute with the
/// resolved page-counter value. Issue 418 widened the placeholder from
/// the original single ASCII `'0'` to an *honest reservation* run of
/// `'0'` digits (the Issue-344 treatment ported from
/// `target-counter()`): in body flow the run is sized from the
/// `max_pages` resource limit; in `@page` margin boxes (resolved
/// per page after pagination) it is sized to the exact formatted
/// value's character count. The range is therefore one-or-more bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageCounterRef {
    /// Inclusive byte offset of the placeholder's first byte inside
    /// the originating `Box::Text.text`.
    pub byte_start: usize,
    /// Exclusive byte offset of the placeholder's last byte + 1.
    pub byte_end: usize,
    /// Which page counter (`page` vs `pages`) this placeholder
    /// substitutes after layout.
    pub kind: PageCounterKind,
    /// Number-formatting style declared at the `counter()` call site.
    /// Issue 418 (closes DEVIATIONS Issue 49.1) threads this onto the
    /// placed glyph via [`PageCounterTag`] so the substitution renders
    /// the declared style (roman front-matter folios, alpha annexes).
    pub style: CounterStyle,
}

/// Per-glyph tag for a `counter(page)` / `counter(pages)` placeholder
/// glyph (Issue 49, widened by Issue 418). Carried on
/// `GlyphFragment::page_counter` so the post-layout substitution pass
/// can resolve the glyph without re-reading the box tree. Mirrors
/// [`TargetCounterTag`] field-for-field (minus the target id — the
/// page counter resolves against the glyph's own landing page).
///
/// Issue 418 replaced the bare [`PageCounterKind`] carrier with this
/// struct so (a) the parsed [`CounterStyle`] survives the box-tree →
/// fragment hop (DEVIATIONS Issue 49.1) and (b) the multi-digit
/// honest-reservation placeholder run can be grouped back into ONE
/// substitution via the strictly-increasing `placeholder_offset`
/// (the Issue 344 mechanism).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageCounterTag {
    /// Which page counter (`page` vs `pages`) this glyph substitutes.
    pub kind: PageCounterKind,
    /// Number-formatting style declared at the `counter()` call site.
    pub style: CounterStyle,
    /// Byte offset of this glyph's cluster *within* the placeholder
    /// range (`cluster_byte - byte_start`; `0` for the first digit).
    /// The substitution pass groups consecutive tagged glyphs into one
    /// placeholder run by requiring this offset to be strictly
    /// increasing; an offset reset marks the start of the next
    /// (adjacent, same-kind) placeholder.
    pub placeholder_offset: usize,
}

/// How the target element of a `target-counter()` reference is named
/// (Issue 329 — auto TOC folios). The first argument of
/// `target-counter(<target>, page)` is a URL; CSS GCPM 4 §5 lets it be
/// a literal fragment (`url(#id)` / `"#id"`) or — the canonical TOC
/// idiom — `attr(href)` reading the consuming element's own `href`.
///
/// Both forms ultimately resolve to a **fragment id** (the `#`-prefix
/// is stripped) that is looked up in
/// [`otisk_geom::Document::element_positions`] after layout to find
/// the page the target landed on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TargetSpec {
    /// `target-counter(attr(<name>), page)` — read attribute `<name>`
    /// (almost always `href`) off the originating element at content-
    /// resolution time. The attribute value is expected to be a
    /// same-document fragment (`#chapter-two`).
    Attr(String),
    /// `target-counter(url(#id), page)` / `target-counter("#id", page)`
    /// — a literal fragment captured verbatim from the stylesheet.
    Fragment(String),
}

/// `target-counter(<target>, <counter-name> [, <style>])` — CSS GCPM 4
/// §5 cross-reference content (Issue 329 — auto TOC folios). Records
/// the parsed call so the box-tree builder can resolve the target id
/// and emit a post-layout placeholder.
///
/// Issue 329 resolves the **`page`** counter only — the single case
/// the publisher's table-of-contents needs ("on what page does this
/// chapter start?"). Other counter names parse and round-trip through
/// `counter_name` but resolve to nothing (the placeholder is not
/// emitted); cross-referencing arbitrary author counters at a target
/// element is a documented follow-up (see DEVIATIONS.md Issue 329).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetCounter {
    /// How to obtain the target fragment id.
    pub target: TargetSpec,
    /// The counter name being cross-referenced. Issue 329 resolves
    /// `page`; any other name is parsed but not resolved.
    pub counter_name: String,
    /// Number-formatting style for the resolved value (default
    /// decimal).
    pub style: CounterStyle,
}

/// One `target-counter()` placeholder recorded on a `Box::Text`
/// (Issue 329 — auto TOC folios).
///
/// The sibling of [`PageCounterRef`]: the box-tree builder resolves
/// the target spec to a concrete fragment id at content-resolution
/// time (it has the originating element in hand, so `attr(href)`
/// becomes a literal id), emits a run of ASCII digit `'0'` placeholder
/// bytes at `byte_start..byte_end` (one per estimated folio digit —
/// Issue 344 widened the original single digit so layout reserves
/// honest width for multi-digit folios), and records this ref. The
/// shape pass tags the resulting
/// [`crate::layout::inline::GlyphFragment`] with a
/// [`TargetCounterTag`]; the post-layout pass
/// [`otisk_geom::substitute_target_counters`] looks the id up in
/// [`otisk_geom::Document::element_positions`] and substitutes the
/// 1-based page index, right-anchored at the placeholder run's right
/// edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetCounterRef {
    /// Inclusive byte offset of the placeholder's first byte inside
    /// the originating `Box::Text.text`.
    pub byte_start: usize,
    /// Exclusive byte offset of the placeholder's last byte + 1.
    pub byte_end: usize,
    /// The resolved fragment id (no leading `#`) whose page the
    /// `page` counter resolves to.
    pub target_id: String,
    /// Number-formatting style declared at the call site.
    pub style: CounterStyle,
}

/// Per-glyph tag for a `target-counter()` placeholder glyph
/// (Issue 329). Carried on
/// [`crate::layout::inline::GlyphFragment::target_counter`] so the
/// post-layout substitution pass can resolve the glyph without
/// re-reading the box tree. Mirrors how
/// [`PageCounterKind`] tags `counter(page)` placeholder glyphs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetCounterTag {
    /// Fragment id (no leading `#`) to resolve against
    /// [`otisk_geom::Document::element_positions`].
    pub target_id: String,
    /// Number-formatting style for the resolved page value.
    pub style: CounterStyle,
    /// Byte offset of this glyph's cluster *within* the placeholder
    /// range (`cluster_byte - byte_start`; `0` for the first digit).
    ///
    /// Issue 344 — the placeholder is now a multi-digit `'0'` run, so a
    /// single `target-counter()` reference produces several tagged
    /// glyphs. The substitution pass groups consecutive tagged glyphs
    /// into one placeholder run by requiring this offset to be strictly
    /// increasing; an offset reset marks the start of the next
    /// (adjacent, same-target) placeholder.
    pub placeholder_offset: usize,
}

/// One `leader(<string>)` placeholder recorded on a `Box::Text`
/// (Issue 377 — book TOC dot leaders).
///
/// The box-tree builder emits a single placeholder byte (an ASCII
/// space) at `byte_start..byte_end` for every `leader()` content item,
/// and records this ref. The inline-layout pass turns the placeholder
/// cluster into a high-stretch `Item::Glue` (a leader glue) whose
/// stretch absorbs the line's leftover space; at line-emit time that
/// glue is filled with repeated shaped `pattern` glyphs, aligned to a
/// pattern grid measured from the line's right edge so dots align
/// vertically across TOC entries.
#[derive(Clone, Debug, PartialEq)]
pub struct LeaderRef {
    /// Inclusive byte offset of the placeholder's first byte inside the
    /// originating `Box::Text.text`.
    pub byte_start: usize,
    /// Exclusive byte offset of the placeholder's last byte + 1.
    pub byte_end: usize,
    /// The repeating fill pattern (verbatim author string or the
    /// keyword-resolved pattern).
    pub pattern: String,
    /// Optional minimum leader width in points (the resolved `<length>`
    /// second argument); `None` when omitted.
    pub min_width: Option<f32>,
}

/// Per-glyph tag for a `leader()` placeholder glyph (Issue 377).
/// Carried on [`crate::layout::inline::GlyphFragment::leader`] so the
/// inline-layout K-P item builder can recognise the placeholder cluster
/// and replace it with a leader glue. Mirrors how [`TargetCounterTag`]
/// tags `target-counter()` placeholder glyphs.
#[derive(Clone, Debug, PartialEq)]
pub struct LeaderTag {
    /// The repeating fill pattern.
    pub pattern: String,
    /// Optional minimum leader width in points; `None` when omitted.
    pub min_width: Option<f32>,
}

/// One `string(<name>)` / `element(<name>)` placeholder recorded on a
/// margin box's resolved content text (Issue 52).
///
/// Same shape as [`PageCounterRef`]: the post-layout running-string
/// substitution pass uses the byte range to locate the placeholder
/// glyphs and rewrite them with the page-scoped resolved value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StringRef {
    /// Inclusive byte offset of the placeholder's first byte inside the
    /// margin box's pre-substitution text.
    pub byte_start: usize,
    /// Exclusive byte offset of the placeholder's last byte + 1.
    pub byte_end: usize,
    /// Which kind of reference (`string(name)` vs `element(name)`).
    pub kind: StringRefKind,
    /// The author-chosen string / running-element identifier.
    pub name: String,
}

/// Discriminator for [`StringRef`] (Issue 52). `string()` resolves
/// per-page (latest-seen string-set element at-or-before the current
/// page wins); `element()` resolves document-scoped (the unique
/// running element keyed by name in the document).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StringRefKind {
    /// `string(<name>)` — per-page rolling value of a `string-set: <name>
    /// content()` capture.
    String,
    /// `element(<name>)` — document-scoped text of the element with
    /// `position: running(<name>)`.
    Element,
}

/// Number-formatting style for the `counter()` function (CSS Lists 3 §3
/// — Issue 48).
///
/// Phase 3 ships the five styles called out in the spec; richer
/// list-style-type values (`georgian`, `armenian`, CJK styles, …) are a
/// Phase 4 follow-up.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CounterStyle {
    /// `1, 2, 3, …` (CSS Lists 3 §6.5). The default when no style is
    /// supplied to `counter(name)`.
    #[default]
    Decimal,
    /// `i, ii, iii, iv, v, …`. Per spec limited to 1..=3999; values
    /// outside that range fall back to decimal.
    LowerRoman,
    /// `I, II, III, IV, V, …`. Same range constraint as
    /// [`Self::LowerRoman`].
    UpperRoman,
    /// `a, b, c, …, z, aa, ab, …`. Values < 1 fall back to decimal.
    LowerAlpha,
    /// `A, B, C, …, Z, AA, AB, …`. Same range constraint as
    /// [`Self::LowerAlpha`].
    UpperAlpha,
}

/// One `<name> content()` entry inside a `string-set` declaration
/// (CSS GCPM 3 §6.1 — Issue 52).
///
/// Phase 3 only parses the `content()` source form — the bare element
/// text. The full GCPM grammar supports `attr()`, function chains, and
/// multi-string-set lists; those are Phase 4. The struct is a single
/// `name` because the value source is implicitly `content()` for now;
/// once the surface grows the `source` will be its own enum.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StringSetDecl {
    /// The author-chosen string identifier (`string-set: chapter
    /// content()` → `name = "chapter"`).
    pub name: String,
}

/// Declared `position` keyword (CSS Positioned Layout 3 §2 — Issue 52
/// extends the surface enough to recognise `running(<name>)`).
///
/// Phase 3 ships **only** the two values the running-element feature
/// requires: `Static` (the initial value — element flows normally) and
/// `Running(name)` (element is removed from body flow and made
/// available to margin boxes via `element(<name>)` in `content`). The
/// remaining CSS values (`absolute`, `relative`, `fixed`, `sticky`)
/// parse-and-record as `Static` so a future positioning surface lands
/// without a cascade rewrite.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PositionValue {
    /// `position: static` (initial value) — no special positioning.
    #[default]
    Static,
    /// `position: relative` — the element stays in normal flow but its
    /// `top` / `right` / `bottom` / `left` shift the rendered position.
    /// Issue 183 wires the cascade through; the layout pass treats it
    /// as a positioning context for `position: absolute` descendants
    /// even when no offsets are declared.
    Relative,
    /// `position: absolute` — removed from normal flow, placed relative
    /// to the nearest positioned ancestor (or the initial containing
    /// block). Issue 183.
    Absolute,
    /// `position: fixed` — positioned relative to the viewport / page
    /// box. Issue 183 collapses to `Absolute` because the engine has no
    /// viewport distinct from the page; this matches Chrome's print-
    /// mode behaviour.
    Fixed,
    /// `position: running(<name>)` — CSS GCPM 3 §3.2. The element is
    /// removed from body flow and registered as a running element
    /// available to margin boxes via `content: element(<name>)`.
    Running(String),
}

/// One `<name> content()` entry inside a `counter-reset` /
/// `counter-increment` declaration (CSS Lists 3 §3.2 — Issue 48).
///
/// The integer defaults to 0 for `counter-reset` and 1 for
/// `counter-increment` per the spec; the parser bakes the default into
/// the parsed entry so the cascade carries a single uniform shape.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CounterDecl {
    /// Counter name (identifier).
    pub name: String,
    /// Integer applied to the counter. For `counter-reset` this is the
    /// value the counter starts at; for `counter-increment` it is the
    /// amount added to the counter on each element instance.
    pub value: i32,
}

/// `text-justify` keyword (CSS Text 3 §7.3 — Issue 45).
///
/// Phase 2 reads this keyword only to gate the K-P pipeline's tolerance:
///
/// * [`Self::Auto`] (initial value) — engine picks tolerance per the
///   active paragraph's dominant script. Latin / Cyrillic / Greek → 1.0,
///   CJK → 2.0 (looser to absorb the wider per-character variance).
/// * [`Self::None`] — disables the optimal Knuth-Plass line breaker and
///   falls back to the greedy comparator. Useful for testing and for
///   pages where the author wants greedy's "first-fit" behaviour.
/// * [`Self::InterWord`] — adjust whitespace only (the K-P default).
///   Phase 2 treats this as a synonym for [`Self::Auto`]; the value is
///   parsed and recorded so a Phase 3 inter-character justification path
///   can fork on it.
///
/// Issue 45 ships parsing + the K-P tolerance gate; full
/// `text-align: justify` interaction is Phase 3.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextJustifyValue {
    /// `text-justify: auto` (initial). Engine picks tolerance per script.
    #[default]
    Auto,
    /// `text-justify: none`. Falls back to greedy line breaking.
    None,
    /// `text-justify: inter-word`. Phase 2: same effect as [`Self::Auto`].
    InterWord,
}

/// `text-align` keyword (CSS Text 3 §7.1 — Issue 165).
///
/// Controls the alignment of inline content within its block container
/// along the inline axis. The initial value is [`Self::Start`]
/// (left-aligned ragged-right in LTR, right-aligned ragged-left in
/// RTL) — this matches Chrome's default behaviour and is the
/// **largest remaining systemic visual gap** the engine closes with
/// Issue 165. Prior to Issue 165 the engine had no `text-align`
/// property at all and implicitly emitted every paragraph with K-P
/// glue stretch (i.e. `text-align: justify`).
///
/// `text-align` is an **inherited** property (CSS Text 3 §7.1):
/// authors set it once on a block-level ancestor and every descendant
/// paragraph follows.
///
/// The six values:
///
/// * [`Self::Start`] — align to the line-start edge. In LTR this is
///   left-align; in RTL right-align. Initial value.
/// * [`Self::End`] — align to the line-end edge. In LTR right-align;
///   in RTL left-align.
/// * [`Self::Left`] — physical left edge, independent of direction.
/// * [`Self::Right`] — physical right edge, independent of direction.
/// * [`Self::Center`] — centred on the inline axis.
/// * [`Self::Justify`] — stretch inter-word glue to fill the line
///   (the pre-Issue-165 implicit behaviour). Last line of a paragraph
///   falls back to `start` per CSS Text 3 §7.2 (a v1.x follow-up will
///   wire `text-align-last` for explicit overrides).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextAlignValue {
    /// `text-align: start` (initial value per CSS Text 3 §7.1). In
    /// LTR paragraphs this collapses to left-align; in RTL to
    /// right-align.
    #[default]
    Start,
    /// `text-align: end`. In LTR right-align; in RTL left-align.
    End,
    /// `text-align: left`. Always left-align, independent of
    /// paragraph direction.
    Left,
    /// `text-align: right`. Always right-align, independent of
    /// paragraph direction.
    Right,
    /// `text-align: center`. Centred on the inline axis.
    Center,
    /// `text-align: justify`. Inter-word glue stretches to fill the
    /// available line width — the pre-Issue-165 implicit behaviour.
    Justify,
}

/// `text-align-last` value (CSS Text 4 §7.2 — Issue 215).
///
/// Controls the alignment of the **last line** of a paragraph (and
/// the only line, but only under `text-align: justify`). The
/// pre-Issue-215 engine had no `text-align-last` property; the
/// `Justify` last-line fallback was hard-coded to `Start` per CSS
/// Text 3 §7.2. Issue 215 introduces the property so authors can
/// override that fallback (e.g. `text-align: justify;
/// text-align-last: center` to centre the final ragged line of a
/// fully-justified paragraph).
///
/// Spec grammar: `auto | start | end | left | right | center |
/// justify | match-parent`. Initial value `auto`. Inherited.
///
/// * [`Self::Auto`] — defer to the existing fallback: when the
///   paragraph's `text-align` is `Justify`, the last line uses
///   `Start` (CSS Text 3 §7.2); otherwise the last line mirrors the
///   paragraph's `text-align` (so a non-justified paragraph's last
///   line matches the rest).
/// * [`Self::MatchParent`] — per CSS Text 4 §7.2 resolves at cascade
///   time to the *parent's* computed `text-align`. The cascade folds
///   `MatchParent` into a concrete align so the line-emit path never
///   sees this variant.
/// * Every other variant carries the same semantics as the matching
///   `text-align` keyword (and is consumed by the LAST-line emit path
///   only).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextAlignLastValue {
    /// Initial value. Last line falls back to `Start` when the
    /// paragraph is justified, else mirrors the paragraph's
    /// `text-align`.
    #[default]
    Auto,
    /// Logical start. Same semantics as `text-align: start`.
    Start,
    /// Logical end. Same semantics as `text-align: end`.
    End,
    /// Physical left. Same semantics as `text-align: left`.
    Left,
    /// Physical right. Same semantics as `text-align: right`.
    Right,
    /// Centred. Same semantics as `text-align: center`.
    Center,
    /// Justified. Same semantics as `text-align: justify` — stretches
    /// inter-word glue on the last line as well.
    Justify,
    /// Resolves at cascade time to the parent's computed
    /// `text-align`. Per CSS Text 4 §7.2 ("match-parent computes to
    /// the computed value of text-align of the parent element"). The
    /// cascade collapses this into one of the concrete variants
    /// above, so the line-emit path never sees `MatchParent`.
    MatchParent,
}

/// `hanging-punctuation` value (CSS Text 4 §9.2 — Issue 308).
///
/// Lets punctuation glyphs at the line edges hang *past* the content
/// edge so a justified text block reads optically straight. The
/// grammar is a set of independent flags:
///
/// ```text
/// none | [ first || [ force-end | allow-end ] || last ]
/// ```
///
/// Each flag is captured as a `bool`/sub-enum; the initial value is
/// the all-`none` struct ([`Self::is_none`] is `true`). The property
/// is **inherited** per spec.
///
/// * `first` — an opening quote / bracket at the very *start* of a
///   line hangs into the start margin (its advance does not count
///   toward the line's start inset; the engine paints it at a
///   negative x).
/// * `last` — a closing quote / bracket at the very *end* of a line
///   hangs into the end margin.
/// * `force-end` / `allow-end` — a stop / comma (and the hyphenation
///   hyphen) at a line end hangs into the end margin. The engine
///   treats both identically (the `force-` vs `allow-` distinction
///   only affects whether the breaker is *required* to fit the stop
///   inside the line; the engine's K-P break already places stops at
///   line ends naturally, so both simply enable the end-hang). The
///   two are mutually exclusive in the grammar; [`Self::end`] records
///   which (if either) was seen.
///
/// For a line whose end-hang is active under justify, the glue
/// stretch target *excludes* the hanging glyph's advance so the
/// optical right edge stays flush.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HangingPunctuationValue {
    /// `first` flag — opening punctuation hangs at line start.
    pub first: bool,
    /// `last` flag — closing punctuation hangs at line end.
    pub last: bool,
    /// `force-end` / `allow-end` flag (mutually exclusive) — a stop /
    /// comma at a line end hangs into the end margin.
    pub end: HangingPunctuationEnd,
}

impl HangingPunctuationValue {
    /// `true` when no flag is set — the initial value (`none`). The
    /// layout pipeline gates the entire feature on `!is_none()` so the
    /// default keeps the WASM-parity byte stream byte-identical.
    #[must_use]
    pub fn is_none(self) -> bool {
        !self.first && !self.last && matches!(self.end, HangingPunctuationEnd::None)
    }

    /// `true` when a line-end stop / closing glyph should hang (either
    /// `last` or `force-end` / `allow-end` is set).
    #[must_use]
    pub fn hangs_end(self) -> bool {
        self.last || !matches!(self.end, HangingPunctuationEnd::None)
    }
}

/// The `force-end` / `allow-end` sub-keyword of `hanging-punctuation`
/// (CSS Text 4 §9.2 — Issue 308). Mutually exclusive in the grammar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HangingPunctuationEnd {
    /// Neither `force-end` nor `allow-end` present.
    #[default]
    None,
    /// `force-end` — a stop at a line end is forced to hang.
    Force,
    /// `allow-end` — a stop at a line end is permitted to hang.
    Allow,
}

/// `line-height` value (CSS 2.1 §10.8 — Issue 167).
///
/// Controls the height of the inline line-box generated for each line
/// of text. The initial value is [`Self::Normal`], whose used value is
/// UA-defined; the engine resolves it to `font-size * 1.2` (the
/// CSS 2.1 §10.8.1 "approximation" — close to Chrome's
/// font-metrics-driven value for Noto Sans). A font-metrics-driven
/// `Normal` is deferred to a Phase 7 follow-up (Issue 167.A).
///
/// `line-height` is an **inherited** property (CSS 2.1 §10.8):
/// authors set it once on a block-level ancestor and every descendant
/// paragraph follows.
///
/// The declared forms and their **computed-value** rules (CSS 2.1
/// §10.8.1 — Issue 403):
///
/// * [`Self::Normal`] — UA-defined. Computed value is the keyword;
///   the engine resolves it from font metrics at layout time.
/// * [`Self::Number`] — bare number (`1.4`). Computed value is the
///   **number itself** (inherited as a factor), so descendants scale
///   relative to their own `font-size`.
/// * [`Self::Length`] — explicit length (`24pt`, `1.5em`, `12px`).
///   Computes to an **absolute length at the declaring element**:
///   `em`/`rem` resolve against the element's own / root `font-size`
///   during the cascade ([`crate::computed::compute`]), and that
///   resolved `pt` length is what descendants inherit.
/// * [`Self::Percent`] — percentage of the element's **own**
///   `font-size`. Computes to an absolute length at the declaring
///   element; the length (not the percentage) inherits.
/// * [`Self::Calc`] — a `calc()` whose `em`/`rem`/`%` terms could not
///   be folded at parse time. Resolved to an absolute length during
///   the cascade exactly like `Length`/`Percent` (a percent term in a
///   `line-height` calc keys off the element's own `font-size`).
///
/// Computed styles produced by the cascade therefore only ever carry
/// `Normal`, `Number`, or a `pt`-denominated `Length` — the
/// `Percent` / relative-`Length` / `Calc` forms exist between parse
/// and compute only.
///
/// Pre-Issue-167 the engine had no `line-height` property at all and
/// hard-coded the line-box height at `font-size * 1.25` via the
/// [`crate::layout::inline::line_height_for`] helper. Issue 167 wires
/// the cascade end-to-end + flips the `Normal` multiplier from `1.25`
/// to `1.2` (matching the CSS 2.1 §10.8.1 reference). Issue 403 moved
/// %/em/rem resolution from layout time to computed-value time so the
/// resolved length (not the symbolic form) inherits, per §10.8.1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LineHeightValue {
    /// `line-height: normal` (initial value per CSS 2.1 §10.8). The
    /// used value is UA-defined; the engine resolves to
    /// `font-size * 1.2` as a pragmatic first cut. Issue 167.A tracks
    /// the font-metrics-driven follow-up.
    #[default]
    Normal,
    /// `line-height: <number>` — bare unitless multiplier. The used
    /// value is `font-size * n` resolved at the element bearing the
    /// declaration; per CSS 2.1 §10.8 the **number** is inherited, so
    /// descendants scale relative to their own `font-size`.
    Number(f32),
    /// `line-height: <length>` — explicit length (`24pt`, `1.5em`,
    /// `12px`, etc.). The compute pass resolves `em`/`rem` against
    /// the declaring element's own / root `font-size` (Issue 403), so
    /// computed styles always carry an absolute `pt` length here and
    /// descendants inherit that length, not the relative form.
    Length(LengthValue),
    /// `line-height: <percentage>` — `n%` resolves to
    /// `font-size * n / 100` **at the declaring element** during the
    /// cascade (Issue 403); the computed style carries the resolved
    /// [`Self::Length`], so this variant never survives into a
    /// computed style produced by the cascade.
    Percent(f32),
    /// `line-height: calc(...)` with a still-relative term
    /// (`em`/`rem`/`%`) that could not be folded at parse time
    /// (Issue 403; an absolute calc folds to [`Self::Length`] at
    /// parse). The compute pass folds `em`/`rem` against the
    /// element's own / root `font-size` and the percent term against
    /// the element's own `font-size` (per CSS 2.1 §10.8.1 line-height
    /// percentages key off font-size), producing [`Self::Length`] —
    /// like `Percent`, this variant never survives into a computed
    /// style produced by the cascade.
    Calc(CalcLength),
}

/// Declared `box-shadow` value (CSS Backgrounds 3 §6.2 — Issue 41).
///
/// Phase 2 ships a **single shadow** per box, **non-inset** only:
///
/// * `offset_x`, `offset_y`: horizontal / vertical offset of the shadow
///   from the box's border-box, in the declared length grammar.
/// * `blur_radius`: optional blur radius (clamped non-negative). When
///   `0` the PDF emit takes a fast filled-rect path; when positive the
///   emit rasterises a separable-Gaussian bitmap and embeds it as an
///   `/DeviceRGB` image XObject + alpha-only `/SMask`.
/// * `spread_radius`: optional positive (expand) / negative (contract)
///   length applied uniformly to every edge of the shadow box.
/// * `color`: the shadow tint (`currentColor` when no `<color>` token is
///   present — the compute pass folds the cascaded `color` in then).
///   `None` here means "no explicit colour token written"; the parser
///   never produces an alpha channel because the engine's `Rgb` type is
///   opaque-only (alpha is dropped at parse time per the existing
///   `parse_color_function` path).
///
/// Inset shadows + multi-shadow stacks (`a, b, c`) are deferred to
/// Phase 3 — the issue brief lists both as out of scope.
///
/// Issue 98 (closes DEVIATIONS 73.D) — `color` widened from
/// `Option<Rgb>` to `Option<crate::css::value::Color>` so a
/// typed `box-shadow: 0 4pt 8pt cmyk(...)` declaration survives the
/// parse boundary verbatim. `Color::Named` / `Color::Spot` carry owned
/// `String`s, so `BoxShadowValue` is no longer `Copy`.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxShadowValue {
    /// `<offset-x>` length token.
    pub offset_x: LengthValue,
    /// `<offset-y>` length token.
    pub offset_y: LengthValue,
    /// Optional `<blur-radius>`. Absent ≡ `0`. Clamped non-negative at
    /// parse time.
    pub blur_radius: Option<LengthValue>,
    /// Optional `<spread-radius>`. Absent ≡ `0`. CSS Backgrounds 3 §6.2
    /// allows negative spread (which contracts the shadow); the parser
    /// preserves the sign verbatim.
    pub spread_radius: Option<LengthValue>,
    /// Explicit `<color>` token. `None` means the cascaded `color`
    /// applies (CSS Backgrounds 3 §6.2 — "If a color is not specified,
    /// the value of the color property is used"). Typed
    /// [`crate::css::value::Color`] since Issue 98.
    pub color: Option<crate::css::value::Color>,
    /// The `inset` keyword.
    pub inset: bool,
}

/// Declared `text-shadow` value (CSS Text Decoration 4 §10 — Issue 207).
///
/// CSS Text Decoration 4 §10 grammar:
/// `none | [<color>? && <length>{2,3}]#` — comma-separated shadow list,
/// each with optional colour and 2-3 lengths
/// (`<offset-x> <offset-y> <blur-radius>?`).
///
/// `text-shadow` has no `inset` keyword (unlike `box-shadow`) and no
/// spread radius, so the carrier is narrower than [`BoxShadowValue`].
/// The parser emits an empty `Vec` for the `none` keyword (and the
/// CSS-wide-keyword fast path); the compute pass treats an empty list
/// as the initial value.
#[derive(Clone, Debug, PartialEq)]
pub struct TextShadowValue {
    /// `<offset-x>` length token. Positive = right.
    pub offset_x: LengthValue,
    /// `<offset-y>` length token. Positive = down.
    pub offset_y: LengthValue,
    /// Optional `<blur-radius>` length token. Absent ≡ `0`. Clamped
    /// non-negative at parse time per CSS Text Decoration 4 §10.
    pub blur_radius: Option<LengthValue>,
    /// Optional `<color>` token. `None` means the cascaded `color`
    /// applies (CSS Text Decoration 4 §10 — "If a color is not
    /// specified, the value of the color property is used").
    pub color: Option<crate::css::value::Color>,
}

/// Declared `border-radius` value for one corner. CSS Backgrounds 3
/// §5.5 allows an elliptical radius (`<length-percentage>{1,2}`): the
/// two axes are modelled as an independent pair. The circular form
/// (`border-radius: 8pt`) sets `horizontal == vertical`; the elliptical
/// `/` form (`border-radius: 40pt / 20pt`) sets them independently —
/// Issue 398 wired the parser/compute/emit through end-to-end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderRadiusCorner {
    /// `<length-percentage>` for the horizontal radius (x-axis) — the
    /// pre-`/` value in the elliptical shorthand.
    pub horizontal: LengthValue,
    /// `<length-percentage>` for the vertical radius (y-axis). Equals
    /// `horizontal` for the circular form; the elliptical (`/`) form
    /// (Issue 398) sets it to the post-`/` value independently.
    pub vertical: LengthValue,
}

impl BorderRadiusCorner {
    /// Construct a circular radius — both axes equal.
    #[must_use]
    pub fn circular(length: LengthValue) -> Self {
        Self {
            horizontal: length,
            vertical: length,
        }
    }
}

impl Default for BorderRadiusCorner {
    /// CSS Backgrounds 3 §5.5 initial value: `0`.
    fn default() -> Self {
        let zero = LengthValue::new(0.0, crate::css::value::LengthUnit::Px);
        Self {
            horizontal: zero,
            vertical: zero,
        }
    }
}

/// Declared `border-radius` shorthand value (CSS Backgrounds 3 §5.5).
///
/// Carries one [`BorderRadiusCorner`] per corner. The parser fills the
/// four corners from the CSS 1-/2-/3-/4-value forms (top-left, top-right,
/// bottom-right, bottom-left — clockwise from the top-left). Longhand
/// declarations target one corner.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderRadiusValue {
    pub top_left: BorderRadiusCorner,
    pub top_right: BorderRadiusCorner,
    pub bottom_right: BorderRadiusCorner,
    pub bottom_left: BorderRadiusCorner,
}

/// `table-layout` keyword (CSS 2.1 §17.5.2). `Auto` consults every
/// cell's content for column widths; `Fixed` consults only the first
/// row + `<col>` widths (and is much cheaper to lay out).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TableLayoutValue {
    /// `table-layout: auto` (initial value) — content-aware column
    /// widths. Issue 39's basic layout pass implements this mode.
    #[default]
    Auto,
    /// `table-layout: fixed` — column widths come from the first row's
    /// cells + `<col>` declarations only; auto columns share the
    /// remainder equally and rows beyond the first never affect widths
    /// (CSS 2.1 §17.5.2.1). Issue 374 implements this mode for tables
    /// with a definite `width`; a `table-layout: fixed` table with
    /// `width: auto` falls back to the auto algorithm (the spec leaves
    /// auto-width fixed tables to the auto path).
    Fixed,
}

/// Declared `border-spacing` value. CSS 2.1 §17.6.1 allows one or two
/// lengths — the optional second length is the vertical spacing; when
/// only one is given it applies to both axes.
///
/// The values stay in declared form ([`LengthValue`]) here; the compute
/// pass resolves them to points (the initial value is `0` on both
/// axes — CSS 2.1 §17.6.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderSpacingValue {
    /// Horizontal spacing between cells.
    pub horizontal: LengthValue,
    /// Vertical spacing between cells. When the author wrote a single
    /// length this equals `horizontal`.
    pub vertical: LengthValue,
}

impl Default for BorderSpacingValue {
    /// CSS 2.1 §17.6.1 initial value: `0` on both axes. We materialise
    /// the zero with `LengthUnit::Px` because every cascade path
    /// already accepts `0px` as "zero, no unit-dependent resolution".
    fn default() -> Self {
        let zero = LengthValue::new(0.0, crate::css::value::LengthUnit::Px);
        Self {
            horizontal: zero,
            vertical: zero,
        }
    }
}

/// `align-items` / `align-self` keyword (CSS Box Alignment 3 §5). Maps
/// onto taffy's [`taffy::AlignItems`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AlignItemsValue {
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    #[default]
    Stretch,
    /// `auto` for `align-self` — defer to the container's `align-items`.
    /// Invalid on `align-items` itself; the parser refuses it there.
    Auto,
}

/// Resolved `vertical-align` (CSS 2.1 §10.8.1 — Issue 92).
///
/// The typed surface covers the values an inline run actually shifts
/// by:
/// * [`Self::Baseline`] (initial value) — no shift.
/// * [`Self::Sub`] / [`Self::Super`] — drop / raise the run's baseline
///   by the font's OS/2 `ySubscriptYOffset` / `ySuperscriptYOffset`
///   when present, em-ratio fallback (-0.20 em / +0.33 em) otherwise
///   (Issue 338; see DEVIATIONS 56.3 for the fallback constants).
/// * [`Self::Length`] — an explicit point offset (positive = raise).
/// * [`Self::Percent`] — fraction of the run's line-height; positive
///   raises (CSS 2.1 §10.8.1).
///
/// Issue 338 added typed [`Self::Middle`] / [`Self::TextTop`] /
/// [`Self::TextBottom`] variants (CSS 2.1 §10.8.1 inline semantics,
/// resolved by the inline layout pass against the parent's font
/// metrics). Issue 370 added typed [`Self::Top`] / [`Self::Bottom`]
/// variants for the CSS 2.1 §17.5.3 table-cell path; the inline layout
/// pass treats `top` / `bottom` as no-shift (`baseline`) because the
/// line-box-relative inline semantics need a two-pass line layout
/// (deferred; see the Issue 338 DEVIATIONS entry). The table-cell
/// consumer (`crate`-external, in `otisk-layout`/`otisk-page`) reads
/// `top` / `middle` / `bottom` / `baseline` from the CELL's computed
/// style with the §17.5.3 cell semantics — distinct from the inline
/// axis meaning of [`Self::Middle`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VerticalAlignValue {
    /// Initial value — no baseline shift on the inline run.
    #[default]
    Baseline,
    /// `sub` — drop the run by the font's OS/2 `ySubscriptYOffset`
    /// when present, else ≈ 0.20 × `font-size` (Issue 338 / DEVIATIONS
    /// 56.3). The companion `font-size` reduction CSS Inline 3 §4.1
    /// specifies for the `<sub>` element is NOT folded in here; it's a
    /// separate `font-size: 0.83em` declaration.
    Sub,
    /// `super` — raise the run by the font's OS/2
    /// `ySuperscriptYOffset` when present, else ≈ 0.33 × `font-size`.
    /// Same caveat as [`Self::Sub`] about font-size.
    Super,
    /// `middle` — align the vertical midpoint of the box with the
    /// parent's baseline plus half the parent's x-height (CSS 2.1
    /// §10.8.1). Issue 338; the x-height comes from OS/2 `sxHeight`
    /// with the usvg/Firefox `0.45 × (ascent − descent)` fallback.
    Middle,
    /// `text-top` — align the top of the box with the top of the
    /// parent's content area (parent font ascent). Issue 338.
    TextTop,
    /// `text-bottom` — align the bottom of the box with the bottom of
    /// the parent's content area (parent font descent). Issue 338.
    TextBottom,
    /// `top` — for table cells (CSS 2.1 §17.5.3) align the cell content's
    /// top with the top of the cell box (`dy = 0`). For inline content
    /// this is line-box-relative and not yet implemented, so the inline
    /// pass treats it as [`Self::Baseline`] (no shift). Issue 370.
    Top,
    /// `bottom` — for table cells (CSS 2.1 §17.5.3) align the cell
    /// content's bottom with the bottom of the cell box
    /// (`dy = cell_h − content_h`). For inline content this is
    /// line-box-relative and not yet implemented, so the inline pass
    /// treats it as [`Self::Baseline`] (no shift). Issue 370.
    Bottom,
    /// Explicit length offset in points. Positive = raise; negative =
    /// drop. The parser pre-resolves px / mm / cm / in / pc / em / rem
    /// to points so the compute pass doesn't have to look at units
    /// twice. `em` / `rem` are kept as [`LengthValue`] here (resolved
    /// against the element's own font-size at compute time).
    Length(LengthValue),
    /// Percentage of the run's line-height. Positive raises.
    Percent(f32),
}

/// One of the Phase 1 whitelisted properties, plus an `Unknown` sink.
///
/// Each variant carries the declared value for that property as a typed
/// [`CssValue`]. Per-property invariants enforced by the parser:
///
/// * `Color` / `BackgroundColor` carry `CssValue::Color`.
/// * `FontSize` / `PaddingTop` / `MarginTop` / `Width` / `Height` carry
///   `CssValue::Length`.
/// * `FontFamily` carries `CssValue::Ident`.
/// * A CSS-wide keyword as the whole value of any of these properties is
///   [`Property::CssWide`] instead, whatever the property.
/// * `FontWeight` carries `CssValue::Number` (the numeric form), or an
///   `Ident` for `bold` / `normal`.
/// * `Display` carries its own narrow [`DisplayValue`] enum (rather than
///   a generic [`CssValue::Ident`]) so the compute pass can dispatch
///   directly without re-parsing the keyword.
///
/// The cascade does **not** care about the inner value — it just sorts
/// declarations. Issue 14 reads the variant tag, dispatches on the inner
/// `CssValue`, and produces the computed value.
#[derive(Clone, Debug, PartialEq)]
pub enum Property {
    Color(CssValue),
    FontSize(CssValue),
    FontFamily(CssValue),
    FontWeight(CssValue),

    Padding(CssValue),
    /// `padding` shorthand with 2-4 values per CSS 2.1 §8.5.4. The
    /// array is `[top, right, bottom, left]` after expansion. Single-
    /// value `padding: 1em` keeps using [`Property::Padding`]. Boxed so
    /// the enum variant stays a single pointer.
    PaddingShorthand(Box<[CssValue; 4]>),
    PaddingTop(CssValue),
    PaddingRight(CssValue),
    PaddingBottom(CssValue),
    PaddingLeft(CssValue),

    Margin(CssValue),
    /// `margin` shorthand with 2-4 values per CSS 2.1 §8.3. Order +
    /// boxing rationale: see [`Property::PaddingShorthand`].
    MarginShorthand(Box<[CssValue; 4]>),
    MarginTop(CssValue),
    MarginRight(CssValue),
    MarginBottom(CssValue),
    MarginLeft(CssValue),

    Width(CssValue),
    Height(CssValue),

    BackgroundColor(CssValue),

    /// `border` shorthand (CSS 2.1 §8.5.4): the
    /// `<line-width> || <line-style> || <color>` components, the same
    /// for all four sides.
    Border(BorderShorthand),
    /// `border-width` with 1–4 `<line-width>` values expanded per CSS
    /// 2.1 §8.5.1 to `[top, right, bottom, left]` (Issue 407 — named
    /// widths `thin` / `medium` / `thick` pre-resolve to 1pt / 3pt /
    /// 5pt at parse time, mirroring the per-edge longhands). Boxed so
    /// the enum variant stays a single pointer.
    BorderWidthShorthand(Box<[LengthValue; 4]>),
    /// `border-color` with 1–4 `<color>` values expanded per CSS 2.1
    /// §8.5.4 to `[top, right, bottom, left]` (Issue 407).
    BorderColorShorthand(Box<[crate::css::value::Color; 4]>),
    /// `border-style` with 1–4 `<line-style>` keywords expanded per
    /// CSS 2.1 §8.5.3 to `[top, right, bottom, left]` (Issue 407).
    BorderStyleShorthand(Box<[BorderStyleValue; 4]>),

    /// `border-top` shorthand (Issue 61) — sets `border-top-width`,
    /// `border-top-style`, `border-top-color` on a single side.
    BorderTop(BorderShorthand),
    /// `border-right` shorthand.
    BorderRight(BorderShorthand),
    /// `border-bottom` shorthand.
    BorderBottom(BorderShorthand),
    /// `border-left` shorthand.
    BorderLeft(BorderShorthand),

    /// `border-top-color` longhand (Issue 202 — CSS Borders 4). Sets the
    /// colour of the top border edge only, leaving width / style alone.
    /// Cf. the four-sided [`Property::BorderColor`] and the per-side
    /// [`Property::BorderTop`] shorthand, which both already write into
    /// `border.top.color`; this variant exposes the standalone longhand
    /// so authors can update one edge without reseting the others.
    BorderTopColor(CssValue),
    /// `border-right-color` longhand — see [`Property::BorderTopColor`].
    BorderRightColor(CssValue),
    /// `border-bottom-color` longhand — see [`Property::BorderTopColor`].
    BorderBottomColor(CssValue),
    /// `border-left-color` longhand — see [`Property::BorderTopColor`].
    BorderLeftColor(CssValue),

    /// `border-top-style` longhand (Issue 203 — CSS Borders 4 §3.1).
    /// Sets the line style of the top border edge only, leaving width /
    /// colour alone. Mirrors [`Property::BorderTopColor`]: the four-sided
    /// [`Property::BorderStyle`] longhand and per-side
    /// [`Property::BorderTop`] shorthand both write into
    /// `border.top.style` already; this variant exposes the standalone
    /// longhand so authors can update one edge without re-emitting the
    /// surrounding shorthand.
    BorderTopStyle(CssValue),
    /// `border-right-style` longhand — see [`Property::BorderTopStyle`].
    BorderRightStyle(CssValue),
    /// `border-bottom-style` longhand — see [`Property::BorderTopStyle`].
    BorderBottomStyle(CssValue),
    /// `border-left-style` longhand — see [`Property::BorderTopStyle`].
    BorderLeftStyle(CssValue),

    /// `border-top-width` longhand (Issue 204 — CSS Borders 4 §3.2).
    /// Sets the line width of the top border edge only, leaving style /
    /// colour alone. Accepts `<length>` or the named widths `thin` /
    /// `medium` / `thick`, kept here as a `CssValue` so the compute pass
    /// resolves `em` / `rem` against the cascaded font-size alongside
    /// every other length on the cascade.
    BorderTopWidth(CssValue),
    /// `border-right-width` longhand — see [`Property::BorderTopWidth`].
    BorderRightWidth(CssValue),
    /// `border-bottom-width` longhand — see [`Property::BorderTopWidth`].
    BorderBottomWidth(CssValue),
    /// `border-left-width` longhand — see [`Property::BorderTopWidth`].
    BorderLeftWidth(CssValue),

    /// `outline` shorthand (Issue 208 — CSS UI 4 §3). Carries the
    /// pre-expanded [`OutlineShorthand`] payload; the cascade apply pass
    /// writes every outline longhand (including `outline-offset`, which
    /// resets to its initial `0` per CSS Cascade 4 §3.4.3).
    Outline(OutlineShorthand),
    /// `outline-color` longhand (Issue 208 — CSS UI 4 §3.1). Accepts
    /// `<color> | invert | auto`. v1 collapses `invert` / `auto` to the
    /// cascaded `color` at apply time (see [`OutlineShorthand`]).
    OutlineColor(CssValue),
    /// `outline-style` longhand (Issue 208 — CSS UI 4 §3.2). Accepts
    /// `auto | <border-style>`. v1 collapses `auto` to `solid`.
    OutlineStyle(CssValue),
    /// `outline-width` longhand (Issue 208 — CSS UI 4 §3.3). Accepts
    /// `<length>` or the named widths `thin` / `medium` / `thick`.
    OutlineWidth(CssValue),
    /// `outline-offset` longhand (Issue 208 — CSS UI 4 §3.4). `<length>`
    /// — positive values move the outline OUTSIDE the border edge.
    OutlineOffset(CssValue),

    /// `border-image` shorthand (Issue 228 — CSS Backgrounds 4 §6).
    /// Carries the pre-expanded [`BorderImageShorthand`] payload; the
    /// cascade apply pass writes every border-image longhand the
    /// shorthand covers and resets the rest to their initial values
    /// per CSS Cascade 4 §3.4.3. v1 ships parser + cascade only — the
    /// 9-slice rasterising emit (load source, slice, render corners /
    /// edges / optional fill) is deferred.
    BorderImage(BorderImageShorthand),
    /// `border-image-source` longhand (Issue 228 — §6.1).
    /// Non-inherited; initial value [`BorderImageSourceValue::None_`].
    BorderImageSource(BorderImageSourceValue),
    /// `border-image-slice` longhand (Issue 228 — §6.2).
    /// Non-inherited; initial value `100%` on every side.
    BorderImageSlice(BorderImageSliceValue),
    /// `border-image-width` longhand (Issue 228 — §6.3).
    /// Non-inherited; initial value `1` on every side (one times the
    /// corresponding `border-*-width`).
    BorderImageWidth(BorderImageWidthValue),
    /// `border-image-outset` longhand (Issue 228 — §6.4).
    /// Non-inherited; initial value `0` on every side.
    BorderImageOutset(BorderImageOutsetValue),
    /// `border-image-repeat` longhand (Issue 228 — §6.5).
    /// Non-inherited; initial value [`BorderImageRepeatMode::Stretch`]
    /// on both axes.
    BorderImageRepeat(BorderImageRepeatValue),

    /// `list-style` shorthand (Issue 218 — CSS Lists 3 §3.4). Carries
    /// the pre-expanded [`ListStyleShorthand`] payload; the cascade
    /// apply pass writes every list-style longhand (each `None` sub-
    /// field resets the matching longhand to its initial value per CSS
    /// Cascade 4 §3.4.3).
    ListStyle(ListStyleShorthand),
    /// `list-style-type` longhand (Issue 218 — CSS Lists 3 §3.3).
    /// Inherited per §3.3. Initial value `Disc`.
    ListStyleType(ListStyleTypeValue),
    /// `list-style-position` longhand (Issue 218 — CSS Lists 3 §3.2).
    /// Inherited per §3.2. Initial value `Outside`.
    ListStylePosition(ListStylePositionValue),
    /// `list-style-image` longhand (Issue 218 — CSS Lists 3 §3.1).
    /// Inherited per §3.1. Initial value `None_`.
    ListStyleImage(ListStyleImageValue),

    /// `display` keyword. Carries the narrow [`DisplayValue`] enum so
    /// Issue 15's box-tree builder can dispatch on the variant without
    /// re-parsing the source token.
    Display(DisplayValue),

    /// `white-space` keyword (CSS Text 3 §3). Controls whitespace
    /// collapse, newline handling and soft-wrap opportunities during
    /// inline shaping. See [`WhiteSpaceValueRaw`].
    WhiteSpace(WhiteSpaceValueRaw),

    /// `text-decoration` / `text-decoration-line` (CSS Text Decoration
    /// 4 §2). v1 supports the three line keywords; the rest of the
    /// shorthand (color, style, thickness) parses but collapses to
    /// the default. See [`TextDecorationLineRaw`].
    TextDecoration(TextDecorationLineRaw),

    /// `text-decoration-line` longhand (Issue 206 — CSS Text Decoration
    /// 4 §2.1). Grammar matches the line-keyword set carried by the
    /// shorthand (`none | underline | overline | line-through | blink`);
    /// `blink` parses to `None_` (the spec marks it as not producing a
    /// rendering on the print target). Non-inherited per §2.1.
    TextDecorationLine(TextDecorationLineRaw),
    /// `text-decoration-color` longhand (Issue 206 — CSS Text Decoration
    /// 4 §2.3). Carries a [`CssValue::Color`]; initial value
    /// `currentColor` is resolved at apply time against the cascaded
    /// `color`. Non-inherited per §2.3.
    TextDecorationColor(CssValue),
    /// `text-decoration-style` longhand (Issue 206 — CSS Text Decoration
    /// 4 §2.2). See [`TextDecorationStyleValue`]. Non-inherited per §2.2.
    TextDecorationStyle(TextDecorationStyleValue),
    /// `text-decoration-thickness` longhand (Issue 206 — CSS Text
    /// Decoration 4 §3). Carries a [`CssValue`] so percentages survive
    /// to compute time alongside `<length>` and the named keywords
    /// (`auto`, `from-font`). Non-inherited per §3.
    TextDecorationThickness(CssValue),

    /// `text-underline-offset` (Issue 227 — CSS Text Decoration 4 §5.1).
    /// Carries a [`CssValue`] so `auto`, lengths, and percentages all
    /// survive to compute time; the percentage resolves against `1em`
    /// (the cascaded `font-size`) per §5.1. Inherited per §5.1.
    TextUnderlineOffset(CssValue),
    /// `text-underline-position` (Issue 227 — CSS Text Decoration 4
    /// §5.2). Keyword-only. Inherited per §5.2. v1 stores every
    /// keyword on the computed style but the emit pass still draws
    /// the underline at the `Auto` position (the descender-aware
    /// `under` path and the OpenType `from-font` metric are
    /// follow-ups; the vertical-writing-mode `left`/`right` keywords
    /// have no horizontal-flow effect).
    TextUnderlinePosition(TextUnderlinePositionValue),
    /// `text-decoration-skip-ink` (Issue 227 — CSS Text Decoration 4
    /// §5.3). Keyword-only. Inherited per §5.3. v1 lands parser +
    /// cascade only; the PDF emitter still paints a continuous
    /// stroke. Per-glyph descender detection is a follow-up.
    TextDecorationSkipInk(TextDecorationSkipInkValue),

    /// CSS Text Decoration 4 §6 — `text-emphasis` shorthand. Issue 233.
    ///
    /// Inherited per §6 (both longhands inherit; the shorthand follows
    /// suit per CSS Cascade 4 §3.4.3). v1 ships parser + cascade only —
    /// CJK emphasis marks are non-trivial to render (per-character mark
    /// placement, font-metric integration) and are a deferred follow-up.
    /// The cascade carries the resolved longhands so a future emit pass
    /// can consume them without a stylesheet-side change.
    TextEmphasis(TextEmphasisShorthand),

    /// CSS Text Decoration 4 §6.2 — `text-emphasis-style` longhand.
    /// Issue 233. Inherited. Initial value `none`. See
    /// [`TextEmphasisStyleValue`] for the shape / fill / string grammar.
    TextEmphasisStyle(TextEmphasisStyleValue),

    /// CSS Text Decoration 4 §6.2 — `text-emphasis-color` longhand.
    /// Issue 233. Inherited. Initial value `currentColor`. Mirrors the
    /// [`Self::TextDecorationColor`] surface — a `CurrentColor` payload
    /// collapses to a `None` sentinel on the computed style so the emit
    /// pass falls back to the cascaded `color`.
    TextEmphasisColor(CssValue),

    /// CSS Text Decoration 4 §6.3 — `text-emphasis-position` longhand.
    /// Issue 233. Inherited. Initial value `over right`. The horizontal
    /// half only matters for vertical writing modes; the cascade carries
    /// it verbatim regardless.
    TextEmphasisPosition(TextEmphasisPositionValue),

    /// CSS Text Decoration 4 §10 — `text-shadow`. Comma-separated list
    /// of shadow descriptors painted underneath each glyph. **Inherited**
    /// per §10. An empty `Vec` is the `none` keyword (initial value);
    /// each entry carries the two mandatory offsets, an optional blur
    /// radius, and an optional explicit colour (falling back to the
    /// cascaded `color`). Issue 207.
    TextShadow(Vec<TextShadowValue>),

    /// CSS Positioned Layout 3 §3 — `top` / `right` / `bottom` /
    /// `left`. Used as inset values when the element's `position`
    /// is `absolute`, `relative`, or `fixed`. Issue 183.
    Top(CssValue),
    Right(CssValue),
    Bottom(CssValue),
    Left(CssValue),

    /// CSS Logical Properties 1 §4 — 2-value logical shorthands for
    /// `margin` / `padding` / `inset` (Issue 216). v1 routes the
    /// singular logical longhands (`margin-block-start`, …) to their
    /// physical equivalents at parse time and emits these
    /// 2-value-shorthand variants for the axis-paired forms
    /// (`margin-block` / `margin-inline` / …). The cascade resolves
    /// each pair to the two physical edges fixed by the
    /// `horizontal-tb` + `ltr` mapping.
    MarginBlock(LogicalPair),
    MarginInline(LogicalPair),
    PaddingBlock(LogicalPair),
    PaddingInline(LogicalPair),
    InsetBlock(LogicalPair),
    InsetInline(LogicalPair),

    /// CSS Logical Properties 1 §6.2 — `inset` shorthand. 1 / 2 / 3 /
    /// 4 values map to top / right / bottom / left under the same
    /// `margin` / `padding`-style expansion (Issue 216).
    Inset(InsetShorthand),

    /// CSS Logical Properties 1 §4.3 — `border-block` / `border-inline`
    /// 2-edge per-side shorthands (Issue 235). v1 routes the singular
    /// `border-block-start` / `border-block-end` / `border-inline-start`
    /// / `border-inline-end` forms DIRECTLY to their physical
    /// equivalents at parse time (no new variant for those), but the
    /// 2-edge axis shorthand carries a single [`BorderShorthand`] that
    /// the cascade applies to BOTH covered physical edges per §4.3 —
    /// `border-block: 1pt solid red` is shorthand for
    /// `border-block-start: 1pt solid red; border-block-end: 1pt solid red`.
    ///
    /// v1 only supports the single-value form (both edges receive the
    /// same `BorderShorthand`); the optional per-edge two-value form
    /// (`border-block: <decl> <decl>`) is a follow-up — the existing
    /// `border-{top,bottom}` declarations remain the workaround.
    ///
    /// Same `horizontal-tb` + `ltr` v1 simplification as Issue 216:
    /// `block-start → top`, `block-end → bottom`, `inline-start → left`,
    /// `inline-end → right`. Dynamic resolution against per-element
    /// `writing-mode` / `direction` is a future follow-up.
    BorderBlock(BorderShorthand),
    /// See [`Property::BorderBlock`].
    BorderInline(BorderShorthand),

    /// CSS 2.1 §10.4 / §10.7 — `min-width` / `min-height` /
    /// `max-width` / `max-height`. Issue 184.
    MinWidth(CssValue),
    MinHeight(CssValue),
    MaxWidth(CssValue),
    MaxHeight(CssValue),

    /// CSS 2.1 §16.1 — `text-indent` (length / percentage). Indents
    /// the first line of every block-level box. Inherited. Issue 185.
    TextIndent(CssValue),

    /// CSS Fonts 4 §3.2 — `font` shorthand. The parsed payload carries
    /// each longhand the engine recognises (size, family, weight,
    /// style, line-height); unsupported components (variant, stretch)
    /// parse cleanly but drop. Issue 186.
    Font(FontShorthand),

    /// CSS Basic UI 3 §6.1 — `box-sizing`. Issue 189.
    BoxSizing(BoxSizingValue),

    /// CSS Fragmentation 3 §6.2 — `box-decoration-break`. Issue 230.
    ///
    /// Non-inherited. Initial value `slice`. v1 ships parser +
    /// cascade only — the engine's pre-Issue-230 emit path already
    /// renders `slice` semantics, and `clone` is recorded on the
    /// computed style for a future emit pass to consume.
    BoxDecorationBreak(BoxDecorationBreakValue),

    /// CSS Text 4 §10 — `text-wrap`. Issue 243.
    ///
    /// Inherited. Initial value `wrap`. v1 ships parser + cascade
    /// only — `wrap` / `nowrap` lower onto the existing K-P axis,
    /// `balance` / `pretty` / `stable` cascade verbatim but emit
    /// treats them identically to `wrap` until a follow-up wires
    /// the best-fit cost variants.
    TextWrap(TextWrapValue),

    /// CSS Writing Modes 4 §5.1 — `text-orientation`. Issue 243.
    ///
    /// Inherited. Initial value `mixed`. v1 ships parser + cascade
    /// only — the vertical-typography per-glyph rotation pass is a
    /// follow-up; the cascade records the declared value so a future
    /// shaper change lights up without a stylesheet-side change.
    TextOrientation(TextOrientationValue),

    /// CSS Generated Content 3 §3 — `quotes`. Issue 243.
    ///
    /// Inherited. Initial value `auto`. v1 ships parser + cascade
    /// only — the `content: open-quote` / `close-quote` substitution
    /// pass that consumes this value at the inline-builder is a
    /// follow-up; the cascade carries the resolved depth stack.
    Quotes(QuotesValue),

    /// CSS Color 5 §6 — `print-color-adjust`. Issue 244.
    ///
    /// Inherited. Initial value `economy`. v1 ships parser + cascade
    /// only — the PDF emit path already paints every declared colour
    /// byte-for-byte; the cascade records the keyword so a future
    /// background-suppression pass lights up without a stylesheet-
    /// side change.
    PrintColorAdjust(PrintColorAdjustValue),

    /// CSS Fonts 4 §6.5 — `font-variation-settings`. Issue 244.
    ///
    /// Inherited. Initial value `normal` (empty list). Comma-
    /// separated `<string> <number>` pairs that override the
    /// declared variable-font axes. v1 ships parser + cascade only —
    /// the rustybuzz / Skia shaper integration that consumes the
    /// resolved axis list is a deferred follow-up; the cascade
    /// carries the resolved overrides so a future shaper change
    /// lights up without a stylesheet-side change.
    FontVariationSettings(Vec<FontVariationAxis>),

    /// CSS Paged Media 3 §3.4 — `page`. Issue 244.
    ///
    /// Non-inherited. Initial value `auto`. v1 ships parser +
    /// cascade only — the paginator does not yet route fragments to
    /// named `@page` contexts; the cascade carries the resolved
    /// identifier so a future @page-lookup pass lights up without a
    /// stylesheet-side change.
    Page(PageValue),

    /// CSS Shapes 2 §3.1 — `shape-margin`. Issue 245.
    ///
    /// Non-inherited. Initial value `0`. Inflates the `shape-outside`
    /// boundary outwards by the resolved length. v1 ships parser +
    /// cascade only — the float-wrap geometry pass that consumes the
    /// inflation is a deferred follow-up.
    ShapeMargin(crate::css::value::CssValue),

    /// CSS Shapes 2 §3.2 — `shape-image-threshold`. Issue 245.
    ///
    /// Non-inherited. Initial value `0`. Alpha cutoff for the image-
    /// derived `shape-outside` extraction pass. v1 ships parser +
    /// cascade only — the image rasterisation pass is deferred.
    ShapeImageThreshold(ShapeImageThresholdValue),

    /// CSS Fonts 4 §6.6 — `font-language-override`. Issue 245.
    ///
    /// Inherited. Initial value `normal`. Overrides the OpenType
    /// `locl` language tag the shaper resolves against. v1 ships
    /// parser + cascade only — the shaper integration is deferred.
    FontLanguageOverride(FontLanguageOverrideValue),

    /// CSS Fonts 4 §6.7 — `font-optical-sizing`. Issue 245.
    ///
    /// Inherited. Initial value `auto`. v1 ships parser + cascade
    /// only — the variable-font `opsz` axis threading is deferred.
    FontOpticalSizing(FontOpticalSizingValue),

    /// CSS Fonts 4 §11.4 — `font-palette`. Issue 245.
    ///
    /// Inherited. Initial value `normal`. v1 ships parser + cascade
    /// only — the COLR/CPAL palette switch at emit time is deferred.
    FontPalette(FontPaletteValue),

    /// CSS Fonts 4 §6.4 — `font-variant-emoji`. Issue 245.
    ///
    /// Inherited. Initial value `auto`. v1 ships parser + cascade
    /// only — the shaper integration that consumes the keyword is
    /// deferred.
    FontVariantEmoji(FontVariantEmojiValue),

    /// CSS Text 4 (draft) — `text-spacing`. Issue 245.
    ///
    /// Inherited. Initial value `normal`. Shorthand for trim +
    /// autospace components; v1 carries the resolved trim half on
    /// the `Components` variant. Parser + cascade only — the per-
    /// axis spacing pass is deferred.
    TextSpacing(TextSpacingValue),

    /// CSS Text 4 (draft) — `text-spacing-trim`. Issue 245.
    ///
    /// Inherited. Initial value `space-all`. Parser + cascade only.
    TextSpacingTrim(TextSpacingTrimValue),

    /// CSS Text 4 §6 — `line-break`. Issue 245.
    ///
    /// Inherited. Initial value `auto`. Parser + cascade only — the
    /// K-P line-breaker does not yet branch on the resolved value.
    LineBreak(LineBreakValue),

    /// CSS Writing Modes 4 §9.1 — `text-combine-upright`. Issue 245.
    ///
    /// Inherited. Initial value `none`. Parser + cascade only — the
    /// vertical-shaper glyph-cluster combining pass is deferred.
    TextCombineUpright(TextCombineUprightValue),

    /// CSS Backgrounds 3 §3.5 — `background-attachment`. Issue 246.
    /// Non-inherited. Initial value `scroll`. Per-layer
    /// comma-separated list.
    BackgroundAttachment(Vec<BackgroundAttachmentValue>),
    /// CSS Text 4 §7.1 — `text-align-all`. Issue 246.
    /// Inherited. Initial `start`. Longhand of `text-align`.
    TextAlignAll(TextAlignValue),
    /// CSS Text 4 §4 — `white-space-collapse`. Issue 246.
    /// Inherited. Initial `collapse`. Longhand of `white-space`.
    WhiteSpaceCollapse(WhiteSpaceCollapseValue),
    /// CSS Inline 3 §3.2 — `baseline-shift`. Issue 246. Non-inherited.
    BaselineShift(BaselineShiftValue),
    /// CSS Inline 3 §4 — `dominant-baseline`. Issue 246. Inherited.
    DominantBaseline(DominantBaselineValue),
    /// CSS Inline 3 §5.1 — `initial-letter`. Issue 246. Non-inherited.
    InitialLetter(InitialLetterValue),
    /// CSS Inline 3 §5.2 — `initial-letter-align`. Issue 246.
    /// Inherited.
    InitialLetterAlign(InitialLetterAlignValue),
    /// CSS Inline 3 §5.3 — `initial-letter-wrap`. Issue 246. Inherited.
    InitialLetterWrap(InitialLetterWrapValue),
    /// CSS Line Grid (draft) — `line-height-step`. Issue 246.
    /// Inherited. P3.
    LineHeightStep(LineHeightStepValue),
    /// CSS Fonts 4 §3.7 — `font-size-adjust`. Issue 246. Inherited.
    FontSizeAdjust(FontSizeAdjustValue),
    /// CSS Fonts 4 §6.10 — `font-variant-east-asian`. Issue 246.
    /// Inherited.
    FontVariantEastAsian(FontVariantEastAsianValue),
    /// CSS Lists 3 §3.1 — `marker-side`. Issue 246. Inherited. P3.
    MarkerSide(MarkerSideValue),
    /// CSS GCPM 4 §3.2 — `footnote-display`. Issue 246. Non-inherited.
    FootnoteDisplay(FootnoteDisplayValue),
    /// CSS GCPM 4 §3.3 — `footnote-policy`. Issue 246. Non-inherited.
    FootnotePolicy(FootnotePolicyValue),
    /// CSS Paged Media 3 §3.3 — `marks`. Issue 246. Non-inherited.
    Marks(MarksPropertyValue),
    /// CSS Paged Media 3 §3.4 — `bleed`. Issue 246. Non-inherited.
    Bleed(BleedPropertyValue),
    /// CSS Transforms 1 §5.2 — `transform-box`. Issue 246.
    /// Non-inherited.
    TransformBox(TransformBoxValue),
    /// CSS Transforms 2 §5 — `transform-style`. Issue 246.
    /// Non-inherited. P3.
    TransformStyle(TransformStyleValue),
    /// CSS Transforms 2 §6 — `perspective`. Issue 246. Non-inherited.
    /// P3.
    Perspective(PerspectiveValue),
    /// CSS Transforms 2 §6.2 — `perspective-origin`. Issue 246.
    /// Non-inherited. P3.
    PerspectiveOrigin(PerspectiveOriginValue),
    /// CSS Transforms 2 §5.3 — `backface-visibility`. Issue 246.
    /// Non-inherited. P3.
    BackfaceVisibility(BackfaceVisibilityValue),
    /// CSS Overflow 3 §3.3 — `overflow-clip-margin`. Issue 246.
    /// Non-inherited.
    OverflowClipMargin(OverflowClipMarginValue),
    /// CSS Cascade 5 §3.1 — `all` shorthand. Issue 246. v1 ships
    /// parser + cascade-recording only; the resolved keyword does
    /// not yet reset every property in the cascade pass.
    All(AllValue),

    /// CSS Compositing 1 §2.2 — `isolation`. Issue 231.
    ///
    /// Non-inherited. Initial value `auto`. v1 ships parser +
    /// cascade only — the Form XObject `/Group /S /Transparency`
    /// envelope that lifts `isolate` into an actual transparency
    /// group is a deferred follow-up; the cascade carries the
    /// resolved keyword so a future emit pass can consume it.
    Isolation(IsolationValue),

    /// CSS Compositing 1 §3.2 — `background-blend-mode`. Issue 231.
    ///
    /// Non-inherited. Initial value `normal`. Comma-separated list,
    /// one [`BlendMode`] per background layer (reuses the keyword
    /// surface from Issue 80's `mix-blend-mode`). v1 ships parser +
    /// cascade only — the per-layer paint pass needs a different
    /// code path from the whole-element `mix-blend-mode` envelope
    /// and is a deferred follow-up.
    BackgroundBlendMode(Vec<BlendMode>),

    /// CSS Masking 1 §4.2 — `mask-image` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `none`. Comma-separated list, one
    /// entry per mask layer. v1 ships parser + cascade only — the
    /// per-element PDF SMask group that lifts each layer onto a
    /// luminance / alpha mask is a deferred follow-up (requires a Form
    /// XObject mask pipeline).
    MaskImage(Vec<MaskImageValue>),
    /// CSS Masking 1 §4.3 — `mask-mode` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `match-source`. Comma-separated list.
    MaskMode(Vec<MaskModeValue>),
    /// CSS Masking 1 §4.4 — `mask-position` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `0% 0%`. Comma-separated list of
    /// `<position>` (same grammar as `background-position`).
    MaskPosition(Vec<BackgroundPositionValue>),
    /// CSS Masking 1 §4.8 — `mask-repeat` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `repeat`. Reuses the keyword shape
    /// from `background-repeat` (Issue 43).
    MaskRepeat(Vec<BackgroundRepeatValue>),
    /// CSS Masking 1 §4.7 — `mask-clip` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `border-box`. Distinct from
    /// `background-clip` because the spec adds `no-clip` + the SVG
    /// `*-box` keywords (`fill-box`, `stroke-box`, `view-box`).
    MaskClip(Vec<MaskClipValue>),
    /// CSS Masking 1 §4.6 — `mask-origin` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `border-box` (CSS Masking 1 §4.6 —
    /// distinct from `background-origin`'s `padding-box` default).
    MaskOrigin(Vec<MaskOriginValue>),
    /// CSS Masking 1 §4.9 — `mask-size` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `auto`. Reuses [`BackgroundSizeValue`]
    /// because the `<bg-size>` grammars match.
    MaskSize(Vec<BackgroundSizeValue>),
    /// CSS Masking 1 §4.5 — `mask-composite` longhand. Issue 234.
    ///
    /// Non-inherited. Initial value `add`. Comma-separated list.
    MaskComposite(Vec<MaskCompositeValue>),
    /// CSS Masking 1 §4 — `mask` shorthand. Issue 234.
    ///
    /// Parser pre-expands the shorthand into the eight longhand
    /// components; the compute pass writes whichever fields the
    /// shorthand touched onto the computed style (CSS Cascade 4
    /// §3.4.3 — every longhand the shorthand touches resets to its
    /// initial value when omitted). v1 supports the single-layer form.
    Mask(MaskShorthand),
    /// CSS Masking 1 §6.1 — `mask-type` (SVG `<mask>` only). Issue 234.
    ///
    /// Non-inherited. Initial value `luminance`. Distinct from
    /// `mask-mode`: this property attaches to the SVG `<mask>` element
    /// the consumer references; `mask-mode` rides on the CSS box.
    MaskType(MaskTypeValue),

    /// CSS Filter Effects 1 §4 — `filter`. Issue 241.
    ///
    /// Non-inherited. Initial value `none` (empty function list). v1
    /// ships parser + cascade only — pixel-level filters require a
    /// rasteriser-side image pipeline, and the two effects that
    /// overlap with already-emitted Fragments (`drop-shadow` ↔
    /// `Fragment::Shadow`, `opacity()` ↔ `Fragment::OpacityBegin/End`)
    /// are a deferred follow-up. The cascade carries the resolved
    /// function list so a future emit pass lights up without a
    /// stylesheet-side change.
    Filter(FilterValue),
    /// CSS Filter Effects 2 §6 — `backdrop-filter`. Issue 241.
    ///
    /// Non-inherited. Same `<filter-function-list>` grammar as
    /// [`Property::Filter`]; the difference is purely at paint time
    /// (the spec routes the function list onto the BACKDROP rather
    /// than the element's own pixels). v1 lands parser + cascade
    /// only — print PDF has no live backdrop to filter — so the
    /// cascade-side declared value is forward-compat with author CSS
    /// shared between screen + print.
    BackdropFilter(FilterValue),

    /// CSS Fonts 4 §1.3 — `font-style`. Issue 194.
    FontStyle(FontStyleValue),

    /// CSS Fonts 4 §1.5 — `font-stretch`. Issue 226. Inherited.
    ///
    /// v1 lands parser + cascade only — the bundled font ships a
    /// single width so neither layout nor PDF emit consults the
    /// resolved percentage. Recording the typed value means a future
    /// variable-font / multi-width-face pass can light up width
    /// selection without a stylesheet-side change.
    FontStretch(FontStretchValue),

    /// CSS Fonts 4 §6.5 — `font-kerning: auto | normal | none`.
    /// Issue 226. Inherited.
    ///
    /// `Auto` / `Normal` keep kerning enabled (the engine's default
    /// behaviour — rustybuzz's per-script default-on set includes
    /// `kern`). `None_` forces `kern=0` into the rustybuzz feature
    /// array at shape time so the explicit disable beats the
    /// script-default per Issue 84's LAST-WINS rule.
    FontKerning(FontKerningValue),

    /// CSS Fonts 4 §6.6 — `font-synthesis` shorthand. Issue 226.
    /// Inherited.
    ///
    /// Carries the three synthesis-axis booleans. `none` keyword
    /// resets every axis to `false`; explicit combinations
    /// (`weight style`) set the named axes to `true` and the rest to
    /// `false` per the spec's "shorthand resets every longhand"
    /// rule (CSS Cascade 4 §3.4.3). v1 records the value but the
    /// synthesis path itself isn't wired (italic / bold fall back to
    /// regular when a face is missing; the field is forward-compat).
    FontSynthesis(FontSynthesisValue),

    /// CSS Fonts 4 §6.6 — `font-synthesis-weight: auto | none`.
    /// Issue 226. Inherited. `auto` enables weight synthesis (the
    /// initial value); `none` disables it.
    FontSynthesisWeight(bool),

    /// CSS Fonts 4 §6.6 — `font-synthesis-style: auto | none`.
    /// Issue 226. Inherited. `auto` enables style synthesis (the
    /// initial value); `none` disables it.
    FontSynthesisStyle(bool),

    /// CSS Fonts 4 §6.6 — `font-synthesis-small-caps: auto | none`.
    /// Issue 226. Inherited. `auto` enables small-caps synthesis (the
    /// initial value); `none` disables it.
    FontSynthesisSmallCaps(bool),

    /// CSS Transforms 1 §6 — `transform` list. Issue 192.
    Transform(TransformList),

    /// CSS Transforms 1 §3 — `transform-origin`. Non-inherited;
    /// initial value `50% 50%` (the box centre). Issue 220.
    TransformOrigin(TransformOrigin),

    /// CSS Transforms 2 §3.1 — individual `translate`. Non-inherited;
    /// initial value `none`. Issue 220.
    Translate(TranslateValue),

    /// CSS Transforms 2 §3.2 — individual `rotate`. Non-inherited;
    /// initial value `none`. Issue 220.
    Rotate(RotateValue),

    /// CSS Transforms 2 §3.3 — individual `scale`. Non-inherited;
    /// initial value `none`. Issue 220.
    Scale(ScaleValue),

    /// CSS Multi-column 1 §6 — `column-span`. Issue 191.
    ColumnSpan(ColumnSpanValue),

    /// CSS Multi-column 1 §3.2 — `column-fill`. Issue 383.
    ColumnFill(ColumnFillValue),

    /// CSS Overflow 3 §2.1 — `overflow`. Issue 196.
    Overflow(OverflowValue),

    /// CSS Masking 1 §3 — `clip-path`. Issue 229.
    ClipPath(ClipPathValue),

    /// CSS Box 3 / CSS Display 3 §11 — `visibility`. Inherited keyword
    /// that gates paint without affecting layout. Issue 205.
    Visibility(VisibilityValue),

    /// CSS Containment 2 §6 — `contain-intrinsic-size` (shorthand).
    /// Issue 237. The cascade splits the one- or two-value declaration
    /// into the matching `width`- and `height`-axis longhand fields on
    /// `ComputedStyle`; the property enum itself is never inspected
    /// post-cascade (we lower to the longhand variants at apply time).
    ContainIntrinsicSize(ContainIntrinsicSizeValue),
    /// CSS Containment 2 §6 — `contain-intrinsic-width` (longhand for
    /// the physical horizontal axis). Issue 237. Non-inherited.
    ContainIntrinsicWidth(ContainIntrinsicAxis),
    /// CSS Containment 2 §6 — `contain-intrinsic-height` (longhand for
    /// the physical vertical axis). Issue 237. Non-inherited.
    ContainIntrinsicHeight(ContainIntrinsicAxis),
    /// CSS Containment 2 §6 — `contain-intrinsic-inline-size`. Issue
    /// 237. The parser routes this to `ContainIntrinsicWidth` under the
    /// `horizontal-tb` LTR writing-mode mapping (matching how the
    /// logical sizing aliases in Issue 217 lower).
    ContainIntrinsicInlineSize(ContainIntrinsicAxis),
    /// CSS Containment 2 §6 — `contain-intrinsic-block-size`. Issue
    /// 237. The parser routes this to `ContainIntrinsicHeight` under
    /// `horizontal-tb` LTR.
    ContainIntrinsicBlockSize(ContainIntrinsicAxis),

    /// CSS Sizing 4 §5 — `aspect-ratio`. Non-inherited. When set, taffy
    /// resolves the missing axis from the explicit one. Issue 209.
    AspectRatio(AspectRatioValue),

    /// CSS Position 3 §6.4 — `z-index`. Non-inherited. v1 lands
    /// parser + cascade only; the paint-order honouring is deferred
    /// (the page assembler currently emits fragments in document
    /// order). See [`ZIndexValue`]. Issue 211.
    ZIndex(ZIndexValue),

    /// CSS Fragmentation 3 §6.3 — `orphans`. Minimum number of lines
    /// of a paragraph that must be left at the BOTTOM of a page
    /// before a fragmentation break. Inherited; initial value `2`.
    /// `u8` (not `i32`) because values >255 are nonsensical for line
    /// counts; the parser clamps to `1..=255` and folds the spec's
    /// "less than 1" recovery (§6.3) onto `1`. v1 lands parser +
    /// cascade only; the emit-side break-pulling is deferred — see
    /// the [`ComputedStyle::orphans`] doc-comment for the architectural
    /// rationale. Issue 213.
    Orphans(u8),
    /// CSS Fragmentation 3 §6.4 — `widows`. Minimum number of lines
    /// of a paragraph that must remain at the TOP of a page after a
    /// fragmentation break. Inherited; initial value `2`. Same `u8`
    /// clamping + deferral rationale as [`Property::Orphans`]. Issue
    /// 213.
    Widows(u8),

    /// CSS Text 4 §6.4 — `letter-spacing`. Length added between
    /// adjacent typographic character units within a run. Issue 198.
    LetterSpacing(CssValue),

    /// CSS Color 4 §3 — `opacity`. Number 0..1 (or percentage) that
    /// scales the alpha of every paint produced by the element and
    /// its descendants. Issue 199.
    Opacity(f32),

    /// CSS Text 4 §4 — `text-transform`. Issue 200.
    TextTransform(TextTransformValue),

    /// CSS Text 4 §6.3 — `word-spacing`. Length added to the advance
    /// of every word-separator cluster (typographic spaces). Issue 201.
    WordSpacing(CssValue),

    /// CSS Text 4 §13 — `tab-size`. Width of the U+0009 tab character
    /// in preserved-whitespace runs. Inherited; initial value `8`
    /// (eight space-advances). Issue 214.
    TabSize(TabSizeValue),

    /// CSS Overflow 3 §3.2 — `text-overflow`. Controls how content
    /// clipped by an `overflow != visible` block container is presented
    /// at the box's inline edges. Non-inherited; initial value
    /// `clip clip`. v1 lands parser + cascade only; the emit-side
    /// ellipsis substitution is deferred (see [`ComputedStyle::text_overflow`]
    /// for rationale). Issue 223.
    TextOverflow(TextOverflowValue),

    /// `break-before` keyword (CSS Fragmentation Level 3 §3). Issue 35
    /// (Phase 2 multi-page page break) drives the multi-page flow loop
    /// off this property — `Page` forces the box onto a new page even if
    /// there is still room on the current one.
    BreakBefore(BreakValue),
    /// `break-after` keyword — see [`Property::BreakBefore`]. `Page`
    /// closes the current page immediately after the box and pushes the
    /// next sibling onto a fresh page.
    BreakAfter(BreakValue),
    /// `break-inside` keyword (CSS Fragmentation 3 §3). Issue 37 parses
    /// the property and records it on the computed style; the page/
    /// column flow loop currently ignores it (Phase 3 widow/orphan
    /// work will honour `avoid` here). Recorded so a designer's
    /// `break-inside: avoid` doesn't trip `Property::Unknown`.
    BreakInside(BreakValue),

    // -------------------------------------------------------------------
    // Issue 37: Multi-column layout properties (Phase 2).
    // -------------------------------------------------------------------
    /// `column-count` — integer or `auto` (CSS Multi-column 1 §3.1).
    ColumnCount(ColumnCountValue),
    /// `column-width` — length or `auto` (CSS Multi-column 1 §3.2). Phase
    /// 2's multi-column algorithm consults `column-count` only; the
    /// `column-width` declaration is parsed and stored so the cascade
    /// is stable, but `column-count` wins when both are set (CSS §3.3).
    ColumnWidth(CssValue),

    // -------------------------------------------------------------------
    // Issue 36: Flexbox container + item properties (Phase 2).
    // -------------------------------------------------------------------
    /// `flex-direction` keyword. Consumed by the flex container; ignored
    /// on non-flex boxes (the compute pass still records the value so the
    /// cascade is stable).
    FlexDirection(FlexDirectionValue),
    /// `flex-wrap` keyword.
    FlexWrap(FlexWrapValue),
    /// `justify-content` keyword — main-axis distribution.
    JustifyContent(JustifyContentValue),
    /// `align-items` keyword — cross-axis alignment for items.
    AlignItems(AlignItemsValue),
    /// `align-content` keyword — cross-axis distribution for multi-line
    /// flex containers (used when `flex-wrap` is not `nowrap`).
    AlignContent(JustifyContentValue),
    /// `gap` shorthand — applies the same length to row-gap and column-gap.
    Gap(CssValue),
    /// `gap` shorthand with two values, `[row-gap, column-gap]`, per CSS
    /// Box Alignment 3 §8.3 (GH #100). The one-value form stays
    /// [`Property::Gap`], which also carries the CSS-wide keywords, so
    /// this variant never holds one. Same split as
    /// [`Property::MarginShorthand`].
    GapShorthand(Box<[CssValue; 2]>),
    /// `row-gap` length.
    RowGap(CssValue),
    /// `column-gap` length.
    ColumnGap(CssValue),

    /// `flex` shorthand. CSS Flexbox 1 §7.2 — the parser pre-expands the
    /// shorthand into three values (`grow`, `shrink`, `basis`) and emits
    /// one `Flex(...)` carrying the tuple; the compute pass writes the
    /// three longhands into the computed style at once. The basis is a
    /// [`CssValue`] so the parser can keep `auto` / `<length>` /
    /// `<percentage>` without a shape gymnastics.
    Flex {
        grow: f32,
        shrink: f32,
        basis: CssValue,
    },
    /// `flex-grow` longhand. Number, clamped non-negative.
    FlexGrow(CssValue),
    /// `flex-shrink` longhand. Number, clamped non-negative.
    FlexShrink(CssValue),
    /// `flex-basis` longhand. `auto`, a length, or a percentage.
    FlexBasis(CssValue),
    /// `align-self` keyword (overrides container's `align-items` per
    /// item). `Auto` defers to the container.
    AlignSelf(AlignItemsValue),
    /// `order` integer (CSS Flexbox 1 §6.5). Negative values are valid.
    /// The taffy bridge sorts items by `order` ascending before pushing
    /// them as taffy children; ties preserve document order.
    Order(i32),

    // -------------------------------------------------------------------
    // Issue 242: CSS Grid 2 family — parser + cascade only. Grid layout
    // via taffy is a separate, substantial issue; the declared values
    // ride the cascade so a future emit pass lights up without a
    // stylesheet-side change.
    // -------------------------------------------------------------------
    /// `grid` shorthand (CSS Grid 2 §7.8), expanded at parse time into
    /// every longhand it sets. A longhand the declaration does not name
    /// carries its initial value (`none` / `row`), because the
    /// shorthand resets it. Non-inherited.
    Grid {
        rows: GridTemplateValue,
        columns: GridTemplateValue,
        areas: GridTemplateValue,
        auto_rows: GridTemplateValue,
        auto_columns: GridTemplateValue,
        auto_flow: GridAutoFlowValue,
    },
    /// `grid-template` shorthand (CSS Grid 2 §7.4), expanded at parse
    /// time into the three explicit-grid longhands. Non-inherited.
    GridTemplate {
        rows: GridTemplateValue,
        columns: GridTemplateValue,
        areas: GridTemplateValue,
    },
    /// `grid-template-columns` longhand (CSS Grid 2 §7.2).
    GridTemplateColumns(GridTemplateValue),
    /// `grid-template-rows` longhand (CSS Grid 2 §7.2).
    GridTemplateRows(GridTemplateValue),
    /// `grid-template-areas` longhand (CSS Grid 2 §7.3).
    GridTemplateAreas(GridTemplateValue),
    /// `grid-auto-rows` (CSS Grid 2 §7.5). Implicit-track size.
    GridAutoRows(GridTemplateValue),
    /// `grid-auto-columns` (CSS Grid 2 §7.5).
    GridAutoColumns(GridTemplateValue),
    /// `grid-auto-flow` (CSS Grid 2 §7.6).
    GridAutoFlow(GridAutoFlowValue),
    /// `grid-row` shorthand (CSS Grid 2 §8.3). Carries the start /
    /// end line pair.
    GridRow {
        start: GridLineValue,
        end: GridLineValue,
    },
    /// `grid-row-start` longhand.
    GridRowStart(GridLineValue),
    /// `grid-row-end` longhand.
    GridRowEnd(GridLineValue),
    /// `grid-column` shorthand.
    GridColumn {
        start: GridLineValue,
        end: GridLineValue,
    },
    /// `grid-column-start` longhand.
    GridColumnStart(GridLineValue),
    /// `grid-column-end` longhand.
    GridColumnEnd(GridLineValue),
    /// `grid-area` shorthand (CSS Grid 2 §8.3). Carries the four
    /// `<grid-line>` values in the order spec — row-start / column-
    /// start / row-end / column-end.
    GridArea {
        row_start: GridLineValue,
        column_start: GridLineValue,
        row_end: GridLineValue,
        column_end: GridLineValue,
    },
    /// `justify-items` (CSS Box Alignment 3 §6 / Grid §11).
    JustifyItems(JustifyItemsValue),
    /// `justify-self` (CSS Box Alignment 3 §6 / Grid §11).
    JustifySelf(JustifyItemsValue),
    /// `place-items` shorthand (CSS Box Alignment 3 §7). Expands to
    /// `align-items` + `justify-items`. v1 packs both halves into a
    /// single declaration so the cascade applies them in one pass.
    PlaceItems {
        align: AlignItemsValue,
        justify: JustifyItemsValue,
    },
    /// `place-content` shorthand. Expands to `align-content` +
    /// `justify-content`.
    PlaceContent {
        align: JustifyContentValue,
        justify: JustifyContentValue,
    },
    /// `place-self` shorthand. Expands to `align-self` +
    /// `justify-self`.
    PlaceSelf {
        align: AlignItemsValue,
        justify: JustifyItemsValue,
    },

    // -------------------------------------------------------------------
    // Issue 38: Table-related properties (CSS 2.1 §17). Cascade-only in
    // Phase 2; layout (Issue 39) consumes the resolved values.
    // -------------------------------------------------------------------
    /// `border-collapse` — `separate` (initial) or `collapse`.
    BorderCollapse(BorderCollapseValue),
    /// `border-spacing` — one or two lengths, in points.
    BorderSpacing(BorderSpacingValue),
    /// `caption-side` — `top` (initial) or `bottom`.
    CaptionSide(CaptionSideValue),
    /// `empty-cells` — `show` (initial) or `hide`.
    EmptyCells(EmptyCellsValue),
    /// `table-layout` — `auto` (initial) or `fixed`.
    TableLayout(TableLayoutValue),

    // -------------------------------------------------------------------
    // Issue 40: border-radius (CSS Backgrounds 3 §5.5) — Phase 2.
    // -------------------------------------------------------------------
    /// `border-radius` shorthand. Carries all four corner radii (top-
    /// left, top-right, bottom-right, bottom-left); the parser expands
    /// the 1-/2-/3-/4-value forms into this shape.
    BorderRadius(BorderRadiusValue),
    /// `border-top-left-radius` longhand — one corner.
    BorderTopLeftRadius(BorderRadiusCorner),
    /// `border-top-right-radius` longhand — one corner.
    BorderTopRightRadius(BorderRadiusCorner),
    /// `border-bottom-right-radius` longhand — one corner.
    BorderBottomRightRadius(BorderRadiusCorner),
    /// `border-bottom-left-radius` longhand — one corner.
    BorderBottomLeftRadius(BorderRadiusCorner),

    // -------------------------------------------------------------------
    // Issue 41: box-shadow (CSS Backgrounds 3 §6.2) — Phase 2.
    // -------------------------------------------------------------------
    /// `box-shadow` — single non-inset shadow per box. `None` is the
    /// `box-shadow: none` keyword (and the CSS-wide-keyword fast path),
    /// which clears the computed style's shadow back to its initial
    /// value. `Some(_)` carries the four declared lengths + the colour.
    /// Multi-shadow stacks (`a, b, c`) and `inset` are deferred to
    /// Phase 3 — see DEVIATIONS.md / Issue 41 brief.
    BoxShadow(Option<BoxShadowValue>),

    // -------------------------------------------------------------------
    // Issue 42: object-fit (CSS Images 3 §5.4) — Phase 2.
    // -------------------------------------------------------------------
    /// `object-fit` — how a replaced element (currently `<img>`) fits
    /// inside its declared content box when the aspect ratios disagree.
    /// Recorded on every element regardless of replacedness; the layout
    /// pass consults the field only on image boxes.
    ObjectFit(ObjectFitValue),

    // -------------------------------------------------------------------
    // Issue 224: object-position + image-rendering + image-orientation
    // (CSS Images 3 §5/§6).
    // -------------------------------------------------------------------
    /// `object-position` — placement of the replaced element's content
    /// inside its content box after `object-fit` resizing. Reuses the
    /// `<position>` grammar of `background-position`. Non-inherited;
    /// initial value `50% 50%`. The page assembler reads it on every
    /// `Box::Image` after [`super::super::super::page::assemble::resolve_object_fit`]
    /// to shift the painted rect within the residual letterbox /
    /// pillarbox area.
    ObjectPosition(BackgroundPositionValue),
    /// `image-rendering` — UA scaling-quality hint. Inherited per CSS
    /// Images 3 §5.5. Lowers to a `/Interpolate` boolean on each
    /// `<img>` Image XObject at PDF emit time.
    ImageRendering(ImageRenderingValue),
    /// `image-orientation` — rotation applied to the image before
    /// paint. Inherited per CSS Images 3 §6. v1 records the value and
    /// the keyword arms (`from-image` / `none`) are identity at emit
    /// time because the decoder has no EXIF path yet; the explicit
    /// angle form parses + cascades but emit-side rotation is deferred.
    ImageOrientation(ImageOrientationValue),

    // -------------------------------------------------------------------
    // Issue 43: background images (CSS Backgrounds 3 §3) — Phase 2.
    // -------------------------------------------------------------------
    /// `background-image: url(...) | <gradient> | none`. Phase 2
    /// supported only a single `url()`; Issue 439 widens the declared
    /// value to [`BackgroundImageValue`] so `linear-gradient(...)`
    /// survives parse → compute → paint. Multi-image stacks
    /// (`url(a), url(b)`) are still deferred to Issue 441.
    /// [`BackgroundImageValue::None`] carries the `background-image:
    /// none` keyword (and the parser's CSS-wide-keyword fast path),
    /// which clears the computed style back to the initial value.
    ///
    /// Issue 441 — widened from a scalar to a top-level comma list, one
    /// entry per background layer (CSS Backgrounds 3 §3.10). A single
    /// declared value yields a length-1 list (byte-identical downstream);
    /// `url(a), url(b)` / layered gradients now survive instead of being
    /// dropped at parse time.
    BackgroundImage(Vec<BackgroundImageValue>),
    /// `background-size` — `auto | cover | contain | <w> <h>`, one entry
    /// per layer (Issue 441 comma list).
    BackgroundSize(Vec<BackgroundSizeValue>),
    /// `background-position` — `<position>`, one entry per layer
    /// (Issue 441 comma list).
    BackgroundPosition(Vec<BackgroundPositionValue>),
    /// `background-repeat` — `<repeat-style>`, one entry per layer
    /// (Issue 441 comma list).
    BackgroundRepeat(Vec<BackgroundRepeatValue>),
    /// `background-clip` — comma-separated list, one entry per background
    /// layer (CSS Backgrounds 4 §3.4 — Issue 219). Initial value
    /// `[border-box]`. Non-inherited. Carrying `Vec` (not a scalar) is
    /// required by the spec's per-layer grammar: a single
    /// `background-image` list element still consumes one slot of the
    /// clip / origin list, and a list longer than the image list wraps
    /// modulo length at use-value time.
    BackgroundClip(Vec<BackgroundClipValue>),
    /// `background-origin` — comma-separated list, one entry per
    /// background layer (CSS Backgrounds 4 §3.3 — Issue 219). Initial
    /// value `[padding-box]`. Non-inherited.
    BackgroundOrigin(Vec<BackgroundBoxValue>),
    /// `background` shorthand (CSS Backgrounds 3 §3.10). Carries the
    /// pre-expanded longhand values; the compute pass writes whichever
    /// fields are `Some` onto the resolved background substruct
    /// ([`crate::computed::style::Background`]) and resets the
    /// rest to their initial values (the shorthand resets every
    /// longhand it touches per CSS Cascade 4 §3.4.3).
    Background(BackgroundShorthand),

    // -------------------------------------------------------------------
    // Issue 44: hyphenation surface (CSS Text 3 §6.4) — Phase 2.
    // -------------------------------------------------------------------
    /// `hyphens: none | manual | auto`. Phase 2 parses + records the
    /// keyword; the dictionary layer in [`crate::text::hyphenation`] is
    /// ready, but the inline-layout pipeline only consumes the value
    /// once Issue 45 wires it into the Knuth-Plass item stream. Initial
    /// value `manual`.
    Hyphens(HyphensValue),

    /// `text-justify: auto | none | inter-word`. Issue 45 — gates the
    /// K-P pipeline's tolerance: `none` falls back to greedy, `auto` /
    /// `inter-word` use the per-script tolerance heuristic. Initial
    /// value `auto`.
    TextJustify(TextJustifyValue),

    /// `word-break: normal | break-all | keep-all | break-word`
    /// (CSS Text 4 §5.1 — Issue 210). Inherited keyword that controls
    /// the soft-break opportunities the line-breaker is allowed to use
    /// inside otherwise unbreakable runs. Initial value `normal`.
    /// Per spec `break-word` is a legacy synonym for
    /// `overflow-wrap: anywhere`; the cascade records the value
    /// verbatim and downstream consumers consult both fields.
    WordBreak(WordBreakValue),

    /// `overflow-wrap: normal | break-word | anywhere` (CSS Text 4 §5.2
    /// — Issue 210). Inherited keyword that controls the **last-resort**
    /// intra-word break the engine is allowed to emit when a word would
    /// otherwise overflow its line. Initial value `normal`.
    ///
    /// Per CSS Text 4 §5.2 the legacy `word-wrap` property is a literal
    /// synonym: the parser collapses `word-wrap: …` declarations into
    /// `Property::OverflowWrap(…)` so the cascade carries a single
    /// dispatch key.
    OverflowWrap(OverflowWrapValue),

    /// `text-align: start | end | left | right | center | justify`
    /// (CSS Text 3 §7.1 — Issue 165). Controls the inline-axis
    /// alignment of inline content within its containing block.
    /// Inherited per spec. Initial value `start` (left-aligned
    /// ragged-right in LTR — matches Chrome). The pre-Issue-165
    /// engine had no `text-align` property and implicitly emitted
    /// every paragraph with K-P inter-word stretch (equivalent to
    /// `justify`); Issue 165 introduces the property so the default
    /// emit matches Chrome's natural inter-word spacing.
    TextAlign(TextAlignValue),

    /// `text-align-last: auto | start | end | left | right | center
    /// | justify | match-parent` (CSS Text 4 §7.2 — Issue 215).
    /// Inherited. Initial value `auto`. Controls the inline-axis
    /// alignment of the LAST line of a paragraph (and the only line
    /// only when `text-align: justify`). `Auto` keeps the
    /// pre-Issue-215 CSS Text 3 §7.2 fallback ("the last line of a
    /// justified paragraph is start-aligned"). `MatchParent` is
    /// folded into a concrete align at cascade time so the inline
    /// emit path branches on the resolved variant only.
    TextAlignLast(TextAlignLastValue),

    /// `hanging-punctuation: none | [ first || [ force-end | allow-end
    /// ] || last ]` (CSS Text 4 §9.2 — Issue 308). Inherited. Initial
    /// value `none`. Lets punctuation at the line edges hang past the
    /// content edge (optical margin alignment) so a justified block
    /// reads straight. The whole feature is gated on a non-`none`
    /// value so the default keeps the byte stream byte-identical.
    HangingPunctuation(HangingPunctuationValue),

    /// `line-height: normal | <number> | <length> | <percentage>`
    /// (CSS 2.1 §10.8 — Issue 167). Controls the line-box height for
    /// each line of inline content. Inherited per spec. Initial value
    /// `normal` (engine resolves to `font-size * 1.2` — see
    /// [`LineHeightValue::Normal`]). The pre-Issue-167 engine
    /// hard-coded the line-box height at `font-size * 1.25` via the
    /// [`crate::layout::inline::line_height_for`] helper; Issue 167
    /// introduces the property so author declarations propagate
    /// through the cascade + flips the default multiplier from `1.25`
    /// to `1.2` (matching the CSS 2.1 §10.8.1 reference).
    LineHeight(LineHeightValue),

    /// `content: normal | none | <content-list>`. Issue 47 — drives the
    /// synthetic `::before` / `::after` text boxes the box-tree builder
    /// inserts when a pseudo-element rule fires. On a regular element
    /// the property is recorded but has no rendered effect; on a
    /// pseudo-element the resolved value is read by the builder. See
    /// [`ContentValue`] for the value grammar.
    Content(ContentValue),

    /// `counter-reset: <name> <integer>?  (<name> <integer>?)*`
    /// (CSS Lists 3 §3.2 — Issue 48). The declared list of name/value
    /// pairs (each integer defaults to `0`). An empty vec collapses to
    /// the initial value (`none`). The `counter-reset: none` keyword
    /// also resolves to an empty vec.
    CounterReset(Vec<CounterDecl>),
    /// `counter-increment: <name> <integer>?  (<name> <integer>?)*`
    /// (CSS Lists 3 §3.2 — Issue 48). The declared list of name/value
    /// pairs (each integer defaults to `1`). Same shape and `none`
    /// behaviour as [`Self::CounterReset`].
    CounterIncrement(Vec<CounterDecl>),
    /// `counter-set: <name> <integer>?  (<name> <integer>?)*`
    /// (CSS Counters 3 §3 — Issue 232). Like [`Self::CounterReset`] in
    /// shape (per-entry integer defaults to `0`, `none` collapses to the
    /// empty list), but the resolver SETS an existing counter rather
    /// than creating a new scope. If no ancestor frame defines the
    /// counter the resolver falls back to creating one on the element's
    /// own scope so the value still lands somewhere visible — matching
    /// the spec's "create a new counter of the given name with a
    /// starting value of 0" fallback applied AFTER the set.
    CounterSet(Vec<CounterDecl>),

    /// `string-set: <name> content()` (CSS GCPM 3 §6.1 — Issue 52).
    /// Each entry captures the element's text content into the named
    /// string; the latest-seen entry on each page becomes that page's
    /// resolved value. Phase 3 only parses the bare `content()`
    /// source — `attr()`, function chains, and multi-string-set lists
    /// are Phase 4.
    StringSet(Vec<StringSetDecl>),
    /// `position: static | running(<name>)` (Issue 52). Phase 3 only
    /// honours the two values the running-element feature requires;
    /// `absolute` / `relative` / `fixed` / `sticky` parse-and-collapse
    /// to `Static`. See [`PositionValue`].
    Position(PositionValue),

    /// `float: none | left | right | footnote` (Issue 56 — CSS GCPM 3
    /// §3 — and Issue 57 — CSS 2.1 §9.5 figure-float). See [`FloatValue`].
    Float(FloatValue),

    /// `clear: none | left | right | both` (Issue 57 — CSS 2.1 §9.5.2).
    /// Drives the block-level "start below the active float" advance in
    /// the page assembler. See [`ClearValue`].
    Clear(ClearValue),

    /// `shape-outside: none | inset() | circle() | polygon()` (CSS Shapes
    /// 1 §3 — Issue 110, closes deviation 93.A). The per-line narrowing
    /// path in `crates/otisk/src/page/assemble.rs::narrowed_line_width`
    /// reads this off the float's resolved style when the line's
    /// y-range overlaps the float's vertical extent and substitutes the
    /// shape geometry for the float's axis-aligned border box. See
    /// [`ShapeOutside`].
    ShapeOutside(ShapeOutside),

    /// `flow-into: none | endnotes` (CSS GCPM 3 §6 — Issue 109).
    /// Reroutes an element from normal flow into a named region. The
    /// box-tree builder reads this field on each element: an
    /// `Endnotes` value pulls the element out of inline / block flow
    /// and collects its content into the endnotes sidecar for the
    /// page-flow loop's document-end pass. See [`FlowIntoValue`].
    FlowInto(FlowIntoValue),

    /// `bookmark-label: <content-list>` (CSS GCPM 4 §6.1 — Issue 240).
    /// Non-inherited; initial value `content(text)` which the parser
    /// records as the single-item list `[ContentItem::Other("content")]`.
    /// Parser + cascade only — the post-layout PDF-outline emit pass is
    /// deferred. The value rides the same `ContentItem` surface as the
    /// `content` property so the resolver can lower bookmark labels with
    /// the same pipeline once the outline emit lands.
    BookmarkLabel(Vec<ContentItem>),
    /// `bookmark-level: none | <integer>` (CSS GCPM 4 §6.1 — Issue 240).
    /// Non-inherited; initial value `None_`. Parser + cascade only.
    BookmarkLevel(BookmarkLevelValue),
    /// `bookmark-state: open | closed` (CSS GCPM 4 §6.1 — Issue 240).
    /// Non-inherited; initial value `Open`. Parser + cascade only.
    BookmarkState(BookmarkStateValue),
    /// `running: none | <custom-ident>` (CSS GCPM 4 §8 — Issue 240).
    /// Non-inherited; initial value `None_`. Parser + cascade only —
    /// the margin-box element() resolution pipeline already exists for
    /// `position: running(<name>)` and a follow-up converges the two
    /// declaration surfaces.
    Running(RunningValue),

    /// `font-feature-settings: normal | <feature-tag-value>#` (CSS Fonts
    /// 4 §6.4 — Issue 58). Each declared `(tag, value)` pair toggles the
    /// matching OpenType feature lookup at shaping time. Phase 3
    /// recognises `liga` / `dlig` / `smcp` / `kern` (the toggleable
    /// features whose lookups the bundled font ships); other tags parse
    /// and pass through to the rustybuzz feature array verbatim with a
    /// one-time `eprintln!` warning. `normal` and the empty value
    /// collapse to an empty `Vec` (initial value). See [`FontFeatureSetting`].
    FontFeatureSettings(Vec<FontFeatureSetting>),

    /// `font-variant-alternates: normal | stylistic(<int>) |
    /// historical-forms | styleset(<int>#) | character-variant(<int>#) |
    /// swash(<int>) | ornaments(<int>) | annotation(<int>)` (CSS Fonts 4
    /// §6.2 — Issue 83). Each declared function call maps to one or more
    /// OpenType feature tags: `styleset(N)` → `ssNN`, `character-variant(N)`
    /// → `cvNN`, `historical-forms` → `hist`, `stylistic(N)` → `salt`
    /// (with the integer carried as the feature parameter). The unwound
    /// list flows through the same [`Vec<FontFeatureSetting>`] surface as
    /// [`Self::FontFeatureSettings`]; the inline-layout pipeline
    /// concatenates the two at shape time. Phase 4 ships the numeric
    /// form only — `@font-feature-values` named lookups are tracked as
    /// DEVIATIONS 83.X. `swash` / `ornaments` / `annotation` parse but
    /// no-op pending Phase 6. `normal` collapses to the empty list.
    FontVariantAlternates(Vec<FontFeatureSetting>),

    /// `font-variant-caps: normal | small-caps | all-small-caps |
    /// petite-caps | all-petite-caps | unicase | titling-caps` (Issue 221
    /// — CSS Fonts 4 §4.4). Inherited per spec ("Computed value: as
    /// specified"). Each non-`normal` keyword maps to one or more
    /// OpenType feature tags at shape time (see [`FontVariantCapsValue`]
    /// for the mapping table). The inline shaper concatenates the
    /// implied feature list with [`Self::FontFeatureSettings`] +
    /// [`Self::FontVariantAlternates`] before invoking rustybuzz.
    FontVariantCaps(FontVariantCapsValue),

    /// `font-variant-ligatures: normal | none | [<common-lig-values> ||
    /// <discretionary-lig-values> || <historical-lig-values> ||
    /// <contextual-alt-values>]` (Issue 221 — CSS Fonts 4 §4.5).
    /// Inherited per spec. `normal` lets every default-on ligature
    /// feature (`liga`, `clig`, `calt`) fire; `none` disables every
    /// ligature feature including `liga` and `calt`. The other
    /// sub-values toggle one feature each. See [`FontVariantLigatures`].
    FontVariantLigatures(FontVariantLigatures),

    /// `font-variant-numeric: normal | [<numeric-figure-values> ||
    /// <numeric-spacing-values> || <numeric-fraction-values> || ordinal
    /// || slashed-zero]` (Issue 221 — CSS Fonts 4 §4.7). Inherited per
    /// spec. Each sub-value maps to one OpenType feature tag (`lnum` /
    /// `onum`, `pnum` / `tnum`, `frac` / `afrc`, `ordn`, `zero`). See
    /// [`FontVariantNumeric`].
    FontVariantNumeric(FontVariantNumeric),

    /// `font-variant-position: normal | sub | super` (Issue 221 — CSS
    /// Fonts 4 §4.3). Inherited per spec. `sub` → `subs`, `super` →
    /// `sups` OpenType feature tags. See [`FontVariantPositionValue`].
    FontVariantPosition(FontVariantPositionValue),

    /// `font-variant: normal | none | [<font-variant-ligatures> ||
    /// <font-variant-caps> || <font-variant-numeric> ||
    /// <font-variant-position>]` (Issue 221 — CSS Fonts 4 §4.1
    /// shorthand). The shorthand combines all four longhands; tokens
    /// may appear in any order. `normal` resets every longhand to its
    /// initial value; `none` resets caps / numeric / position to
    /// `Normal` and forces `font-variant-ligatures: none`. See
    /// [`FontVariantShorthand`].
    FontVariant(FontVariantShorthand),

    /// `-gs-print-color-black-policy: true | rich` (Issue 75 — otisk
    /// namespaced extension). Controls the pure-black-bypass behaviour
    /// for the CMYK [`crate::pdf::emit::OutputIntent`] paths. See
    /// [`BlackPolicyValue`] for the per-value semantics. Initial value
    /// is [`BlackPolicyValue::True`]. The property is non-inherited
    /// per otisk convention; it must be declared on the root
    /// element (or `@page`) to take effect document-wide.
    PrintColorBlackPolicy(BlackPolicyValue),

    /// `-gs-overprint-fill: auto | overprint | knockout` (Issue 77 —
    /// otisk namespaced extension; **not** in any CSS standard).
    /// Controls the PDF 1.7 §8.6.7 `/op` (fill overprint) ExtGState
    /// entry for fragments produced by this element (and descendants
    /// via inheritance). See [`OverprintPolicyValue`] for the per-value
    /// semantics. Initial value [`OverprintPolicyValue::Auto`].
    OverprintFill(OverprintPolicyValue),
    /// `-gs-overprint-stroke: auto | overprint | knockout` — mirror of
    /// [`Self::OverprintFill`] for the PDF 1.7 `/OP` (stroke
    /// overprint) ExtGState entry. Initial value
    /// [`OverprintPolicyValue::Auto`].
    OverprintStroke(OverprintPolicyValue),
    /// `-gs-overprint-mode: 0 | 1` — maps onto the PDF 1.7 `/OPM`
    /// ExtGState entry. `1` is the Adobe-compliant nonzero overprint
    /// the PDF/X-4 standard recommends; `0` is the legacy override-all-
    /// colorants behaviour. Initial value [`OverprintModeValue::Zero`].
    OverprintMode(OverprintModeValue),
    /// `-gs-inline-decoration-layer: line | block`. Initial value
    /// [`InlineDecorationLayerValue::Line`]; inherited.
    InlineDecorationLayer(InlineDecorationLayerValue),
    /// `text-box-trim` (CSS Inline 3 §5.1). Not inherited.
    TextBoxTrim(TextBoxTrimValue),
    /// `text-box-edge` (CSS Inline 3 §5.2). Inherited.
    TextBoxEdge(TextBoxEdgeValue),
    /// The `text-box` shorthand (CSS Inline 3 §5.3): `normal` is
    /// `none auto`; an omitted trim is `trim-both`, an omitted edge
    /// `auto`.
    TextBox(TextBoxTrimValue, TextBoxEdgeValue),

    /// `mix-blend-mode` keyword (CSS Compositing & Blending Level 1 §2.1
    /// — Issue 80). One of the 16 [`BlendMode`] variants; the cascade
    /// records the keyword and the PDF emit pass lowers any non-`Normal`
    /// value into an isolated transparency group (form XObject with
    /// `/Group /S /Transparency /I true /K false`) plus an ExtGState
    /// `/BM` entry. Initial value [`BlendMode::Normal`]. The property is
    /// **non-inherited** per CSS Compositing 1 §2.1.
    MixBlendMode(BlendMode),

    /// `vertical-align` keyword | length | percentage (CSS 2.1 §10.8.1
    /// — Issue 92). Drives the per-run baseline shift the inline-layout
    /// pass applies when emitting glyphs:
    /// `sub` / `super` → OS/2 sub/superscript y-offsets with em-ratio
    /// fallback (-0.20em / +0.33em — Issue 338); `middle` / `text-top`
    /// / `text-bottom` → parent-font-metric alignment (Issue 338);
    /// `<length>` → literal pt offset; `<percentage>` → fraction of
    /// the run's line-height. `top` / `bottom` parse but collapse to
    /// `baseline` (line-box-relative — deferred; table-cell semantics
    /// land with Issue 370). **Non-inherited** per CSS 2.1 §10.8.1.
    VerticalAlign(VerticalAlignValue),

    /// `writing-mode` keyword (CSS Writing Modes 3 §3.1 — Issue 111).
    /// Selects the block-progression axis. Phase 5 ships three values:
    /// `horizontal-tb` (initial), `vertical-rl`, `vertical-lr`. The
    /// `sideways-*` values are Phase 6 work. **Inherited** per spec —
    /// a single declaration at the document root cascades to every
    /// descendant. The resolved value is consumed by the PDF emit pass
    /// (root-level rotation transform for `vertical-*`) and by Issue
    /// 112's logical-direction float resolver (`float: inline-start /
    /// inline-end`).
    WritingMode(WritingModeValue),

    /// `direction` keyword (CSS Writing Modes 3 §2.1 — Issue 112). The
    /// inline-base direction of a box. **Inherited** per spec. Phase 5
    /// ships the cascade plumbing so Issue 112's logical-direction
    /// floats can resolve `inline-start` / `inline-end` against the
    /// effective `direction` at compute time; the inline-layout
    /// pipeline still detects per-run direction via UAX #9 (untouched
    /// by Issue 112 — the cascaded value is consumed only by the
    /// logical-float fixup today).
    Direction(DirectionValue),

    /// A declaration whose whole value is `inherit`, `initial` or `unset`
    /// (CSS Cascade 4 §7.3), on any property the engine models. The
    /// keyword is resolved in the compute pass: every computed field the
    /// property sets is copied from the parent or from the initial style.
    /// `name` is the property's canonical name (`block-size` is recorded
    /// as `height`, the same name [`Property::name`] gives its typed
    /// declaration). `all` is carried here too and applies the keyword to
    /// every property except `direction`.
    CssWide {
        /// Canonical, lower-cased property name.
        name: &'static str,
        /// The keyword.
        keyword: crate::css::value::CssWideKeyword,
    },

    /// Anything outside the Phase 1 whitelist. `name` is the raw property
    /// name (lower-cased) and `raw` is the verbatim value text, kept so
    /// Issue 26's diagnostics can echo the original declaration back at
    /// the user.
    Unknown {
        name: AtomString,
        raw: String,
    },

    /// Issue 368 — a `calc()` expression was declared on a property the
    /// engine does not resolve `calc()` for. The declaration carries no
    /// computed value (it is dropped at the cascade), but the variant is
    /// recorded so the pipeline can emit a [`W0027`
    /// `CalcUnsupportedProperty`](otisk_diag::DiagCode::CalcUnsupportedProperty)
    /// diagnostic instead of the pre-368 silent drop. `name` is the
    /// lower-cased property name.
    CalcUnsupported {
        /// Lower-cased property name the calc was declared on.
        name: AtomString,
    },

    /// Issue 463 — a custom-property declaration (`--name: <value>`).
    ///
    /// Custom properties are *inherited* properties that participate in
    /// the cascade like any other (CSS Variables 1 §2 / CSS Cascade 5
    /// §3.4), so the declaration is carried through the cascade rather
    /// than being harvested out of the source text. `value` is the
    /// verbatim token text as written, with `var()` references left
    /// unresolved — substitution happens at computed-value time against
    /// the *element's* resolved map.
    ///
    /// `name` keeps its original case: custom-property names are
    /// case-**sensitive** (`--C` and `--c` are distinct), unlike every
    /// other property name in CSS.
    CustomProperty {
        /// Property name including the leading `--`, case preserved.
        name: AtomString,
        /// Verbatim declared value, `var()` unresolved.
        value: String,
    },

    /// Issue 463 — a declaration whose value contains a `var()` reference
    /// and therefore cannot be typed until computed-value time (CSS
    /// Variables 1 §3, "pending-substitution value").
    ///
    /// The cascade carries it like any other declaration; the computed
    /// -style pass substitutes against the element's resolved custom
    /// -property map and re-parses the result through the normal typed
    /// parser. If substitution fails, the declaration is invalid at
    /// computed-value time and the property falls back to
    /// inherited/initial (§3.2) rather than to an earlier declaration.
    PendingVar {
        /// Lower-cased property name the value was declared on.
        name: AtomString,
        /// Verbatim declared value, `var()` unresolved.
        value: String,
    },
}

/// One `font-feature-settings` entry (CSS Fonts 4 §6.4 — Issue 58).
///
/// The grammar is `<opentype-tag> <feature-value>` where the tag is a
/// four-character ASCII string and the value is one of:
///   * `on` / `off` keyword (`on` → 1, `off` → 0)
///   * a non-negative integer
///   * absent (defaults to 1)
///
/// We pre-normalise the value at parse time: `on` / absent → 1, `off` →
/// 0, integer literal kept verbatim. The tag is stored as a fixed
/// 4-byte array so it can feed straight into rustybuzz's
/// [`rustybuzz::Feature::new`] (which takes a `ttf_parser::Tag`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FontFeatureSetting {
    /// 4-byte OpenType feature tag (`b"liga"`, `b"kern"`, …).
    /// ASCII-lower-cased at parse time so the cascade key is stable
    /// regardless of source casing.
    pub tag: [u8; 4],
    /// Feature parameter (0 = disable, 1 = enable, ≥2 = stylistic
    /// alternate index for tags like `salt` / `cv01`).
    pub value: u32,
}

/// Issue 221 — typed value carried by `Property::FontVariantCaps`.
///
/// CSS Fonts 4 §4.4 grammar:
/// `normal | small-caps | all-small-caps | petite-caps |
///  all-petite-caps | unicase | titling-caps`.
///
/// Each non-`normal` keyword expands to one or two OpenType feature
/// tags (see [`Self::feature_tags`]):
///
/// | CSS keyword       | OT tag(s)   |
/// |-------------------|-------------|
/// | `normal`          | (none)      |
/// | `small-caps`      | `smcp`      |
/// | `all-small-caps`  | `c2sc smcp` |
/// | `petite-caps`     | `pcap`      |
/// | `all-petite-caps` | `c2pc pcap` |
/// | `unicase`         | `unic`      |
/// | `titling-caps`    | `titl`      |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontVariantCapsValue {
    /// `normal` (initial value) — no caps-related feature toggles. The
    /// shape pass forwards the default-on feature set unchanged so the
    /// WASM-parity baseline (no fixture declares this property) stays
    /// byte-identical.
    #[default]
    Normal,
    /// `small-caps` → OT `smcp` (Small Capitals). Lowercase letters
    /// rendered as small versions of capitals; uppercase letters
    /// untouched.
    SmallCaps,
    /// `all-small-caps` → OT `c2sc` + `smcp`. Both lowercase and
    /// uppercase letters rendered as small capitals.
    AllSmallCaps,
    /// `petite-caps` → OT `pcap`. Like `small-caps` but using the
    /// font's "petite" variant when available (slightly smaller than
    /// small caps; OpenType §4.4).
    PetiteCaps,
    /// `all-petite-caps` → OT `c2pc` + `pcap`. Petite variant of
    /// `all-small-caps`.
    AllPetiteCaps,
    /// `unicase` → OT `unic`. Mixed small-cap / capital design
    /// (uppercase glyphs use the small-cap design at lowercase
    /// positions).
    Unicase,
    /// `titling-caps` → OT `titl`. Spacing-adjusted uppercase
    /// (intended for all-caps titling at large display sizes).
    TitlingCaps,
}

impl FontVariantCapsValue {
    /// Spec-mandated OT feature tags this keyword activates (CSS Fonts
    /// 4 §4.4). The returned slice is the *order* the tags must appear
    /// in the rustybuzz feature array — for the two two-tag values
    /// (`all-small-caps` / `all-petite-caps`) the "c2*" tag precedes
    /// the lowercase tag because that's the order CSS Fonts 4 §4.4
    /// spells out and it matches the OpenType spec's recommended
    /// application order.
    #[must_use]
    pub fn feature_tags(self) -> &'static [[u8; 4]] {
        // `static` literals: the returned slice references program-
        // constant data, not a temporary on the stack — required so
        // the function can return a `&'static` reference.
        static SMCP: [[u8; 4]; 1] = [*b"smcp"];
        static ALL_SMCP: [[u8; 4]; 2] = [*b"c2sc", *b"smcp"];
        static PCAP: [[u8; 4]; 1] = [*b"pcap"];
        static ALL_PCAP: [[u8; 4]; 2] = [*b"c2pc", *b"pcap"];
        static UNIC: [[u8; 4]; 1] = [*b"unic"];
        static TITL: [[u8; 4]; 1] = [*b"titl"];
        match self {
            FontVariantCapsValue::Normal => &[],
            FontVariantCapsValue::SmallCaps => &SMCP,
            FontVariantCapsValue::AllSmallCaps => &ALL_SMCP,
            FontVariantCapsValue::PetiteCaps => &PCAP,
            FontVariantCapsValue::AllPetiteCaps => &ALL_PCAP,
            FontVariantCapsValue::Unicase => &UNIC,
            FontVariantCapsValue::TitlingCaps => &TITL,
        }
    }
}

/// Issue 221 — typed value carried by `Property::FontVariantLigatures`.
///
/// CSS Fonts 4 §4.5 grammar:
/// `normal | none | [<common-lig-values> || <discretionary-lig-values>
///  || <historical-lig-values> || <contextual-alt-values>]`.
///
/// The four sub-axes are independent flags (each can be `Unspecified`,
/// `Enable`, or `Disable`). The two top-level keywords are encoded as
/// "modes":
///
/// * `normal` → every flag `Unspecified` (no feature toggles emitted;
///   rustybuzz applies its default-on set).
/// * `none` → emits `-liga -clig -dlig -hlig -calt` (every ligature
///   feature force-disabled, per CSS Fonts 4 §4.5).
///
/// Per-flag mapping at shape time (only `Enable` / `Disable` emit a
/// feature; `Unspecified` is a no-op):
///
/// | flag           | OT tag    |
/// |----------------|-----------|
/// | common         | `liga` + `clig` |
/// | discretionary  | `dlig`    |
/// | historical     | `hlig`    |
/// | contextual     | `calt`    |
///
/// CSS Fonts 4 §4.5 specifies that the `common-ligatures` value
/// activates BOTH `liga` and `clig` — the "common ligatures" group is
/// defined as the union of standard ligatures + contextual ligatures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontVariantLigatures {
    /// `none` mode flag — overrides every per-axis flag. When `true`
    /// the shaper emits `-liga -clig -dlig -hlig -calt` regardless of
    /// the per-axis flags below.
    pub none: bool,
    /// `common-ligatures` / `no-common-ligatures` → `liga` + `clig`.
    pub common: LigatureFlag,
    /// `discretionary-ligatures` / `no-discretionary-ligatures` → `dlig`.
    pub discretionary: LigatureFlag,
    /// `historical-ligatures` / `no-historical-ligatures` → `hlig`.
    pub historical: LigatureFlag,
    /// `contextual` / `no-contextual` → `calt`.
    pub contextual: LigatureFlag,
}

/// Issue 221 — tri-state flag for one ligature sub-axis of
/// `font-variant-ligatures`. `Unspecified` is the initial value and
/// emits nothing; `Enable` forces the matching OT feature on,
/// `Disable` forces it off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LigatureFlag {
    /// Not declared by the author — no feature toggle is emitted.
    /// rustybuzz's per-script default-on set applies.
    #[default]
    Unspecified,
    /// Force the matching OT feature ON (value 1).
    Enable,
    /// Force the matching OT feature OFF (value 0).
    Disable,
}

impl FontVariantLigatures {
    /// `true` iff this value is the initial value (`normal`) — every
    /// flag is `Unspecified` and `none` is `false`. The shape pass
    /// short-circuits on this case so the WASM-parity baseline stays
    /// byte-identical.
    #[must_use]
    pub fn is_normal(&self) -> bool {
        !self.none
            && matches!(self.common, LigatureFlag::Unspecified)
            && matches!(self.discretionary, LigatureFlag::Unspecified)
            && matches!(self.historical, LigatureFlag::Unspecified)
            && matches!(self.contextual, LigatureFlag::Unspecified)
    }
}

/// Issue 221 — typed value carried by `Property::FontVariantNumeric`.
///
/// CSS Fonts 4 §4.7 grammar:
/// `normal | [<numeric-figure-values> || <numeric-spacing-values> ||
///  <numeric-fraction-values> || ordinal || slashed-zero]`.
///
/// Each sub-axis is independent. Mapping at shape time:
///
/// | sub-value           | OT tag |
/// |---------------------|--------|
/// | `lining-nums`       | `lnum` |
/// | `oldstyle-nums`     | `onum` |
/// | `proportional-nums` | `pnum` |
/// | `tabular-nums`      | `tnum` |
/// | `diagonal-fractions`| `frac` |
/// | `stacked-fractions` | `afrc` |
/// | `ordinal`           | `ordn` |
/// | `slashed-zero`      | `zero` |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontVariantNumeric {
    /// Figure shape: `lining-nums` vs `oldstyle-nums`. `None` = the
    /// initial value (no figure-shape toggle).
    pub figure: Option<NumericFigure>,
    /// Figure spacing: `proportional-nums` vs `tabular-nums`. `None` =
    /// the initial value.
    pub spacing: Option<NumericSpacing>,
    /// Fraction form: `diagonal-fractions` vs `stacked-fractions`.
    /// `None` = the initial value.
    pub fraction: Option<NumericFraction>,
    /// `ordinal` keyword — toggles the `ordn` OT feature when `true`.
    pub ordinal: bool,
    /// `slashed-zero` keyword — toggles the `zero` OT feature when `true`.
    pub slashed_zero: bool,
}

/// Issue 221 — figure-shape sub-axis of `font-variant-numeric`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericFigure {
    /// `lining-nums` → OT `lnum` (cap-height-aligned figures).
    Lining,
    /// `oldstyle-nums` → OT `onum` (descender-bearing oldstyle figures).
    Oldstyle,
}

/// Issue 221 — figure-spacing sub-axis of `font-variant-numeric`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericSpacing {
    /// `proportional-nums` → OT `pnum` (per-glyph advance).
    Proportional,
    /// `tabular-nums` → OT `tnum` (uniform monospaced advance).
    Tabular,
}

/// Issue 221 — fraction sub-axis of `font-variant-numeric`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericFraction {
    /// `diagonal-fractions` → OT `frac` (slash-separated form).
    Diagonal,
    /// `stacked-fractions` → OT `afrc` (alternate stacked form).
    Stacked,
}

impl FontVariantNumeric {
    /// `true` iff every sub-axis is at its initial value (the property
    /// is at `normal`). The shape pass short-circuits on this case.
    #[must_use]
    pub fn is_normal(&self) -> bool {
        self.figure.is_none()
            && self.spacing.is_none()
            && self.fraction.is_none()
            && !self.ordinal
            && !self.slashed_zero
    }
}

/// Issue 221 — typed value carried by `Property::FontVariantPosition`.
///
/// CSS Fonts 4 §4.3 grammar: `normal | sub | super`.
///
/// `sub` → OT `subs` (subscript glyphs from the font's `subs` lookup);
/// `super` → OT `sups` (superscript glyphs). `normal` emits no feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontVariantPositionValue {
    /// `normal` (initial value) — no position-related feature toggle.
    #[default]
    Normal,
    /// `sub` → OT `subs`.
    Sub,
    /// `super` → OT `sups`.
    Super,
}

impl FontVariantPositionValue {
    /// OpenType feature tag implied by this keyword, or `None` for the
    /// initial value. Returned as an owned 4-byte tag so the caller
    /// can push directly into the rustybuzz feature array.
    #[must_use]
    pub fn feature_tag(self) -> Option<[u8; 4]> {
        match self {
            FontVariantPositionValue::Normal => None,
            FontVariantPositionValue::Sub => Some(*b"subs"),
            FontVariantPositionValue::Super => Some(*b"sups"),
        }
    }
}

/// Issue 221 — typed value carried by `Property::FontVariant` (the
/// shorthand). CSS Fonts 4 §4.1 defines `font-variant` as a shorthand
/// for the four longhands `font-variant-caps`, `font-variant-ligatures`,
/// `font-variant-numeric`, `font-variant-position`. The parser unwinds
/// the shorthand into the four typed payloads; the cascade pass applies
/// each one to its matching computed-style field.
///
/// The top-level keywords:
/// * `normal` — every longhand resets to its initial value.
/// * `none` — `font-variant-ligatures: none`; the other longhands
///   reset to `Normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontVariantShorthand {
    /// Resolved `font-variant-caps` value (initial = `Normal`).
    pub caps: FontVariantCapsValue,
    /// Resolved `font-variant-ligatures` value (initial = all flags
    /// `Unspecified`, `none = false`).
    pub ligatures: FontVariantLigatures,
    /// Resolved `font-variant-numeric` value (initial = every sub-axis
    /// at its initial value).
    pub numeric: FontVariantNumeric,
    /// Resolved `font-variant-position` value (initial = `Normal`).
    pub position: FontVariantPositionValue,
}

/// Issue 77 — typed value carried by `Property::OverprintFill` /
/// `Property::OverprintStroke` (otisk namespaced extensions). The
/// CSS surface is `-gs-overprint-fill | -gs-overprint-stroke : auto |
/// overprint | knockout` (default `auto`).
///
/// Overprint (PDF 1.7 §8.6.7) controls what happens to the **underlying
/// colour plates** when a fragment paints. With *knockout* (the PDF
/// default) the painted plates fully replace whatever was underneath —
/// the bottom plate gets "knocked out". With *overprint* the bottom
/// plate is preserved, and the top plate adds to it. Overprint is
/// critical on real CMYK presses to avoid four-plate misregistration
/// ghosting on small black text + thin lines.
///
/// The `auto` policy lets the engine decide per-fragment. For text:
/// pure-black glyphs sitting over a non-white (i.e. coloured)
/// background are flipped to overprint fill — the canonical trapping
/// scenario. Everything else (non-black text, text on white, all
/// non-text fragments) stays at knockout (the PDF default).
///
/// The property is *inherited* per otisk convention so a single
/// declaration at the document root sets the policy for every
/// descendant; per-element overrides still win via the normal cascade.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverprintPolicyValue {
    /// `auto` (initial value) — the emitter decides per-fragment using
    /// the documented heuristic (pure-black text on a non-white ancestor
    /// background flips fill to overprint; everything else stays at the
    /// PDF default of knockout).
    #[default]
    Auto,
    /// `overprint` — force overprint on this fragment (and its
    /// descendants by inheritance). Emits `/op true` (fill) / `/OP true`
    /// (stroke) in the per-fragment ExtGState.
    Overprint,
    /// `knockout` — explicit opt-out from overprint (the PDF default).
    /// Emits `/op false` / `/OP false` so a descendant of an
    /// `overprint` declaration can selectively go back to knockout.
    Knockout,
}

/// Issue 77 — typed value carried by `Property::OverprintMode`. The CSS
/// surface is `-gs-overprint-mode: 0 | 1` (otisk namespaced
/// extension). Maps onto the PDF 1.7 §8.6.7 `/OPM` ExtGState entry:
///
/// * `0` — the legacy PDF overprint behaviour: an overprint operation
///   always discards every underlying colorant, even if one of the
///   source colorants is zero.
/// * `1` — the Adobe-compliant nonzero overprint: an overprint
///   operation discards only the colorants whose source value is
///   non-zero. This is the value the PDF/X-4 standard requires for
///   correct trapping; it is also the value Adobe Acrobat defaults to
///   in print preview.
///
/// The property is *inherited*. Initial value `Zero` — matches the
/// `OverprintMode::OverrideAllColorants` default of pdf-writer, which
/// is what the PDF spec specifies when the entry is absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverprintModeValue {
    /// `0` (initial value) — legacy behaviour, every colorant is
    /// overprinted. PDF 1.7 §8.6.7. Corresponds to pdf-writer's
    /// `OverprintMode::OverrideAllColorants`.
    #[default]
    Zero,
    /// `1` — nonzero overprint (Adobe-compliant; PDF/X-4 recommended).
    /// Corresponds to pdf-writer's `OverprintMode::IgnoreZeroChannel`.
    One,
}

/// Issue 80 — typed value carried by `Property::MixBlendMode`. The CSS
/// surface is `mix-blend-mode` (CSS Compositing & Blending Level 1 §2.1)
/// accepting one of the 16 keywords in the enum below. Each value maps
/// onto a PDF 1.7 §11.3.5 `/BM` Name (ExtGState entry) the emit pass
/// pushes before invoking the element's transparency group:
///
/// | CSS keyword     | PDF `/BM` Name |
/// |-----------------|----------------|
/// | `normal`        | `/Normal`      |
/// | `multiply`      | `/Multiply`    |
/// | `screen`        | `/Screen`      |
/// | `overlay`       | `/Overlay`     |
/// | `darken`        | `/Darken`      |
/// | `lighten`       | `/Lighten`     |
/// | `color-dodge`   | `/ColorDodge`  |
/// | `color-burn`    | `/ColorBurn`   |
/// | `hard-light`    | `/HardLight`   |
/// | `soft-light`    | `/SoftLight`   |
/// | `difference`    | `/Difference`  |
/// | `exclusion`     | `/Exclusion`   |
/// | `hue`           | `/Hue`         |
/// | `saturation`    | `/Saturation`  |
/// | `color`         | `/Color`       |
/// | `luminosity`    | `/Luminosity`  |
///
/// The property is **non-inherited** per the CSS Compositing spec. A
/// declaration on a leaf element wraps only that element's painted
/// fragments in a form XObject (transparency group); nested
/// declarations stack — a child `mix-blend-mode` inside a parent
/// `mix-blend-mode` produces nested form XObjects, both isolated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    /// `normal` (initial value) — the PDF default. No transparency
    /// group is emitted; the engine's content stream stays byte-
    /// identical to the pre-Issue-80 baseline for any element at this
    /// value.
    #[default]
    Normal,
    /// `multiply` → PDF `/Multiply`. Top × backdrop component-wise;
    /// any non-white pixel darkens whatever sits below.
    Multiply,
    /// `screen` → PDF `/Screen`. The "inverse" of multiply — any
    /// non-black pixel lightens the backdrop.
    Screen,
    /// `overlay` → PDF `/Overlay`. Combination of multiply (on dark
    /// backdrop) and screen (on light backdrop).
    Overlay,
    /// `darken` → PDF `/Darken`. Per-component min of top and backdrop.
    Darken,
    /// `lighten` → PDF `/Lighten`. Per-component max of top and backdrop.
    Lighten,
    /// `color-dodge` → PDF `/ColorDodge`. Brightens the backdrop to
    /// reflect the source colour.
    ColorDodge,
    /// `color-burn` → PDF `/ColorBurn`. Darkens the backdrop to reflect
    /// the source colour.
    ColorBurn,
    /// `hard-light` → PDF `/HardLight`. Overlay with the roles swapped
    /// (top picks the regime instead of backdrop).
    HardLight,
    /// `soft-light` → PDF `/SoftLight`. A gentler relative of overlay.
    SoftLight,
    /// `difference` → PDF `/Difference`. `|backdrop − source|` per
    /// component.
    Difference,
    /// `exclusion` → PDF `/Exclusion`. A softer relative of difference.
    Exclusion,
    /// `hue` → PDF `/Hue`. CSS Compositing non-separable mode — keeps
    /// backdrop's luminosity + saturation, takes source's hue.
    Hue,
    /// `saturation` → PDF `/Saturation`. Backdrop's luminosity + hue,
    /// source's saturation.
    Saturation,
    /// `color` → PDF `/Color`. Backdrop's luminosity, source's hue +
    /// saturation.
    Color,
    /// `luminosity` → PDF `/Luminosity`. Backdrop's hue + saturation,
    /// source's luminosity.
    Luminosity,
}

impl BlendMode {
    /// Map this enum onto its PDF 1.7 §11.3.5 `/BM` Name. The returned
    /// byte slice is the value the emit pass writes (verbatim) into an
    /// ExtGState dict entry.
    #[must_use]
    pub fn to_pdf_name(self) -> &'static [u8] {
        match self {
            BlendMode::Normal => b"Normal",
            BlendMode::Multiply => b"Multiply",
            BlendMode::Screen => b"Screen",
            BlendMode::Overlay => b"Overlay",
            BlendMode::Darken => b"Darken",
            BlendMode::Lighten => b"Lighten",
            BlendMode::ColorDodge => b"ColorDodge",
            BlendMode::ColorBurn => b"ColorBurn",
            BlendMode::HardLight => b"HardLight",
            BlendMode::SoftLight => b"SoftLight",
            BlendMode::Difference => b"Difference",
            BlendMode::Exclusion => b"Exclusion",
            BlendMode::Hue => b"Hue",
            BlendMode::Saturation => b"Saturation",
            BlendMode::Color => b"Color",
            BlendMode::Luminosity => b"Luminosity",
        }
    }

    /// `true` iff this mode requires the PDF emit pass to wrap the
    /// element's content in an isolated transparency group. Only
    /// [`Self::Normal`] short-circuits — every other variant emits a
    /// form XObject + `/BM` ExtGState.
    #[must_use]
    pub fn requires_group(self) -> bool {
        !matches!(self, BlendMode::Normal)
    }
}

/// Issue 75 — typed value carried by `Property::PrintColorBlackPolicy`.
///
/// Controls how pure black is emitted into the PDF content stream when the
/// caller selects a CMYK [`crate::pdf::emit::OutputIntent`]. The default
/// (`true`) bypasses the ICC transform for any source colour that is
/// already pure black (`color: black`, `rgb(0, 0, 0)`, or
/// `cmyk(0, 0, 0, 1)`) and emits the four-component `0 0 0 1 k` /
/// `0 0 0 1 K` operators directly. The `rich` value keeps the ICC
/// transform so designers who prefer the chromatically-accurate "rich
/// black" CMYK can opt out.
///
/// Phase 4 honours the policy on **non-text fragments only**: text
/// glyphs always take the pure-black bypass regardless of policy
/// because small black text on a coloured background is the canonical
/// case where rich black causes the four-plate-misregistration ghosting
/// the spec calls out (`SPECIFICATION.md` §7 Fáze 4). The `rich` policy
/// therefore affects `background-color: black`, `border-color: black`,
/// and `box-shadow` fills but never text.
///
/// The CSS surface for this property is `-gs-print-color-black-policy:
/// true | rich`, a otisk namespaced extension. Outside CMYK output
/// intents the property is parsed and recorded but has no rendered
/// effect (the sRGB DeviceRGB path emits `r g b rg` for every colour
/// regardless).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackPolicyValue {
    /// `true` (the initial value) — emit pure-black source colours as
    /// `0 0 0 1 k` / `0 0 0 1 K` directly, bypassing the ICC transform.
    /// Eliminates the four-plate misregistration ghosting that
    /// ICC-converted "rich black" introduces on small text and thin
    /// lines.
    #[default]
    True,
    /// `rich` — take the ICC transform regardless of the source colour.
    /// Affects non-text fragments only (text always uses the `true`
    /// behaviour). Produces chromatically-accurate CMYK at the cost of
    /// the registration risk on small features.
    Rich,
}

/// Issue 111 — typed value carried by `Property::WritingMode`.
///
/// CSS Writing Modes 3 §3.1 defines `writing-mode` as the property that
/// selects the *block-progression* axis of a box. Phase 5 shipped three
/// values; Phase 6 (Issue 130) widens the surface with the two
/// `sideways-*` keywords. The CJK upright-punctuation lookups and the
/// full Indic vertical pipeline remain Phase 6+ follow-ups (or out of
/// v1 entirely — see Issue 131).
///
/// The property is **inherited** per CSS Writing Modes 3 §3.1 ("Computed
/// value: as specified"); a single declaration on `:root` / `<html>` /
/// `<body>` propagates the writing mode through every descendant unless
/// an explicit override fires further down the cascade.
///
/// ## Phase 5 surface (Issue 111)
///
/// Issue 111 shipped the **property surface** end-to-end: parse,
/// cascade, computed value, and inherit predicate. This is the minimum
/// bar Issue 112's logical-direction floats need to resolve `float:
/// inline-start` / `inline-end` against the writing mode in effect.
///
/// ## Phase 6 widening (Issue 130)
///
/// Issue 130 adds the `sideways-rl` and `sideways-lr` keyword variants.
/// Per CSS Writing Modes 3 §3.1 the difference between `sideways-*` and
/// `vertical-*` is the *glyph orientation policy* — `sideways-*` always
/// lays glyphs sideways (rotated 90° CW for `sideways-rl`, 90° CCW for
/// `sideways-lr`), whereas `vertical-*` can interact with
/// `text-orientation` to render upright glyphs for CJK runs. The
/// engine does NOT yet implement a per-glyph upright/sideways
/// orientation seam (no `text-orientation` support), so at the
/// page-CTM level `sideways-rl` is currently equivalent to
/// `vertical-rl` and `sideways-lr` is equivalent to `vertical-lr`.
/// The per-glyph orientation distinction is deferred to a Phase 7
/// follow-up that ships `text-orientation` first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WritingModeValue {
    /// `horizontal-tb` (the initial value) — content flows left-to-right
    /// (or right-to-left under [bidi mixed runs](crate::layout::bidi)),
    /// with successive lines stacked top-to-bottom. This is the
    /// pre-Issue-111 behaviour and the WASM-parity baseline keys off it.
    #[default]
    HorizontalTb,
    /// `vertical-rl` — Japanese vertical layout. Content flows
    /// top-to-bottom within a line, successive lines stack right-to-left
    /// (newer content is to the LEFT of older content). Glyphs are
    /// rotated 90° clockwise via a single content-stream transform at
    /// PDF emit time when this value is the resolved root writing mode.
    VerticalRl,
    /// `vertical-lr` — Mongolian / less-common Japanese layout. Content
    /// flows top-to-bottom, successive lines stack left-to-right. Same
    /// glyph rotation as [`Self::VerticalRl`] but with the page-level
    /// translation mirrored.
    VerticalLr,
    /// `sideways-rl` (Issue 130) — same block-progression axis as
    /// [`Self::VerticalRl`] (lines stack right-to-left, content flows
    /// top-to-bottom within a line) but glyphs are forced sideways
    /// regardless of `text-orientation`. Until the engine grows a
    /// per-glyph orientation seam, this variant produces the SAME
    /// page-CTM as [`Self::VerticalRl`]; see the type-level docstring.
    SidewaysRl,
    /// `sideways-lr` (Issue 130) — same block-progression axis as
    /// [`Self::VerticalLr`] (lines stack left-to-right, content flows
    /// top-to-bottom within a line) but glyphs are forced sideways.
    /// Until the engine grows a per-glyph orientation seam, this
    /// variant produces the SAME page-CTM as [`Self::VerticalLr`].
    SidewaysLr,
}

impl WritingModeValue {
    /// `true` iff this writing mode places the block-progression axis on
    /// a vertical axis (i.e. lines stack horizontally instead of
    /// vertically). Used by the PDF emit pass to decide whether to wrap
    /// the page content stream in the 90° rotation transform.
    ///
    /// Issue 130 widened this predicate with the two `sideways-*`
    /// variants — they share the vertical block-progression axis with
    /// their `vertical-*` counterparts.
    #[must_use]
    pub fn is_vertical(self) -> bool {
        matches!(
            self,
            WritingModeValue::VerticalRl
                | WritingModeValue::VerticalLr
                | WritingModeValue::SidewaysRl
                | WritingModeValue::SidewaysLr
        )
    }
}

/// Issue 112 — typed value carried by `Property::Direction`.
///
/// CSS Writing Modes 3 §2.1 defines `direction` as the inline-base
/// direction of a box. Phase 5 ships the two CSS-spec values; the full
/// bidi-reordering pipeline lives in [`crate::layout::bidi`] and reads
/// the resolved value off [`crate::computed::style::ComputedStyle`]
/// at line-build time. The property is **inherited** per CSS Writing
/// Modes 3 §2.1 ("Computed value: as specified").
///
/// Phase 5's only consumer of the cascaded value is Issue 112's
/// logical-direction-float resolver: `float: inline-start` /
/// `inline-end` collapse to physical `Left` / `Right` based on this
/// field combined with `writing-mode`. The inline-layout pipeline still
/// runs its own per-run UAX #9 direction detection (untouched in Phase
/// 5); a future Phase 6 follow-up will wire the cascaded `direction`
/// into the bidi paragraph-level direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DirectionValue {
    /// `direction: ltr` (the initial value) — inline content flows
    /// left-to-right (or top-to-bottom for vertical writing modes,
    /// where the *block* axis is vertical and `ltr` puts the inline
    /// start at the top of the line).
    #[default]
    Ltr,
    /// `direction: rtl` — inline content flows right-to-left (or
    /// bottom-to-top for vertical writing modes).
    Rtl,
}

/// Issue 55 — typed value carried by `Property::Bleed`.
///
/// CSS Paged Media 3 §3.2 defines `bleed` as one of:
///
///   * `auto` — the default, which expands to a length only when
///     `marks` is non-`none` (in which case the spec mandates 6mm).
///   * `<length>` — a single absolute length applied uniformly on all
///     four sides. Phase 3 ships the uniform form; per-side longhands
///     (`bleed-top` etc.) are a Phase 4 follow-up (Issue 55.1).
///
/// The length value is in PDF points (1/72 inch); the parser
/// converts every recognised unit (px / pt / mm / cm / in / pc)
/// before storing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BleedValue {
    /// `bleed: auto` — resolves to `6 mm × MM_TO_PT` when `marks` is
    /// non-`none`, and to zero otherwise. The actual zero / non-zero
    /// decision happens at per-page resolution time so the
    /// `bleed: auto` declaration co-located with `marks: none` stays
    /// at zero bleed (the WASM-parity baseline keeps this path).
    Auto,
    /// `bleed: <length>` — uniform absolute length, pre-resolved to
    /// points.
    Length(f32),
}

/// CSS Grid 2 §7.2 — declared value for the grid track-list properties
/// (`grid-template-columns` / `grid-template-rows` / `grid-template-areas`,
/// plus the `grid-auto-rows` / `grid-auto-columns` implicit-track
/// surfaces). Issue 242.
///
/// The track-sizing longhands (`grid-template-columns` / `-rows`,
/// `grid-auto-columns` / `-rows`) parse into typed [`Self::Tracks`]
/// (GH #103), so their lengths go through the same unit handling as
/// every other length property and `em` / `rem` resolve at compute
/// time. The `grid` / `grid-template` shorthands expand into the same
/// typed longhands. `grid-template-areas` carries its strings verbatim
/// in [`Self::Tokens`].
///
/// `none` is the spec initial value on every grid-template-* property
/// (CSS Grid 2 §7.2) and collapses to [`Self::None_`]; CSS-wide
/// keywords (`inherit` / `initial` / `unset`) collapse the same way.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum GridTemplateValue {
    /// `none` (the initial value): no explicit track list.
    #[default]
    None_,
    /// Raw `grid-template-areas` text: the area strings, quoted.
    Tokens(String),
    /// A parsed `<track-list>` (or the `<track-size>+` of the
    /// `grid-auto-*` properties). Declared lengths keep their unit;
    /// the computed value holds every length in `pt`.
    Tracks(Vec<GridTrackListComponent>),
}

/// One top-level component of a parsed `<track-list>` (CSS Grid 2
/// §7.2): a single track or a `repeat(<integer>, <track-size>+)`.
/// Named-line brackets are not carried, and `auto-fill` / `auto-fit`
/// repetitions are not parsed.
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackListComponent {
    /// A single `<track-size>`.
    Single(GridTrackSize),
    /// `repeat(count, tracks)` with a positive integer count.
    Repeat {
        count: u16,
        tracks: Vec<GridTrackSize>,
    },
}

/// A `<track-size>` (CSS Grid 2 §7.2).
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackSize {
    /// A bare `<track-breadth>`.
    Breadth(GridTrackBreadth),
    /// `minmax(min, max)`. The parser rejects an `fr` minimum.
    MinMax(GridTrackBreadth, GridTrackBreadth),
    /// `fit-content(<length-percentage>)`. The parser only stores a
    /// [`GridTrackBreadth::Length`] or [`GridTrackBreadth::Percent`].
    FitContent(GridTrackBreadth),
}

/// A `<track-breadth>` (CSS Grid 2 §7.2).
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackBreadth {
    /// A `<length>`. Declared with its own unit; compute resolves it to
    /// [`crate::css::value::LengthUnit::Pt`].
    Length(LengthValue),
    /// A `<percentage>`, raw coefficient (`50.0` for `50%`).
    Percent(f32),
    /// A `<flex>` value (`Nfr`), the `N`.
    Fr(f32),
    /// `auto`
    Auto,
    /// `min-content`
    MinContent,
    /// `max-content`
    MaxContent,
}

/// CSS Grid 2 §8.3 — declared value for an item-side grid line
/// (`grid-row-start` / `grid-row-end` / `grid-column-start` /
/// `grid-column-end`). Issue 242.
///
/// v1 carries the four shapes the spec's `<grid-line>` grammar
/// enumerates:
///
/// * `auto` — the spec initial value; placement falls to the implicit
///   auto-placement algorithm.
/// * `<integer>` — explicit numeric line. Negative values count from
///   the end of the explicit grid.
/// * `<custom-ident>` — named grid line (defined inside `[name]`
///   brackets on `grid-template-columns` / `grid-template-rows`).
/// * `span <integer>` — relative span starting from the opposite
///   line. The integer is `>= 1` per §8.3.
///
/// The `span <ident>` form (which names a line to span to rather than
/// a count) lowers to [`Self::Span`] with `1` plus the named ident
/// recorded — v1's simplified shape can't express both at once, so the
/// span count wins and the ident is dropped. A follow-up will widen
/// this to a struct once grid layout lands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum GridLineValue {
    /// `auto` — the initial value; falls through to auto-placement.
    #[default]
    Auto,
    /// `<integer>` — explicit line number. Negative = count from the
    /// end of the explicit grid.
    Line(i32),
    /// `<custom-ident>` — named line.
    Name(String),
    /// `span <integer>` — relative span count (`>= 1`).
    Span(u32),
}

/// CSS Grid 2 §7.6 — declared `grid-auto-flow` keyword. Issue 242.
///
/// Drives the auto-placement algorithm: `Row` (the initial value) packs
/// items along the row axis filling explicit columns first; `Column`
/// packs along the column axis filling explicit rows first; the
/// `*-dense` variants enable the dense-packing pass that backfills
/// gaps with later items that fit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GridAutoFlowValue {
    /// `row` (initial) — pack along the row axis, no dense backfill.
    #[default]
    Row,
    /// `column` — pack along the column axis, no dense backfill.
    Column,
    /// `row dense` — pack along the row axis with dense backfill.
    RowDense,
    /// `column dense` — pack along the column axis with dense backfill.
    ColumnDense,
}

/// CSS Grid 2 §11 — declared value for `justify-items` / `justify-self`
/// (and the inherited surface of `place-items` / `place-self`). Issue
/// 242.
///
/// Distinct from [`AlignItemsValue`] only in admitting `Left` / `Right`
/// (the inline-axis-specific keywords); the rest of the keyword set is
/// shared with the block-axis `align-*` surfaces. Per CSS Box Alignment
/// 3 §5.5, `auto` is legal on `justify-self` and resolves against the
/// container's `justify-items` at layout time; on `justify-items` the
/// parser collapses `auto` to the initial value (`Legacy`-equivalent
/// `Start` here).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JustifyItemsValue {
    /// `start` — initial value under the v1 collapse of `legacy` /
    /// `normal`.
    #[default]
    Start,
    /// `end`.
    End,
    /// `center`.
    Center,
    /// `stretch`.
    Stretch,
    /// `baseline`.
    Baseline,
    /// `left` (inline-axis specific).
    Left,
    /// `right` (inline-axis specific).
    Right,
    /// `auto` — legal on `justify-self`; the parser collapses it to
    /// the initial value on `justify-items` (CSS Box Alignment 3
    /// §5.5).
    Auto,
}

impl Property {
    /// Property name as it appears in CSS source (lower-cased). Used by
    /// the determinism snapshot helper and by Issue 14's diagnostic
    /// builder.
    #[must_use]
    pub fn name(&self) -> &str {
        self.table_name()
    }

    /// `true` when the declaration parsed to a property that carries a
    /// computed value of its own: everything except [`Property::Unknown`],
    /// [`Property::CalcUnsupported`] (the declaration is dropped),
    /// [`Property::CustomProperty`] (it only feeds the variable map) and
    /// [`Property::PendingVar`] (replaced by its substituted form before
    /// the apply pass). The parser tests use it to assert a declaration
    /// did not fall through to one of those.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_known(&self) -> bool {
        !matches!(
            self,
            Property::Unknown { .. }
                | Property::CalcUnsupported { .. }
                | Property::CustomProperty { .. }
                | Property::PendingVar { .. }
        )
    }
}

/// Convenience constructor for the `inherit` CSS-wide keyword. Used by
/// tests and the parser when it sees the keyword in any property's grammar.
#[must_use]
pub fn inherit() -> CssValue {
    CssValue::Keyword(KeywordValue::Inherit)
}

/// Convenience constructor for an opaque RGB value. Used by the parser
/// when assembling `Color(...)` declarations.
#[must_use]
pub fn rgb(r: u8, g: u8, b: u8) -> CssValue {
    CssValue::Color(crate::css::value::Color::Rgb(Rgb::new(r, g, b)))
}

/// Convenience constructor for a length value, e.g. `length(24.0, Pt)`.
#[must_use]
pub fn length(value: LengthValue) -> CssValue {
    CssValue::Length(value)
}
