//! Inline layout — port of `spike-layout`'s rustybuzz + Knuth–Plass pipeline,
//! adapted to walk a [`Box::Inline`] subtree of the engine's box tree.
//!
//! ## What this is (and isn't)
//!
//! The spike (`archive/phase0-spikes/spike-layout/src/inline.rs`) took a bare string + a
//! single font + a single size and produced placed glyphs. That covers the
//! algorithm but does *not* answer the question "what happens with
//! `<p>foo <strong>bold</strong> bar</p>`?". The engine box tree gives us
//! exactly that input shape: a [`Box::Inline`] root whose children mix
//! nested [`Box::Inline`] subtrees and [`Box::Text`] leaves, each carrying
//! its own [`Arc<ComputedStyle>`] (different `font_size`, `font_weight`,
//! `color`, …).
//!
//! Our job is to flatten that tree into a sequence of styled text runs —
//! one `InlineSegment` per `Box::Text` — and then push each segment through
//! the spike's shape → K-P → place pipeline. The K-P boxes / glues are
//! stamped per segment so per-segment styling rides through to the placed
//! glyphs.
//!
//! ## Notes
//!
//! * **Fonts.** Each segment resolves its `font-family` chain through the
//!   [`FontProvider`]; a cluster the chosen face has no glyph for is
//!   re-shaped with the next face in the cache's fallback chain (see
//!   `shape_with_fallback_chain`).
//! * **Bidi (UAX #9).** Directional runs are segmented and shaped per
//!   run. The K-P line-breaker runs on the **logical**-order cluster
//!   stream (RTL runs
//!   are reversed back from rustybuzz's visual order before they enter
//!   the item list), so the paragraph wraps as it reads — line 1 holds
//!   the logically-first content. After breaks are chosen, each line's
//!   runs are reordered into visual order by their bidi embedding level
//!   (rule L2) for x-positioning. Pure-LTR paragraphs carry all-zero
//!   levels and take a no-op reorder path.
//! * **`line-height: normal`** maps to `font_size * 1.2` (the CSS 2.1
//!   §10.8.1 reference value). See the [`line_height_for`] helper for
//!   how the cascaded [`LineHeightValue`] resolves.
//! * **Line breaking.** Knuth–Plass, with hyphenation when the
//!   paragraph's language has a dictionary. A greedy breaker sets
//!   `text-justify: none` paragraphs and any paragraph K-P cannot set
//!   even with emergency stretch.
//!
//! ## Memoisation
//!
//! `EngineInlineMeasurer` caches `(BoxId, available_width.to_bits())` →
//! [`InlineLayout`]. Taffy's flex algorithm calls
//! [`InlineMeasurer::measure_inline_height`] up to four times per element
//! (min-content / max-content / two definite widths) — without the cache
//! that's four full shape + break passes per paragraph, which dwarfs the
//! cost of every other phase.

#![allow(clippy::cast_precision_loss)]

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::bidi::{dominant_script, segment_paragraph_with_direction, ScriptGroup};
use crate::block::InlineMeasurer;
use crate::inline_block::InlineBlockFragments;
use crate::knuth_plass::{
    break_lines_padded, rebreak_for_wrap_style, BreakPadding, Demerits, Item, LineBreaker, LineFit,
    LineWidths, WrapStyle, INFINITE_PENALTY, MINUS_INFINITE_PENALTY,
};
use crate::measure_scope::{LayoutDeadline, MeasureScope};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_style::atom::AtomString;
use otisk_style::computed::style::ComputedStyle;
use otisk_style::css::property::{
    BoxDecorationBreakValue, DirectionValue, HangingPunctuationValue, HyphensValue,
    LineHeightValue, OverflowWrapValue, PositionValue, TextAlignLastValue, TextAlignValue,
    TextJustifyValue, TextWrapValue, WordBreakValue, WritingModeValue,
};
use otisk_style::css::value::Color;
use otisk_text::{by_variant, Lang};

// ---------------------------------------------------------------------------
// Font provider trait + Issue 17-compat bundled provider.
// ---------------------------------------------------------------------------
//
// Issue 18 moved the real font-loading machinery into `otisk_text` and
// replaced `BundledFontProvider` with the cache-backed
// `FontCacheProvider`. The trait surface (`FontProvider`, `FontHandle`,
// `FontStyle`) and the type-alias `FontFace` are preserved here so the
// inline-layout code, its tests, and downstream callers keep working
// without semantic change.

// `FontStyle` and `FontHandle` live in `otisk-style` (the cascade and the
// font cache use them too). Re-exported here so the
// `crate::inline::{FontStyle, FontHandle}` references inside `layout`
// resolve. `FontProvider` (below) stays here: it references
// `text::FontFace`.
pub use otisk_style::font::{FontHandle, FontStyle};

/// One concrete font face — owns the bytes and exposes the
/// `ttf-parser` view.
///
/// This is a re-export alias of [`otisk_text::FontFace`]; the type lived
/// in this module pre-Issue 18 and is kept here so callers that imported
/// `crate::inline::FontFace` keep compiling. New code should use
/// the canonical `otisk_text::FontFace` path.
pub type FontFace = otisk_text::FontFace;

// `FontProvider` was relocated into `otisk_text` (next to `FontFace`,
// which its `face()` method returns) to break the last `text -> layout`
// dependency edge — see `otisk_text::provider`. It is re-exported here so
// the many `crate::inline::FontProvider` references across `layout`,
// `page` and `pdf` keep resolving unchanged, and `BundledFontProvider`
// (below) keeps implementing it.
pub use otisk_text::FontProvider;

/// Default-font provider for tests.
///
/// A thin wrapper around a [`otisk_text::FontCache`] pre-populated with
/// the bundled faces, so a test can measure text without building a
/// cache. Test support only: compiled under `cfg(test)` or the
/// `test-support` feature, never into a release build. The engine
/// itself uses [`otisk_text::FontCacheProvider`] over the document's
/// own cache.
///
/// The internal cache is leaked once via `Box::leak` on first lookup so
/// the [`FontProvider::face`] return is `&'static FontFace`-backed; it
/// is never reclaimed.
#[cfg(any(test, feature = "test-support"))]
pub struct BundledFontProvider {
    /// The interning provider that resolves lookups against the leaked
    /// default-cache singleton. Populated on first lookup.
    provider: std::cell::OnceCell<otisk_text::FontCacheProvider<'static>>,
}

#[cfg(any(test, feature = "test-support"))]
impl BundledFontProvider {
    /// Construct the bundled provider. Cheap — no allocation until the
    /// first lookup.
    #[must_use]
    pub fn new() -> Self {
        Self {
            provider: std::cell::OnceCell::new(),
        }
    }

    fn provider(&self) -> &otisk_text::FontCacheProvider<'static> {
        self.provider.get_or_init(|| {
            // One `Box::leak` per *first BundledFontProvider construction*
            // in the process — the bundled cache is effectively a build
            // asset. The pattern is the same one Issue 17 used for the
            // `'static` font byte slice and is forced by the
            // `unsafe_code = "deny"` workspace lint.
            // Fully-qualified `std::boxed::Box` because the engine's
            // box-tree enum `otisk_box_tree::tree::Box` is in scope and
            // shadows the stdlib type.
            let leaked: &'static otisk_text::FontCache =
                std::boxed::Box::leak(std::boxed::Box::new(otisk_text::FontCache::with_default()));
            otisk_text::FontCacheProvider::new(leaked)
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for BundledFontProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FontProvider for BundledFontProvider {
    fn lookup(&self, family: &[AtomString], weight: u16, style: FontStyle) -> Option<FontHandle> {
        self.provider().lookup(family, weight, style)
    }

    fn face(&self, handle: FontHandle) -> &FontFace {
        self.provider().face(handle)
    }
}

// ---------------------------------------------------------------------------
// Public output types.
// ---------------------------------------------------------------------------

/// One placed glyph — the smallest unit of inline output.
///
/// Issue 96 — `color` widened to typed [`Color`] (closes
/// DEVIATIONS 73.A + 74.A). The pre-Issue-96 `Copy` derive was dropped
/// because `Color::Named` owns a `String`; the broader pipeline already
/// handles `Clone` semantics and the two spread-syntax call sites
/// (`..g.clone()`, `..template.clone()`) take the explicit clone to
/// stay obvious at the call site.
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphFragment {
    /// X offset from the line origin in points.
    pub x: f32,
    /// Glyph id within the resolved font.
    pub glyph_id: u32,
    /// Horizontal advance in points (after font-size scaling).
    pub advance: f32,
    /// Which font supplied this glyph (Phase 1 always
    /// [`FontHandle::BUNDLED`]).
    pub font_handle: FontHandle,
    /// `color` from the originating segment's [`ComputedStyle`].
    ///
    /// Issue 96 widened this from the Phase 1 `Rgb` to the typed
    /// [`Color`] so `cmyk(...)` / `device-cmyk(...)` survive end-to-end
    /// down to the PDF emit pass. `Color::Cmyk` carries the four
    /// components verbatim; the emit pass routes per the
    /// `(source variant × OutputIntent)` table in Issue 96's spec.
    pub color: Color,
    /// `font-size` in points from the originating segment.
    pub font_size_pt: f32,
    /// First source codepoint that produced this glyph, recorded at
    /// shape time so the PDF emitter can build a real ToUnicode CMap
    /// (otherwise `pdftotext` / copy-paste recovers garbage). `None`
    /// when the glyph doesn't correspond to a single codepoint — e.g.
    /// the trailing glyph of a multi-glyph cluster, or a future
    /// hyphenation substitution. Phase 1's mostly-ASCII content is
    /// 1:1 in practice; the `Option` is the seam for ligatures /
    /// hyphenation later.
    pub codepoint: Option<u32>,
    /// Issue 281 — additional source codepoints for ligature clusters
    /// (one output glyph rendering multiple source codepoints). When
    /// rustybuzz's GSUB applies a ligature substitution (e.g. `fl` →
    /// one glyph), the cluster's byte range covers both source
    /// codepoints; `codepoint` carries the first (`'f'`) and this Vec
    /// carries the rest (`['l']`). Used by `crate::pdf::content::collect_used_glyphs`
    /// to build a multi-codepoint ToUnicode CMap entry per PDF 32000-1
    /// §9.10.3 (`bfchar` array form `<XXXX> <0066006C>`) so
    /// `pdftotext` / copy-paste / accessibility readers recover the
    /// full original text. Empty on every non-ligature glyph — the
    /// WASM-parity baseline keys off this default for fixtures whose
    /// shaped text never triggers a GSUB ligature.
    pub additional_codepoints: Vec<u32>,
    /// Issue 49 — `Some(tag)` when this glyph was shaped from a
    /// `counter(page)` / `counter(pages)` placeholder character. The
    /// post-layout substitution pass in
    /// `crate::page::substitute_page_counters` swaps the glyph run
    /// with the re-shaped resolved page-counter value, right-anchored
    /// at the run's right edge (Issue 418). The tag carries the
    /// counter kind, the declared [`otisk_style::css::property::CounterStyle`]
    /// (Issue 418 — closes DEVIATIONS Issue 49.1), and the glyph's
    /// byte offset within the multi-digit honest-reservation
    /// placeholder run. `None` for every glyph produced by ordinary
    /// author text — the WASM-parity baseline keys off this field
    /// staying `None` for the five Phase 1 baseline fixtures.
    pub page_counter: Option<otisk_style::css::property::PageCounterTag>,
    /// Issue 329 — `Some(tag)` when this glyph was shaped from a
    /// `target-counter(<target>, page)` placeholder character (auto TOC
    /// folios). The post-layout pass
    /// `crate::page::substitute_target_counters` looks the tag's
    /// target id up in `crate::page::Document::element_positions` and
    /// swaps the glyph(s) for the resolved 1-based folio. `None` for
    /// every glyph produced by ordinary author text — the WASM-parity
    /// baseline keys off this field staying `None` for the five Phase 1
    /// baseline fixtures (none of which use `target-counter`).
    pub target_counter: Option<otisk_style::css::property::TargetCounterTag>,
    /// Issue 53 — when this glyph descends from an `<a href>` element,
    /// the [`otisk_box_tree::tree::BoxId`] of that element's inline
    /// box. Threaded down from the originating inline segment's
    /// `link_box` field at shape time so the page assembler can group
    /// glyphs into one
    /// [`crate::fragment::LinkFragment`] per ancestor anchor
    /// per line. `None` for every glyph that is not under an anchor —
    /// the WASM-parity baseline keys off this field staying `None`
    /// for the five Phase 1 baseline fixtures (none of which contain
    /// `<a href>`).
    pub link_box: Option<otisk_box_tree::tree::BoxId>,
    /// Issue 92 — CSS 2.1 §10.8.1 baseline shift in points. Positive
    /// raises the glyph above the baseline (PDF +y up); negative
    /// drops it. The shape pass resolves the originating segment's
    /// `vertical-align` declaration into a literal point offset and
    /// records it here so the PDF emitter can pin the glyph at
    /// `pdf_y + baseline_shift_pt`. `0.0` (the initial value) means
    /// no shift — the WASM-parity baseline keys off this default so
    /// pure-zero shifts are bit-identical to the pre-Issue-92 emit.
    pub baseline_shift_pt: f32,
    /// Issue 174 — engine-y offset (added on top of the line's
    /// `y_top`) so the per-glyph PDF baseline calculation
    /// `engine_y + own_ascent_pt` lands every glyph on the line's
    /// *shared* baseline at `y_top + max_ascent` (CSS 2.1 §10.8.1).
    /// For uniform-font lines `y_offset_pt` is `0.0` and the prior
    /// `engine_y == y_top` invariant is preserved — the WASM-parity
    /// baseline keys off this default. For mixed-font lines, smaller-
    /// font glyphs carry a positive offset so their baseline shifts
    /// downward to match the line's tallest segment.
    pub y_offset_pt: f32,
    /// Issue 182 — `text-decoration-line` for the run this glyph
    /// belongs to (CSS Text Decoration 4 §2). The PDF emitter pairs
    /// consecutive glyphs with the same value into one stroked line
    /// segment painted at the appropriate position relative to the
    /// baseline. Default `TextDecorationLine::None` keeps the legacy
    /// no-stroke byte stream byte-identical.
    pub text_decoration: otisk_style::computed::style::TextDecorationLine,
    /// Issue 206 — `text-decoration-color` for the run (CSS Text
    /// Decoration 4 §2.3). `None` means "follow `currentColor`" — the
    /// emitter falls back to the run's fill colour. `Some(_)` overrides
    /// it. Default `None` keeps the pre-Issue-206 byte stream identical
    /// for fixtures that never declare the longhand.
    pub text_decoration_color: Option<Color>,
    /// Issue 206 — `text-decoration-style` for the run (CSS Text
    /// Decoration 4 §2.2). Default `Solid` is the spec initial value
    /// and matches the pre-Issue-206 single-stroke emit byte-identical.
    pub text_decoration_style: otisk_style::css::property::TextDecorationStyleValue,
    /// Issue 206 — `text-decoration-thickness` resolved length in
    /// points (CSS Text Decoration 4 §3). `None` defers to the UA
    /// heuristic (`font-size × 0.06`); an explicit `Some(pt)` overrides.
    /// Default `None` keeps the pre-Issue-206 emit byte-identical.
    pub text_decoration_thickness: Option<f32>,
    /// Issue 227 — `text-underline-offset` resolved length in points
    /// (CSS Text Decoration 4 §5.1). `None` defers to the UA
    /// heuristic (`font-size × 0.1` below baseline); an explicit
    /// `Some(pt)` overrides. Default `None` keeps the pre-Issue-227
    /// emit byte-identical for fixtures that never declare the
    /// longhand.
    pub text_underline_offset: Option<f32>,
    /// Issue 330 — `true` iff this glyph is the *synthesized* line-end
    /// hyphen the breaker inserts when the chosen breakpoint is a
    /// flagged hyphenation penalty (a K-P dictionary break, Issue 45,
    /// or an author U+00AD soft hyphen honoured per Issue 319). The
    /// PDF emitter wraps such glyphs in a
    /// `/Span << /ActualText <FEFF00AD> >> BDC … EMC` marked-content
    /// span so ActualText-honouring extractors (Acrobat, macOS
    /// Preview, poppler `pdftotext`) replace the visible `-` with
    /// U+00AD SOFT HYPHEN and the broken word re-forms in search /
    /// copy-paste. Author-typed `-` glyphs keep the default `false`
    /// and are never wrapped — the WASM-parity baseline keys off this
    /// default for every fixture that never hyphenates.
    pub is_break_hyphen: bool,
    /// Issue 331 — `true` iff this glyph is the *synthesized* zero-ink
    /// space glyph the line-placement loop emits into every inter-word
    /// gap (an `Item::Glue` flagged `word_space`, i.e. glue that
    /// originated from collapsible source whitespace). The glyph is the
    /// font's real U+0020 space glyph positioned at the gap's start
    /// with the *effective* (justify-stretched) gap as its advance, so
    /// PDF text extractors recover a genuine word boundary via
    /// ToUnicode instead of guessing from `Tm` x-jumps. A space glyph
    /// paints no ink, so visual output is unchanged — but it is
    /// EXCLUDED from the per-line `max_ascent` computation so a
    /// whitespace-only segment with a larger font than its line's
    /// visible glyphs can never shift the shared baseline. Author
    /// glyphs (including preserved `white-space: pre` space *boxes*)
    /// keep the default `false`.
    pub is_word_space: bool,
    /// Issue 362 — GPOS horizontal placement offset in points
    /// (`rustybuzz::GlyphPosition::x_offset × scale`). HarfBuzz
    /// semantics: a paint-time delta that does NOT move the pen — it
    /// must never enter advance / cluster-width / justification math.
    /// Applied at emit only (`Tm` x = `g.x + gpos_x_offset_pt`).
    /// Distinct from [`Self::x`] (pen position) — marks attach with
    /// negative offsets pulling them back over their base. `0.0` for
    /// every glyph without GPOS attachment (all precomposed Latin /
    /// Czech text with the bundled fonts) — the WASM-parity baseline
    /// keys off this default.
    pub gpos_x_offset_pt: f32,
    /// Issue 362 — GPOS vertical placement offset in points
    /// (`rustybuzz::GlyphPosition::y_offset × scale`). Positive is
    /// *up*, same convention as [`Self::baseline_shift_pt`] at emit
    /// (`pdf_y += gpos_y_offset_pt`). NOT folded into
    /// `baseline_shift_pt` (that feeds decoration logic) and NOT
    /// [`Self::y_offset_pt`] (Issue 174's engine-y shared-baseline
    /// correction). `0.0` without GPOS attachment — the WASM-parity
    /// baseline keys off this default.
    pub gpos_y_offset_pt: f32,
    /// Issue 377 — `Some(tag)` when this glyph was shaped from a
    /// `leader(<string>)` placeholder cluster (book TOC dot leaders).
    /// The placeholder is a single zero-ink space the box-tree builder
    /// emits per `leader()` content item; the shape pass tags it here
    /// (mirroring [`Self::target_counter`]) and forces its cluster to a
    /// non-collapsing `Item::Box` so the line-placement loop can find
    /// it. At emit the loop NEVER paints the placeholder glyph: it
    /// computes the line's leftover space, fills it with repeated shaped
    /// `pattern` glyphs aligned to a grid measured from the line's right
    /// edge (so dots align vertically across TOC entries), and gives ALL
    /// the leftover to the leader (normal word glue stays at natural
    /// width — GCPM/Prince leader behaviour). `None` for every glyph
    /// produced by ordinary author text — the WASM-parity baseline keys
    /// off this default (no fixture uses `leader()`).
    pub leader: Option<otisk_style::css::property::LeaderTag>,
}

/// One laid-out line. The top is `y_top`, the baseline is implicitly
/// `y_top + max(ascender)` for the line's tallest glyph — but Phase 1
/// uses a single ascender per paragraph (all segments share a face) so
/// the baseline is `y_top + face.ascender * font_size / upem` for any
/// glyph on the line.
#[derive(Clone, Debug)]
pub struct LineFragment {
    /// Top of the line in points relative to the paragraph origin.
    pub y_top: f32,
    /// Glyphs on this line, left-to-right.
    pub glyphs: Vec<GlyphFragment>,
    /// Issue 265 — atomic inline `<svg>` placements on this line. Each
    /// entry pins a `Box::Svg` (with computed `display: inline`) to a
    /// specific `(x, y)` within the line box. The page assembler emits
    /// one `Fragment::Image` per placement, reusing the same Form XObject
    /// `Do` machinery `<img>` uses (see `page::assemble.rs`'s
    /// `Box::Svg` arm). Empty for every paragraph that doesn't contain
    /// an inline `<svg>` — the WASM-parity baseline keys off this
    /// default for every existing fixture.
    #[allow(missing_docs)]
    pub atomic_svg_placements: Vec<AtomicSvgPlacement>,
    /// Issue 339 — atomic inline-block placements on this line. Each
    /// entry pins a [`Box::InlineBlock`]'s *outer* (border-box) rect
    /// within the line box so the page assembler can emit the
    /// inline-block's `background-color` / `border` fragments at the
    /// placed position (decoration paints under the already-spliced
    /// sub-glyphs — the assembler pushes Rect/Border before the line's
    /// glyph fragments). Empty for every paragraph without an atomic
    /// inline-block; the assembler additionally gates emission on the
    /// box actually declaring a background / visible border, so
    /// undecorated inline-blocks produce no new fragments and the
    /// WASM-parity baseline is preserved.
    #[allow(missing_docs)]
    pub atomic_block_placements: Vec<AtomicBlockPlacement>,
    /// Issue 382 — per-line-fragment background / border / padding box
    /// for every styled `Box::Inline` (a `<span>` with a visible
    /// `background-color` and/or border) whose glyphs land on this line.
    /// Per CSS 2.1 §10.6.1 an inline box paints its background/border
    /// *per line fragment*: each line the span crosses gets one rect
    /// running from the span's first to its last glyph on that line.
    /// The page assembler emits one `Fragment::Rect` (background) and
    /// one `Fragment::Border` per entry BEFORE the line's glyph
    /// fragments (paint order background → border → text). Empty for
    /// every paragraph without a decorated inline span — the
    /// WASM-parity baseline keys off this default for every existing
    /// fixture.
    #[allow(missing_docs)]
    pub inline_span_decorations: Vec<InlineSpanDecoration>,
    /// Issue 313 — the line's shared text baseline, in points **below
    /// [`Self::y_top`]**.
    ///
    /// This is the value the placement loop already used internally to
    /// settle atomic-SVG / inline-block / decorated-span geometry
    /// (`max(ascent)` over the line's glyphs, plus the Issue 338
    /// vertical-align growth and the Issue 313 half-leading), promoted to
    /// a field so consumers outside `inline.rs` can locate a baseline
    /// without re-deriving font metrics. The rendered PDF baseline of any
    /// glyph on the line is exactly `y_top + baseline_offset_pt` (each
    /// glyph's `y_offset_pt` carries `max_ascent − own_ascent`, and the
    /// emitter adds `own_ascent` back).
    ///
    /// `0.0` for a line with no glyph-bearing content.
    pub baseline_offset_pt: f32,
    /// The measure this line needs, in points: everything on it (text,
    /// inline padding, inline-blocks, replaced elements, a first-line
    /// indent) without a trailing space and before `text-align` moves it.
    /// The intrinsic-width probes read it, so that a box sized to its
    /// content holds that content.
    #[doc(hidden)]
    pub natural_width_pt: f32,
}

/// Issue 313 — round a natural line-box block size **up** to the closest
/// integer multiple of a baseline-grid step.
///
/// This is the sizing half of CSS Rhythmic Sizing's `line-height-step`:
/// a line box always occupies a whole number of grid cells, so a
/// paragraph's line-to-line advance is always `k · step`. Rounding *up*
/// (never down) is what keeps a tall line — a big inline run, an
/// inline-block, an inline `<svg>` — from overlapping its neighbours; it
/// simply claims two cells instead of one.
///
/// A `step_pt <= 0.0`, a non-finite input, or a non-positive natural
/// size all return `natural_pt` unchanged, so the initial
/// `line-height-step: 0` is a *strict* no-op.
#[must_use]
pub fn snap_line_box_to_step(natural_pt: f32, step_pt: f32) -> f32 {
    if !natural_pt.is_finite() || !step_pt.is_finite() || step_pt <= 0.0 || natural_pt <= 0.0 {
        return natural_pt;
    }
    // `ceil` with a relative tolerance so a natural height that is
    // already an exact multiple (the common uniform-leading case, e.g.
    // `line-height: 12pt; line-height-step: 12pt`) is not pushed a whole
    // step further by f32 dust in the division.
    let steps = natural_pt / step_pt;
    let rounded = steps.round();
    let n = if (steps - rounded).abs() <= 1e-4 {
        rounded
    } else {
        steps.ceil()
    };
    (n.max(1.0) * step_pt).max(natural_pt)
}

/// Issue 382 — one styled inline span's background / border box on one
/// line fragment (CSS 2.1 §10.6.1).
///
/// The inline box paints its decoration per line fragment: a `<span>`
/// that wraps across three lines produces three of these (one per
/// line), each spanning the span's first-to-last glyph on that line.
///
/// **Vertical model (pinned against Chrome).** The painted box's height
/// is the span's own *content area* — `ascent_pt + descent_pt` of the
/// span's font (CSS 2.1 §10.6.1 "the height of the content area"), NOT
/// the line height. The content area is centred on the line's text
/// baseline: its top sits `ascent_pt` above the baseline and its bottom
/// `descent_pt` below. Vertical padding (`pad_top_pt` / `pad_bot_pt`)
/// extends the painted box outward WITHOUT moving the line (the inline
/// box model — vertical padding on an inline does not affect line-box
/// height, CSS 2.1 §10.8). Horizontal padding is folded into `x` / `w`
/// directly (see below).
///
/// **`box-decoration-break: slice` (the initial value).** A span that
/// fragments across lines paints its left border edge + left padding
/// only on its FIRST fragment and its right border edge + right padding
/// only on its LAST fragment (the interior fragments get neither side
/// rail — the box is one continuous flow that happens to wrap). The
/// `first_fragment` / `last_fragment` flags drive that edge and corner
/// suppression in the page assembler.
///
/// **`box-decoration-break: clone`.** Every fragment is a self-contained
/// box: it carries the left and right padding (the line breaker reserves
/// that room at every break inside the span, and the glyphs after a
/// break start past the left padding), and the assembler paints both
/// side rails and all four rounded corners on it. The flags still mark
/// the true first / last fragment.
///
/// **Nesting.** Outer spans are recorded before inner spans (document
/// order on each line), so the assembler emits outer decoration first
/// and inner spans paint over their ancestors (painter's algorithm).
#[derive(Clone, Copy, Debug)]
pub struct InlineSpanDecoration {
    /// Originating `Box::Inline` node — the page assembler's key into
    /// the arena for the box's `ComputedStyle` (background colour,
    /// border edges, radii, overprint, `box-decoration-break`).
    pub box_id: BoxId,
    /// Painted-box left X in points relative to the line origin
    /// (`page_x_origin`). Already includes the span's left padding when
    /// this is the span's first fragment, or on every fragment under
    /// `box-decoration-break: clone`.
    pub x: f32,
    /// Painted-box top Y in points relative to the line's `y_top`.
    /// `baseline_top_pt - ascent_pt - pad_top_pt` (content-area top
    /// lifted by the top padding), where `baseline_top_pt` is the
    /// line's settled shared-baseline offset from `y_top`.
    pub top_pt: f32,
    /// Painted-box width in points (`last_x − first_x` of the span's
    /// glyphs on this line, plus left padding on the first fragment and
    /// right padding on the last; both on every fragment under `clone`).
    pub w: f32,
    /// Painted-box height in points: `ascent_pt + descent_pt +
    /// pad_top_pt + pad_bot_pt`.
    pub h: f32,
    /// `true` iff this is the span's FIRST line fragment — the left
    /// border edge (and left padding) paints only here under
    /// `box-decoration-break: slice`.
    pub first_fragment: bool,
    /// `true` iff this is the span's LAST line fragment — the right
    /// border edge (and right padding) paints only here under
    /// `box-decoration-break: slice`.
    pub last_fragment: bool,
}

/// Issue 339 — one atomic inline-block placement on a line.
///
/// Carries the resolved outer (border-box) rect of a placed
/// [`Box::InlineBlock`]: `x` relative to the line origin, `top_pt`
/// relative to the line's `y_top`, and the outer dimensions from the
/// cached [`crate::inline_block::InlineBlockFragment`]. The page
/// assembler looks the originating box's `ComputedStyle` up by
/// `box_id` and emits `Fragment::Rect` (background) + `Fragment::
/// Border` for the rect — reusing the block-box decoration emit
/// helpers (`border_edges_from`, radii clamp, overprint resolution).
///
/// **Vertical math.** The box's internal baseline sits
/// `baseline_offset_pt` below its outer top (CSS 2.1 §10.8 last-line
/// baseline; v1 first-line proxy) and the sub-glyphs render on the
/// outer line's shared baseline, so
/// `top_pt = line_baseline - baseline_offset - vertical_align_shift`.
/// May be negative when the line's baseline sits higher than the
/// box's ascent and the box carries no insets (no growth extents are
/// recorded then — pre-339 line geometry is preserved and no
/// decoration is emitted for such boxes anyway).
#[derive(Clone, Copy, Debug)]
pub struct AtomicBlockPlacement {
    /// Originating [`Box::InlineBlock`] node — the page assembler's
    /// key into the arena for the box's `ComputedStyle`.
    pub box_id: BoxId,
    /// Outer-box X in points relative to the line origin.
    pub x: f32,
    /// Outer-box top Y in points relative to the line's `y_top`.
    pub top_pt: f32,
    /// Outer (border-box) width in points.
    pub outer_w_pt: f32,
    /// Outer (border-box) height in points.
    pub outer_h_pt: f32,
}

/// Issue 265 — one inline `<svg display: inline>` placement on a line.
///
/// Carries the resolved `(x, baseline_y_top)` for the SVG's outer box,
/// the outer dimensions (`outer_w_pt × outer_h_pt`, sourced from the
/// `Box::Svg`'s `SvgViewport::intrinsic_size`), the `ImageId` that
/// resolves to the registered Form XObject, and the originating `BoxId`
/// for diagnostics + future styling hooks (margin / padding rendering
/// is currently out of scope for v1 — most inline `<svg>` ships with
/// `margin: 0` and no surrounding box decoration).
///
/// **Baseline math (CSS Inline 3 §3.2 / SVG 2 §8.5).** For SVG, the
/// MVP baseline is the bottom of the viewport. The page assembler
/// computes the SVG's outer-top y-coordinate as
/// `line_baseline_y - outer_h_pt` so the SVG's bottom edge touches the
/// surrounding text baseline. `baseline_top_pt` (this struct's field)
/// is the offset from the line's `y_top` down to the SVG's outer top
/// edge — equal to `line_height - outer_h_pt` when `outer_h_pt <=
/// line_height` (the SVG fits in the line), or `0.0` when the SVG is
/// taller than the line (it has already raised `per_line_height` to
/// its `outer_h_pt` and sits flush with the line's top).
///
/// Issue 338 — `vertical-align: middle | text-top | text-bottom` on
/// the SVG element's CSS shifts the box off the bottom-on-baseline
/// default (the shift is folded into `baseline_top_pt` at line
/// placement; positive shift = raise). Still out of scope:
/// `baseline-shift` / `dominant-baseline` from SVG attributes and the
/// line-box-relative `vertical-align: top | bottom` keywords.
#[derive(Clone, Copy, Debug)]
pub struct AtomicSvgPlacement {
    /// Originating [`Box::Svg`] node, for diagnostics + page-assembler
    /// dispatch.
    pub box_id: BoxId,
    /// [`otisk_box_tree::tree::ImageId`] of the SVG carrier — passed
    /// verbatim into `Fragment::Image::image_idx`.
    pub image_idx: otisk_box_tree::tree::ImageId,
    /// Outer-box X in points relative to the line origin.
    pub x: f32,
    /// Outer-box top Y in points relative to the line's `y_top`.
    /// Computed as `max(0, line_height - outer_h_pt)` so the SVG's
    /// bottom edge touches the line baseline (MVP rule).
    pub baseline_top_pt: f32,
    /// Outer width in points (= `SvgViewport::intrinsic_size().0`
    /// converted to pt, since the engine uses 1px = 1pt at 72dpi for
    /// the layout baseline — see `crate::px_to_pt`).
    pub outer_w_pt: f32,
    /// Outer height in points.
    pub outer_h_pt: f32,
}

/// Output of one inline-layout pass over a [`Box::Inline`] subtree.
#[derive(Clone, Debug)]
pub struct InlineLayout {
    /// One [`LineFragment`] per laid-out line, top-to-bottom.
    pub line_fragments: Vec<LineFragment>,
    /// Total height in points — sum of per-line `line-height`s.
    pub total_height_pt: f32,
    /// Issue 173 — pre-measured [`crate::inline_block::InlineBlockFragment`]
    /// for every `Box::InlineBlock` reached during segment collection.
    /// Keyed by the inline-block's `BoxId` so the page assembler can
    /// look up the originating box's `ComputedStyle` (for background /
    /// border emission) without re-walking the box tree. Empty for
    /// every paragraph that doesn't contain an inline-block — the
    /// WASM-parity baseline keys off this default for the legacy
    /// fast path.
    pub inline_block_fragments: InlineBlockFragments,
    /// Issue 352 — out-of-flow `position: absolute | fixed` `Box::Block`
    /// descendants encountered during segment collection, in document
    /// order. The walker captures them instead of walking them "as if
    /// the box were transparent" (the pre-352 behaviour rendered an abs
    /// element's content as in-flow inline glyphs at its source
    /// position, insets ignored, background dropped).
    ///
    /// Consumers:
    ///
    ///   * [`crate::inline_block::measure_inline_block_box`] — an
    ///     inline-block interior's captures are laid out against the
    ///     inline-block's padding box (CSS 2.1 §10.1) and recorded as
    ///     [`crate::inline_block::AbsInlineBlockChild`] placements for
    ///     the page assembler.
    ///   * Paragraph-level layouts — captures can only arise here from
    ///     the out-of-v1-scope inline-block fallback path (`width:
    ///     auto` inline-block walked transparently): the box-tree
    ///     pre-pass (`otisk-box-tree::anon`, Issue 352) re-parents abs
    ///     descendants of plain inline ancestors before layout ever
    ///     runs. Such fallback captures are taken out of flow but not
    ///     positioned (documented degradation).
    ///
    /// Empty for every document without an abs element in inline
    /// context — the WASM-parity baseline keys off this default.
    pub out_of_flow_abs: Vec<BoxId>,
    /// Issue 455 — `Some(..)` when the paragraph's first Knuth–Plass
    /// pass found no feasible breakpoint sequence at the advertised
    /// tolerance and the line breaker had to leave the optimal path.
    ///
    /// `None` — the overwhelming majority — means the paragraph is not
    /// justified, or was set by the ordinary K-P pass (or by a deliberately
    /// greedy breaker, e.g. `text-justify: none`, which is not a fallback). The page
    /// assembler reads this to raise `W0033 JustificationFallback`;
    /// nothing about rendering keys off it, so the WASM-parity baseline
    /// keeps the `None` default.
    pub justification_fallback: Option<JustificationFallback>,
}

/// Issue 455 — how a paragraph was set once the first Knuth–Plass pass
/// came back infeasible.
///
/// Carried on [`InlineLayout::justification_fallback`] purely so the
/// condition is *observable*: pre-455 a paragraph silently swapped
/// line-breaking algorithm and the author only found out in print.
#[derive(Debug, Clone, PartialEq)]
pub struct JustificationFallback {
    /// Emergency stretch, in points, that made a K-P solution exist
    /// (see [`crate::knuth_plass::Demerits::emergency_stretch`]), or
    /// `None` when even that failed and the paragraph was set greedily —
    /// the genuinely unsettable case (a single word wider than the
    /// measure), which no relaxation can rescue.
    pub emergency_stretch_pt: Option<f32>,
    /// A short prefix of the paragraph's text, so the diagnostic can
    /// name *which* paragraph fell off the optimal path. Truncated to
    /// [`JUSTIFY_FALLBACK_EXCERPT_CHARS`] characters (with an ellipsis)
    /// so a pathological document cannot blow the diagnostic vector up.
    pub excerpt: String,
}

/// Issue 455 — character budget for
/// [`JustificationFallback::excerpt`].
pub const JUSTIFY_FALLBACK_EXCERPT_CHARS: usize = 48;

/// Issue 455 — the retry pass's `\emergencystretch`, in `em` of the
/// paragraph's first segment's `font-size`.
///
/// `3em` is TeX's own customary value (*The TeXbook*, p. 107) and is
/// kept as a single bounded quantity rather than a ladder of increasing
/// relaxations. A ladder (`0.5em → 1em → 2em → 3em`, stopping at the
/// first rung that yields a solution) was implemented and measured
/// first; on the Issue 320 corpus it returned break-for-break the same
/// answer as the single `3em` pass on all twelve infeasible
/// (paragraph, measure) pairs, so it bought nothing but a name for four
/// arbitrary numbers.
///
/// The value is bounded because it is a real knob, not a free pass: the
/// emergency pass scores badness against `stretch + emergency_stretch`
/// (see [`crate::knuth_plass::Demerits::emergency_stretch`]), so a
/// larger value discounts a line's looseness more and the search grows
/// more willing to leave a line short. `3em` is a modest discount at a
/// book measure (30 pt against a 250 pt line) and it is the largest
/// value with an established typographic pedigree.
const EMERGENCY_STRETCH_EM: f32 = 3.0;

// ---------------------------------------------------------------------------
// Internal segment + cluster types.
// ---------------------------------------------------------------------------

/// One flat run of text + the style it inherits from the box tree.
#[derive(Clone)]
struct InlineSegment {
    text: String,
    style: Arc<ComputedStyle>,
    /// Resolved BCP-47 language for this run (Issue 45). Picked off the
    /// nearest ancestor `lang="..."` HTML attribute during box-tree
    /// build (see `box_tree::build::resolve_lang_for_text`). `None`
    /// means "no recognised ancestor language" — the inline pipeline
    /// then skips hyphenation regardless of `hyphens: auto`.
    lang: Option<Lang>,
    /// Issue 49 — placeholder byte ranges for `counter(page)` /
    /// `counter(pages)` references inside this segment's `text`. The
    /// shape pass tags every glyph whose cluster's `byte_offset` falls
    /// inside one of these ranges with the matching [`PageCounterKind`]
    /// (carried on [`GlyphFragment::page_counter`]). After layout, the
    /// pipeline pass walks the placed glyphs and substitutes the
    /// resolved page-counter value in their place. Empty for every
    /// segment that doesn't carry a page-flow counter reference.
    page_counter_refs: Vec<otisk_style::css::property::PageCounterRef>,
    /// Issue 329 — placeholder byte ranges for `target-counter(<target>,
    /// page)` cross-references inside this segment's `text`. The shape
    /// pass tags every glyph whose cluster byte offset falls inside one
    /// of these ranges with a [`otisk_style::css::property::TargetCounterTag`]
    /// (carried on [`GlyphFragment::target_counter`]); the post-layout
    /// pass substitutes the resolved folio. Empty for every segment
    /// that doesn't carry a target-counter reference.
    target_counter_refs: Vec<otisk_style::css::property::TargetCounterRef>,
    /// Issue 377 — placeholder byte ranges for `leader(<string>)` dot
    /// leaders inside this segment's `text`. The K-P item builder turns
    /// the placeholder cluster (a single ASCII space) into a leader
    /// glue whose width the emit loop expands to fill the line, then
    /// renders the pattern glyphs into it. Empty for every segment that
    /// doesn't carry a leader reference — the WASM-parity baseline keys
    /// off this default.
    leader_refs: Vec<otisk_style::css::property::LeaderRef>,
    /// Issue 53 — when this segment's [`Box::Text`] descended from
    /// an `<a href>` inline element, the [`BoxId`] of that anchor
    /// box. Threaded onto every shaped [`GlyphFragment::link_box`]
    /// at shape time so the page assembler can group glyphs into
    /// per-anchor [`crate::fragment::LinkFragment`]s.
    ///
    /// `None` for text outside any `<a href>` — the WASM-parity
    /// baseline keys off this field staying `None` for every
    /// existing fixture.
    link_box: Option<BoxId>,
    /// CSS 2.1 §8.3 / §8.4 — horizontal margin and padding inherited from
    /// an enclosing `Box::Inline` ancestor (the cascade resolves
    /// `padding-left` on inline elements to a pt value in
    /// [`ComputedStyle::padding`]), so negative when a negative margin
    /// outweighs the padding. On an atomic segment also the margin of the
    /// atomic box itself, and part of the box's one item. The K-P item
    /// builder emits an [`Item::Box`] of this width before this segment's
    /// first cluster, so the visible gap appears between the previous
    /// content and this segment's first glyph.
    ///
    /// Accumulates across nested inlines: `<span pl=4mm><span pl=2mm>X
    /// </span></span>` puts 6 mm of leading box on the segment carrying
    /// the `X`. Stays at 0.0 for every segment that doesn't sit inside
    /// an inline with non-zero `padding-left` — the WASM-parity
    /// baseline keys off this default.
    leading_edge_pt: f32,
    /// CSS 2.1 §8.4 — horizontal padding inherited from the `Box::Inline`
    /// ancestor *closing* immediately after this segment's last cluster.
    /// Mirror of [`Self::leading_edge_pt`]: the K-P item builder
    /// emits an [`Item::Box`] of this width after the segment's last
    /// cluster. Empty inline elements (no text children) attach their
    /// `padding-right` to the previous segment's `trailing_edge_pt`
    /// or, if none exists yet, to the *next* segment's
    /// `leading_edge_pt`.
    trailing_edge_pt: f32,
    /// Issue 173 — when `Some`, this segment is an atomic
    /// [`otisk_box_tree::Box::InlineBlock`] placeholder: `text` is
    /// empty, no shaping happens, and the K-P item builder emits a
    /// single `Item::Box { width: outer_width_pt, glyph_indices: <pre-
    /// translated sub-glyphs> }` for the inline-block's outer
    /// dimensions. The `BoxId` lets the page assembler look up the
    /// cached [`crate::inline_block::InlineBlockFragment`] for
    /// sub-fragment metadata (background, border) at placement time.
    ///
    /// `None` for every plain `Box::Text` segment — the WASM-parity
    /// baseline keys off this default for the legacy fast path.
    atomic_block: Option<AtomicBlockMarker>,
    /// Issue 265 — when `Some`, this segment is an atomic inline `<svg>`
    /// placeholder (a [`otisk_box_tree::Box::Svg`] reached during
    /// inline-flow collection with computed `display: inline`). Like
    /// [`Self::atomic_block`], `text` is empty, no shaping happens, and
    /// the K-P item builder emits a single `Item::Box { width:
    /// outer_w_pt }` so K-P treats the SVG as one non-breakable atom.
    /// The line-placement loop records an [`AtomicSvgPlacement`] on the
    /// owning [`LineFragment`] instead of pushing sub-glyphs (SVG
    /// content is paint-emitted as a Form XObject `Do`, not as glyphs).
    ///
    /// `None` for every other segment kind — the WASM-parity baseline
    /// keys off this default for every existing fixture.
    atomic_svg: Option<AtomicSvgMarker>,
    /// Issue 338 — resolved font metrics of the segment's *vertical-
    /// align parent* (the element this segment's `vertical-align`
    /// declaration aligns against per CSS 2.1 §10.8.1). Populated by
    /// the segment collector **only** when
    /// [`ComputedStyle::vertical_align`] is one of the parent-relative
    /// keywords (`middle` / `text-top` / `text-bottom`); `None`
    /// everywhere else — the WASM-parity baseline keys off this
    /// default (`baseline` / `sub` / `super` / lengths never consult
    /// it).
    va_parent: Option<VaParentMetrics>,
    /// Issue 352 — accumulated CSS 2.1 §9.4.3 `position: relative`
    /// visual offset `(dx, dy)` in pt inherited from enclosing
    /// `Box::Inline` ancestors (positive dx = right, positive dy =
    /// down, matching the engine's y-down layout frame). Relative
    /// positioning of an inline box is a pure PAINT shift: line
    /// breaking, line height, and the positions of every following box
    /// are computed as if the box were not offset, so the K-P pass
    /// ignores this field entirely and the line-placement loop applies
    /// it to the segment's placed glyphs (and atomic placements) only.
    /// Nested relative inlines accumulate (each child's normal position
    /// lives inside its already-shifted parent).
    ///
    /// `(0.0, 0.0)` for every segment outside a relatively positioned
    /// inline — the WASM-parity baseline keys off this default (the
    /// placement loop's offset applications are gated on non-zero
    /// components so the float arithmetic is literally the pre-352
    /// expression).
    rel_offset_pt: (f32, f32),
    /// Issue 382 — the chain of styled `Box::Inline` ancestors (with a
    /// visible `background-color` and/or border) this segment sits
    /// inside, recorded OUTERMOST-first (document order). Each entry
    /// carries the box's geometry inputs (own content-area ascent /
    /// descent + the horizontal/vertical padding) so the line-placement
    /// loop can accumulate per-line min/max x and the post-pass can
    /// settle the painted box vertically and apply
    /// `box-decoration-break: slice` edge suppression — all without the
    /// page assembler re-walking the box tree or re-probing the font.
    ///
    /// Empty for every segment outside a decorated span — the
    /// WASM-parity baseline keys off this default (no span fixture
    /// declares an inline background/border, so the line-placement
    /// loop's extent accumulation never fires and the fragment stream
    /// is byte-identical).
    decorated_spans: Vec<DecoratedSpan>,
}

/// Issue 382 — one styled inline-box ancestor of a segment, with the
/// geometry inputs the line-placement loop and page assembler need to
/// paint its per-line-fragment background / border box (CSS 2.1
/// §10.6.1). Resolved once at segment-collection time from the box's
/// own [`ComputedStyle`] (so the page assembler never re-probes the
/// font); see [`InlineSpanDecoration`] for the painted-box semantics.
#[derive(Clone, Copy, Debug)]
struct DecoratedSpan {
    /// The originating `Box::Inline` node.
    box_id: BoxId,
    /// The span's own font ascent in pt (`ascender × font-size / upem`)
    /// — the content area's extent ABOVE the baseline (CSS 2.1
    /// §10.6.1). `0.0` when the face lookup fails / `upem == 0`.
    ascent_pt: f32,
    /// The span's own font descent **magnitude** in pt — the content
    /// area's extent BELOW the baseline. `0.0` for a degenerate face.
    descent_pt: f32,
    /// CSS 2.1 §8.4 `padding-left` of the span in pt (folded into the
    /// painted box only on the span's first line fragment under
    /// `box-decoration-break: slice`).
    pad_left_pt: f32,
    /// `padding-right` of the span in pt (last fragment only).
    pad_right_pt: f32,
    /// `margin-left` of the span in pt: outside its own painted box, but
    /// inside the box of a decorated span around it.
    margin_left_pt: f32,
    /// `margin-right` of the span in pt, like `margin_left_pt`.
    margin_right_pt: f32,
    /// `padding-top` of the span in pt — extends the painted box upward
    /// without moving the line (inline box model, CSS 2.1 §10.8).
    pad_top_pt: f32,
    /// `padding-bottom` of the span in pt — extends the painted box
    /// downward without moving the line.
    pad_bot_pt: f32,
    /// `box-decoration-break: clone`: every line fragment of the span
    /// repeats its left and right padding, so a line that starts or ends
    /// inside the span is that much narrower (CSS Fragmentation 3 §6.2).
    clone: bool,
}

/// The glyphs one decorated span owns on a single line fragment, used
/// inside the line-placement loop. The settle pass at the end of the
/// line, after every horizontal shift (`text-align`, hanging
/// punctuation, bidi reordering), takes the hull of those glyphs plus
/// the span's content-area metrics as the line's [`InlineSpanDecoration`].
#[derive(Clone, Copy, Debug)]
struct LineSpanExtent {
    /// The decorated span (geometry inputs resolved at segment
    /// collection).
    span: DecoratedSpan,
    /// Index into the line's glyphs of the span's first glyph (logical
    /// order).
    first_glyph: usize,
    /// Index of the span's last glyph on this line. The glyphs between
    /// the two (word spaces included) all belong to the span.
    last_glyph: usize,
    /// How many decorated spans enclose this one (0 for the outermost).
    /// A deeper span whose glyphs lie within this one's is nested in it.
    depth: usize,
}

/// Issue 352 — CSS 2.1 §9.4.3 used relative-position offset of one
/// inline box, in pt (positive dx = right, positive dy = down).
///
/// * Horizontal: when both `left` and `right` are specified the box is
///   over-constrained — `left` wins under `direction: ltr`, `right`
///   (negated) under `rtl`. One specified inset implies the other
///   (`right = -left`).
/// * Vertical: `top` wins; `bottom` applies (negated) only when `top`
///   is `auto`.
/// * v1 scope: `<length>` insets only. Percentages resolve against the
///   containing block (CSS 2.1 §9.4.3 via §10.1), which the segment
///   collector doesn't carry — they are treated as `auto` (no shift),
///   the safe degradation (the box stays at its normal position).
///
/// Returns `(0.0, 0.0)` for every non-`relative` style.
fn relative_inline_offset_pt(style: &ComputedStyle) -> (f32, f32) {
    use otisk_style::computed::style::SizeValue;
    if !matches!(style.position, PositionValue::Relative) {
        return (0.0, 0.0);
    }
    let len = |sv: SizeValue| match sv {
        SizeValue::Length(v) => Some(v),
        // Issue 368 — a calc()-with-percent inset on a relative inline
        // has no CB width here; fall back like a plain percent (None).
        SizeValue::Auto | SizeValue::Percent(_) | SizeValue::Calc { .. } => None,
    };
    let dx = match (len(style.inset_left), len(style.inset_right)) {
        (Some(l), Some(r)) => match style.direction {
            DirectionValue::Ltr => l,
            DirectionValue::Rtl => -r,
        },
        (Some(l), None) => l,
        (None, Some(r)) => -r,
        (None, None) => 0.0,
    };
    let dy = match (len(style.inset_top), len(style.inset_bottom)) {
        (Some(t), _) => t,
        (None, Some(b)) => -b,
        (None, None) => 0.0,
    };
    (dx, dy)
}

/// Issue 338 — font metrics of a segment's vertical-align parent, in
/// **points** (already scaled by the parent's `font-size`). Resolved
/// once at segment-collection time from the parent's primary face (the
/// same `lookup(family, weight, style)` probe
/// [`normal_line_height_from_metrics`] uses).
///
/// `vertical-align: middle` consumes `x_height_pt`; `text-top` /
/// `text-bottom` consume `ascent_pt` / `descent_pt` (parent content
/// area edges, CSS 2.1 §10.8.1).
#[derive(Clone, Copy, Debug)]
struct VaParentMetrics {
    /// Parent font x-height in pt (OS/2 `sxHeight`, usvg/Firefox
    /// `0.45 × (ascent − descent)` fallback — see
    /// [`otisk_text::FontFace::x_height_pt`]).
    x_height_pt: f32,
    /// Parent font ascent in pt (`hhea.ascender × font-size / upem`).
    ascent_pt: f32,
    /// Parent font descent **magnitude** in pt (positive;
    /// `|hhea.descender| × font-size / upem`).
    descent_pt: f32,
    /// Cap height in pt (OS/2 `sCapHeight`, ascent fallback — see
    /// [`otisk_text::FontFace::cap_height_pt`]); read by
    /// `text-box-edge: cap`.
    cap_height_pt: f32,
}

/// Issue 338 — does this `vertical-align` value need the parent's font
/// metrics resolved at segment-collection time? Only the three
/// parent-relative keywords do; everything else resolves against the
/// run's own style (or not at all).
fn va_needs_parent_metrics(va: otisk_style::css::property::VerticalAlignValue) -> bool {
    use otisk_style::css::property::VerticalAlignValue;
    matches!(
        va,
        VerticalAlignValue::Middle | VerticalAlignValue::TextTop | VerticalAlignValue::TextBottom
    )
}

/// Issue 338 — resolve the [`VaParentMetrics`] for a vertical-align
/// parent `style`. Probes the parent's primary face the same way
/// [`normal_line_height_from_metrics`] does (family + weight +
/// font-style key). Returns `None` when the face lookup fails or the
/// face is degenerate (`upem == 0`) — the caller then treats the
/// keyword as `baseline` (no shift), the safe degradation.
fn va_parent_metrics_for(
    style: &ComputedStyle,
    font_provider: &dyn FontProvider,
) -> Option<VaParentMetrics> {
    let style_key = match style.font_style {
        otisk_style::css::property::FontStyleValue::Normal => FontStyle::Normal,
        otisk_style::css::property::FontStyleValue::Italic
        | otisk_style::css::property::FontStyleValue::Oblique(_) => FontStyle::Italic,
    };
    let handle = font_provider.lookup(&style.font_family, style.font_weight, style_key)?;
    let face_wrapper = font_provider.face(handle);
    let face = &face_wrapper.face;
    // Issue 338 — ONE reused `scale = font_size ÷ upem` factor drives both
    // the ascent and the descent, so this site takes the shared
    // `FontFace::scale_factor` (which preserves the `units × (size ÷ upem)`
    // op order) rather than `scale_metric_pt`. `upem <= 0` keeps the local
    // `None` "treat the keyword as baseline" degradation.
    let scale = face_wrapper.scale_factor(style.font_size)?;
    Some(VaParentMetrics {
        x_height_pt: face_wrapper.x_height_pt(style.font_size),
        cap_height_pt: face_wrapper.cap_height_pt(style.font_size),
        ascent_pt: f32::from(face.ascender()) * scale,
        descent_pt: f32::from(face.descender()).abs() * scale,
    })
}

/// CSS Inline 3 §5.1 — which sides of `inline_root`'s lines
/// `text-box-trim` trims, as `(start, end)`.
///
/// Its own value applies to its own first and last line. A block
/// ancestor's applies too when these are that ancestor's first (last)
/// formatted line: `inline_root` is a block-level box, every step up is
/// its parent's first (last) in-flow child, and no box strictly between
/// the line and the ancestor's content edge has padding or a border on
/// that side ("intervening non-zero padding or borders" stop the trim).
/// The trimming ancestor's own padding is outside its content edge, so it
/// does not intervene, just as a block's own padding does not stop its
/// own trim. An inline-block's lines are its own formatting context, not
/// its container's first formatted line (CSS Pseudo 4 §2.1.1 does not
/// enter atomic inlines), so only its own value applies to them.
fn effective_text_box_trim(arena: &BoxArena, inline_root: BoxId) -> (bool, bool) {
    use otisk_style::css::property::{FloatValue, PositionValue};
    let own = arena.get(inline_root).style().text_box_trim;
    let (mut start, mut end) = (own.trims_start(), own.trims_end());
    let clear = |s: &ComputedStyle, top: bool| {
        let (pad, border) = if top {
            (s.padding.top, &s.border.top)
        } else {
            (s.padding.bottom, &s.border.bottom)
        };
        let border_w = match border.style {
            otisk_style::computed::style::BorderStyle::None
            | otisk_style::computed::style::BorderStyle::Hidden => 0.0,
            _ => border.width,
        };
        pad <= 0.0 && border_w <= 0.0
    };
    let in_flow = |id: BoxId| {
        let s = arena.get(id).style();
        !matches!(s.position, PositionValue::Absolute | PositionValue::Fixed)
            && matches!(s.float, FloatValue::None_)
    };
    let own_style = arena.get(inline_root).style();
    let (mut start_open, mut end_open) = (clear(own_style, true), clear(own_style, false));
    let mut cur = inline_root;
    while (start_open || end_open) && matches!(arena.get(cur), Box::Block { .. }) {
        let Some(parent) = arena.parent(cur) else {
            break;
        };
        let parent_box = arena.get(parent);
        if !matches!(parent_box, Box::Block { .. }) {
            break;
        }
        let ps = parent_box.style();
        let mut kids = parent_box
            .children()
            .iter()
            .copied()
            .filter(|&c| in_flow(c));
        let first = kids.next();
        let last = kids.next_back().or(first);
        start_open &= first == Some(cur);
        end_open &= last == Some(cur);
        start |= start_open && ps.text_box_trim.trims_start();
        end |= end_open && ps.text_box_trim.trims_end();
        // `ps`'s own padding / border closes the path for the ancestors
        // above it, not for `ps` itself.
        start_open &= clear(ps, true);
        end_open &= clear(ps, false);
        cur = parent;
    }
    (start, end)
}

/// CSS Inline 3 §5 — apply `text-box-trim` to a laid-out inline
/// formatting context: move every line up by the first line's over trim
/// and shorten the content by both trims.
///
/// The over trim is the space from the first line's top to its root
/// inline box's `text-box-edge` over metric above the baseline (ascent,
/// cap height or x-height); the under trim the space from the last
/// line's baseline-relative under metric (descent, or the baseline for
/// `alphabetic`) to the line's bottom. Both are measured with the
/// `inline_root`'s primary face at its own `font-size`, the root inline
/// box. A trim is negative when a tight `line-height` puts the edge
/// outside the line, which grows the box to reach it, as the spec says.
/// A line with no text (baseline offset 0) is not trimmed.
fn trim_text_box(
    arena: &BoxArena,
    inline_root: BoxId,
    font_provider: &dyn FontProvider,
    lines: &mut [LineFragment],
    total_height_pt: &mut f32,
) {
    use otisk_style::css::property::{TextBoxOverEdge, TextBoxUnderEdge};
    if lines.is_empty() {
        return;
    }
    let (start, end) = effective_text_box_trim(arena, inline_root);
    if !start && !end {
        return;
    }
    let style = arena.get(inline_root).style();
    let Some(metrics) = va_parent_metrics_for(style, font_provider) else {
        return;
    };
    let edge = style.text_box_edge;
    let mut over_trim = 0.0_f32;
    if start && lines[0].baseline_offset_pt > 0.0 {
        let over = match edge.over {
            TextBoxOverEdge::Text => metrics.ascent_pt,
            TextBoxOverEdge::Cap => metrics.cap_height_pt,
            TextBoxOverEdge::Ex => metrics.x_height_pt,
        };
        over_trim = lines[0].baseline_offset_pt - over;
    }
    let mut under_trim = 0.0_f32;
    if let Some(last) = lines.last().filter(|l| end && l.baseline_offset_pt > 0.0) {
        let line_h = *total_height_pt - last.y_top;
        let under = match edge.under {
            TextBoxUnderEdge::Text => metrics.descent_pt,
            TextBoxUnderEdge::Alphabetic => 0.0,
        };
        under_trim = line_h - last.baseline_offset_pt - under;
    }
    if over_trim != 0.0 {
        for line in lines.iter_mut() {
            line.y_top -= over_trim;
        }
    }
    *total_height_pt = (*total_height_pt - over_trim - under_trim).max(0.0);
}

/// Issue 382 — does this inline box carry a visible background and/or
/// border, i.e. would it paint anything as a per-line-fragment
/// decoration box (CSS 2.1 §10.6.1)? A span with neither is recorded
/// nowhere, so the line-placement loop's extent accumulation never
/// fires and the fragment stream stays byte-identical (the WASM-parity
/// baseline contract).
fn inline_box_has_visible_decoration(style: &ComputedStyle) -> bool {
    let edge_visible = |s: &otisk_style::computed::style::BorderSide| {
        s.width > 0.0
            && !matches!(
                s.style,
                otisk_style::computed::style::BorderStyle::None
                    | otisk_style::computed::style::BorderStyle::Hidden
            )
    };
    style.background_color.is_some()
        || style.background_spot.is_some()
        || edge_visible(&style.border.top)
        || edge_visible(&style.border.right)
        || edge_visible(&style.border.bottom)
        || edge_visible(&style.border.left)
}

/// Issue 382 — resolve the span's own content-area ascent / descent in
/// pt for its per-line-fragment decoration box. The painted box's
/// height is the span's content area (`ascent + descent`), NOT the line
/// height (CSS 2.1 §10.6.1 — pinned against Chrome). Probes the span's
/// primary face the same way [`va_parent_metrics_for`] /
/// [`normal_line_height_from_metrics`] do. Returns `(0.0, 0.0)` when the
/// face lookup fails or `upem == 0` (the painted box then collapses to
/// its padding height, which is the safe degradation — a face that
/// can't be measured can't shape glyphs onto the line either).
fn span_content_area_pt(style: &ComputedStyle, font_provider: &dyn FontProvider) -> (f32, f32) {
    let style_key = match style.font_style {
        otisk_style::css::property::FontStyleValue::Normal => FontStyle::Normal,
        otisk_style::css::property::FontStyleValue::Italic
        | otisk_style::css::property::FontStyleValue::Oblique(_) => FontStyle::Italic,
    };
    let Some(handle) = font_provider.lookup(&style.font_family, style.font_weight, style_key)
    else {
        return (0.0, 0.0);
    };
    let face_wrapper = font_provider.face(handle);
    let face = &face_wrapper.face;
    // Issue 382 — ONE reused `scale = font_size ÷ upem` drives both the
    // ascent and descent, so this site takes the shared
    // `FontFace::scale_factor` (preserving the `units × (size ÷ upem)` op
    // order). `upem <= 0` keeps the local `(0.0, 0.0)` "collapse to padding
    // height" fallback.
    let Some(scale) = face_wrapper.scale_factor(style.font_size) else {
        return (0.0, 0.0);
    };
    (
        f32::from(face.ascender()) * scale,
        f32::from(face.descender()).abs() * scale,
    )
}

/// Issue 338 — CSS 2.1 §10.8.1 box shift for an *atomic inline* under
/// one of the parent-relative keywords. Positive = raise the box.
///
/// The atomic box's default (un-shifted, `vertical-align: baseline`)
/// position is described by `top_above_baseline_pt` — the distance
/// from the box's outer top edge down to the line baseline (for an
/// inline `<svg>` whose bottom sits on the baseline this is the outer
/// height; for an inline-block it's the fragment's
/// `baseline_offset_pt`) — and `box_height_pt` (the outer height).
///
/// * `middle` — align the box's vertical midpoint with `baseline +
///   x-height(parent) / 2`.
/// * `text-top` — align the box's top with the top of the parent's
///   content area (parent ascent above the baseline).
/// * `text-bottom` — align the box's bottom with the bottom of the
///   parent's content area (parent descent below the baseline).
///
/// Every other `vertical-align` value returns `0.0` (atomic inlines
/// keep their Issue 173 / Issue 265 baseline placement; `sub` /
/// `super` / lengths on atomics stay out of Issue 338's scope).
fn va_keyword_box_shift_pt(
    va: otisk_style::css::property::VerticalAlignValue,
    parent: &VaParentMetrics,
    top_above_baseline_pt: f32,
    box_height_pt: f32,
) -> f32 {
    use otisk_style::css::property::VerticalAlignValue;
    match va {
        VerticalAlignValue::Middle => {
            parent.x_height_pt / 2.0 - (top_above_baseline_pt - box_height_pt / 2.0)
        }
        VerticalAlignValue::TextTop => parent.ascent_pt - top_above_baseline_pt,
        VerticalAlignValue::TextBottom => {
            (box_height_pt - top_above_baseline_pt) - parent.descent_pt
        }
        _ => 0.0,
    }
}

/// Per-segment payload describing an atomic inline-block placeholder.
/// See [`InlineSegment::atomic_block`].
#[derive(Clone, Debug)]
struct AtomicBlockMarker {
    /// The originating [`otisk_box_tree::Box::InlineBlock`] BoxId.
    box_id: BoxId,
    /// Outer width in pt — the K-P box width.
    outer_width_pt: f32,
    /// Distance from the inline-block's outer top to its baseline
    /// (top inset + first-line ascent). Sub-glyphs render at the
    /// surrounding line's baseline by construction (v1 single-line);
    /// Issue 339 consumes this to settle the placed outer-box top
    /// (`AtomicBlockPlacement::top_pt = line_baseline −
    /// baseline_offset − shift`) and Issue 338 to size the
    /// vertical-align keyword shift / line-growth extents.
    baseline_offset_pt: f32,
    /// Issue 338 — `vertical-align: middle | text-top | text-bottom`
    /// box shift in pt (positive = raise the whole inline-block above
    /// the surrounding baseline). Resolved at collection time from the
    /// parent's [`VaParentMetrics`] + this box's own outer height /
    /// baseline offset. `0.0` for every other `vertical-align` value —
    /// the WASM-parity baseline keys off this default. Applied by the
    /// K-P item builder onto every materialised sub-glyph's
    /// `baseline_shift_pt`.
    baseline_shift_pt: f32,
    /// Issue 339 — horizontal content-box inset (`border.left.width +
    /// padding.left`) in pt. The line-placement loop adds it to the
    /// pen `x` before splicing the (content-box-relative) sub-glyphs
    /// so the interior starts at the padding edge instead of the
    /// border edge. `0.0` for every undecorated inline-block — the
    /// placement arithmetic is then literally the pre-339 expression
    /// (WASM-parity baseline keys off this default).
    content_inset_left_pt: f32,
    /// Issue 339 — `true` iff the inline-block declares any non-zero
    /// padding or border edge. Gates the CSS 2.1 §10.8 line-box-growth
    /// extents (reusing Issue 338's `line_va_extents` machinery) so a
    /// decorated box's top/bottom insets grow the line instead of
    /// painting into the neighbouring lines, while inset-free
    /// inline-blocks keep the pre-339 line geometry byte-identical.
    has_insets: bool,
}

/// `(left, right)` margins an inline-level box takes along its line. A
/// vertical line runs from top to bottom, so there they are on the block
/// axis (CSS Writing Modes 4 §6) and take no room on it.
pub(crate) fn line_margins_pt(style: &ComputedStyle) -> (f32, f32) {
    match style.writing_mode {
        WritingModeValue::HorizontalTb => (style.margin.left, style.margin.right),
        _ => (0.0, 0.0),
    }
}

/// Whether a character sets the direction of its run: `Some(true)` to
/// right-to-left. Numbers run left to right in either direction.
fn strong_rtl(c: char) -> Option<bool> {
    use unicode_bidi::BidiClass;
    match unicode_bidi::bidi_class(c) {
        BidiClass::R | BidiClass::AL => Some(true),
        BidiClass::L | BidiClass::EN | BidiClass::AN => Some(false),
        _ => None,
    }
}

/// Whether the edge of a segment is painted as part of a right-to-left run.
/// `at_edge` finds the character that decides it, from that edge inwards;
/// text without one follows `direction`. An atomic box keeps its edges in
/// its own item, which no reordering turns around.
fn runs_right_to_left(segment: &InlineSegment, at_edge: impl Fn(&str) -> Option<bool>) -> bool {
    if segment.atomic_block.is_some() || segment.atomic_svg.is_some() {
        return false;
    }
    at_edge(&segment.text).unwrap_or_else(|| matches!(segment.style.direction, DirectionValue::Rtl))
}

/// Issue 265 — look up a `Box::Svg`'s `image_idx`. Panics if `id` is not
/// a `Box::Svg`; the caller (the inline collector) only invokes this on
/// a node it has already matched against `Box::Svg { .. }`.
fn image_idx_of_svg(arena: &BoxArena, id: BoxId) -> otisk_box_tree::tree::ImageId {
    match arena.get(id) {
        Box::Svg { image_idx, .. } => *image_idx,
        _ => unreachable!("image_idx_of_svg called on non-Svg box"),
    }
}

/// GH issue #47 — `true` when this segment-collection pass is laying out
/// an **inline-block's interior** (`root` is the [`Box::InlineBlock`]
/// whose sub-layout [`crate::inline_block::measure_inline_block_box`]
/// started).
///
/// That is the one context in which a replaced element reached by the
/// walk gets no taffy leaf of its own: the interior is not part of the
/// block layout tree at all, so the "layout emits the image separately"
/// assumption the [`Box::Image`] arm rests on does not hold and the
/// element has to become an atomic inline here or disappear. Every other
/// root (a `Box::Block`'s inline content, an abs descendant's interior)
/// keeps the Issue 42 skip: there the image DOES have its own taffy leaf
/// and emitting it here would paint it twice.
fn is_inline_block_interior(arena: &BoxArena, root: BoxId) -> bool {
    matches!(arena.get(root), Box::InlineBlock { .. })
}

/// GH issue #47 — `true` when a replaced box is an **in-flow,
/// inline-level** one, i.e. an atomic inline that participates in the
/// line box `text-align` distributes (CSS 2.1 §16.2 / §9.2.2).
///
/// The same three exclusions [`crate::text_align_replaced`] applies one
/// level up, for the same reasons: a block-level replaced element is
/// §10.3.3's business (`margin: auto`), and floats (§9.5) / out-of-flow
/// boxes (§10.3.7) are not part of the line box. Inside an inline-block
/// none of those three has a placement mechanism yet — the interior has
/// no block formatting context (a documented deferral, see
/// [`crate::inline_block`]) — so they keep today's behaviour rather than
/// being smuggled onto the line as if they were inline-level.
fn is_atomic_inline_replaced(style: &ComputedStyle) -> bool {
    use otisk_style::computed::style::DisplayOutside;
    if style.display.outside() != Some(DisplayOutside::Inline) {
        return false;
    }
    if matches!(
        style.float,
        otisk_style::css::property::FloatValue::Left
            | otisk_style::css::property::FloatValue::Right
    ) {
        return false;
    }
    !matches!(
        style.position,
        otisk_style::css::property::PositionValue::Absolute
            | otisk_style::css::property::PositionValue::Fixed
    )
}

/// GH issue #47 — used content size, in points, of an atomic inline
/// `<img>` (CSS 2.1 §10.3.2 / §10.6.2 for inline replaced elements).
///
/// `available_width_pt` is the containing block's content width — for an
/// inline-block interior, the inline-block's own content-box width.
///
/// * A definite CSS `width` / `height` wins (a percentage resolves
///   against the containing block; a percentage *height* has no definite
///   base here, which CSS 2.1 §10.5 computes to `auto`).
/// * One definite axis derives the other through the intrinsic ratio.
/// * Neither definite → the intrinsic pixel size at the CSS-spec 96 DPI
///   (`1 px = 0.75 pt`, [`crate::px_to_pt`]) — the same conversion the
///   taffy bridge's `image_size_dimensions` uses for a block-shaped
///   `<img>`, so the two paths size the same image identically.
///
/// `min-width` / `max-width` are NOT applied: on the block-shaped path
/// taffy owns that clamp, and the atomic path has no equivalent. A
/// clamped `<img>` inside an inline-block therefore lays out at its
/// unclamped used size — a residual of this fix, not of the clamp.
fn atomic_image_used_size_pt(
    style: &ComputedStyle,
    intrinsic_w_px: u32,
    intrinsic_h_px: u32,
    available_width_pt: f32,
    cb_height_pt: Option<f32>,
) -> (f32, f32) {
    use otisk_style::computed::style::SizeValue;
    let axis = |value: SizeValue, cb: Option<f32>| -> Option<f32> {
        match value {
            SizeValue::Length(pt) => Some(pt.max(0.0)),
            SizeValue::Percent(p) => cb.map(|c| (c * p / 100.0).max(0.0)),
            SizeValue::Calc { percent, length } => {
                cb.map(|c| (c * percent / 100.0 + length).max(0.0))
            }
            SizeValue::Auto => None,
        }
    };
    let cb_w = percentage_base_width_pt(available_width_pt).filter(|v| v.is_finite() && *v > 0.0);
    let w = axis(style.width, cb_w);
    // GH issue #101: a percentage height resolves against the inline
    // formatting context root's definite content height (CSS 2.1
    // §10.5); `None` (indefinite) makes it compute to `auto`. A
    // definite 0 is a real basis, unlike a zero line width.
    let cb_h = cb_height_pt.filter(|v| v.is_finite());
    let h = axis(style.height, cb_h);
    let ratio = if intrinsic_w_px > 0 && intrinsic_h_px > 0 {
        Some(intrinsic_w_px as f32 / intrinsic_h_px as f32)
    } else {
        None
    };
    let intrinsic_pt = (
        crate::px_to_pt(intrinsic_w_px as f32),
        crate::px_to_pt(intrinsic_h_px as f32),
    );
    match (w, h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map_or(intrinsic_pt.1, |r| w / r)),
        (None, Some(h)) => (ratio.map_or(intrinsic_pt.0, |r| h * r), h),
        (None, None) => intrinsic_pt,
    }
}

/// GH issue #47 — one atomic replaced element spliced out of an
/// inline-block's interior layout into the outer line.
///
/// Geometry is stored **relative to the inline-block's own outer box**
/// (`block_index` names it in the line's `atomic_block_placements`), so
/// the entry is immune to every shift the outer line still applies to
/// that box: hanging punctuation, the `text-align` leftover
/// distribution, `position: relative`, and the post-baseline `top_pt`
/// settle all move the box, and the interior element follows for free.
#[derive(Clone, Copy, Debug)]
struct InteriorAtomicReplaced {
    /// Index into the line's `atomic_block_placements` — the enclosing
    /// inline-block.
    block_index: usize,
    /// The originating replaced [`otisk_box_tree::Box`].
    box_id: BoxId,
    /// Image carrier, passed verbatim to `Fragment::Image`.
    image_idx: otisk_box_tree::tree::ImageId,
    /// X of the element's outer box relative to the inline-block's
    /// outer-box left edge (interior x + the box's left content inset).
    dx: f32,
    /// Y of the element's outer top relative to the inline-block's
    /// outer-box top (top content inset + interior line top + the
    /// element's own within-line offset).
    dy: f32,
    /// Outer width in pt.
    w: f32,
    /// Outer height in pt.
    h: f32,
}

/// Issue 265 — per-segment payload describing an **atomic inline
/// replaced element**: an inline `<svg>` (Issue 265) or — GH issue #47 —
/// an `<img>` inside an inline-block's interior, which has no taffy leaf
/// to be emitted from. Both are carried through the line builder and the
/// page assembler identically: one `Fragment::Image` at the recorded
/// placement, dispatched on the carrier kind at PDF emit.
/// See [`InlineSegment::atomic_svg`].
#[derive(Clone, Debug)]
struct AtomicSvgMarker {
    /// The originating [`otisk_box_tree::Box::Svg`] / GH #47
    /// [`otisk_box_tree::Box::Image`] BoxId.
    box_id: BoxId,
    /// [`otisk_box_tree::tree::ImageId`] of the SVG carrier registered
    /// in `BoxArena::images` by the box-tree builder. The page
    /// assembler emits `Fragment::Image { image_idx, .. }`; PDF emit
    /// (`pdf/emit.rs::write_all_embedded_images`) routes
    /// `DecodedImage::Svg` carriers through `svg_emit::emit::emit_svg_form_xobject`
    /// — the same Form XObject path `<img src="*.svg">` uses.
    image_idx: otisk_box_tree::tree::ImageId,
    /// Outer width in pt — the K-P item width. Equals
    /// `SvgViewport::intrinsic_size().0` in CSS px converted to pt via
    /// `crate::px_to_pt` (1 px = 0.75 pt at 96 DPI).
    outer_width_pt: f32,
    /// Outer height in pt. Drives the per-line `max-height` computation
    /// (CSS 2.1 §10.8.1) so a tall inline `<svg>` raises the line box
    /// height to match.
    outer_height_pt: f32,
    /// Issue 338 — `vertical-align: middle | text-top | text-bottom`
    /// box shift in pt (positive = raise the SVG's bottom edge above
    /// the line baseline; the default `0.0` keeps the Issue 265
    /// bottom-of-viewport-on-baseline placement byte-identical).
    /// Resolved at collection time from the parent's
    /// [`VaParentMetrics`] + the SVG's own outer height. Consumed by
    /// the line-placement loop's `baseline_top_pt` patch and the
    /// Issue 338 line-box growth pass.
    baseline_shift_pt: f32,
}

/// One shaped cluster — either a visible Box or a whitespace Glue.
#[derive(Clone, Debug)]
struct Cluster {
    glyphs: Vec<GlyphFragment>,
    width: f32,
    is_space: bool,
    /// Byte offset within the originating segment's text where this
    /// cluster's first codepoint starts (Issue 45 — used to map
    /// hyphenation breakpoints onto cluster boundaries). `None` for
    /// clusters synthesised outside the shape path (none today).
    byte_offset: Option<usize>,
}

// ---------------------------------------------------------------------------
// Tree → segment flattening.
// ---------------------------------------------------------------------------

/// Issue 53 — flatten the inline subtree into a vector of
/// [`InlineSegment`]s, optionally threading a `BoxId → LinkTarget`
/// map (from [`otisk_box_tree::build::BuildResult::link_targets`])
/// onto each descendant `Box::Text`'s emitted
/// [`InlineSegment::link_box`].
///
/// An empty `link_targets` map produces byte-identical output to
/// the pre-Issue-53 collector — the WASM-parity baseline keys off
/// this fast path. The legacy
/// `collect_segments(arena, root, &mut out)` shape is preserved
/// for call sites that don't carry a link-target map: they call
/// this function with an empty `BTreeMap` and pay zero overhead.
// Nine legitimate inputs (arena/root/links/fonts/out + the three opt-in
// ČSN substitution flags from Issues 351/352/354); bundling them buys
// nothing over the explicit threading.
#[allow(clippy::too_many_arguments)]
fn collect_segments_with_links(
    arena: &BoxArena,
    root: BoxId,
    // Issue 391 — the inline formatting context's available (line-box)
    // width in pt. An auto-width `display:inline-block` shrink-to-fits
    // against this value per CSS 2.1 §10.3.9 (`min(max(min-content,
    // available), max-content)`). Constant for the whole walk; the
    // recursion forwards it unchanged.
    available_width_pt: f32,
    // GH issue #101: the inline formatting context root's content
    // height when definite (CSS 2.1 §10.5), else `None`. A percentage
    // `height` on an atomic `<svg>` / `<img>` resolves against it; with
    // `None` it computes to `auto` and the aspect ratio applies.
    cb_height_pt: Option<f32>,
    link_targets: &std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
    font_provider: &dyn FontProvider,
    scope: &MeasureScope,
    inline_block_cache: &mut InlineBlockFragments,
    // Issue 351 — when `true`, run the ČSN smart-quote substitution as a
    // post-pass over the flattened segments (so the open/close context
    // threads across `Box::Text` boundaries). `false` (the default for
    // every pre-Issue-351 caller and every WASM-parity fixture) leaves
    // the segment text byte-identical.
    smart_quotes: bool,
    // Issue 352 — when `true`, run the ČSN smart-dash + ellipsis
    // substitution as a post-pass over the flattened segments. `false`
    // (the default for every pre-Issue-352 caller and every WASM-parity
    // fixture) leaves the segment text byte-identical.
    smart_dashes: bool,
    // Issue 354 — when `true`, run the ČSN thin-space thousands
    // substitution as a post-pass over the flattened segments. `false`
    // (the default for every pre-Issue-354 caller and every WASM-parity
    // fixture) leaves the segment text byte-identical.
    smart_numbers: bool,
    out: &mut Vec<InlineSegment>,
    // Issue 352 — out-of-flow abs/fixed `Box::Block` descendants
    // captured (in document order) instead of being walked
    // transparently. See [`InlineLayout::out_of_flow_abs`].
    out_of_flow_abs: &mut Vec<BoxId>,
) {
    // Issue 173 — when the layout entry point itself targets a
    // `Box::InlineBlock` (i.e. we're inside `inline_block::measure_-
    // inline_block_box` shaping the inline-block's *contents*), the
    // walker must NOT treat the root as an atomic marker — that
    // would self-recurse infinitely. Pass the root BoxId as
    // `exempt_root` so the walk's `Box::InlineBlock` arm falls
    // through to the transparent path for exactly that one node.
    let exempt_root = matches!(arena.get(root), Box::InlineBlock { .. }).then_some(root);
    #[allow(clippy::too_many_arguments)] // Issue 173 — atomic-block plumbing
    fn walk(
        arena: &BoxArena,
        id: BoxId,
        // Issue 352 — the layout entry root. The `Box::Block` arm's
        // abs-capture must never fire on the root itself: the inline
        // pipeline is routinely invoked ON an absolutely positioned
        // block (its own interior measure — e.g. an Issue 351-hoisted
        // abs box, or an Issue 352 abs child re-measured by
        // `inline_block::measure_inline_block_box`), and capturing the
        // root would recurse the box into its own out-of-flow list.
        root: BoxId,
        // Issue 391 — the available (line-box) width threaded from
        // `collect_segments_with_links`, forwarded unchanged through the
        // recursion. The `Box::InlineBlock` arm feeds it to
        // `measure_inline_block_box` so an auto-width inline-block can
        // shrink-to-fit against it (CSS 2.1 §10.3.9).
        available_width_pt: f32,
        // GH issue #101: the inline formatting context root's definite
        // content height, forwarded unchanged like the width. Atomic
        // replaced elements resolve a percentage `height` against it.
        cb_height_pt: Option<f32>,
        current_link: Option<BoxId>,
        // CSS 2.1 §8.4 — `padding-left` on the enclosing `Box::Inline`
        // ancestors that haven't yet seen their first text child gets
        // *carried* into the leading_edge_pt of the next segment
        // emitted. We accumulate across the recursion so nested
        // inlines stack their padding-lefts.
        pending_leading_pt: &mut f32,
        link_targets: &std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
        font_provider: &dyn FontProvider,
        scope: &MeasureScope,
        inline_block_cache: &mut InlineBlockFragments,
        // Issue 173 — the inline-block sub-layout entry point invokes
        // this walk with the inline-block itself as `root`. We must
        // not atomic-marker it (that would infinite-recurse through
        // `measure_inline_block_box`), so the walk treats this one
        // BoxId as transparent. `None` everywhere else.
        exempt_root: Option<BoxId>,
        // Issue 338 — the style of the element a `vertical-align:
        // middle | text-top | text-bottom` declaration at this level
        // aligns against (CSS 2.1 §10.8.1 "parent box"). Block-level
        // arms reset it to their own style; a `Box::Inline` carrying
        // one of the parent-relative keywords passes the value it
        // *received* down (its own text children align against the
        // inline's parent), every other inline passes its own style
        // (so a nested keyword-carrying inline aligns against it).
        va_parent_style: &ComputedStyle,
        // Issue 352 — accumulated `position: relative` visual offset
        // from enclosing `Box::Inline` ancestors, stamped onto every
        // emitted segment's [`InlineSegment::rel_offset_pt`]. `(0.0,
        // 0.0)` everywhere outside a relative inline.
        rel_offset: (f32, f32),
        // Issue 382 — the chain of decorated `Box::Inline` ancestors
        // (outermost-first) the current node sits inside. Every emitted
        // segment clones this onto its `decorated_spans`. Empty outside
        // any decorated span; a `Box::Inline` (or its transparent
        // inline-block fallback) with a visible background/border pushes
        // one entry and walks its children with the extended slice.
        current_spans: &[DecoratedSpan],
        out: &mut Vec<InlineSegment>,
        out_of_flow_abs: &mut Vec<BoxId>,
    ) {
        match arena.get(id) {
            Box::Block {
                children, style, ..
            }
            | Box::Flex {
                children, style, ..
            }
            | Box::Table {
                children, style, ..
            } => {
                // Issue 352 — an out-of-flow `Box::Block` (an abs
                // `<span>` blockified per Issue 248, or an abs
                // `<div>`) reached during inline collection must NOT
                // be walked transparently: CSS 2.1 §9.7/§10.1 take it
                // out of flow entirely. Pre-352 its content rendered
                // as in-flow inline glyphs at the source position with
                // insets ignored and background dropped. Capture it
                // for the caller (an inline-block interior lays it
                // against the IB's padding box; see
                // [`InlineLayout::out_of_flow_abs`] for the remaining
                // paths) and skip its subtree. The root exemption
                // keeps the pipeline's own entry on an abs block (its
                // interior measure) walking normally. Flex / Table
                // variants keep the transparent degradation — Issue
                // 351 scoped the out-of-flow handling to `Box::Block`
                // and the Issue 248 blockification only produces
                // blocks.
                if id != root
                    && matches!(arena.get(id), Box::Block { .. })
                    && matches!(
                        style.position,
                        PositionValue::Absolute | PositionValue::Fixed
                    )
                {
                    out_of_flow_abs.push(id);
                    return;
                }
                // Issue 38: a `Box::Table` reached here means an
                // author's `display: table-*` element appeared in a
                // pure-inline-flow context (parent was a `<p>` etc.).
                // Phase 2 has no table layout (Issue 39); the safe
                // degradation is to walk the children as if the box
                // were transparent — any text inside still flows
                // into the inline pipeline.
                for c in children {
                    walk(
                        arena,
                        *c,
                        root,
                        available_width_pt,
                        cb_height_pt,
                        current_link,
                        pending_leading_pt,
                        link_targets,
                        font_provider,
                        scope,
                        inline_block_cache,
                        exempt_root,
                        // Issue 338 — a block-level container resets
                        // the vertical-align parent to itself (text /
                        // atomic inlines directly inside it align
                        // against the block's own font metrics).
                        style.as_ref(),
                        // Issue 352 — a transparent block in inline
                        // context passes the accumulated relative
                        // offset through unchanged (its descendants
                        // still sit inside the shifted inline host).
                        rel_offset,
                        // Issue 382 — a transparent block doesn't open
                        // a decorated span; pass the chain through.
                        current_spans,
                        out,
                        out_of_flow_abs,
                    );
                }
            }
            Box::Inline {
                children, style, ..
            } => {
                // Issue 53 — when this inline box is itself an
                // `<a href>` (i.e. carries an entry in
                // `link_targets`), every descendant text run inherits
                // its BoxId as the active anchor. Nested `<a>` is
                // illegal HTML, but if the parser permits it the
                // innermost wins (PDF readers only render one rect
                // per glyph anyway, so this matches what every UA
                // does in practice).
                let next_link = if link_targets.contains_key(&id) {
                    Some(id)
                } else {
                    current_link
                };
                // CSS 2.1 §8.4 — inline elements honour padding-left /
                // padding-right on the horizontal axis (the line box's
                // height is unchanged; only glyph placement shifts).
                // Defer the leading padding to the *next* segment's
                // `leading_edge_pt`; collect the trailing padding
                // to attach to the *last* segment emitted inside this
                // inline (or carry it onward if the inline is empty).
                //
                // The margins (§8.3) take room on the line the same way,
                // outside the padding. `auto` and percentages are zero in
                // the computed edges (the latter with a `W0025`), and the
                // root's own margins are its container's to apply.
                let (margin_l, margin_r) = if id == root {
                    (0.0, 0.0)
                } else {
                    line_margins_pt(style)
                };
                let edge_l = margin_l + style.padding.left;
                let edge_r = style.padding.right + margin_r;
                *pending_leading_pt += edge_l;
                // Issue 338 — descendant vertical-align parent. When
                // THIS inline carries a parent-relative keyword, its
                // own text children (which inherit the inline's full
                // computed style, keyword included) must align against
                // the inline's *parent* — i.e. the value this arm
                // received. Otherwise descendants align against this
                // inline itself.
                let child_va_parent: &ComputedStyle =
                    if va_needs_parent_metrics(style.vertical_align) {
                        va_parent_style
                    } else {
                        style.as_ref()
                    };
                // Issue 352 — a `position: relative` inline shifts its
                // descendants' PAINT position by its used §9.4.3
                // offset; nested relative inlines accumulate. The
                // helper returns `(0.0, 0.0)` for every non-relative
                // inline so the addition is exact (no drift) on the
                // WASM-parity corpus.
                let own_rel = relative_inline_offset_pt(style);
                let child_rel = (rel_offset.0 + own_rel.0, rel_offset.1 + own_rel.1);
                // Issue 382 — when this inline carries a visible
                // background and/or border, open a decorated span: its
                // descendant segments record it on `decorated_spans` so
                // the line-placement loop can paint a per-line-fragment
                // background / border box (CSS 2.1 §10.6.1). The chain
                // is OUTERMOST-first, so a nested decorated `<span>`
                // appends after its ancestor and the page assembler
                // emits the outer box's decoration first (inner paints
                // over outer). Undecorated inlines pass the chain
                // through unchanged — the WASM-parity corpus (no inline
                // background/border) keeps the empty-slice fast path.
                let extended_spans: Vec<DecoratedSpan>;
                let child_spans: &[DecoratedSpan] = if inline_box_has_visible_decoration(style) {
                    let (ascent_pt, descent_pt) = span_content_area_pt(style, font_provider);
                    let mut v = current_spans.to_vec();
                    v.push(DecoratedSpan {
                        box_id: id,
                        ascent_pt,
                        descent_pt,
                        pad_left_pt: style.padding.left,
                        pad_right_pt: style.padding.right,
                        pad_top_pt: style.padding.top,
                        pad_bot_pt: style.padding.bottom,
                        margin_left_pt: margin_l,
                        margin_right_pt: margin_r,
                        clone: matches!(
                            style.box_decoration_break,
                            BoxDecorationBreakValue::Clone_
                        ),
                    });
                    extended_spans = v;
                    &extended_spans
                } else {
                    current_spans
                };
                let pre_len = out.len();
                for c in children {
                    walk(
                        arena,
                        *c,
                        root,
                        available_width_pt,
                        cb_height_pt,
                        next_link,
                        pending_leading_pt,
                        link_targets,
                        font_provider,
                        scope,
                        inline_block_cache,
                        exempt_root,
                        child_va_parent,
                        child_rel,
                        child_spans,
                        out,
                        out_of_flow_abs,
                    );
                }
                if out.len() > pre_len {
                    // At least one segment was emitted inside this
                    // inline. Attach the trailing edge to the last
                    // one — its `trailing_edge_pt` accumulates so
                    // a nested-inline `</span></span>` stacks.
                    //
                    // The margins are physical, but the edges follow the
                    // text: rule L2 paints the leading edge of
                    // right-to-left text on its right, so there the two
                    // margins trade places.
                    if runs_right_to_left(&out[pre_len], |t| t.chars().find_map(strong_rtl)) {
                        out[pre_len].leading_edge_pt += margin_r - margin_l;
                    }
                    if let Some(last) = out.last_mut() {
                        last.trailing_edge_pt += edge_r;
                        if runs_right_to_left(last, |t| t.chars().rev().find_map(strong_rtl)) {
                            last.trailing_edge_pt += margin_l - margin_r;
                        }
                    }
                } else {
                    // Empty inline — no child segments. The leading
                    // edge we just pushed is still pending (no
                    // segment consumed it); add the trailing edge
                    // to that pending leading so the gap survives
                    // onto the next segment outside this inline.
                    *pending_leading_pt += edge_r;
                }
            }
            // Issue 173 — `Box::InlineBlock` is an atomic inline-level
            // box. Pre-measure its sub-layout via the dedicated
            // `inline_block` module; the result lands in
            // `inline_block_cache` for the page assembler and the K-P
            // item builder, and we emit a placeholder `InlineSegment`
            // carrying `atomic_block: Some(...)`. The shape pass skips
            // atomic segments (their `text` is empty); the K-P item
            // builder materialises the sub-glyphs and emits an
            // `Item::Box { width: outer_width_pt }` so K-P treats the
            // inline-block as one non-breakable atom on the line.
            //
            // If `measure_inline_block_box` returns `None` (e.g. v1
            // scope limits — `width: auto`, no explicit length) we
            // fall back to the transparent-walk path the variant had
            // before this step landed: the children flow into the
            // parent's line context like a plain inline. That matches
            // the pre-Issue-173 visual output and is the safe
            // degradation for cases outside v1 scope.
            Box::InlineBlock {
                children, style, ..
            } => {
                let next_link = if link_targets.contains_key(&id) {
                    Some(id)
                } else {
                    current_link
                };
                // Issue 173 — when this inline-block is the
                // *exempt root* (i.e. `measure_inline_block_box`
                // started a sub-layout pass on this exact node), walk
                // its children transparently to avoid an infinite
                // recurse. The atomic-marker emit happens only when
                // we encounter the inline-block from an enclosing
                // line context.
                //
                // Issue 339 — the inline-block's own padding is NOT
                // injected into the interior segments here (pre-339 it
                // was added as leading/trailing padding, eating into
                // the content width AND being normalised away again by
                // the outer splice's `base_x` subtraction). The
                // interior is laid out at the true content-box width
                // with glyph positions relative to the content-box
                // origin; the outer line builder applies the
                // `border.left + padding.left` inset once, at splice
                // time (`AtomicBlockMarker::content_inset_left_pt`).
                if exempt_root == Some(id) {
                    for c in children {
                        walk(
                            arena,
                            *c,
                            root,
                            available_width_pt,
                            cb_height_pt,
                            next_link,
                            pending_leading_pt,
                            link_targets,
                            font_provider,
                            scope,
                            inline_block_cache,
                            // From this child onward we are no longer
                            // at the exempt root — nested inline-blocks
                            // resume their atomic behaviour.
                            None,
                            // Issue 338 — inside its own sub-layout the
                            // inline-block acts as the block container:
                            // descendants align against it.
                            style.as_ref(),
                            // Issue 352 — the inline-block interior is
                            // a fresh formatting context: relative
                            // offsets of OUTER ancestors apply to the
                            // atomic box as a whole (in the outer
                            // line), never to its interior glyphs.
                            (0.0, 0.0),
                            // Issue 382 — same fresh-formatting-context
                            // rule: an outer decorated span's box never
                            // wraps the inline-block's interior glyphs
                            // (its own decoration is emitted at the
                            // atomic placement). Start a fresh chain.
                            &[],
                            out,
                            out_of_flow_abs,
                        );
                    }
                    return;
                }
                // Issue 391 — `measure_inline_block_box` now always
                // returns a fragment for a `Box::InlineBlock`: an
                // auto-width inline-block shrink-to-fits (CSS 2.1
                // §10.3.9) against `available_width_pt` instead of
                // dissolving into inline flow. The `else` branch below
                // is therefore unreachable for a well-formed
                // `Box::InlineBlock` (the only `None` path inside the
                // measurer is its box-type guard, which we already
                // matched), but is kept as a defensive transparent walk.
                if let Some(fragment) = crate::inline_block::measure_inline_block_in(
                    arena,
                    id,
                    available_width_pt,
                    font_provider,
                    scope,
                ) {
                    let outer_width_pt = fragment.outer_width_pt;
                    let outer_height_pt = fragment.outer_height_pt;
                    let baseline_offset_pt = fragment.baseline_offset_pt;
                    inline_block_cache.insert(id, fragment);
                    let (margin_l, margin_r) = line_margins_pt(style);
                    let leading = *pending_leading_pt + margin_l;
                    *pending_leading_pt = 0.0;
                    // Issue 338 — `vertical-align: middle | text-top |
                    // text-bottom` on the inline-block shifts the whole
                    // atomic box against the parent's font metrics.
                    // The default (`baseline` et al.) stays a literal
                    // `0.0` so the Issue 173 placement is untouched.
                    let baseline_shift_pt = if va_needs_parent_metrics(style.vertical_align) {
                        va_parent_metrics_for(va_parent_style, font_provider).map_or(0.0, |p| {
                            va_keyword_box_shift_pt(
                                style.vertical_align,
                                &p,
                                baseline_offset_pt,
                                outer_height_pt,
                            )
                        })
                    } else {
                        0.0
                    };
                    // Issue 339 — left content-box inset + insets
                    // predicate for the line-box growth gate. Both
                    // resolve to the inert defaults (`0.0` / `false`)
                    // for the undecorated inline-blocks the WASM-parity
                    // corpus keys off.
                    let content_inset_left_pt = style.border.left.width + style.padding.left;
                    let has_insets = style.padding.left != 0.0
                        || style.padding.right != 0.0
                        || style.padding.top != 0.0
                        || style.padding.bottom != 0.0
                        || style.border.left.width != 0.0
                        || style.border.right.width != 0.0
                        || style.border.top.width != 0.0
                        || style.border.bottom.width != 0.0;
                    out.push(InlineSegment {
                        text: String::new(),
                        style: style.clone(),
                        lang: None,
                        page_counter_refs: Vec::new(),
                        target_counter_refs: Vec::new(),
                        leader_refs: Vec::new(),
                        link_box: next_link,
                        leading_edge_pt: leading,
                        trailing_edge_pt: margin_r,
                        atomic_block: Some(AtomicBlockMarker {
                            box_id: id,
                            outer_width_pt,
                            baseline_offset_pt,
                            baseline_shift_pt,
                            content_inset_left_pt,
                            has_insets,
                        }),
                        atomic_svg: None,
                        va_parent: None,
                        // Issue 352 — an atomic inline-level box under
                        // `position: relative` (its own, or inherited
                        // from an enclosing relative inline) shifts as
                        // ONE box in the outer line: the placement
                        // loop offsets both the spliced sub-glyphs and
                        // the recorded `AtomicBlockPlacement`.
                        rel_offset_pt: {
                            let own = relative_inline_offset_pt(style);
                            (rel_offset.0 + own.0, rel_offset.1 + own.1)
                        },
                        // Issue 382 — an atomic inline-block's own
                        // decoration is emitted at its `AtomicBlock-
                        // Placement`; an outer span wrapping the
                        // inline-block is out of v1 scope (the spliced
                        // sub-glyphs carry no per-span membership), so
                        // no decorated-span box wraps it here.
                        decorated_spans: Vec::new(),
                    });
                } else {
                    // Out-of-v1-scope fallback: transparent walk
                    // mirroring `Box::Inline` so the cascade /
                    // glyph stream stays sensible.
                    let pad_l = style.padding.left;
                    let pad_r = style.padding.right;
                    *pending_leading_pt += pad_l;
                    // Issue 338 — same descendant vertical-align-parent
                    // rule as the `Box::Inline` arm (the fallback IS
                    // the transparent-inline path).
                    let child_va_parent: &ComputedStyle =
                        if va_needs_parent_metrics(style.vertical_align) {
                            va_parent_style
                        } else {
                            style.as_ref()
                        };
                    // Issue 352 — the fallback IS the transparent-
                    // inline path: accumulate a relative offset the
                    // same way the `Box::Inline` arm does.
                    let own_rel = relative_inline_offset_pt(style);
                    let child_rel = (rel_offset.0 + own_rel.0, rel_offset.1 + own_rel.1);
                    // Issue 382 — the transparent-inline fallback opens
                    // a decorated span the same way the `Box::Inline`
                    // arm does (it IS the transparent-inline path).
                    let extended_spans: Vec<DecoratedSpan>;
                    let child_spans: &[DecoratedSpan] = if inline_box_has_visible_decoration(style)
                    {
                        let (ascent_pt, descent_pt) = span_content_area_pt(style, font_provider);
                        let mut v = current_spans.to_vec();
                        v.push(DecoratedSpan {
                            box_id: id,
                            ascent_pt,
                            descent_pt,
                            pad_left_pt: style.padding.left,
                            pad_right_pt: style.padding.right,
                            pad_top_pt: style.padding.top,
                            pad_bot_pt: style.padding.bottom,
                            margin_left_pt: 0.0,
                            margin_right_pt: 0.0,
                            clone: matches!(
                                style.box_decoration_break,
                                BoxDecorationBreakValue::Clone_
                            ),
                        });
                        extended_spans = v;
                        &extended_spans
                    } else {
                        current_spans
                    };
                    let pre_len = out.len();
                    for c in children {
                        walk(
                            arena,
                            *c,
                            root,
                            available_width_pt,
                            cb_height_pt,
                            next_link,
                            pending_leading_pt,
                            link_targets,
                            font_provider,
                            scope,
                            inline_block_cache,
                            exempt_root,
                            child_va_parent,
                            child_rel,
                            child_spans,
                            out,
                            out_of_flow_abs,
                        );
                    }
                    if out.len() > pre_len {
                        if let Some(last) = out.last_mut() {
                            last.trailing_edge_pt += pad_r;
                        }
                    } else {
                        *pending_leading_pt += pad_r;
                    }
                }
            }
            Box::Text {
                text,
                style,
                lang,
                page_counter_refs,
                target_counter_refs,
                leader_refs,
                ..
            } => {
                let leading = *pending_leading_pt;
                *pending_leading_pt = 0.0;
                // Issue 338 — resolve the vertical-align parent's font
                // metrics only when this run actually carries one of
                // the parent-relative keywords; every other value
                // (incl. the `Baseline` default of the entire
                // WASM-parity corpus) keeps the `None` fast path.
                //
                // Suppression: a `Box::Text` whose style is *literally*
                // the va-parent's own style (`Arc` pointer equality —
                // text boxes clone their element's `Arc<ComputedStyle>`
                // verbatim at box-tree build) is the container's OWN
                // inline content, not a shifted child: `vertical-align`
                // on a block container doesn't apply (CSS 2.1 §10.8.1
                // applies it to inline-level boxes only), and the
                // interior of a keyword-carrying inline-block must not
                // re-shift — the box-level `AtomicBlockMarker::
                // baseline_shift_pt` already moves the whole box in
                // the OUTER line. Without this gate the inline-block
                // interior would double-shift (box + per-glyph).
                let va_parent = if va_needs_parent_metrics(style.vertical_align)
                    && !std::ptr::eq(Arc::as_ptr(style), std::ptr::from_ref(va_parent_style))
                {
                    va_parent_metrics_for(va_parent_style, font_provider)
                } else {
                    None
                };
                out.push(InlineSegment {
                    text: text.clone(),
                    style: style.clone(),
                    lang: *lang,
                    page_counter_refs: page_counter_refs.clone(),
                    target_counter_refs: target_counter_refs.clone(),
                    leader_refs: leader_refs.clone(),
                    link_box: current_link,
                    leading_edge_pt: leading,
                    trailing_edge_pt: 0.0,
                    atomic_block: None,
                    atomic_svg: None,
                    va_parent,
                    rel_offset_pt: rel_offset,
                    // Issue 382 — the decorated `Box::Inline` ancestors
                    // (outermost-first) this text run sits inside. Empty
                    // outside any decorated span (the WASM-parity
                    // corpus).
                    decorated_spans: current_spans.to_vec(),
                });
            }
            // Issue 42: a `Box::Image` reached during inline-segment
            // collection means an `<img>` appeared somewhere inside the
            // text flow of an inline-only block. The image itself is
            // *not* a text run (it's a replaced element); skip it in
            // the inline shaping pass. Layout (via the taffy bridge)
            // and the page assembler emit the image's `Fragment::Image`
            // separately. This conservative degradation matches the
            // "treat `<img>` as block-level" reduction documented in
            // DEVIATIONS.md for Issue 42 — the image flows on its own
            // line rather than mixing with surrounding glyph runs.
            //
            // GH issue #47 — EXCEPT inside an inline-block's interior.
            // There the "layout emits it separately" premise is false:
            // `inline_block::measure_inline_block_box` lays the interior
            // out with this very pipeline and the inline-block is an
            // atomic box on its parent's line, so the interior never
            // reaches the taffy bridge and no `Fragment::Image` is ever
            // emitted — the `<img>` was dropped outright (not, as GH #47
            // assumed, merely left flush-left). An in-flow inline-level
            // replaced element in that position is exactly what the
            // Issue 265 atomic-inline path already models for an inline
            // `<svg>`: it becomes one non-breakable item in the
            // inline-block's own IFC, which places it — including the
            // per-line `text-align` re-alignment every other atomic
            // placement on that line gets. No second implementation of
            // §16.2: the interior is aligned by the same emit loop that
            // aligns text one level up.
            Box::Image {
                style,
                image_idx,
                intrinsic_w,
                intrinsic_h,
                ..
            } => {
                if is_inline_block_interior(arena, root) && is_atomic_inline_replaced(style) {
                    let (outer_width_pt, outer_height_pt) = atomic_image_used_size_pt(
                        style,
                        *intrinsic_w,
                        *intrinsic_h,
                        available_width_pt,
                        cb_height_pt,
                    );
                    let (margin_l, margin_r) = line_margins_pt(style);
                    let leading = *pending_leading_pt + margin_l;
                    *pending_leading_pt = 0.0;
                    // Issue 338 — same parent-relative `vertical-align`
                    // box shift the atomic `<svg>` arm below applies.
                    let baseline_shift_pt = if va_needs_parent_metrics(style.vertical_align) {
                        va_parent_metrics_for(va_parent_style, font_provider).map_or(0.0, |p| {
                            va_keyword_box_shift_pt(
                                style.vertical_align,
                                &p,
                                outer_height_pt,
                                outer_height_pt,
                            )
                        })
                    } else {
                        0.0
                    };
                    out.push(InlineSegment {
                        text: String::new(),
                        style: style.clone(),
                        lang: None,
                        page_counter_refs: Vec::new(),
                        target_counter_refs: Vec::new(),
                        leader_refs: Vec::new(),
                        link_box: current_link,
                        leading_edge_pt: leading,
                        trailing_edge_pt: margin_r,
                        atomic_block: None,
                        atomic_svg: Some(AtomicSvgMarker {
                            box_id: id,
                            image_idx: *image_idx,
                            outer_width_pt,
                            outer_height_pt,
                            baseline_shift_pt,
                        }),
                        va_parent: None,
                        rel_offset_pt: {
                            let own = relative_inline_offset_pt(style);
                            (rel_offset.0 + own.0, rel_offset.1 + own.1)
                        },
                        decorated_spans: Vec::new(),
                    });
                }
            }
            // Issue 256 + Issue 265: a `Box::Svg` reached during inline-
            // segment collection.
            //
            // * `display: inline` — Issue 265's atomic-inline path:
            //   emit a placeholder segment carrying
            //   `atomic_svg: Some(...)`. The K-P item builder turns it
            //   into a single non-breakable `Item::Box`; the line-
            //   placement loop records an `AtomicSvgPlacement` on the
            //   owning `LineFragment` (no glyphs); the page assembler
            //   emits a `Fragment::Image` at the line-baseline-aligned
            //   position.
            // * Any other `display` (`inline-block`, `block`, ...) —
            //   the SVG is a separate taffy leaf (Issue 256's MVP path)
            //   and produces its own `Fragment::Image` via the
            //   `Box::Svg` arm in `page::assemble`. We skip here so the
            //   inline pass doesn't double-emit it.
            Box::Svg {
                style, viewport, ..
            } => {
                use otisk_style::computed::style::Display;
                if matches!(style.display, Display::Inline) {
                    // GH issue #32 — the *used* size, not the intrinsic
                    // one: CSS `width` / `height` beat the SVG
                    // presentation attributes, percentage attributes and
                    // a bare `viewBox` resolve against the containing
                    // block (here the line-box width), and only an SVG
                    // with neither a declared size nor a `viewBox` ratio
                    // falls back to the 300 × 150 default object size.
                    // Pre-#32 this read `viewport.intrinsic_size()`,
                    // which ignored CSS outright and sized every
                    // `viewBox`-only icon at the 300 px default — so a
                    // 40 pt-wide icon laid out 225 pt tall, its line box
                    // no longer fitted the page, and the whole line
                    // broke to the next one.
                    let (iw_px, ih_px) = crate::svg_size::inline_svg_used_size_px(
                        viewport,
                        style,
                        available_width_pt,
                        cb_height_pt,
                    );
                    let outer_width_pt = crate::px_to_pt(iw_px);
                    let outer_height_pt = crate::px_to_pt(ih_px);
                    let (margin_l, margin_r) = line_margins_pt(style);
                    let leading = *pending_leading_pt + margin_l;
                    *pending_leading_pt = 0.0;
                    // Issue 338 — `vertical-align: middle | text-top |
                    // text-bottom` shifts the atomic SVG box against
                    // the parent's font metrics. The un-shifted
                    // default position is bottom-of-viewport on the
                    // baseline (Issue 265), i.e. the box's top sits
                    // `outer_height_pt` above the baseline.
                    let baseline_shift_pt = if va_needs_parent_metrics(style.vertical_align) {
                        va_parent_metrics_for(va_parent_style, font_provider).map_or(0.0, |p| {
                            va_keyword_box_shift_pt(
                                style.vertical_align,
                                &p,
                                outer_height_pt,
                                outer_height_pt,
                            )
                        })
                    } else {
                        0.0
                    };
                    out.push(InlineSegment {
                        text: String::new(),
                        style: style.clone(),
                        lang: None,
                        page_counter_refs: Vec::new(),
                        target_counter_refs: Vec::new(),
                        leader_refs: Vec::new(),
                        link_box: current_link,
                        leading_edge_pt: leading,
                        trailing_edge_pt: margin_r,
                        atomic_block: None,
                        atomic_svg: Some(AtomicSvgMarker {
                            box_id: id,
                            image_idx: image_idx_of_svg(arena, id),
                            outer_width_pt,
                            outer_height_pt,
                            baseline_shift_pt,
                        }),
                        va_parent: None,
                        // Issue 352 — an atomic inline `<svg>` under a
                        // relative inline (or itself relative) shifts
                        // as one box, like the inline-block above.
                        rel_offset_pt: {
                            let own = relative_inline_offset_pt(style);
                            (rel_offset.0 + own.0, rel_offset.1 + own.1)
                        },
                        // Issue 382 — atomic inline SVG; no wrapping
                        // decorated-span box (same rationale as the
                        // inline-block marker above).
                        decorated_spans: Vec::new(),
                    });
                }
            }
        }
    }
    let mut pending_leading_pt = 0.0_f32;
    walk(
        arena,
        root,
        root,
        available_width_pt,
        cb_height_pt,
        None,
        &mut pending_leading_pt,
        link_targets,
        font_provider,
        scope,
        inline_block_cache,
        exempt_root,
        // Issue 338 — the inline-formatting context's containing block
        // is the outermost vertical-align parent.
        style_of(arena, root),
        // Issue 352 — the layout root contributes no inline relative
        // offset (a relatively positioned BLOCK is shifted by taffy as
        // a whole; only `Box::Inline` ancestors accumulate here).
        (0.0, 0.0),
        // Issue 382 — the walk starts outside any decorated span.
        &[],
        out,
        out_of_flow_abs,
    );
    // CSS 2.1 §8.4 — any padding-right or margin-right left at the very
    // end of the walk belongs to the last segment.
    if pending_leading_pt != 0.0 {
        if let Some(last) = out.last_mut() {
            last.trailing_edge_pt += pending_leading_pt;
        }
    }

    // Issue 342 — CSS Text 4 §4 `text-transform`, applied to the
    // flattened segment STRING before shaping. Pre-342 the transform
    // ran at shape time under a byte-length guard that silently
    // suppressed every length-changing mapping (ß → SS, Turkish
    // i → İ); rewriting `seg.text` here keeps every downstream
    // byte-offset consumer — hyphenation (Issues 45/319/330), cluster
    // `byte_offset`s, the per-glyph `codepoint` tags that feed
    // ToUnicode / extraction (Issue 331), bidi segmentation — agreeing
    // on the one *painted* (transformed) string. The `CaseContext`
    // threads `capitalize` word state and the Final_Sigma left context
    // across `Box::Text` boundaries in document order; an atomic
    // inline-block / inline-SVG marker acts as a word separator. The
    // Issue 49/329 counter placeholder byte ranges are remapped through
    // the transform's offset map. `text-transform: none` (every
    // WASM-parity fixture) leaves the segment text byte-identical.
    let mut case_ctx = CaseContext::default();
    for seg in out.iter_mut() {
        if seg.text.is_empty() {
            if seg.atomic_block.is_some() || seg.atomic_svg.is_some() {
                case_ctx.at_word_start = true;
                case_ctx.prev_cased = false;
            }
            continue;
        }
        if let Some((new_text, offset_map)) =
            apply_text_transform(&seg.text, seg.style.text_transform, seg.lang, case_ctx)
        {
            for r in &mut seg.page_counter_refs {
                r.byte_start = remap_byte_offset(&offset_map, r.byte_start);
                r.byte_end = remap_byte_offset(&offset_map, r.byte_end);
            }
            for r in &mut seg.target_counter_refs {
                r.byte_start = remap_byte_offset(&offset_map, r.byte_start);
                r.byte_end = remap_byte_offset(&offset_map, r.byte_end);
            }
            // Issue 377 — keep leader placeholder ranges aligned across a
            // `text-transform` rewrite of the segment text.
            for r in &mut seg.leader_refs {
                r.byte_start = remap_byte_offset(&offset_map, r.byte_start);
                r.byte_end = remap_byte_offset(&offset_map, r.byte_end);
            }
            seg.text = new_text;
        }
        // Advance the cross-run context over the (possibly transformed)
        // text — casing preserves alphanumeric-ness and case-
        // ignorability, so this matches advancing over the source.
        case_ctx.advance_str(&seg.text);
    }

    // Issue 351 — ČSN smart-quote substitution. Runs after the flatten
    // walk so a quote that straddles two `Box::Text` runs (e.g. the
    // opening `"` of `<p>"<em>x</em>"</p>` and the word it precedes)
    // resolves open/close with the right context. The
    // `SmartQuoteState` threads the previous character + nesting depth
    // across segment boundaries in document order. Only the ASCII quote
    // bytes are rewritten — Czech quotes already present (and atomic
    // marker segments with empty text) pass through untouched.
    if smart_quotes {
        let mut state = otisk_text::SmartQuoteState::new();
        for seg in out.iter_mut() {
            if seg.text.is_empty() {
                continue;
            }
            seg.text = otisk_text::substitute_smart_quotes(&seg.text, seg.lang, &mut state);
        }
    }

    // Issue 352 — ČSN §C smart-dash + ellipsis substitution. Runs after
    // smart quotes (so the two compose): `...` → `…`, a spaced ` - ` →
    // ` – `, a numeric range `5-10` → `5–10`, and `<num> x <num>` →
    // `<num> × <num>`. Compound-word hyphens stay an ASCII hyphen. Like
    // the smart-quote loop above, the pass threads a `SmartDashState`
    // (Issue 405) so a hyphen's *left* context survives segment
    // boundaries in document order — a boundary-split ` - ` (`text
    // <em>- bar</em>`) and the ČSN paragraph-initial dialogue dash
    // (`<p>- Ano,</p>`) both convert; the right edge stays run-local
    // (a hyphen ending a segment is pinned unconverted). Only the ASCII
    // trigger bytes are rewritten — dashes / ellipses already present
    // (and empty marker segments) pass through.
    if smart_dashes {
        let mut state = otisk_text::SmartDashState::new();
        for seg in out.iter_mut() {
            if seg.text.is_empty() {
                continue;
            }
            seg.text = otisk_text::substitute_smart_dashes(&seg.text, &mut state);
        }
    }

    // Issue 354 — ČSN thin-space thousands substitution. Runs after smart
    // quotes / smart dashes (so all three compose) and is purely run-local:
    // a regular space separating qualifying digit groups (`1 234 567`) is
    // rewritten to a U+202F NARROW NO-BREAK SPACE. Bare numbers and
    // non-thousands spaces pass through; a U+202F already present is never
    // re-touched (idempotent). Numbers are language-neutral, so this is not
    // lang-gated. Empty marker segments are skipped.
    if smart_numbers {
        for seg in out.iter_mut() {
            if seg.text.is_empty() {
                continue;
            }
            seg.text = otisk_text::substitute_smart_numbers(&seg.text);
        }
    }
}

// ---------------------------------------------------------------------------
// Shaping.
// ---------------------------------------------------------------------------

/// Shape one segment with rustybuzz, returning a sequence of [`Cluster`]s
/// with X positions reset to 0 (per-cluster). The caller stitches them
/// together into the K-P stream.
///
/// Issue 45 — the function now optionally accepts a substring + bidi
/// direction so a paragraph that mixes LTR + RTL can shape each
/// directional run independently. The legacy "shape the whole segment
/// as LTR" entry point is preserved via [`shape_segment`] for the fast
/// path that the WASM-parity baseline fixtures take (no RTL, no
/// hyphenation — byte-identical pre/post Issue 45).
fn shape_segment(
    segment: &InlineSegment,
    font_provider: &dyn FontProvider,
) -> (Vec<Cluster>, FontHandle) {
    shape_segment_range(
        segment,
        0,
        segment.text.len(),
        rustybuzz::Direction::LeftToRight,
        font_provider,
    )
}

/// Shape a sub-range of `segment.text` (`start..end`, byte offsets)
/// with the supplied rustybuzz direction.
///
/// The returned cluster X positions are relative to the run's local
/// origin; the caller stitches runs into a single stream and adjusts
/// X at line-place time. `byte_offset` on each cluster is the
/// **segment-relative** byte offset of the cluster's first codepoint —
/// the K-P-item builder needs it to map hyphenation breakpoints onto
/// cluster boundaries.
fn shape_segment_range(
    segment: &InlineSegment,
    start: usize,
    end: usize,
    direction: rustybuzz::Direction,
    font_provider: &dyn FontProvider,
) -> (Vec<Cluster>, FontHandle) {
    debug_assert!(start <= end && end <= segment.text.len());
    debug_assert!(segment.text.is_char_boundary(start));
    debug_assert!(segment.text.is_char_boundary(end));

    let weight = segment.style.font_weight;
    // Issue 59 — request the *full ordered chain* of font handles
    // (author chain ⊕ engine-bundled fallback chain). The primary
    // face is `chain[0]`; subsequent entries are tried only when a
    // cluster shaped against the previous face produced a `.notdef`
    // glyph (`glyph_id == 0`). For ASCII / Latin paragraphs the
    // primary face covers every codepoint, so only `chain[0]` is
    // ever assigned to a glyph and `FontCacheProvider::fonts_used`
    // returns a single-element vec — the pre-Issue-59 byte stream
    // is preserved (the WASM-parity SHA-256 baseline keys off this).
    // Issue 194 — thread `font-style` through the lookup so an
    // `<em>` / italic-cascaded segment finds the italic face. The
    // ComputedStyle's parser-facing `FontStyleValue` collapses to the
    // matcher's narrow two-state `FontStyle` (Normal vs slanted).
    let style = match segment.style.font_style {
        otisk_style::css::property::FontStyleValue::Normal => FontStyle::Normal,
        otisk_style::css::property::FontStyleValue::Italic
        | otisk_style::css::property::FontStyleValue::Oblique(_) => FontStyle::Italic,
    };
    // Issue 155 — variation-aware chain lookup. The empty-axes
    // fast path collapses to the pre-Issue-155 pointer-identity
    // intern key, so wasm-parity baseline fixtures (none of which
    // request variations) produce byte-identical output.
    let chain = lookup_chain_with_axes(
        font_provider,
        &segment.style.font_family,
        weight,
        style,
        &segment.style.font_variation_axes,
    );
    // Issue 325 — `font-optical-sizing: auto`. Resolve the primary face
    // first, then fold an auto `opsz` coordinate into the axis tuple if
    // that face carries an `opsz` axis. Re-key the chain on the
    // augmented tuple so the interned handle (and therefore the
    // instanced PDF subset, via `axes_used`) matches the `opsz` the
    // shaper applies. When no `opsz` is added — every existing font —
    // `effective_variation_axes` returns the cascaded tuple unchanged
    // and we reuse the original chain (no extra intern, byte-identical).
    let base_primary = chain.first().copied().unwrap_or(FontHandle::BUNDLED);
    let eff_axes = effective_variation_axes(&segment.style, &font_provider.face(base_primary).face);
    let chain = if eff_axes == segment.style.font_variation_axes {
        chain
    } else {
        lookup_chain_with_axes(
            font_provider,
            &segment.style.font_family,
            weight,
            style,
            &eff_axes,
        )
    };
    let primary_handle = chain.first().copied().unwrap_or(FontHandle::BUNDLED);
    // Issue 200 / Issue 342 — CSS Text 4 §4 `text-transform` is applied
    // to `segment.text` itself at flatten time (see the Issue 342
    // post-pass in `collect_segments_with_links`), BEFORE shaping. The
    // slice we shape here is therefore already the transformed text, so
    // cluster byte offsets, hyphenation, the per-glyph `codepoint` tags
    // (ToUnicode) and every other `segment.text` consumer agree on one
    // string — including length-changing mappings (ß → SS, Turkish
    // i → İ) that the pre-342 shape-time transform had to suppress.
    let after_transform = &segment.text[start..end];
    // CSS Text 3 §4.1.1 — when the active `white-space` mode collapses
    // both newlines and consecutive spaces (Normal / Nowrap), the
    // characters U+000A LF, U+000D CR, U+0009 TAB are all *collapsible
    // whitespace* and should advance the pen by one U+0020 SPACE
    // worth. Most fonts have no glyph for LF / CR / TAB; rustybuzz
    // shapes them to `.notdef`, whose advance is typically far wider
    // than the space glyph. That widens the K-P glue we emit per
    // CSS Text 3 §4.1.1 run-collapse and shows up as visibly wider
    // gaps between inline elements (every `</span>\n\t<span>` boundary
    // in indented source HTML inflates by ~2× to ~3× the natural
    // space). Pre-normalise the slice to U+0020 here so shaping
    // returns the correct space advance. Byte-length-preserving
    // (all single-byte ASCII), so cluster `byte_offset`s remain
    // valid against `segment.text`.
    let normalized_storage: Option<String> =
        normalize_collapsible_whitespace(after_transform, segment.style.white_space);
    let slice: &str = normalized_storage.as_deref().unwrap_or(after_transform);
    let clusters =
        shape_with_fallback_chain(segment, slice, start, direction, &chain, font_provider);
    (clusters, primary_handle)
}

/// Pre-normalise collapsible whitespace (`\n`, `\r`, `\t`) to U+0020
/// SPACE for shaping when the active `white-space` mode collapses both
/// newlines and consecutive spaces.
///
/// Returns `Some(new)` when any character changed; `None` lets the
/// caller stay on the original slice (zero-allocation fast path).
pub(super) fn normalize_collapsible_whitespace(
    input: &str,
    white_space: otisk_style::computed::style::WhiteSpaceValue,
) -> Option<String> {
    if white_space.preserves_newlines() || white_space.preserves_spaces() {
        return None;
    }
    if !input.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\t')) {
        return None;
    }
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\n' | '\r' | '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Issue 342 — locale-aware `text-transform` (pre-shape flatten pass).
// ---------------------------------------------------------------------------

/// Cross-segment casing context for the Issue 342 `text-transform`
/// flatten pass. Threaded across `Box::Text` boundaries in document
/// order so `capitalize` doesn't re-capitalize mid-word at an inline
/// element boundary (`he<b>llo</b>` → `Hello`, not `HeLlo`) and the
/// Greek Final_Sigma "preceded by a cased letter" condition sees the
/// previous run (`ΟΔΟ<b>Σ</b>` → `οδο` + `ς`).
#[derive(Clone, Copy, Debug)]
struct CaseContext {
    /// `capitalize` word-boundary tracker. A "word" begins after any
    /// non-alphanumeric character (the Issue 200 approximation,
    /// retained).
    at_word_start: bool,
    /// Final_Sigma left context: was the last non-case-ignorable
    /// character a cased (approximated: alphabetic) one?
    prev_cased: bool,
}

impl Default for CaseContext {
    fn default() -> Self {
        Self {
            at_word_start: true,
            prev_cased: false,
        }
    }
}

impl CaseContext {
    /// Advance the context over one **source** character. Casing never
    /// changes alphanumeric-ness or case-ignorability, so advancing
    /// over the source text is equivalent to advancing over the
    /// transformed text.
    fn advance(&mut self, c: char) {
        self.at_word_start = !c.is_alphanumeric();
        if !is_case_ignorable_approx(c) {
            self.prev_cased = c.is_alphabetic();
        }
    }

    fn advance_str(&mut self, text: &str) {
        for c in text.chars() {
            self.advance(c);
        }
    }
}

/// Issue 342 — small approximation of Unicode `Case_Ignorable` for the
/// Final_Sigma scan and the cross-run cased-context tracker: word-
/// internal apostrophes / middle dots, the soft hyphen, and the common
/// combining-mark blocks. A full property table would need a Unicode
/// data dependency the issue explicitly rules out; for the Greek
/// final-sigma decision this covers every realistic input (Greek
/// combining diacritics live in U+0300–U+036F).
fn is_case_ignorable_approx(c: char) -> bool {
    matches!(
        c,
        '\'' | '\u{2019}' | '\u{00AD}' | '\u{00B7}' | '\u{0387}'
            | '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Issue 342 — Turkic dotted/dotless-i tailoring applies for Turkish
/// and Azerbaijani (BCP-47 primary subtags `tr` / `az` — the two
/// Prince 16 tailors). Lithuanian dot-above retention is **not**
/// implemented (optional per the issue; documented in STATUS).
fn is_turkic(lang: Option<Lang>) -> bool {
    matches!(lang, Some(Lang::Turkish | Lang::Azerbaijani))
}

/// Final_Sigma right context: does a cased (approximated: alphabetic)
/// character follow within the word, skipping case-ignorables?
fn followed_by_cased(rest: &str) -> bool {
    rest.chars()
        .find(|&c| !is_case_ignorable_approx(c))
        .is_some_and(|c| c.is_alphabetic())
}

/// Full uppercase mapping for one char — Rust's `char::to_uppercase`
/// emits **all** mapped chars (ß → SS, ﬁ → FI), plus the Turkic
/// tailoring `i` → `İ` (U+0130). `ı` → `I` already falls out of the
/// default tables.
fn push_uppercase(c: char, turkic: bool, out: &mut String) {
    if turkic && c == 'i' {
        out.push('\u{0130}');
        return;
    }
    for u in c.to_uppercase() {
        out.push(u);
    }
}

/// Full lowercase mapping for one char. Turkic tailoring: `I` → `ı`
/// (U+0131) and `İ` → plain `i` (the default tables map `İ` to
/// `i` + U+0307 COMBINING DOT ABOVE, which is correct outside tr/az).
/// Greek: `Σ` → `ς` when the SpecialCasing Final_Sigma condition holds
/// over the segment text (`prev_cased` left context + no cased letter
/// in `rest` before the next non-case-ignorable).
fn push_lowercase(c: char, turkic: bool, prev_cased: bool, rest: &str, out: &mut String) {
    if turkic {
        match c {
            'I' => {
                out.push('\u{0131}');
                return;
            }
            '\u{0130}' => {
                out.push('i');
                return;
            }
            _ => {}
        }
    }
    if c == 'Σ' && prev_cased && !followed_by_cased(rest) {
        out.push('ς');
        return;
    }
    for l in c.to_lowercase() {
        out.push(l);
    }
}

/// Titlecase mapping for the word-initial char of `capitalize`. The
/// Unicode titlecase digraphs (Ǆ/ǅ/ǆ, Ǉ/ǈ/ǉ, Ǌ/ǋ/ǌ, Ǳ/ǲ/ǳ) map to
/// their **middle** (titlecase) form — `char::to_uppercase` would
/// produce the all-caps form. Everything else falls back to the full
/// uppercase mapping (incl. the Turkic `i` → `İ` tailoring).
fn push_titlecase(c: char, turkic: bool, out: &mut String) {
    match c {
        '\u{01C4}' | '\u{01C5}' | '\u{01C6}' => out.push('\u{01C5}'), // ǅ
        '\u{01C7}' | '\u{01C8}' | '\u{01C9}' => out.push('\u{01C8}'), // ǈ
        '\u{01CA}' | '\u{01CB}' | '\u{01CC}' => out.push('\u{01CB}'), // ǋ
        '\u{01F1}' | '\u{01F2}' | '\u{01F3}' => out.push('\u{01F2}'), // ǲ
        _ => push_uppercase(c, turkic, out),
    }
}

/// Issue 342 — locale-aware CSS Text 4 §4 `text-transform` over one
/// flattened segment string, applied BEFORE shaping (the pre-342
/// transform ran at shape time under a byte-length guard that silently
/// suppressed every length-changing mapping).
///
/// Returns `None` when the transform leaves the text byte-identical
/// (including `text-transform: none`) — the zero-allocation fast path
/// the WASM-parity baseline keys off. Otherwise returns the new string
/// plus a per-char offset map `(source_byte_offset,
/// transformed_byte_offset)` — one entry per source char boundary plus
/// a final `(source_len, transformed_len)` sentinel — so the caller can
/// remap any byte ranges recorded against the source text (the
/// Issue 49/329 counter placeholder ranges).
///
/// Locale tailoring is keyed off the segment's resolved `lang` only —
/// never the system locale (determinism: native and WASM builds see
/// the same document-supplied language).
fn apply_text_transform(
    input: &str,
    transform: otisk_style::css::property::TextTransformValue,
    lang: Option<Lang>,
    ctx: CaseContext,
) -> Option<(String, Vec<(usize, usize)>)> {
    use otisk_style::css::property::TextTransformValue::*;
    if matches!(transform, None_) {
        return None;
    }
    let turkic = is_turkic(lang);
    let mut ctx = ctx;
    let mut out = String::with_capacity(input.len());
    let mut offsets: Vec<(usize, usize)> = Vec::with_capacity(input.chars().count() + 1);
    let mut changed = false;
    for (i, c) in input.char_indices() {
        offsets.push((i, out.len()));
        let before = out.len();
        match transform {
            None_ => out.push(c),
            Uppercase => push_uppercase(c, turkic, &mut out),
            Lowercase => {
                let rest = &input[i + c.len_utf8()..];
                push_lowercase(c, turkic, ctx.prev_cased, rest, &mut out);
            }
            Capitalize => {
                // CSS Text 4 §4: `capitalize` titlecases the first
                // typographic letter unit of each word and leaves every
                // other character untouched.
                if ctx.at_word_start && c.is_alphabetic() {
                    push_titlecase(c, turkic, &mut out);
                } else {
                    out.push(c);
                }
            }
        }
        changed |= out[before..] != input[i..i + c.len_utf8()];
        ctx.advance(c);
    }
    offsets.push((input.len(), out.len()));
    if changed {
        Some((out, offsets))
    } else {
        None
    }
}

/// Remap a byte offset recorded against the pre-transform segment text
/// onto the transformed text via the offset map returned by
/// [`apply_text_transform`]. Counter placeholder ranges are always
/// char-aligned, so the exact-match arm is the live one; the `Err` arm
/// clamps a (defensively impossible) intra-char offset to the nearest
/// preceding boundary.
fn remap_byte_offset(map: &[(usize, usize)], old: usize) -> usize {
    match map.binary_search_by_key(&old, |&(o, _)| o) {
        Ok(idx) => map[idx].1,
        Err(idx) => map[idx.saturating_sub(1)].1,
    }
}

/// Issue 342 — test-only observable for [`apply_text_transform`].
#[cfg(test)]
pub(crate) fn debug_apply_text_transform(
    input: &str,
    transform: otisk_style::css::property::TextTransformValue,
    lang: Option<Lang>,
) -> Option<(String, Vec<(usize, usize)>)> {
    apply_text_transform(input, transform, lang, CaseContext::default())
}

/// Issue 342 — test-only observable for [`remap_byte_offset`].
#[cfg(test)]
pub(crate) fn debug_remap_byte_offset(map: &[(usize, usize)], old: usize) -> usize {
    remap_byte_offset(map, old)
}

/// Issue 59 — resolve the ordered font fallback chain for a segment's
/// `(family, weight, style)` lookup.
///
/// Routes through [`otisk_text::FontCacheProvider::lookup_chain`]
/// when the provider is a `FontCacheProvider`; for other
/// [`FontProvider`] impls (the legacy `BundledFontProvider`,
/// test stubs) we fall back to the single-handle path via
/// [`FontProvider::lookup`] so the function is always callable.
///
/// We can't downcast through `dyn FontProvider` without `Any`, and
/// adding `Any` to the trait would ripple through every test stub. The
/// chain entry-point is reached only via [`shape_segment_range`] —
/// when the provider is the legacy stub it returns a single handle
/// and the fallback path is a no-op (the stub's bundled face is the
/// only face anyway). The pipeline (`pipeline::render`) always wires
/// in a `FontCacheProvider`, so the multi-face path is exercised on
/// the production code path; only test-only providers take the
/// degenerate single-handle branch.
/// Issue 155 — variation-aware front-door for the segment shaper.
///
/// Threads `axes` (the consolidated OT variation tuple from the
/// segment's computed style — see
/// [`otisk_style::computed::style::ComputedStyle::font_variation_axes`])
/// into the provider's intern key so two segments that share a face
/// but request different `font-variation-settings` resolve to
/// **distinct** [`FontHandle`]s. Each handle then drives its own
/// subset and its own PDF font dict at emit time.
///
/// When `axes` is empty the call collapses to
/// [`FontProvider::lookup_chain`] byte-for-byte — wasm-parity-
/// preserving for the existing 67-fixture baseline.
fn lookup_chain_with_axes(
    font_provider: &dyn FontProvider,
    family: &[AtomString],
    weight: u16,
    style: FontStyle,
    axes: &std::collections::BTreeMap<[u8; 4], f32>,
) -> Vec<FontHandle> {
    font_provider.lookup_chain_with_axes(family, weight, style, axes)
}

/// Issue 59 — shape `slice` (a byte range inside `segment.text`) using
/// `chain[0]`; for every cluster whose glyphs contain a `.notdef`
/// (`glyph_id == 0`), re-shape the cluster's input byte range through
/// the next face in the chain. The walk terminates when either the
/// re-shape produces no `.notdef` glyphs or the chain is exhausted —
/// in the latter case the original `.notdef`-bearing cluster from the
/// primary face is emitted. Reporting of the exhaustion is no longer
/// done here (Issue 371): the pipeline's glyph-collection pass scans
/// the final painted glyph stream and raises one `FontFallbackExhausted`
/// (W0028) diagnostic per distinct `(codepoint, font)` pair.
///
/// `range_start` is the segment-relative byte offset of `slice[0]`
/// (i.e. the `start` argument of [`shape_segment_range`]). It is
/// threaded through so each emitted [`Cluster::byte_offset`] points
/// at the segment's source text (not the local slice), preserving
/// the `byte_offset` contract every downstream consumer relies on.
fn shape_with_fallback_chain(
    segment: &InlineSegment,
    slice: &str,
    range_start: usize,
    direction: rustybuzz::Direction,
    chain: &[FontHandle],
    font_provider: &dyn FontProvider,
) -> Vec<Cluster> {
    // Empty slice / empty chain — match the pre-Issue-59 fast path.
    if chain.is_empty() || slice.is_empty() {
        return Vec::new();
    }
    let primary = chain[0];
    let mut clusters = shape_slice_with_face(
        segment,
        slice,
        range_start,
        direction,
        primary,
        font_provider,
    );
    // Issue 59 — walk the chain. For each cluster whose glyph stream
    // contains a `.notdef` (glyph_id == 0), re-shape that cluster's
    // source byte range through `chain[i+1]`. The replacement
    // re-shape may produce N clusters where the original had one — we
    // splice them in place, preserving the surrounding clusters'
    // ordering. Multi-cluster substitutions retain their relative
    // byte_offsets; cluster X positions are reset (callers will
    // stitch them back into a paragraph stream anyway).
    for &fallback in chain.iter().skip(1) {
        if !clusters.iter().any(cluster_has_notdef) {
            break;
        }
        clusters = reshape_notdef_clusters(
            segment,
            slice,
            range_start,
            direction,
            &clusters,
            fallback,
            font_provider,
        );
    }
    // Issue 371 — fallback exhaustion is no longer reported here. The
    // exhausted clusters keep their `.notdef` (GID 0) glyphs and the
    // PDF emit pass paints them as tofu; the pipeline's glyph-collection
    // pass (`pipeline::collect_fallback_exhausted_diagnostics`) scans
    // the *final* painted glyph stream for surviving `.notdef`-on-
    // visible-codepoint glyphs and raises one `FontFallbackExhausted`
    // (W0028) diagnostic per distinct `(codepoint, font)` pair. Pushing
    // it from the final stream — not from this shaping loop — means the
    // diagnostic reflects exactly what the reader will see (a cluster
    // that exhausts the chain here but is later dropped by line breaking
    // or page overflow correctly produces no warning) and keeps this
    // hot inner loop allocation-free. See Issue 59 / Issue 371.
    clusters
}

/// `true` when any glyph in `cluster.glyphs` has `glyph_id == 0`
/// (the TrueType `.notdef` sentinel) AND the cluster's source
/// codepoint is one we expect a visible glyph for.
///
/// Whitespace + control codepoints (`\n`, `\t`, `\u{200B}`
/// zero-width-space, etc.) legitimately shape as `.notdef` on every
/// font in the chain — fonts don't carry glyphs for them. Treating
/// them as "missing glyph" would trigger the fallback re-shape loop
/// for every newline / tab in author markup, which **(a)** wastes
/// shape cycles and **(b)** can shift the emitted byte stream
/// because the re-shaped cluster (notdef-on-Hebrew → notdef-on-Arabic
/// → notdef-on-Latin) carries a different advance / cluster
/// alignment than the original Latin-shaped notdef. Skipping these
/// codepoints is the load-bearing fix for the WASM-parity baseline
/// invariant: ASCII paragraphs whose only `.notdef` glyphs sit on
/// newlines / tabs reproduce the pre-Issue-59 byte stream exactly.
///
/// Re-shaping at the cluster level is the smallest granularity
/// HarfBuzz exposes via `info.cluster`; a single-glyph `.notdef` and
/// a multi-glyph cluster that *happens* to contain one are treated
/// identically — the whole cluster's source byte range is re-shaped
/// through the next face. Acceptable for Phase 3 because a partially-
/// shaped cluster against a script-specific face is rare in author
/// content.
fn cluster_has_notdef(c: &Cluster) -> bool {
    if !c.glyphs.iter().any(|g| g.glyph_id == 0) {
        return false;
    }
    // The cluster's first glyph carries the source codepoint
    // (rustybuzz only sets `info.cluster` on the leading glyph; we
    // mirror that on the first GlyphFragment). Whitespace +
    // C0/C1 control characters do not warrant a fallback re-shape.
    let codepoint = c.glyphs.first().and_then(|g| g.codepoint);
    if let Some(cp) = codepoint {
        if is_expected_notdef_codepoint(cp) {
            return false;
        }
    }
    true
}

/// Codepoints that are expected to render as `.notdef` on every face
/// and therefore must NOT trigger the fallback re-shape pass. The
/// list mirrors HarfBuzz's "default-ignorable" set narrowed to what
/// the engine actually emits — Unicode whitespace + the C0 / C1
/// control planes plus a handful of zero-width markers.
///
/// Issue 371 — also the single source of truth for the
/// `FontFallbackExhausted` (W0028) diagnostic's whitespace exemption:
/// the pipeline's tofu scanner re-uses this exact predicate so a
/// `.notdef`-on-newline glyph (which legitimately shapes as GID 0 on
/// every face) never raises the diagnostic.
#[must_use]
pub fn is_expected_notdef_codepoint(cp: u32) -> bool {
    // C0 controls (0x00–0x1F) + DEL (0x7F) + C1 controls (0x80–0x9F).
    if cp <= 0x1F || (0x7F..=0x9F).contains(&cp) {
        return true;
    }
    // Bog-standard Unicode whitespace — char::is_whitespace covers
    // the ASCII space (already shaped by every face's space glyph),
    // U+00A0 NBSP (also routinely present), the rest of the
    // Unicode Whitespace set (line/paragraph separators, NEL, etc.).
    if let Some(c) = char::from_u32(cp) {
        if c.is_whitespace() {
            return true;
        }
    }
    // Zero-width / formatting markers that HarfBuzz treats as
    // default-ignorable.
    matches!(
        cp,
        0x200B // zero-width space
        | 0x200C // ZWNJ
        | 0x200D // ZWJ
        | 0x200E // LRM
        | 0x200F // RLM
        | 0x202A..=0x202E // bidi overrides
        | 0x2060 // word joiner
        | 0x2066..=0x2069 // isolate controls
        | 0xFEFF, // BOM / ZWNBSP
    )
}

/// Re-shape every cluster in `clusters` that carries a `.notdef`
/// against `fallback_handle`. Clusters with no `.notdef` glyph are
/// emitted verbatim; replaced clusters' source byte ranges are
/// shaped through `fallback_handle` and their resulting clusters
/// spliced in.
///
/// Cluster X positions are reset locally per re-shape — the caller
/// (paragraph stitcher in [`measure_inline_block_with_links`]) does
/// not rely on `cluster_x`; it consumes `Cluster::width` and
/// `Cluster::glyphs[].x` (per-cluster local origins). Whitespace
/// clusters that re-shape do not change their `is_space` flag (the
/// underlying byte is still ASCII space).
fn reshape_notdef_clusters(
    segment: &InlineSegment,
    slice: &str,
    range_start: usize,
    direction: rustybuzz::Direction,
    clusters: &[Cluster],
    fallback_handle: FontHandle,
    font_provider: &dyn FontProvider,
) -> Vec<Cluster> {
    // Phase 3 audit FU3.4 — derive each cluster's exclusive byte_end
    // in a *direction-aware* fashion. rustybuzz emits clusters in
    // **visual** order, so for an RTL run `clusters[i].byte_offset`
    // monotonically *decreases* with `i` (the rightmost cluster
    // corresponds to the last logical codepoint). The pre-fix logic
    // computed `cluster_end = clusters[i + 1].byte_offset` for every
    // cluster, which for RTL is *smaller* than `cluster_start` →
    // every interior RTL cluster fell into the defensive branch and
    // its `.notdef` glyph was emitted verbatim, while the *last*
    // visual cluster (`i = clusters.len() - 1`, leftmost glyph) had
    // no successor and re-shaped the **whole** RTL slice. That double
    // path produced the `bidi_mixed` golden's "Arabic rendered twice
    // sandwiched between two tofu runs" pattern (Issue 67).
    //
    // The fix: for RTL, a cluster's `[start, end)` is bounded by the
    // *previous* visual cluster's `byte_offset` (the one that owns
    // the codepoints *after* this cluster in logical order). For LTR
    // the original "next visual cluster's byte_offset" logic is
    // correct (visual order == logical order).
    let is_rtl = matches!(direction, rustybuzz::Direction::RightToLeft);
    let mut out: Vec<Cluster> = Vec::with_capacity(clusters.len());
    for (idx, c) in clusters.iter().enumerate() {
        if !cluster_has_notdef(c) {
            out.push(c.clone());
            continue;
        }
        let cluster_start = c
            .byte_offset
            .map(|o| o.saturating_sub(range_start))
            .unwrap_or(0);
        let cluster_end = if is_rtl {
            // Previous-in-visual-order cluster carries the byte_offset
            // of the codepoint that follows *this* cluster in logical
            // order. For the rightmost / first-visual-cluster
            // (`idx == 0`) there is no predecessor — that cluster
            // extends to the slice end.
            if idx == 0 {
                slice.len()
            } else {
                clusters[idx - 1]
                    .byte_offset
                    .map(|o| o.saturating_sub(range_start))
                    .unwrap_or(slice.len())
            }
        } else {
            clusters
                .get(idx + 1)
                .and_then(|nxt| nxt.byte_offset.map(|o| o.saturating_sub(range_start)))
                .unwrap_or(slice.len())
        };
        if cluster_end <= cluster_start || cluster_end > slice.len() {
            // Defensive — keep the original on a malformed range.
            out.push(c.clone());
            continue;
        }
        let sub_slice = &slice[cluster_start..cluster_end];
        if font_provider.passes_over(fallback_handle, sub_slice) {
            out.push(c.clone());
            continue;
        }
        let sub_range_start = range_start + cluster_start;
        let reshaped = shape_slice_with_face(
            segment,
            sub_slice,
            sub_range_start,
            direction,
            fallback_handle,
            font_provider,
        );
        if reshaped.is_empty() {
            out.push(c.clone());
            continue;
        }
        // Splice the reshaped clusters in. They carry their own
        // local X positions; downstream stitching only consumes
        // `width` + per-glyph `x` so the splice is positionally
        // correct.
        out.extend(reshaped);
    }
    out
}

/// Issue 325 — the `opsz` axis range of `face`, if it carries one.
/// `(min, max)` in the axis's own units (points, per the OpenType
/// `opsz` registration). `None` for any face without an `opsz` axis
/// (every bundled + example font today).
fn opsz_axis_range(face: &ttf_parser::Face<'_>) -> Option<(f32, f32)> {
    face.variation_axes()
        .into_iter()
        .find(|a| a.tag.to_bytes() == *b"opsz")
        .map(|a| (a.min_value, a.max_value))
}

/// Issue 325 — CSS Fonts 4 §3.5 `font-optical-sizing`. The cascaded
/// [`otisk_style::computed::style::ComputedStyle::font_variation_axes`]
/// tuple, plus an automatic `opsz` coordinate when **all** of:
///
/// * `font-optical-sizing: auto` (the initial value), and
/// * the resolved `face` actually carries an `opsz` axis, and
/// * the author has not already pinned `opsz` via
///   `font-variation-settings` (an explicit `opsz` always wins).
///
/// The auto value is the used `font-size` **in points** (the engine's
/// `font_size` is already pt), clamped to the axis's declared range —
/// so large text picks the font's display-optimised instance and small
/// text its text-optimised one without any author CSS.
///
/// Faces with no `opsz` axis return the cascaded tuple **unchanged**,
/// so output is byte-identical to pre-Issue-325 for every existing
/// document (the wasm-parity baseline keys off this). This helper is
/// the single source of truth consulted by both the variation-aware
/// font-handle lookup (so the embedded subset is instanced at the same
/// `opsz`) and the shape-time `set_variations` call.
fn effective_variation_axes(
    style: &otisk_style::computed::style::ComputedStyle,
    face: &ttf_parser::Face<'_>,
) -> std::collections::BTreeMap<[u8; 4], f32> {
    use otisk_style::css::property::FontOpticalSizingValue;
    let mut axes = style.font_variation_axes.clone();
    if style.font_optical_sizing == FontOpticalSizingValue::Auto && !axes.contains_key(b"opsz") {
        if let Some((min, max)) = opsz_axis_range(face) {
            axes.insert(*b"opsz", style.font_size.clamp(min, max));
        }
    }
    axes
}

/// Issue 59 — shape one byte slice with one concrete face. Mirrors the
/// pre-Issue-59 shape body verbatim (same rustybuzz `Face::from_slice`,
/// same script hint, same feature list, same cluster aggregation
/// rules), parameterised on `face_handle`. Called twice in the
/// primary path: once for the chain's primary face, and once per
/// fallback face that still has `.notdef` clusters to absorb.
fn shape_slice_with_face(
    segment: &InlineSegment,
    slice: &str,
    range_start: usize,
    direction: rustybuzz::Direction,
    face_handle: FontHandle,
    font_provider: &dyn FontProvider,
) -> Vec<Cluster> {
    if slice.is_empty() {
        return Vec::new();
    }
    let face_wrapper = font_provider.face(face_handle);
    // Issue 325 — `effective_variation_axes` folds in the auto `opsz`
    // coordinate (font-size → optical size) when the face carries an
    // `opsz` axis and `font-optical-sizing: auto`. For every face without
    // an `opsz` axis (and no author `font-variation-settings`) this is
    // empty, which is the common case — including the entire wasm-parity
    // baseline, which never declares variations.
    let eff_axes = effective_variation_axes(&segment.style, &face_wrapper.face);
    let upem = f32::from(face_wrapper.face.units_per_em());
    let scale = segment.style.font_size / upem;

    let script = pick_rustybuzz_script(slice, direction);
    let features: Vec<rustybuzz::Feature> = build_feature_pairs(&segment.style, script)
        .into_iter()
        .map(|(tag, value)| rustybuzz::Feature::new(ttf_parser::Tag::from_bytes(&tag), value, ..))
        .collect();

    // Shape with the resolved face.
    //
    // Variation-free runs (the common path) reuse the per-`FontFace`
    // cached `rustybuzz::Face`, which is parsed once and shared read-only
    // — this collapses the thousands of `Face::from_slice` re-parses the
    // old code did (once per text run against the same handful of faces)
    // to one parse per face. Output is byte-identical to the previous path
    // here: with no variations there was no `set_variations` call, so the
    // freshly-parsed face and the cached face are the same default-coord
    // face, and `rustybuzz::shape` is a pure function of `(&face,
    // features, buffer)`.
    //
    // Variable runs (Issue 155) need `set_variations`, which mutates the
    // face, so they parse a fresh, owned, mutable face — the shared cached
    // face is never observed with non-default coordinates.
    //
    // Robustness: a `None` here means rustybuzz rejected the
    // (attacker-controllable `@font-face`) bytes. Degrade gracefully —
    // skip shaping this run — rather than panic and abort the render.
    let glyph_buf = if eff_axes.is_empty() {
        let Some(shaped) = face_wrapper.shape(slice, direction, script, features) else {
            return Vec::new();
        };
        shaped
    } else {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(slice);
        buf.set_direction(direction);
        buf.set_script(script);
        // Issue 375 — re-open the SAME collection face the loader
        // selected (`face_index` is 0 for standalone fonts, byte-identical
        // to the pre-375 path).
        let Some(mut rb_face) =
            rustybuzz::Face::from_slice(&face_wrapper.bytes, face_wrapper.face_index())
        else {
            return Vec::new();
        };
        let variations: Vec<rustybuzz::Variation> = eff_axes
            .iter()
            .map(|(tag, value)| rustybuzz::Variation {
                tag: rustybuzz::ttf_parser::Tag::from_bytes(tag),
                value: *value,
            })
            .collect();
        rb_face.set_variations(&variations);
        rustybuzz::shape(&rb_face, &features, buf)
    };

    let infos = glyph_buf.glyph_infos();
    let positions = glyph_buf.glyph_positions();

    // Issue 92 — resolve the segment's `vertical-align` declaration
    // into a literal point shift to stamp onto every emitted
    // [`GlyphFragment::baseline_shift_pt`]. The default (`Baseline`)
    // resolves to `0.0`, leaving the glyph stream bit-identical to
    // pre-Issue-92 — the WASM-parity baseline keys off this fast path.
    // Issue 338 — `sub` / `super` / `middle` / `text-top` /
    // `text-bottom` consult the metrics of the face actually shaping
    // this slice (so fallback-face runs shift by their own metrics)
    // plus, for the three parent-relative keywords, the segment's
    // pre-resolved [`VaParentMetrics`].
    let baseline_shift_pt = resolve_vertical_align_shift_pt(
        &segment.style,
        segment.va_parent,
        face_wrapper,
        font_provider,
    );

    let mut clusters: Vec<Cluster> = Vec::new();
    let mut current_cluster: Option<u32> = None;
    let mut cluster_x = 0.0_f32;

    for (info, pos) in infos.iter().zip(positions.iter()) {
        #[allow(clippy::cast_precision_loss)]
        let advance = pos.x_advance as f32 * scale;
        // Issue 362 — GPOS placement offsets (mark attachment, cursive
        // attachment, sups/subs single adjustments). Paint-time deltas
        // per HarfBuzz semantics: they never move the pen, so they stay
        // out of `advance` / `cluster_x` / `Cluster::width` and are
        // applied at PDF emit only. rustybuzz `y_offset` is +up — the
        // same convention as `baseline_shift_pt` at emit.
        #[allow(clippy::cast_precision_loss)]
        let gpos_x_offset_pt = pos.x_offset as f32 * scale;
        #[allow(clippy::cast_precision_loss)]
        let gpos_y_offset_pt = pos.y_offset as f32 * scale;
        let is_new_cluster = Some(info.cluster) != current_cluster;
        let cluster_byte = info.cluster as usize;
        let segment_relative = range_start + cluster_byte;
        let codepoint = if is_new_cluster {
            slice
                .get(cluster_byte..)
                .and_then(|s| s.chars().next())
                .map(|c| c as u32)
        } else {
            None
        };
        // Issue 418 — carry the full tag (kind + declared style +
        // placeholder offset) instead of the bare kind, so the
        // post-layout substitution renders the declared counter style
        // (closes DEVIATIONS Issue 49.1) and can group the multi-digit
        // honest-reservation run into one substitution (the Issue 344
        // mechanism, ported from `target_counter`).
        let page_counter = segment
            .page_counter_refs
            .iter()
            .find(|r| segment_relative >= r.byte_start && segment_relative < r.byte_end)
            .map(|r| otisk_style::css::property::PageCounterTag {
                kind: r.kind,
                style: r.style,
                placeholder_offset: segment_relative - r.byte_start,
            });
        // Issue 329 — tag a glyph whose cluster falls inside a
        // `target-counter()` placeholder range so the post-layout
        // folio substitution pass can resolve it. Issue 344 — the
        // placeholder is a multi-digit `'0'` run, so the tag also
        // records the cluster's byte offset within the range; the
        // substitution pass uses the strictly-increasing offsets to
        // group one placeholder's glyphs into a single run.
        let target_counter = segment
            .target_counter_refs
            .iter()
            .find(|r| segment_relative >= r.byte_start && segment_relative < r.byte_end)
            .map(|r| otisk_style::css::property::TargetCounterTag {
                target_id: r.target_id.clone(),
                style: r.style,
                placeholder_offset: segment_relative - r.byte_start,
            });
        // Issue 377 — tag a glyph whose cluster falls inside a
        // `leader()` placeholder range so the line-placement loop can
        // recognise it (and force its cluster to a non-collapsing box —
        // see the `is_space` override below). Mirrors `target_counter`.
        let leader = segment
            .leader_refs
            .iter()
            .find(|r| segment_relative >= r.byte_start && segment_relative < r.byte_end)
            .map(|r| otisk_style::css::property::LeaderTag {
                pattern: r.pattern.clone(),
                min_width: r.min_width,
            });
        let placed = GlyphFragment {
            x: cluster_x,
            glyph_id: info.glyph_id,
            advance,
            font_handle: face_handle,
            // Issue 96 — the typed `Color` flows through the inline pipeline.
            color: segment.style.color.clone(),
            font_size_pt: segment.style.font_size,
            codepoint,
            // Issue 281 — populated post-loop once cluster byte ranges are
            // known. Default empty preserves the pre-Issue-281 emit for every
            // non-ligature glyph.
            additional_codepoints: Vec::new(),
            page_counter,
            target_counter,
            link_box: segment.link_box,
            baseline_shift_pt,
            y_offset_pt: 0.0,
            text_decoration: segment.style.text_decoration,
            // Issue 206 — propagate the three sub-field overrides onto
            // every glyph. `None`-valued color/thickness preserve the
            // pre-Issue-206 emit defaults; `Solid` style does too.
            text_decoration_color: segment.style.text_decoration_color.clone(),
            text_decoration_style: segment.style.text_decoration_style,
            text_decoration_thickness: segment.style.text_decoration_thickness,
            // Issue 227 — propagate the `text-underline-offset` so the
            // PDF emitter can place the underline stroke at the
            // declared distance from the baseline.
            text_underline_offset: segment.style.text_underline_offset,
            // Issue 330 — author-typed glyphs are never the synthesized
            // break hyphen; only the line-placement loop's hyphen-
            // template path sets this.
            is_break_hyphen: false,
            // Issue 331 — author-typed glyphs are never the synthesized
            // inter-word space; only the line-placement loop's glue-
            // emit path sets this.
            is_word_space: false,
            // Issue 362 — GPOS paint-time placement offsets, scaled to
            // points above. Zero for every glyph without GPOS
            // attachment (the WASM-parity baseline path).
            gpos_x_offset_pt,
            gpos_y_offset_pt,
            // Issue 377 — leader placeholder tag (see above). `None`
            // for every author glyph (the WASM-parity baseline path).
            leader,
        };

        if !is_new_cluster {
            if let Some(last) = clusters.last_mut() {
                last.glyphs.push(placed);
                last.width += advance;
            }
            cluster_x += advance;
        } else {
            current_cluster = Some(info.cluster);
            cluster_x = advance;
            // Phase 3 audit FU3.3 — treat *every* Unicode whitespace
            // codepoint (and the C0 / C1 control planes) as a "space"
            // cluster, not just the ASCII space (`0x20`). The pre-fix
            // path only matched `b' '` and therefore left embedded
            // `\n` / `\t` / NBSP / etc. clusters flagged
            // `is_space: false`. K-P then turned each such cluster into
            // an `Item::Box`; the cluster's glyph was the font's
            // `.notdef` (gid 0, because none of our faces carry a
            // glyph for an unprintable whitespace codepoint) so the
            // PDF content stream emitted a tofu rectangle at every
            // line break of multi-line HTML source — visible at the
            // end of every wrapped line in the `float_wrap` golden
            // (Issue 66) and at three line ends of the `text_only`
            // baseline. Treating these clusters as Glue means K-P
            // collapses them with the surrounding ASCII spaces (the
            // CSS Text "white-space: normal" reduction is degenerate
            // here: every run is a single Glue item) and the offending
            // tofu glyph never reaches the emit pass.
            // Issue 377 — a `leader()` placeholder is a literal space,
            // but it must NOT collapse into the surrounding word glue:
            // the line-placement loop needs a stable, addressable item
            // to anchor the dot-fill at. Force its cluster to a
            // non-space `Item::Box` (the placeholder glyph paints
            // nothing — the loop replaces it with the leader fill).
            let is_space = placed.leader.is_none()
                && codepoint
                    .and_then(char::from_u32)
                    .map(|c| c.is_whitespace())
                    .unwrap_or(false);
            clusters.push(Cluster {
                // Issue 96 — `GlyphFragment` is no longer `Copy` because
                // `color: Color` may carry a heap-allocated `Named` variant.
                glyphs: vec![GlyphFragment {
                    x: 0.0,
                    ..placed.clone()
                }],
                width: advance,
                is_space,
                byte_offset: Some(segment_relative),
            });
        }
    }

    // Issue 281 — populate `additional_codepoints` on the first glyph of
    // each cluster whose source byte range covers more than one codepoint
    // (i.e. an OpenType ligature: rustybuzz emitted ONE output glyph for
    // N input codepoints, all sharing one `info.cluster`). The PDF
    // emitter consumes these in `pdf::content::collect_used_glyphs` to
    // build a multi-codepoint ToUnicode CMap entry (the `bfchar` array
    // form `<XXXX> <0066006C>` from PDF 32000-1 §9.10.3). Without this
    // pass `pdftotext` recovers only the cluster's first codepoint
    // (`A5 fyer` instead of `A5 flyer` from a `fl`-ligature run).
    //
    // The pass uses the cluster byte offsets we already record: sort
    // them to find each cluster's source byte range, then decode any
    // codepoints AFTER the first in that range and stash them on the
    // cluster's first glyph. Direction-agnostic — RTL clusters appear
    // in visual order in `clusters` but their `byte_offset`s still index
    // into the same logical source slice, so the sorted boundaries are
    // correct for both directions.
    //
    // Single-codepoint clusters (the overwhelming majority on Latin-1
    // text without ligature substitutions) leave `additional_codepoints`
    // empty — the WASM-parity baseline keys off this default for every
    // fixture whose shaped text never triggers a GSUB ligature.
    if !clusters.is_empty() {
        // Collect sorted unique byte offsets — the boundaries between
        // logically-adjacent clusters in the source slice.
        let mut starts: Vec<usize> = clusters.iter().filter_map(|c| c.byte_offset).collect();
        // Account for range_start: byte_offset is segment-relative
        // (range_start + cluster_byte), and `slice` starts at
        // range_start. Translate back to slice-local offsets.
        starts
            .iter_mut()
            .for_each(|s| *s = s.saturating_sub(range_start));
        starts.sort_unstable();
        starts.dedup();
        for cluster in clusters.iter_mut() {
            let Some(seg_rel) = cluster.byte_offset else {
                continue;
            };
            let local = seg_rel.saturating_sub(range_start);
            // Find the next boundary after this cluster's start. If
            // none, the cluster runs to slice end.
            let end = starts
                .iter()
                .copied()
                .find(|&s| s > local)
                .unwrap_or(slice.len());
            let Some(range) = slice.get(local..end) else {
                continue;
            };
            let mut chars = range.chars();
            let _ = chars.next(); // First codepoint already in `codepoint`.
            let extras: Vec<u32> = chars.map(|c| c as u32).collect();
            if !extras.is_empty() {
                if let Some(first) = cluster.glyphs.first_mut() {
                    first.additional_codepoints = extras;
                }
            }
        }
    }

    // Issue 214 — apply CSS Text 4 §13 `tab-size`. Only takes effect
    // when the segment's `white-space` preserves whitespace
    // (`pre`, `pre-wrap`, `pre-line`); under `normal` / `nowrap` the
    // tab collapses into the surrounding whitespace run (see
    // `build_items_*`) and the cluster's resolved width is never
    // observed. Replace each U+0009 cluster's `.notdef` glyph with
    // the face's space glyph, widen the cluster's advance to the
    // resolved tab width, and shift every following cluster's
    // glyph x positions by the same delta so subsequent boxes /
    // glyphs stay positionally aligned.
    if segment.style.white_space.preserves_spaces()
        || segment.style.white_space.preserves_newlines()
    {
        let tab_width_pt = resolve_tab_size_pt(segment, &face_wrapper.face, upem);
        if let Some(tab_w) = tab_width_pt {
            let space_gid = face_wrapper
                .face
                .glyph_index(' ')
                .map(|g| u32::from(g.0))
                .unwrap_or(0);
            let mut accumulated_shift = 0.0_f32;
            for cluster in clusters.iter_mut() {
                if accumulated_shift != 0.0 {
                    for g in cluster.glyphs.iter_mut() {
                        g.x += accumulated_shift;
                    }
                }
                let is_tab = cluster.glyphs.first().and_then(|g| g.codepoint) == Some(0x09);
                if is_tab {
                    let old_w = cluster.width;
                    let delta = tab_w - old_w;
                    cluster.width = tab_w;
                    if let Some(first) = cluster.glyphs.first_mut() {
                        first.glyph_id = space_gid;
                        first.advance = tab_w;
                    }
                    accumulated_shift += delta;
                }
            }
        }
    }

    // Issue 198 — apply CSS Text 4 §6.4 `letter-spacing`. The shaped
    // cluster widths come from rustybuzz's natural advances; we add
    // the cascaded `letter_spacing` between every pair of adjacent
    // clusters by widening each cluster's slot (except the last) and
    // shifting subsequent clusters' glyph x positions by the running
    // accumulator. Zero letter-spacing short-circuits to a byte-
    // identical glyph stream — the WASM-parity baseline keys off
    // that fast path.
    let ls = segment.style.letter_spacing;
    let ws = segment.style.word_spacing;
    if (ls.abs() > 1e-6 || ws.abs() > 1e-6) && !clusters.is_empty() {
        // Issue 201 — fold word-spacing into the letter-spacing pass.
        // Per CSS Text 4 §6.3, word-spacing adds extra advance to the
        // advance of word-separator clusters; we widen each
        // space-cluster's width by `ws` (which propagates through
        // the running shift accumulator below).
        let mut accumulated_shift = 0.0_f32;
        let n_clusters = clusters.len();
        for (i, cluster) in clusters.iter_mut().enumerate() {
            if i > 0 {
                for g in cluster.glyphs.iter_mut() {
                    g.x += accumulated_shift;
                }
            }
            // Each cluster widens by `ls` (between every pair) +
            // `ws` if it's a word separator. The last cluster
            // doesn't get the trailing `ls` (no following cluster
            // to push), but a trailing space cluster STILL widens by
            // `ws` — `word-spacing` is on the space itself.
            let widen_ls = if i < n_clusters - 1 { ls } else { 0.0 };
            let widen_ws = if cluster.is_space { ws } else { 0.0 };
            let widen = widen_ls + widen_ws;
            cluster.width += widen;
            accumulated_shift += widen;
        }
    }

    clusters
}

/// Issue 214 — resolve a segment's [`TabSizeValue`] to a literal pt
/// width using the face's space-glyph advance for the `Number(n)`
/// arm (CSS Text 4 §13: `<number>` is `n × space-advance`). A
/// `Length` arrives in `pt`, resolved by the compute pass. Returns
/// `None` for the initial value (`8 × space-advance`) when the face has
/// no `' '` glyph, leaving the cluster's pre-Issue-214 width intact
/// for any degenerate face.
fn resolve_tab_size_pt(
    segment: &InlineSegment,
    face: &ttf_parser::Face<'_>,
    upem: f32,
) -> Option<f32> {
    use otisk_style::css::property::TabSizeValue;
    match segment.style.tab_size {
        TabSizeValue::Number(n) => {
            let gid = face.glyph_index(' ')?;
            let adv = face.glyph_hor_advance(gid)?;
            let space_pt = f32::from(adv) * segment.style.font_size / upem;
            Some(n.max(0.0) * space_pt)
        }
        TabSizeValue::Length(len) => Some(len.value.max(0.0)),
    }
}

/// Issue 58 / Issue 83 — set of OpenType feature tags the engine
/// recognises. Tags outside this list parse and forward to rustybuzz
/// verbatim (rustybuzz handles every OT tag opaquely); the warning
/// helps authors notice typos and tells them which features the
/// hermetic test font is known to carry.
///
/// Issue 83 (Phase 4) widened the original Issue-58 list of eight
/// "common toggles" with the full OpenType stylistic-set (`ss01..ss20`,
/// 20 tags) and character-variant (`cv01..cv99`, 99 tags) families —
/// 119 new tags. These are needed by modern fonts that expose alternate
/// glyphs (Inter's alternate `a`/`g`, JetBrains Mono's alternate
/// characters, etc.) via the CSS Fonts 4 `font-variant-alternates`
/// surface. DEVIATIONS 58.2 tracks the full inventory.
const KNOWN_FEATURE_TAGS: &[[u8; 4]] = &{
    // Eight Issue-58 toggles + 20 stylistic sets (`ss01..ss20`) + 99
    // character variants (`cv01..cv99`) = 127 tags.
    let mut out: [[u8; 4]; 127] = [[0u8; 4]; 127];
    let issue_58: [[u8; 4]; 8] = [
        *b"liga", *b"dlig", *b"smcp", *b"kern", *b"clig", *b"hlig", *b"calt", *b"locl",
    ];
    let mut i = 0;
    while i < 8 {
        out[i] = issue_58[i];
        i += 1;
    }
    // `ss01..ss20` — slot indices 8..28.
    let mut n: u8 = 1;
    while n <= 20 {
        out[8 + (n as usize - 1)] = [b's', b's', b'0' + n / 10, b'0' + n % 10];
        n += 1;
    }
    // `cv01..cv99` — slot indices 28..127.
    let mut m: u8 = 1;
    while m <= 99 {
        out[28 + (m as usize - 1)] = [b'c', b'v', b'0' + m / 10, b'0' + m % 10];
        m += 1;
    }
    out
};

/// One-shot warning bus — emits an `eprintln!` the first time the
/// engine sees an unrecognised feature tag. We don't carry per-tag
/// state because the diagnostic surface (Issue 26) is the right place
/// for that; this is just a developer-facing nudge so a typo doesn't
/// silently no-op.
fn warn_unknown_feature_tag(tag: [u8; 4]) {
    use std::sync::Mutex;
    use std::sync::OnceLock;
    static SEEN: OnceLock<Mutex<std::collections::BTreeSet<[u8; 4]>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()));
    let mut guard = seen.lock().expect("font-feature warning mutex");
    if guard.insert(tag) {
        eprintln!(
            "otisk: forwarding unrecognised font-feature tag '{}' to rustybuzz verbatim \
             (Phase 3 ships {} as toggles; other tags are out of v1 scope — \
             DEVIATIONS 58.2).",
            tag.iter().map(|&b| b as char).collect::<String>(),
            KNOWN_FEATURE_TAGS
                .iter()
                .map(|t| t.iter().map(|&b| b as char).collect::<String>())
                .collect::<Vec<_>>()
                .join(" / "),
        );
    }
}

/// Issue 345 — the optional-ligature feature tags auto-disabled when
/// `letter-spacing` is non-zero (CSS Text 3 §8.1). This is exactly the
/// set `font-variant-ligatures: none` lowers to (CSS Fonts 4 §4.5):
/// standard (`liga`), contextual (`clig`), discretionary (`dlig`),
/// historical (`hlig`) ligatures plus contextual alternates (`calt`).
/// `dlig` / `hlig` are opt-in features, but an author who enabled them
/// *without* also opting in under tracking gets the same broken
/// "ligature glyph letter-spaced as one unit" artefact, so the
/// auto-disable covers them too — re-opting-in via
/// `font-variant-ligatures` / `font-feature-settings` still wins (see
/// [`build_feature_pairs`]). Deliberately absent: `kern` (kerning composes
/// with tracking) and every *required* shaping feature (`rlig`, Arabic
/// joining forms, Indic basic forms — rustybuzz's script shapers keep
/// those regardless; see [`build_feature_pairs`]).
const LS_DISABLED_LIGATURE_TAGS: &[[u8; 4]] = &[*b"liga", *b"clig", *b"dlig", *b"hlig", *b"calt"];

/// Translate a style's resolved `font-feature-settings` list (Issue 58),
/// `font-variant-alternates` list (Issue 83), `font-variant-*`
/// longhands, `font-kerning` and `letter-spacing` into the ordered
/// `(tag, value)` pairs the shape pass forwards to rustybuzz, one
/// [`rustybuzz::Feature`] per pair over the whole buffer (`..` range,
/// global feature application). The pairs are returned instead of
/// `Feature` values because `Feature` exposes no tag or value accessor,
/// so the feature tests can inspect this exact output. The output order
/// matches the input order; both source lists are already sorted by tag
/// at the parser layer for stable cascade keys.
///
/// CSS Fonts 4 §6.2 spells out the relative precedence:
/// `font-feature-settings` declarations are an author-final override of
/// the higher-level `font-variant-*` family. We honour that here by
/// appending the `font-feature-settings` entries **after** the
/// `font-variant-alternates` entries — rustybuzz applies features in
/// list order, so a later entry with the same tag wins.
///
/// When both lists are empty (the initial values) the output is the
/// empty slice, so rustybuzz applies its default-on feature set (kern /
/// liga / mark / mkmk / ccmp / calt). This means the WASM-parity
/// baseline fixtures (none of which declare either property) reach the
/// exact same `rustybuzz::shape(&rb_face, &[], buf)` call shape as
/// before Issues 58 / 83.
///
/// **Issue 84** — when at least one user feature *is* present, the
/// per-script default-on tags from [`script_default_features`] are
/// **prepended** to the output so that explicit author overrides (such
/// as `font-feature-settings: "init" 0` against Arabic's joining-form
/// default) come last in the list and therefore win. See the
/// [`script_default_features`] doc for the why and the matrix.
///
/// **Issue 345** — CSS Text 3 §8.1: "When the effective spacing
/// between two characters is not zero (because of either justification
/// or a non-zero value of letter-spacing), user agents should not
/// apply optional ligatures." A non-zero `letter_spacing` therefore
/// injects `liga=0 clig=0 dlig=0 hlig=0 calt=0` — the five *optional*
/// ligature/contextual features (the same set `font-variant-ligatures:
/// none` lowers to, CSS Fonts 4 §4.5). Sequencing encodes the
/// precedence contract:
///
/// * the auto-disable lands **after** the script defaults (so it beats
///   the per-script default-on `liga`/`clig`/`calt` entries), but
/// * **before** the `font-variant-*` family features, `alternates`,
///   and `settings` — so an explicit author opt-in
///   (`font-variant-ligatures: common-ligatures` or
///   `font-feature-settings: "liga" 1`) still WINS over the
///   auto-disable via rustybuzz's last-writer-wins rule. CSS Text 3
///   leaves this precedence to the UA; we match Prince and the
///   browsers: an explicit author opt-in is honoured under tracking.
///
/// `kern` is deliberately NOT disabled — kerning and tracking compose
/// fine (the per-cluster letter-spacing pass adds on top of the kerned
/// advances). *Required* shaping is also unaffected: rustybuzz's
/// per-script shapers enable required features (`rlig`, Arabic
/// `init`/`medi`/`fina`/`isol` joining forms, the Indic basic-form
/// set `nukt`/`akhn`/`rphf`/`half`/…) inside the shape plan itself,
/// and the user feature list only overrides tags it names — none of
/// the five disabled tags is a required feature, so Arabic lam-alef
/// (`rlig`) and joining forms keep firing under tracking exactly as
/// CSS Text 3 mandates ("ligatures and advanced shaping necessary for
/// correct layout of the script must not be disabled").
///
/// The injection is gated on `letter_spacing != 0` (same `1e-6`
/// epsilon as the post-shaping width pass), so every zero-tracking
/// document — the entire WASM-parity baseline included — keeps the
/// exact pre-Issue-345 feature list and byte-identical output.
pub(crate) fn build_feature_pairs(
    style: &ComputedStyle,
    script: rustybuzz::Script,
) -> Vec<([u8; 4], u32)> {
    let settings = &style.font_feature_settings;
    let alternates = &style.font_variant_alternates;
    // Issue 221 — collect the per-family OT feature toggles that the
    // four `font-variant-*` longhands imply. The shape-time order is
    // unchanged otherwise: script-defaults → variant-family →
    // alternates → settings, so an explicit `font-feature-settings`
    // entry on the same tag still wins per CSS Fonts 4 §6.2.
    let family_features = build_font_variant_family_features(
        style.font_variant_caps,
        style.font_variant_ligatures,
        style.font_variant_numeric,
        style.font_variant_position,
    );
    // Issue 226 — `font-kerning: none` forces `kern=0` into the
    // feature array. `Auto` / `Normal` emit nothing (the rustybuzz
    // script-default + the bundled font's own `kern` lookup fire
    // normally). The kern override is concatenated AFTER the script
    // defaults but before settings so an explicit
    // `font-feature-settings: "kern" 1` author override can still win
    // per CSS Fonts 4 §6.4.
    let kern_override = matches!(
        style.font_kerning,
        otisk_style::css::property::FontKerningValue::None_
    );
    // Issue 345 — non-zero tracking auto-disables the optional
    // ligature features (gate mirrors the post-shaping letter-spacing
    // width pass so the two fire together; ls=0 stays byte-identical).
    let ls_disable = style.letter_spacing.abs() > 1e-6;
    let script_defaults = script_default_features(script);
    let mut out: Vec<([u8; 4], u32)> = Vec::with_capacity(
        script_defaults.len()
            + family_features.len()
            + usize::from(kern_override)
            + LS_DISABLED_LIGATURE_TAGS.len() * usize::from(ls_disable)
            + settings.len()
            + alternates.len(),
    );

    // Issue 84 — per-script default-on features come FIRST so that any
    // explicit author entry on the same tag (in either `alternates` or
    // `settings`) can override them. rustybuzz applies features in
    // list order and the LAST entry for a given tag wins, matching
    // CSS Fonts 4 §6.1's "explicit author override beats the script
    // default" rule (e.g. `font-feature-settings: "init" 0` disables
    // Arabic's `init` even though it's a script default).
    //
    // The script-default emission is GATED on the user CSS already
    // supplying at least one feature. With an empty user list we
    // forward `&[]` to rustybuzz exactly as the pre-Issue-84 code did
    // — rustybuzz's per-script collectors (HarfBuzz Arabic / Indic /
    // etc. shapers) already enable these tags internally when the
    // buffer's script is set correctly, so the visible behaviour
    // is the same. The byte-identical WASM-parity baseline (five
    // fixtures, no `font-feature-settings`) stays on the `&[]` path.
    let any_user_features = !settings.is_empty()
        || !alternates.is_empty()
        || !family_features.is_empty()
        || kern_override
        || ls_disable;
    if any_user_features {
        for tag_bytes in script_defaults {
            out.push((**tag_bytes, 1));
        }
    }

    // Issue 345 — the letter-spacing auto-disable comes right after
    // the script defaults (it must beat the default-on `liga` /
    // `clig` / `calt`) and BEFORE every author surface — the
    // `font-variant-*` family features, `alternates`, and `settings`
    // all land later in the list, so an explicit author opt-in on any
    // of these tags wins per rustybuzz's last-writer-wins rule.
    if ls_disable {
        for tag_bytes in LS_DISABLED_LIGATURE_TAGS {
            out.push((*tag_bytes, 0));
        }
    }

    // Issue 221 — the four `font-variant-*` longhands' implied
    // features come before `font-variant-alternates` so that an
    // explicit `alternates` (or `settings`) entry on the same tag
    // wins (rustybuzz LAST-WINS precedence). Order matches CSS Fonts
    // 4 §6.1: `font-feature-settings` overrides every higher-level
    // surface, and `font-variant-alternates` overrides the four
    // sub-property longhands.
    out.extend_from_slice(&family_features);

    // Issue 226 — `font-kerning: none` lowers to `kern=0`. Pushed
    // BEFORE `alternates` / `settings` so an explicit
    // `font-feature-settings: "kern" 1` author override can still win
    // (CSS Fonts 4 §6.4 — feature-settings is the final author
    // surface).
    if kern_override {
        out.push((*b"kern", 0));
    }

    // `font-variant-alternates` first — the high-level surface is
    // overridden by an explicit `font-feature-settings` entry on the
    // same tag (CSS Fonts 4 §6.2).
    for s in alternates.iter().chain(settings) {
        if !KNOWN_FEATURE_TAGS.contains(&s.tag) {
            warn_unknown_feature_tag(s.tag);
        }
        out.push((s.tag, s.value));
    }
    out
}

/// Issue 221 — expand the four `font-variant-*` longhands into an
/// ordered list of `(tag, value)` pairs ready to feed rustybuzz.
///
/// Order matches CSS Fonts 4 §4: caps → ligatures → numeric →
/// position. Each entry encodes the spec's mapping table; the
/// `font-variant-ligatures: none` mode emits `-liga -clig -dlig -hlig
/// -calt` regardless of the per-axis flags (CSS Fonts 4 §4.5).
///
/// Output is empty for the default-init case (every longhand at
/// `Normal` / `default()`) — the WASM-parity baseline (no fixture
/// declares any font-variant-* property) hits this fast path so the
/// PDF byte stream stays bit-identical to the pre-Issue-221 baseline.
fn build_font_variant_family_features(
    caps: otisk_style::css::property::FontVariantCapsValue,
    ligatures: otisk_style::css::property::FontVariantLigatures,
    numeric: otisk_style::css::property::FontVariantNumeric,
    position: otisk_style::css::property::FontVariantPositionValue,
) -> Vec<([u8; 4], u32)> {
    use otisk_style::css::property::{
        LigatureFlag, NumericFigure, NumericFraction, NumericSpacing,
    };
    let mut out: Vec<([u8; 4], u32)> = Vec::new();

    // font-variant-caps — slice of one or two tags, all enabled (value 1).
    for tag in caps.feature_tags() {
        out.push((*tag, 1));
    }

    // font-variant-ligatures — `none` forces every ligature feature
    // off; otherwise emit one entry per non-`Unspecified` flag.
    if ligatures.none {
        // CSS Fonts 4 §4.5: `none` disables `liga`, `clig`, `dlig`,
        // `hlig`, and `calt`.
        out.push((*b"liga", 0));
        out.push((*b"clig", 0));
        out.push((*b"dlig", 0));
        out.push((*b"hlig", 0));
        out.push((*b"calt", 0));
    } else {
        // `common-ligatures` enables both `liga` AND `clig` per CSS
        // Fonts 4 §4.5 ("common ligatures" group definition).
        match ligatures.common {
            LigatureFlag::Enable => {
                out.push((*b"liga", 1));
                out.push((*b"clig", 1));
            }
            LigatureFlag::Disable => {
                out.push((*b"liga", 0));
                out.push((*b"clig", 0));
            }
            LigatureFlag::Unspecified => {}
        }
        match ligatures.discretionary {
            LigatureFlag::Enable => out.push((*b"dlig", 1)),
            LigatureFlag::Disable => out.push((*b"dlig", 0)),
            LigatureFlag::Unspecified => {}
        }
        match ligatures.historical {
            LigatureFlag::Enable => out.push((*b"hlig", 1)),
            LigatureFlag::Disable => out.push((*b"hlig", 0)),
            LigatureFlag::Unspecified => {}
        }
        match ligatures.contextual {
            LigatureFlag::Enable => out.push((*b"calt", 1)),
            LigatureFlag::Disable => out.push((*b"calt", 0)),
            LigatureFlag::Unspecified => {}
        }
    }

    // font-variant-numeric.
    match numeric.figure {
        Some(NumericFigure::Lining) => out.push((*b"lnum", 1)),
        Some(NumericFigure::Oldstyle) => out.push((*b"onum", 1)),
        None => {}
    }
    match numeric.spacing {
        Some(NumericSpacing::Proportional) => out.push((*b"pnum", 1)),
        Some(NumericSpacing::Tabular) => out.push((*b"tnum", 1)),
        None => {}
    }
    match numeric.fraction {
        Some(NumericFraction::Diagonal) => out.push((*b"frac", 1)),
        Some(NumericFraction::Stacked) => out.push((*b"afrc", 1)),
        None => {}
    }
    if numeric.ordinal {
        out.push((*b"ordn", 1));
    }
    if numeric.slashed_zero {
        out.push((*b"zero", 1));
    }

    // font-variant-position.
    if let Some(tag) = position.feature_tag() {
        out.push((tag, 1));
    }

    out
}

/// Issue 84 — per-script default-on OpenType features matrix.
///
/// Returns the slice of feature tags that should be enabled by default
/// for the given `script` according to the OpenType Layout Spec's
/// per-script tables (and HarfBuzz's per-script collectors, which the
/// engine's `rustybuzz` dependency mirrors).
///
/// ## Pragmatic note
///
/// rustybuzz's internal shapers (`hb::ot_shaper_arabic`,
/// `hb::ot_shaper_indic`, the default Latin/Cyrillic/Greek/Hebrew path)
/// **already enable** every tag returned here when the buffer's script
/// is set via `UnicodeBuffer::set_script`. The matrix is therefore
/// largely a **diagnostic + override-semantics** artefact:
///
/// - it documents the engine's *contract* with authors about what
///   fires automatically;
/// - it gives downstream tooling a single source of truth for the
///   per-script default-on set;
/// - it ensures that when the user supplies `font-feature-settings:
///   "init" 0` (or any other script-default disable), the explicit
///   author entry lands *after* the script default in the rustybuzz
///   feature array, so the LAST-WRITER-WINS precedence rule yields the
///   override the author asked for. (Without the matrix, the override
///   still works because rustybuzz's internal collectors are also
///   trumped by user entries — but the explicit list makes the
///   override path uniform across the script set.)
///
/// The matrix is **only emitted** when the user already declares at
/// least one `font-feature-settings` or `font-variant-alternates`
/// entry; the all-empty path forwards `&[]` to rustybuzz, preserving
/// the byte-identical WASM-parity baseline (Issue 31).
///
/// Per-script entries follow CSS Fonts 4 §6.1 + the OpenType Layout
/// Spec's per-script feature tables.
#[must_use]
pub fn script_default_features(script: rustybuzz::Script) -> &'static [&'static [u8; 4]] {
    // Arabic — joining-form selection + Arabic-specific ligatures.
    // Authors disable these one-by-one via `font-feature-settings`
    // (rare; standards-compliant).
    const ARABIC_DEFAULTS: &[&[u8; 4]] = &[
        b"init", b"medi", b"fina", b"isol", b"liga", b"dlig", b"rlig", b"mset", b"calt",
    ];
    // Devanagari — Indic shaping presentation forms + ligation.
    const DEVANAGARI_DEFAULTS: &[&[u8; 4]] = &[
        b"nukt", b"akhn", b"rphf", b"blwf", b"half", b"vatu", b"cjct", b"pres", b"abvs", b"blws",
        b"psts", b"haln", b"calt",
    ];
    // Hebrew — niqud mark positioning + ligation.
    const HEBREW_DEFAULTS: &[&[u8; 4]] = &[b"liga", b"dlig", b"mark", b"mkmk"];
    // Latin / Cyrillic / Greek — the most common alphabetic scripts;
    // rustybuzz's default `HORIZONTAL_FEATURES` set already enables
    // these for every horizontal-direction run.
    const ALPHABETIC_DEFAULTS: &[&[u8; 4]] = &[b"liga", b"clig", b"calt"];
    // Fallback for scripts not enumerated above — the generic
    // "what HarfBuzz applies to every shaping plan" set.
    const FALLBACK_DEFAULTS: &[&[u8; 4]] = &[b"liga", b"calt", b"kern", b"mark", b"mkmk"];

    match script {
        rustybuzz::script::ARABIC => ARABIC_DEFAULTS,
        rustybuzz::script::DEVANAGARI => DEVANAGARI_DEFAULTS,
        rustybuzz::script::HEBREW => HEBREW_DEFAULTS,
        rustybuzz::script::LATIN | rustybuzz::script::CYRILLIC | rustybuzz::script::GREEK => {
            ALPHABETIC_DEFAULTS
        }
        _ => FALLBACK_DEFAULTS,
    }
}

/// Pick a rustybuzz `Script` hint that matches the run's content +
/// direction (Issue 45). The bundled Noto Sans face has Latin / Latin-
/// Extended / IPA glyphs; rustybuzz shapes other scripts as the LATIN
/// fallback when the face lacks them, which is fine for our hermetic
/// test fixtures.
///
/// The function is pure — same `(slice, direction)` always yields the
/// same `Script` — so the WASM-parity SHA-256 baseline is unaffected.
fn pick_rustybuzz_script(slice: &str, direction: rustybuzz::Direction) -> rustybuzz::Script {
    // For LTR we keep the historical LATIN hint regardless of content;
    // the bundled font's coverage matrix has only Latin / Latin-1 /
    // Latin Extended glyphs so a Cyrillic / Greek hint would shape
    // identically. The baseline fixtures are ASCII-only and never
    // reach this code path with a non-LTR direction.
    if direction == rustybuzz::Direction::RightToLeft {
        // Inspect the first non-whitespace codepoint; Arabic vs Hebrew
        // gets the matching script tag so HB picks the right
        // substitution table when an OpenType font is available.
        for ch in slice.chars() {
            let cp = ch as u32;
            if (0x0590..=0x05FF).contains(&cp) {
                return rustybuzz::script::HEBREW;
            }
            if (0x0600..=0x06FF).contains(&cp) || (0x0750..=0x077F).contains(&cp) {
                return rustybuzz::script::ARABIC;
            }
        }
        // Unknown RTL — fall back to ARABIC (the most common RTL script).
        return rustybuzz::script::ARABIC;
    }
    rustybuzz::script::LATIN
}

// ---------------------------------------------------------------------------
// K-P item construction.
// ---------------------------------------------------------------------------

/// Build the K-P item stream from a flat list of clusters. The
/// `glyph_stream` is filled in document order so `Item::Box::glyph_indices`
/// can index it back when we walk breaks.
///
/// **WASM-parity invariant.** This function's output for clusters
/// produced by the pre-Issue-45 LTR-no-hyphenation path is byte-
/// identical to its pre-Issue-45 output. The five baseline fixtures
/// reach this exact path (no `lang` ancestor → no hyphenation
/// segments are passed; pure-LTR → no bidi reorder hooks). Adding any
/// item-stream variation here without a gate will shift the
/// SHA-256 hashes in `tests/wasm_parity.rs`.
fn build_items(clusters: &[Cluster], glyph_stream: &mut Vec<GlyphFragment>) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::with_capacity(clusters.len() + 2);
    // CSS Text 3 §4.1.1 "Collapsible Spaces" — under `white-space:
    // normal` (the only value Phase 2 supports), any sequence of
    // collapsible whitespace is reduced to a single space. The
    // shaper emits one cluster per whitespace codepoint (so the
    // HTML source `paragraph\n    of` produces five consecutive
    // `is_space` clusters); fold the run into one Glue here. We
    // keep the maximum cluster width across the run so a
    // newline-then-space sequence (where `\n` shapes to `.notdef`
    // with potentially-zero advance) still emits a real space-
    // sized gap, not a zero-width one.
    let mut i = 0usize;
    while i < clusters.len() {
        let c = &clusters[i];
        if c.is_space {
            let mut run_end = i + 1;
            while run_end < clusters.len() && clusters[run_end].is_space {
                run_end += 1;
            }
            // CSS Text 3 §4.1.1 — the run collapses to a single U+0020
            // SPACE. Use the width of an ASCII-space cluster from the
            // run; the first non-space whitespace codepoint (e.g. `\n`
            // → `.notdef`, `\t` → wider tab-rectangle) may shape to a
            // wider glyph and would overshoot the visible gap.
            // Fall back to the first cluster's width when the run
            // contains no ASCII space (degenerate single-`\t` or NBSP).
            let collapsed_w = clusters[i..run_end]
                .iter()
                .find(|cl| cl.glyphs.first().and_then(|g| g.codepoint) == Some(0x20))
                .map(|cl| cl.width)
                .unwrap_or(c.width);
            items.push(Item::Glue {
                width: collapsed_w,
                stretch: collapsed_w / 2.0,
                shrink: collapsed_w / 3.0,
                // Issue 331 — this glue collapsed from real source
                // whitespace between words; the line-placement loop
                // emits the font's zero-ink space glyph into the gap
                // so extraction recovers a genuine U+0020.
                word_space: true,
            });
            i = run_end;
        } else {
            let start = glyph_stream.len();
            // Issue 96 — `GlyphFragment` is `!Copy`; clone per glyph.
            glyph_stream.extend(c.glyphs.iter().cloned());
            let indices = start..glyph_stream.len();
            items.push(Item::Box {
                width: c.width,
                glyph_indices: indices,
            });
            i += 1;
        }
    }
    // Paragraph terminator — same trick the spike uses. Synthetic
    // fill glue, not a source space (Issue 331: `word_space: false`).
    items.push(Item::Glue {
        width: 0.0,
        stretch: 1e9,
        shrink: 0.0,
        word_space: false,
    });
    items.push(Item::Penalty {
        width: 0.0,
        penalty: MINUS_INFINITE_PENALTY,
        flagged: false,
    });
    items
}

/// Issue 399 — `true` iff this cluster's source codepoint is U+000A
/// LINE FEED (the cluster the shaper emits for a source `\n`).
fn is_newline_cluster(c: &Cluster) -> bool {
    c.glyphs.first().and_then(|g| g.codepoint) == Some(0x0A)
}

/// Issue 399 — the segment index owning flat cluster `k`, resolved via
/// the `(c_start, c_end, seg_idx)` span table. `None` for an
/// out-of-range index (paragraph end); empty spans (atomic inline-block
/// / inline-`<svg>` markers) own no clusters and are never returned.
fn seg_of_cluster(cluster_spans: &[(usize, usize, usize)], k: usize) -> Option<usize> {
    cluster_spans
        .iter()
        .find(|(c_start, c_end, _)| *c_start <= k && k < *c_end)
        .map(|&(_, _, seg_idx)| seg_idx)
}

/// Issue 399 — THE uniform scope rule for collapsible whitespace runs.
///
/// CSS Text 3 §4.1.1: element boundaries are transparent to white-space
/// collapsing, so a run of collapsible `is_space` clusters folds into a
/// **single** `Item::Glue` even when it straddles one or more segment
/// (`cluster_spans`) boundaries. The merged Glue is owned by the
/// segment of the run's FIRST cluster (document-order owner), which
/// keeps the Issue 331 space-template font resolution deterministic.
///
/// Returns the exclusive flat-cluster index at which the run starting
/// at `start` (a space cluster inside span `span_pos`) ends. The run
/// stops:
///
/// * at the first non-space cluster;
/// * before a segment whose `white-space` PRESERVES spaces
///   (`pre` / `pre-wrap`) — a collapsible run never merges into a
///   preserved-space segment (the merge is scoped to segments whose
///   `white-space` collapses, CSS Text 3 §3);
/// * before a preserved newline in a newline-preserving segment
///   (`pre-line` — the newline is a forced break, not part of the
///   collapsible run);
/// * at an atomic inline-block / inline-`<svg>` segment — replaced
///   content separates the two whitespace stretches even though the
///   marker segment itself contributes no clusters (the flat cluster
///   list is contiguous across it).
///
/// Both K-P item-builder sites and the `item_to_seg` counting loop in
/// `measure_inline_block_per_line_sq` derive their run extents from
/// this one function ([`build_items`]'s flat collapse is this rule
/// with a single implicit all-collapsing span), so the item stream and
/// the item↔segment attribution agree by construction.
fn collapsible_run_end(
    clusters: &[Cluster],
    cluster_spans: &[(usize, usize, usize)],
    segments: &[InlineSegment],
    span_pos: usize,
    start: usize,
) -> usize {
    let mut end = start;
    for &(_, c_end, seg_idx) in &cluster_spans[span_pos..] {
        let segment = &segments[seg_idx];
        // Replaced content (atomic marker) between the two whitespace
        // stretches — the run stops at the boundary.
        if segment.atomic_block.is_some() || segment.atomic_svg.is_some() {
            return end;
        }
        let ws = segment.style.white_space;
        // `pre` / `pre-wrap` preserve their spaces — never merge into
        // such a segment (a `normal`→`pre` straddle stays two gaps).
        if ws.preserves_spaces() {
            return end;
        }
        while end < c_end && clusters[end].is_space {
            // `pre-line` collapses spaces but preserves newlines: the
            // preserved newline is a forced break that terminates the
            // collapsible run.
            if ws.preserves_newlines() && is_newline_cluster(&clusters[end]) {
                return end;
            }
            end += 1;
        }
        if end < c_end {
            return end; // stopped at a non-space cluster
        }
        // Span fully consumed (or empty, e.g. a paddings-only inline)
        // — the run may continue into the next span's clusters.
    }
    end
}

/// The eleven "does this paragraph opt into a non-legacy inline
/// feature?" predicates that gate [`build_items_with_hyphenation`]'s
/// long path. Extracted verbatim (same scans, same order, same gating
/// issues) so the builder's head reads as one [`Self::detect`] call plus
/// an [`Self::all_default`] short-circuit instead of eleven inline
/// `.any(...)` expressions.
///
/// Each field is `true` iff at least one segment (or cluster span) in
/// the paragraph triggers that feature. [`Self::all_default`] is the
/// exact negation of every field — the "legacy fast path" predicate that
/// routes a plain paragraph straight to [`build_items`], byte-identical
/// to pre-Issue-45 (the `tests/wasm_parity.rs` SHA-256 baseline keys off
/// exactly this set of defaults being `false`).
struct ParagraphFeatures {
    any_hyphens: bool,
    any_soft_hyphen: bool,
    any_zero_width_marker: bool,
    any_padding: bool,
    any_atomic: bool,
    any_atomic_svg: bool,
    any_white_space_special: bool,
    any_word_break_or_overflow_wrap: bool,
    any_keep_single_char: bool,
    any_keep_locale: bool,
    any_keep_glue_pattern: bool,
}

impl ParagraphFeatures {
    /// Scan `clusters` / `segments` / `cluster_spans` for each of the
    /// eleven long-path triggers. Every predicate below is moved verbatim
    /// from the pre-extraction head of [`build_items_with_hyphenation`];
    /// see each field's inline comment for its gating rationale.
    fn detect(
        clusters: &[Cluster],
        segments: &[InlineSegment],
        cluster_spans: &[(usize, usize, usize)],
    ) -> Self {
        // Determine whether any segment opts into hyphenation.
        let any_hyphens = cluster_spans
            .iter()
            .any(|(_, _, seg_idx)| can_hyphenate(&segments[*seg_idx]));
        // Issue 319 — author U+00AD SOFT HYPHEN break hints. Lang-independent
        // and honoured under `hyphens: manual` (the CSS default) and `auto`.
        // Gated on a soft hyphen actually being present so soft-hyphen-free
        // paragraphs stay byte-identical to the pre-Issue-319 fast path (the
        // WASM-parity fixtures contain no U+00AD).
        let any_soft_hyphen = segments.iter().any(honors_soft_hyphen);
        // Issue 355 — zero-width break / non-break markers (U+200B from
        // `<wbr>` or author text, U+2060 / U+FEFF word joiners). Gated on a
        // marker actually being present so marker-free paragraphs stay
        // byte-identical on the fast path (the WASM-parity fixtures contain
        // none of these codepoints).
        let any_zero_width_marker = segments.iter().any(has_zero_width_marker);
        let any_padding = segments
            .iter()
            .any(|s| s.leading_edge_pt != 0.0 || s.trailing_edge_pt != 0.0);
        let any_atomic = segments.iter().any(|s| s.atomic_block.is_some());
        // Issue 265 — atomic inline `<svg>` segments take the long path so
        // the K-P item builder can emit a width-only `Item::Box` and the
        // line-placement loop can record an `AtomicSvgPlacement`. Empty
        // for every paragraph without an inline `<svg>` — the WASM-parity
        // baseline keys off this default.
        let any_atomic_svg = segments.iter().any(|s| s.atomic_svg.is_some());
        // Issue 175 — `white-space: pre | pre-wrap | pre-line | nowrap`
        // changes the per-cluster emit policy below; gate the legacy
        // fast path on the default (`Normal`) value so existing fixtures
        // stay byte-identical (the WASM-parity baseline keys off this).
        let any_white_space_special = segments
            .iter()
            .any(|s| s.style.white_space != otisk_style::computed::style::WhiteSpaceValue::Normal);
        // Issue 210 — `word-break: break-all | break-word` and
        // `overflow-wrap: break-word | anywhere` (CSS Text 4 §5) inject per-
        // cluster break opportunities below. The legacy fast path in
        // [`build_items`] only knows about Unicode whitespace breakpoints,
        // so a paragraph that opts into Issue 210 semantics must take the
        // long path even if none of the other "special" predicates fire.
        let any_word_break_or_overflow_wrap = segments.iter().any(|s| {
            !matches!(
                s.style.word_break,
                WordBreakValue::Normal | WordBreakValue::KeepAll
            ) || !matches!(s.style.overflow_wrap, OverflowWrapValue::Normal)
        });
        // Issue 306 — line-breaker "keep" rules (single-char word at line
        // end + runt prevention). Both are locale-gated off the cascaded
        // `lang`: they fire only for segments whose resolved [`Lang`] has a
        // non-empty `single_char_keep_set` (Czech / English today). A
        // paragraph with at least one such segment carrying an actual
        // single-char keep word (rule 1) takes the long path so the
        // non-breaking penalty can be injected. The runt rule (rule 2) keys
        // off the same locale gate and is applied as a post-pass below.
        //
        // Parity: the five baseline WASM-parity fixtures carry no `lang`
        // ancestor (`segment.lang == None`), so `keep_lang_of` returns
        // `None` for every segment and neither predicate fires — the fast
        // path is preserved byte-for-byte.
        let any_keep_single_char = cluster_spans.iter().any(|(c_start, c_end, seg_idx)| {
            keep_lang_of(&segments[*seg_idx]).is_some()
                && paragraph_has_keep_word(&clusters[*c_start..*c_end], &segments[*seg_idx])
        });
        let any_keep_locale = segments.iter().any(|s| keep_lang_of(s).is_some());
        // Issue 309 — generalized non-breaking glue (number+unit, name
        // initials, section refs). The number+unit family is largely
        // *universal* (locale-independent), so the gate scans every
        // paragraph's cluster spans for an inter-word boundary that matches
        // one of the keep patterns regardless of `lang`. The other two
        // families (initials, section refs) are likewise script-universal
        // here; locale only widens the abbreviation set (`keep_glue_lang_of`).
        //
        // Parity: the five baseline WASM-parity fixtures contain none of
        // these patterns (no "10 mm" / "J. Tenniel" / "Fig. 3"), so
        // `paragraph_has_keep_glue_pattern` returns `false` for every span
        // and the byte-identical fast path is preserved.
        let any_keep_glue_pattern = cluster_spans.iter().any(|(c_start, c_end, seg_idx)| {
            paragraph_has_keep_glue_pattern(&clusters[*c_start..*c_end], &segments[*seg_idx])
        });

        Self {
            any_hyphens,
            any_soft_hyphen,
            any_zero_width_marker,
            any_padding,
            any_atomic,
            any_atomic_svg,
            any_white_space_special,
            any_word_break_or_overflow_wrap,
            any_keep_single_char,
            any_keep_locale,
            any_keep_glue_pattern,
        }
    }

    /// The legacy fast-path predicate: `true` iff NONE of the eleven
    /// long-path features fire, so the paragraph can delegate to
    /// [`build_items`] byte-identically to pre-Issue-45.
    fn all_default(&self) -> bool {
        !self.any_hyphens
            && !self.any_soft_hyphen
            && !self.any_zero_width_marker
            && !self.any_padding
            && !self.any_atomic
            && !self.any_atomic_svg
            && !self.any_white_space_special
            && !self.any_word_break_or_overflow_wrap
            && !self.any_keep_single_char
            && !self.any_keep_locale
            && !self.any_keep_glue_pattern
    }
}

/// Hyphenation-aware variant of [`build_items`] (Issue 45).
///
/// `clusters` is the flat cluster stream for one paragraph; `spans` is
/// a list of `(cluster_index_range, segment_index)` pairs the caller
/// records so this function can pull each cluster span's segment
/// (and thus its `lang` + `hyphens` + font_size) without re-walking
/// the box tree. For every cluster span whose segment has
/// `hyphens: auto` + a resolved `Lang`, the function:
///
/// 1. Finds word boundaries by walking the cluster `byte_offset`s
///    + the segment's source text (whitespace splits a word).
/// 2. Calls `Hyphenator::hyphenate(word)` to get language-correct
///    break points (byte offsets within the word).
/// 3. Maps each break point onto the nearest cluster boundary and
///    inserts an `Item::Penalty { width: hyphen_advance, penalty: 50,
///    flagged: true }` between the matching `Item::Box`es.
///
/// The width of the inserted penalty is the hyphen glyph's advance
/// shaped through the segment's font (cached per segment in
/// `hyphen_width_cache` so we don't re-shape `-` for every word).
///
/// **Gating.** The hyphenation-aware path **only fires** when the
/// caller's per-segment iteration encounters at least one segment
/// with `hyphens: auto` + `lang.is_some()`. For paragraphs where no
/// segment meets both conditions, the function delegates to
/// [`build_items`] — preserving the WASM-parity SHA-256 baseline for
/// the five Phase 1 fixtures.
fn build_items_with_hyphenation(
    clusters: &[Cluster],
    segments: &[InlineSegment],
    cluster_spans: &[(usize, usize, usize)],
    hyphen_widths: &[Option<f32>],
    inline_block_fragments: &InlineBlockFragments,
    glyph_stream: &mut Vec<GlyphFragment>,
) -> Vec<Item> {
    // Detect the eleven non-legacy inline features up front. If NONE
    // fire — no hyphenation, no inline padding (CSS 2.1 §8.4), no
    // inline-block atomic marker (Issue 173), etc. — delegate to the
    // legacy builder, which is byte-identical to pre-Issue-45 and
    // preserves the WASM-parity baseline. `features` is kept in scope for
    // the Issue 306 runt-prevention post-pass below (`any_keep_locale`).
    let features = ParagraphFeatures::detect(clusters, segments, cluster_spans);
    if features.all_default() {
        return build_items(clusters, glyph_stream);
    }

    let mut items: Vec<Item> = Vec::with_capacity(clusters.len() * 2 + 2);

    // Issue 399 — paragraph-scope state. Whitespace collapsing (CSS
    // Text 3 §4.1.1), the Issue 306/309 word tracking and the Issue
    // 355 joiner suppression all operate on the paragraph's TEXT,
    // to which inline-element (segment) boundaries are transparent —
    // so the state survives across the per-span iterations instead of
    // resetting at every boundary. Atomic segments (replaced content)
    // reset it explicitly below.
    //
    // `consumed_until` is the flat cluster index up to which space
    // clusters were already folded into an earlier span's merged Glue
    // (a collapsible run that straddles segment boundaries, owner =
    // the run's first cluster's segment); later spans skip them.
    let mut consumed_until = 0usize;
    let mut last_was_box = false;
    // Issue 388 — the source codepoint of the most recently emitted
    // *content* Box (a real cluster, not a padding / tab / collapsed-
    // whitespace box), or `None` when the previous item is not such a
    // Box. The `word-break: break-all` injection reads this to decide
    // whether the candidate boundary sits *inside* a cursive-joining
    // run (Arabic, Syriac, Mongolian, N'Ko, …): a free break there
    // would sever a join and strand a medial form at the line edge, so
    // it is suppressed. Tracked in lockstep with `last_was_box`; set
    // `None` at every non-content Box and at every `last_was_box =
    // false` (Glue) transition so a stale codepoint can never gate a
    // boundary that isn't an in-run cursive join.
    let mut prev_box_cp: Option<u32> = None;
    // Issue 355 scope addition — `true` while the most recent consumed
    // cluster was a U+2060 / U+FEFF word joiner, so the *next*
    // break-opportunity emit (inter-word glue, hyphenation penalty,
    // word-break penalty, U+200B penalty) knows it must be suppressed.
    let mut joiner_pending = false;
    // Issue 306 (rule 1) / Issue 309 — the characters of the word
    // currently being accumulated, so the inter-word Glue emit can
    // decide whether the *preceding* word is a single-char keep word
    // (306) or forms a non-breaking unit with the following word
    // (309). Issue 399 — hoisted to paragraph scope so a word that
    // ends at a segment boundary (`<b>v</b> lese`) is still visible
    // to the keep checks at the following span's Glue emit.
    let mut pending_word: Vec<char> = Vec::new();

    for (span_pos, &(c_start, c_end, seg_idx)) in cluster_spans.iter().enumerate() {
        let segment = &segments[seg_idx];
        // An atomic box and the edges around it are one item: nothing on
        // the line can come between them, and the item is all of the
        // segment that `item_to_seg` maps back to the box.
        let atomic_edges_pt = segment.leading_edge_pt + segment.trailing_edge_pt;
        let is_atomic = segment.atomic_block.is_some() || segment.atomic_svg.is_some();
        // CSS 2.1 §8.3 / §8.4 — emit the leading-edge box BEFORE the
        // segment's clusters so the visible glyphs start at the
        // requested inline-element offset.
        let segment_items_start = items.len();
        if !is_atomic && segment.leading_edge_pt != 0.0 {
            items.push(Item::Box {
                width: segment.leading_edge_pt,
                glyph_indices: 0..0,
            });
        }
        // Issue 173 — atomic inline-block segments carry no text and
        // produce no clusters during shaping. Materialise the pre-
        // measured sub-layout's glyphs into the outer `glyph_stream`
        // (positions stay relative to the inline-block's content-box
        // left edge), then emit a single `Item::Box` of width equal
        // to the inline-block's *outer* width. K-P treats the box as
        // an unbreakable atom; line placement translates the sub-
        // glyphs into absolute positions via the same
        // `x + (g.x - base_x)` rule it uses for text clusters, plus
        // the Issue 339 `border.left + padding.left` content-box
        // inset for decorated inline-blocks.
        //
        // The post-emission `continue` skips the cluster-loop /
        // trailing-edge logic — an atomic segment's edges are part of
        // its item (the inline-block's own padding lives inside its
        // outer width per CSS 2.1 §10.3.2).
        if let Some(atomic) = &segment.atomic_block {
            if let Some(fragment) = inline_block_fragments.get(&atomic.box_id) {
                let start = glyph_stream.len();
                // Issue 391 — splice EVERY interior line, not just the
                // first. An auto-width / `max-width`-clamped inline-block
                // re-wraps its content at the final (post-clamp) content
                // width (`measure_inline_block_box` re-lays-out the
                // interior at that width), so a box narrower than its
                // max-content carries several `LineFragment`s. The
                // height the box reserves (`outer_height_pt`) already
                // counts every wrapped line; the glyphs must follow.
                //
                // Each interior glyph's vertical position is engine-y
                // `line.y_top + g.y_offset_pt` (down-positive), so a
                // glyph on interior line N is dropped below line 0 by
                // `line[N].y_top − line[0].y_top`. Folding that delta
                // into `y_offset_pt` reproduces the interior's own
                // inter-line advance after the box is placed on the
                // outer baseline (which aligns the FIRST interior line).
                //
                // Single-line interiors (every pre-391 inline-block, the
                // whole WASM-parity corpus) take `line_drop == 0.0` and
                // emit byte-identically to the prior `.first()`-only path.
                let first_y_top = fragment
                    .inline_layout
                    .line_fragments
                    .first()
                    .map_or(0.0, |l| l.y_top);
                for line in &fragment.inline_layout.line_fragments {
                    let line_drop = line.y_top - first_y_top;
                    for sub_g in &line.glyphs {
                        // Issue 338 — a `vertical-align: middle |
                        // text-top | text-bottom` inline-block shifts
                        // as one atomic box: fold the box shift into
                        // every materialised sub-glyph's baseline
                        // shift. `0.0` for every other value, keeping
                        // the Issue 173 emit byte-identical (gated so
                        // the float arithmetic is literally the
                        // pre-Issue-338 clone).
                        let baseline_shift_pt = if atomic.baseline_shift_pt != 0.0 {
                            sub_g.baseline_shift_pt + atomic.baseline_shift_pt
                        } else {
                            sub_g.baseline_shift_pt
                        };
                        // Drop later interior lines (gated so line 0 —
                        // and thus every single-line inline-block — keeps
                        // the pre-391 `y_offset_pt` byte-identical).
                        let y_offset_pt = if line_drop != 0.0 {
                            sub_g.y_offset_pt + line_drop
                        } else {
                            sub_g.y_offset_pt
                        };
                        glyph_stream.push(GlyphFragment {
                            baseline_shift_pt,
                            y_offset_pt,
                            ..sub_g.clone()
                        });
                    }
                }
                let indices = start..glyph_stream.len();
                items.push(Item::Box {
                    width: atomic.outer_width_pt + atomic_edges_pt,
                    glyph_indices: indices,
                });
            } else {
                // Cache miss — should not happen because the collector
                // populated the cache before emitting the marker. Defend
                // with a zero-width Item::Box so K-P still sees an item.
                items.push(Item::Box {
                    width: atomic.outer_width_pt + atomic_edges_pt,
                    glyph_indices: 0..0,
                });
            }
            // Issue 399 — replaced content resets the paragraph-scope
            // text state (pre-hoist behaviour: per-span reset).
            last_was_box = false;
            joiner_pending = false;
            pending_word.clear();
            continue;
        }
        // Issue 265 — atomic inline `<svg>` segment. Carries no clusters
        // and no glyphs (SVG content is paint-emitted as a Form XObject
        // `Do`, recorded as an `AtomicSvgPlacement` on the owning
        // `LineFragment` at line-placement time). Emit a single
        // width-only `Item::Box` so K-P treats the SVG as one non-
        // breakable atom on the line; line breaks may land before or
        // after the SVG via the surrounding Glue items, never inside.
        if let Some(marker) = &segment.atomic_svg {
            items.push(Item::Box {
                width: marker.outer_width_pt + atomic_edges_pt,
                glyph_indices: 0..0,
            });
            // Issue 399 — replaced content resets the paragraph-scope
            // text state (pre-hoist behaviour: per-span reset).
            last_was_box = false;
            joiner_pending = false;
            pending_word.clear();
            continue;
        }
        let hyphen_advance = hyphen_widths[seg_idx];
        let hyphen_breakpoints: Vec<usize> = if can_hyphenate(segment) && hyphen_advance.is_some() {
            compute_hyphenation_break_points(segment)
        } else {
            Vec::new()
        };
        // Issue 319 — does this segment honour author soft-hyphen break
        // hints? The U+00AD clusters are turned into flagged hyphenation
        // penalties below (and their boxes suppressed) instead of being
        // emitted as zero-advance glyphs.
        let segment_soft_hyphen = honors_soft_hyphen(segment);
        // Issue 355 — does this segment carry zero-width break / non-
        // break markers? U+200B clusters become zero-width unflagged
        // break penalties; U+2060 / U+FEFF clusters suppress the break
        // opportunity between their neighbours. Both are suppressed
        // from the glyph stream (no glyph, no advance, no extraction
        // artifact).
        let segment_zero_width = has_zero_width_marker(segment);

        // CSS Text 3 §4.1.1 — collapse runs of consecutive `is_space`
        // clusters into a single Glue (see `build_items` for the
        // rationale). Issue 399 — the run's scope is the whole
        // paragraph, not this segment: a run that straddles a segment
        // boundary folds into ONE Glue owned by this (first-cluster)
        // segment; see [`collapsible_run_end`].
        //
        // Issue 175 — when the segment's `white-space` value is non-
        // `Normal`, every whitespace cluster gets its own item (no
        // collapsing) and newlines become forced `MINUS_INFINITE`
        // penalties (CSS Text 3 §3, table in
        // `WhiteSpaceValue` docstring).
        use otisk_style::computed::style::WhiteSpaceValue;
        let ws = segment.style.white_space;
        let seg_clusters = &clusters[c_start..c_end];
        // Issue 306 (rule 1) — the keep-locale for this segment (if
        // any). `None` disables the rule for the segment (no `lang`,
        // or a `lang` with an empty keep set).
        let keep_lang = keep_lang_of(segment);
        // Issue 309 — the locale used to widen the section-ref
        // abbreviation set (`Some` for every recognised `lang`; the
        // number+unit + initial families are locale-independent and
        // fire even when this is `None`). When *either* the 306 keep
        // rule or any 309 rule could apply we must accumulate
        // `pending_word` so the inter-word Glue emit can inspect the
        // preceding word; gate the accumulation on that union.
        let keep_glue_lang = segment.lang;
        let track_words = keep_lang.is_some() || segment_has_keep_glue_candidate(segment);
        // Issue 399 — a non-tracking span cannot keep `pending_word`
        // up to date, so a stale word from an earlier tracking span
        // must not leak into this span's keep checks.
        if !track_words {
            pending_word.clear();
        }
        // Issue 399 — skip the leading clusters an earlier span's
        // merged cross-boundary Glue already consumed.
        let mut idx = consumed_until
            .saturating_sub(c_start)
            .min(seg_clusters.len());
        while idx < seg_clusters.len() {
            let c = &seg_clusters[idx];
            let absolute_idx = c_start + idx;
            if c.is_space {
                let is_newline = c.glyphs.first().and_then(|g| g.codepoint) == Some(0x0A);
                // Pre / PreWrap / PreLine — newline forces a line
                // break. Use the same `Glue(0, +INF, 0) +
                // Penalty(-INF)` pattern the paragraph terminator
                // emits: the high-stretch Glue absorbs leftover
                // line-end slack so the preceding content doesn't
                // justify, and the `-INF` penalty forces K-P to
                // break right there. Both items are essential — K-P
                // refuses to break at a Penalty unless the previous
                // valid stop was a Box or a Glue, so a bare Penalty
                // following another Penalty (the empty leading
                // newline → empty line case) gets ignored and the
                // line-breaker fails into a degraded path that
                // emits no content.
                if is_newline && ws.preserves_newlines() {
                    // Issue 331 — synthetic line-terminator fill glue,
                    // not a source space: extractors infer the newline
                    // from the Tm y-jump, so no space glyph is wanted.
                    items.push(Item::Glue {
                        width: 0.0,
                        stretch: 1e9,
                        shrink: 0.0,
                        word_space: false,
                    });
                    items.push(Item::Penalty {
                        width: 0.0,
                        penalty: MINUS_INFINITE_PENALTY,
                        flagged: false,
                    });
                    last_was_box = false;
                    pending_word.clear(); // Issue 306
                    joiner_pending = false; // Issue 355 — never suppresses a forced break
                    idx += 1;
                    continue;
                }
                // PreLine + Normal + Nowrap with newline: collapse it
                // into the regular whitespace run (handled below).
                // Pre / PreWrap with regular spaces: emit each
                // whitespace cluster as its own Box (Pre — no soft
                // break allowed) or Glue (PreWrap — break allowed).
                if ws.preserves_spaces() {
                    let w = c.width;
                    if ws.allows_soft_wrap() {
                        // PreWrap: each preserved space is a Glue
                        // (allows a break opportunity) with zero
                        // stretch / shrink so the preserved width
                        // doesn't justify away.
                        // Issue 331 — a preserved source space is
                        // still a source space; emit its glyph.
                        items.push(Item::Glue {
                            width: w,
                            stretch: 0.0,
                            shrink: 0.0,
                            word_space: true,
                        });
                        last_was_box = false;
                    } else {
                        // Pre: each preserved space is a Box (no break
                        // opportunity, no collapse). Emit the source
                        // glyph(s) so the PDF carries the visible
                        // whitespace.
                        let start = glyph_stream.len();
                        glyph_stream.extend(c.glyphs.iter().cloned());
                        let indices = start..glyph_stream.len();
                        items.push(Item::Box {
                            width: w,
                            glyph_indices: indices,
                        });
                        last_was_box = true;
                        // Issue 388 — a preserved-space Box is not a
                        // cursive content cluster; a following letter's
                        // boundary with it severs no join.
                        prev_box_cp = None;
                    }
                    pending_word.clear(); // Issue 306
                    joiner_pending = false; // Issue 355 — preserved-space scope: not suppressed
                    idx += 1;
                    continue;
                }
                // Issue 399 — the collapsible run's extent in FLAT
                // cluster indices, merged across segment boundaries
                // per the uniform scope rule (CSS Text 3 §4.1.1 —
                // element boundaries are transparent to collapsing).
                let run_end =
                    collapsible_run_end(clusters, cluster_spans, segments, span_pos, absolute_idx);
                // CSS Text 3 §4.1.1 — collapse to a single U+0020 SPACE.
                // Pick the ASCII-space cluster's width (the `\n` /
                // `\t` clusters may shape to wider glyphs and would
                // overshoot the visible gap). See `build_items`.
                let collapsed_w = clusters[absolute_idx..run_end]
                    .iter()
                    .find(|cl| cl.glyphs.first().and_then(|g| g.codepoint) == Some(0x20))
                    .map(|cl| cl.width)
                    .unwrap_or(c.width);
                if matches!(ws, WhiteSpaceValue::Nowrap) {
                    // Nowrap — collapse like Normal but emit the result
                    // as a Box so K-P can never break on it.
                    let start = glyph_stream.len();
                    if let Some(g0) = c.glyphs.first() {
                        glyph_stream.push(g0.clone());
                    }
                    let indices = start..glyph_stream.len();
                    items.push(Item::Box {
                        width: collapsed_w,
                        glyph_indices: indices,
                    });
                    last_was_box = true;
                    // Issue 388 — a collapsed-whitespace (nowrap) Box is
                    // not a cursive content cluster.
                    prev_box_cp = None;
                } else {
                    // Issue 306 (rule 1) — if the word immediately
                    // preceding this inter-word space is a single-char
                    // keep word for the segment's locale (Czech
                    // prepositions `k s v z o u a i`, English `a` / `I`),
                    // inject an `INFINITE_PENALTY` *before* the Glue. K-P
                    // treats a Glue as a legal break only when the item
                    // before it is a Box (`is_legal_breakpoint`); placing
                    // a non-breakable Penalty between the word's Box and
                    // this Glue makes the space non-breaking, so the
                    // one-letter word can never end a line. Equivalent to
                    // converting the inter-word space to U+00A0.
                    // Issue 306 (rule 1) — single-char keep word.
                    let mut make_nonbreaking = if let Some(lang) = keep_lang {
                        is_single_char_keep_word(&pending_word, lang)
                    } else {
                        false
                    };
                    // Issue 309 — generalized non-breaking glue. When the
                    // 306 rule did not already fire, peek the *following*
                    // word (the run of non-space clusters after this
                    // whitespace run) and test the preceding+following word
                    // pair against the keep-glue patterns (number+unit,
                    // name initial, section ref). A match makes the space
                    // non-breaking, exactly like converting it to U+00A0.
                    if !make_nonbreaking {
                        // Issue 399 — peek over the FLAT cluster list
                        // so the following word is visible even when
                        // it lives in a later segment (`10 <em>mm</em>`).
                        let next_word = peek_next_word(clusters, run_end);
                        if should_keep_glue(&pending_word, &next_word, keep_glue_lang) {
                            make_nonbreaking = true;
                        }
                    }
                    // Issue 355 scope addition (Prince 12 parity) — a
                    // U+2060 WORD JOINER (or legacy U+FEFF ZWNBSP)
                    // adjacent to this whitespace run suppresses the
                    // break opportunity between its neighbours
                    // (Unicode TR14 class WJ): either the run was
                    // PRECEDED by a joiner cluster (`joiner_pending`)
                    // or the first cluster AFTER the run is one. Same
                    // mechanics as the Issue 306/309 non-breaking
                    // glue — an `INFINITE_PENALTY` before the Glue.
                    // Issue 399 — the cluster after the merged run may
                    // belong to a LATER segment; gate the joiner check
                    // on that owning segment's zero-width-marker flag
                    // (in-segment runs resolve to this segment, which
                    // is the pre-399 `segment_zero_width` gate).
                    if !make_nonbreaking
                        && (joiner_pending
                            || (clusters.get(run_end).is_some_and(is_word_joiner_cluster)
                                && seg_of_cluster(cluster_spans, run_end)
                                    .is_some_and(|si| has_zero_width_marker(&segments[si]))))
                    {
                        make_nonbreaking = true;
                    }
                    if make_nonbreaking {
                        items.push(Item::Penalty {
                            width: 0.0,
                            penalty: INFINITE_PENALTY,
                            flagged: false,
                        });
                    }
                    items.push(Item::Glue {
                        width: collapsed_w,
                        stretch: collapsed_w / 2.0,
                        shrink: collapsed_w / 3.0,
                        // Issue 331 — collapsed inter-word source
                        // whitespace (same as the `build_items` fast
                        // path); a non-breaking 306/309 keep penalty
                        // before this glue does not change the fact
                        // that the source had a space here.
                        word_space: true,
                    });
                    last_was_box = false;
                }
                pending_word.clear();
                // Issue 355 — consumed at the Glue emit.
                joiner_pending = false;
                // Issue 399 — the merged run may extend past this
                // span's end; record the flat extent so later spans
                // skip the clusters this Glue already folded in.
                consumed_until = run_end;
                idx = run_end.min(c_end) - c_start;
            } else if segment_soft_hyphen && is_soft_hyphen_cluster(c) {
                // Issue 319 — author U+00AD SOFT HYPHEN. The cluster
                // shapes to a zero-advance, invisible glyph; replace it
                // with a flagged hyphenation `Item::Penalty` so the
                // line-breaker MAY break here and the line-placement loop
                // (the Issue 45 emit) renders a hyphen glyph at the line
                // end. We do NOT emit the U+00AD glyph itself, so the
                // soft hyphen leaves no mark mid-line.
                //
                // The penalty is only meaningful between two Boxes (K-P
                // breaks at Glue, or at a Penalty that follows a Box). A
                // soft hyphen with no preceding Box (word-initial, after
                // whitespace) is a no-op break hint — drop it. We also
                // need a hyphen advance for the width; without a glyph
                // for `-` the break would render nothing, so skip then.
                if last_was_box {
                    if let Some(width) = hyphen_advance {
                        items.push(Item::Penalty {
                            width,
                            // TeX default hyphenation penalty per
                            // Knuth-Plass §4 (paper value `p = 50`) —
                            // same score Issue 45 uses for dictionary
                            // breaks, so author hints and dictionary
                            // breaks compete on equal footing.
                            penalty: 50,
                            flagged: true,
                        });
                    }
                }
                // `last_was_box` stays as-is: the suppressed U+00AD does
                // not break the surrounding word's Box run, so a later
                // soft hyphen / dictionary break still sees a preceding
                // Box. The cluster emits no glyph and no Box. The
                // invisible soft hyphen also does not extend the in-
                // progress `pending_word` for the 306 / 309 keep rules.
                idx += 1;
            } else if segment_zero_width && is_zwsp_cluster(c) {
                // Issue 355 — U+200B ZERO WIDTH SPACE (synthesized for
                // `<wbr>`, or author-typed): a zero-width break
                // opportunity WITHOUT a hyphen. Suppress the cluster's
                // (invisible, default-ignorable) glyph entirely — so
                // neither the content stream nor the ToUnicode CMap
                // ever carries the U+200B — and emit a zero-width
                // *unflagged* `Item::Penalty { penalty: 0 }` in its
                // place: a free break opportunity that renders nothing
                // when chosen (the line-end hyphen emit keys off
                // `width > 0`).
                //
                // NOT gated on `hyphens` (unlike the U+00AD branch
                // above): `<wbr>` is an explicit author opportunity,
                // honoured even under `hyphens: none` (matches
                // browsers / CSS Text 3 §6.4, which scopes `hyphens`
                // to hyphenation opportunities only).
                //
                // The penalty is meaningful only after a Box (K-P
                // breaks at Glue-after-Box or at a Penalty; after a
                // Glue the opportunity already exists, and at
                // paragraph start a break would make an empty line) —
                // use `items.last()` rather than `last_was_box` so a
                // `<wbr>`-synthesized single-cluster segment still
                // sees the PREVIOUS segment's word Box. `white-space:
                // pre | nowrap` suppresses soft wrapping entirely
                // (CSS Text 3 §3), and a pending U+2060 WORD JOINER
                // wins over an adjacent break opportunity (UAX #14).
                if ws.allows_soft_wrap()
                    && !joiner_pending
                    && matches!(items.last(), Some(Item::Box { .. }))
                {
                    items.push(Item::Penalty {
                        width: 0.0,
                        penalty: 0,
                        flagged: false,
                    });
                }
                // `last_was_box` stays as-is (mirror of the U+00AD
                // branch): the invisible marker does not break the
                // surrounding word's Box run and does not extend
                // `pending_word`.
                joiner_pending = false;
                idx += 1;
            } else if segment_zero_width && is_word_joiner_cluster(c) {
                // Issue 355 scope addition (Prince 12 parity) — U+2060
                // WORD JOINER (+ U+FEFF in its legacy ZWNBSP role): a
                // zero-width NON-breaking marker. No glyph, no advance;
                // it arms `joiner_pending` so the next break-opportunity
                // emit (inter-word Glue, hyphenation / word-break /
                // U+200B penalty) is suppressed — the Issue 309
                // non-breaking glue semantics at zero width. The
                // preceding-glue direction ("space then joiner") is
                // handled by the whitespace branch's `run_end` peek.
                joiner_pending = true;
                idx += 1;
            } else {
                // Inject a hyphenation penalty *before* this Box if its
                // segment-relative byte offset matches one of the
                // breakpoints recorded for this segment, and the
                // previous item in the stream was a Box (a penalty
                // between Glue and Box is meaningless — K-P only
                // breaks at Glue or at a Penalty that follows a Box).
                //
                // Issue 355 scope addition — a U+2060 WORD JOINER
                // between the previous Box and this one suppresses
                // every break opportunity at this boundary (the
                // hyphenation breakpoint and the Issue 210 word-break /
                // overflow-wrap penalties alike).
                if last_was_box && !joiner_pending {
                    if let (Some(offset), Some(width)) = (c.byte_offset, hyphen_advance) {
                        if hyphen_breakpoints.contains(&offset) {
                            items.push(Item::Penalty {
                                width,
                                // TeX default hyphenation penalty per
                                // Knuth-Plass §4 (paper value `p = 50`).
                                penalty: 50,
                                flagged: true,
                            });
                        }
                    }
                    // Issue 210 — CSS Text 4 §5 break-opportunity
                    // injection. The cascade carries the resolved
                    // `word-break` / `overflow-wrap` keywords on every
                    // segment; this is where they fire.
                    //
                    // * `word-break: break-all` (CSS Text 4 §5.1) —
                    //   emit a free break opportunity (penalty `0`)
                    //   between every pair of typographic characters.
                    //   K-P prefers these to glue stretch only when
                    //   forced to, so paragraphs that fit without
                    //   mid-word breaks stay byte-identical.
                    // * `overflow-wrap: break-word | anywhere`
                    //   (CSS Text 4 §5.2) — emit a *high-penalty*
                    //   break opportunity. K-P uses these only as a
                    //   last resort, matching the spec's "break only
                    //   when otherwise overflowing" wording. The
                    //   spec's `anywhere` extra effect — counting the
                    //   break into min-content — is recorded in the
                    //   cascade but not yet consumed by intrinsic
                    //   sizing; see [`OverflowWrapValue::Anywhere`].
                    // * `word-break: break-word` is a legacy synonym
                    //   for `overflow-wrap: anywhere` per CSS Text 4
                    //   §5.1; we fold it into the same path.
                    let wb = segment.style.word_break;
                    let ow = segment.style.overflow_wrap;
                    // Issue 388 — script-gate the mid-word break. CSS
                    // Text 3 §5.1 requires that a cursive script broken
                    // under `word-break` / `overflow-wrap` is still
                    // shaped as if the word were whole (final/initial
                    // joining forms must appear at the break). The shaped
                    // glyph stream is computed once and is NOT re-shaped
                    // at the chosen break, so breaking inside a
                    // cursive-joining run (Arabic, Syriac, Mongolian,
                    // N'Ko, …) would strand a medial form at the line
                    // edge. Suppress the break when BOTH sides of this
                    // boundary are cursive-joining (the previous content
                    // Box and this cluster) — no break is strictly
                    // better than a broken shape, and it matches the
                    // conservative behaviour browsers fall back to here.
                    // A boundary with a non-cursive neighbour (e.g. the
                    // Latin↔Arabic transition in mixed text) severs no
                    // join and stays a legal break. Applies to BOTH the
                    // `break-all` free break and the `overflow-wrap` /
                    // `break-word` last-resort break so no stale joining
                    // form is reachable via any `word-break` keyword.
                    let cur_cp = c.glyphs.first().and_then(|g| g.codepoint);
                    let severs_cursive_join = prev_box_cp
                        .is_some_and(otisk_text::is_cursive_joining_codepoint)
                        && cur_cp.is_some_and(otisk_text::is_cursive_joining_codepoint);
                    if !severs_cursive_join {
                        if matches!(wb, WordBreakValue::BreakAll) {
                            items.push(Item::Penalty {
                                width: 0.0,
                                penalty: 0,
                                flagged: false,
                            });
                        } else if matches!(
                            ow,
                            OverflowWrapValue::BreakWord | OverflowWrapValue::Anywhere
                        ) || matches!(wb, WordBreakValue::BreakWord)
                        {
                            items.push(Item::Penalty {
                                width: 0.0,
                                // Just below `INFINITE_PENALTY` — K-P
                                // never breaks here unless every other
                                // option violates the line-width
                                // constraint. Matches the spec's
                                // "last-resort" wording.
                                penalty: 900,
                                flagged: false,
                            });
                        }
                    }
                }
                let start = glyph_stream.len();
                // Issue 96 — `GlyphFragment` is `!Copy`; clone per glyph.
                glyph_stream.extend(c.glyphs.iter().cloned());
                let indices = start..glyph_stream.len();
                items.push(Item::Box {
                    width: c.width,
                    glyph_indices: indices,
                });
                last_was_box = true;
                // Issue 388 — record this content cluster's source
                // codepoint so the next break-all boundary can test
                // whether it sits inside a cursive-joining run.
                prev_box_cp = c.glyphs.first().and_then(|g| g.codepoint);
                // Issue 355 — the joiner's suppression is consumed at
                // this boundary.
                joiner_pending = false;
                // Issue 306 (rule 1) / Issue 309 — accumulate this
                // cluster's source character onto the in-progress word so
                // the next inter-word Glue can test whether the word (a)
                // is a single-char keep word (306) or (b) forms a
                // non-breaking unit with the following word (309). Tracked
                // when either rule could apply for this segment.
                if track_words {
                    match c
                        .glyphs
                        .first()
                        .and_then(|g| g.codepoint)
                        .and_then(char::from_u32)
                    {
                        Some(ch) => pending_word.push(ch),
                        // Unrecoverable codepoint → poison the word so it
                        // is never mistaken for a single-char keep word.
                        None => pending_word.push('\u{FFFD}'),
                    }
                }
                let _ = absolute_idx; // keep for future per-cluster diagnostics
                idx += 1;
            }
        }
        // CSS 2.1 §8.3 / §8.4 — emit the trailing-edge box AFTER the
        // segment's clusters so the next segment's first glyph starts
        // past the closing inline element's right padding and margin.
        // The box goes before the space the element ends with, if it
        // does: a break at that space leaves the edge on the element's
        // own line instead of opening the next one with it.
        if segment.trailing_edge_pt != 0.0 {
            let closing = items[segment_items_start..]
                .iter()
                .rev()
                .take_while(|it| match it {
                    Item::Box { .. } => false,
                    Item::Glue { word_space, .. } => *word_space,
                    Item::Penalty { penalty, .. } => *penalty > MINUS_INFINITE_PENALTY,
                })
                .count();
            let at = items.len() - closing;
            // An element of white space alone has nothing to go after.
            let at = if at == segment_items_start {
                items.len()
            } else {
                at
            };
            items.insert(
                at,
                Item::Box {
                    width: segment.trailing_edge_pt,
                    glyph_indices: 0..0,
                },
            );
            // Issue 388 — a closing inline element's `padding-right`
            // box physically separates this run from the next; it is
            // not a cursive content cluster, so don't let it gate a
            // following cross-segment break-all boundary.
            prev_box_cp = None;
        }
    }

    // Issue 306 (rule 2) — runt prevention. Before appending the
    // paragraph terminator, discourage the paragraph's last line from
    // being a single short word ("runt"). We make the *last* inter-word
    // Glue non-breaking (inject an `INFINITE_PENALTY` before it) when the
    // final word is narrower than `RUNT_THRESHOLD_PT`. That binds the
    // final two words together — K-P then re-balances the earlier breaks
    // and pulls a word down from the previous line, so the last line
    // carries at least two words instead of a lone runt.
    //
    // Gated on `features.any_keep_locale` (a keep-locale `lang` somewhere
    // in the paragraph). Parity: the WASM-parity fixtures have no `lang`,
    // so this never runs for them and the legacy item stream is preserved.
    if features.any_keep_locale {
        apply_runt_prevention(&mut items);
    }
    // A hyphen break inside the final word can strand a fragment as short
    // as a runt word ("situ- / ace."), whatever the language: dictionary
    // hyphenation in any `lang`, or an author's `&shy;` with no `lang` at
    // all. Gated on hyphenation being in play, so the WASM-parity fixtures
    // (no `hyphens: auto`, no U+00AD) keep their item stream.
    if features.any_hyphens || features.any_soft_hyphen {
        // The last *breakable* inter-word glue. When the runt rule above has
        // already made the final space non-breaking (its Penalty now precedes
        // that Glue), this finds the space before it, so `word_start` spans the
        // bound pair ("bude situace."). That is intended: the pair always sits
        // together on the last line, so a hyphen in either word with a short
        // tail would strand that tail there.
        let word_start = items
            .iter()
            .enumerate()
            .rev()
            .skip_while(|(i, it)| {
                !(*i > 0
                    && matches!(it, Item::Glue { .. })
                    && matches!(items[i - 1], Item::Box { .. }))
            })
            .map(|(i, _)| i + 1)
            .next()
            .unwrap_or(0);
        suppress_short_final_hyphen_tails(&mut items, word_start, RUNT_THRESHOLD_PT);
    }

    // Paragraph terminator — same trick the spike uses. Synthetic
    // fill glue, not a source space (Issue 331: `word_space: false`).
    items.push(Item::Glue {
        width: 0.0,
        stretch: 1e9,
        shrink: 0.0,
        word_space: false,
    });
    items.push(Item::Penalty {
        width: 0.0,
        penalty: MINUS_INFINITE_PENALTY,
        flagged: false,
    });
    items
}

/// Width below which a paragraph's last word, or the tail of a hyphenated
/// last word, counts as a runt. Tuned against the engine's 12 pt body text
/// (≈ 6 pt per lowercase glyph), so it catches lone 1–3-character last
/// words (`a`, `to`, `the`) and fragments like `ace.` while leaving longer
/// trailing words alone. Absolute (in pt) so the rule is independent of
/// column width. Shared by [`apply_runt_prevention`] and
/// [`suppress_short_final_hyphen_tails`].
const RUNT_THRESHOLD_PT: f32 = 24.0;

/// Issue 306 (rule 2) — runt-prevention post-pass over the built item
/// stream (before the paragraph terminator is appended).
///
/// Finds the last inter-word break opportunity — the trailing
/// `Box ( Glue )` boundary nearest the end of `items` where the Glue is
/// a legal K-P break — sums the widths of the Box run *after* it (the
/// paragraph's final word), and, when that final word is narrower than
/// [`RUNT_THRESHOLD_PT`], inserts an `INFINITE_PENALTY` immediately
/// before that Glue. K-P can no longer break there, so the final word
/// keeps company with the one before it and the last line is never a
/// lone short word.
///
/// No-op when:
/// * there is no inter-word Glue (single-word paragraph — nothing to
///   pull down), or
/// * the final word is already wide enough (`>= RUNT_THRESHOLD_PT`), or
/// * the last Glue is already non-breaking (a single-char keep Penalty
///   from rule 1 already precedes it — we must not double-insert).
fn apply_runt_prevention(items: &mut Vec<Item>) {
    // Locate the last Glue whose preceding item is a Box (the only Glue
    // shape K-P treats as a legal break — `is_legal_breakpoint`). Scan
    // from the end so we find the boundary nearest the paragraph end.
    let mut last_glue: Option<usize> = None;
    for i in (1..items.len()).rev() {
        if matches!(items[i], Item::Glue { .. }) && matches!(items[i - 1], Item::Box { .. }) {
            last_glue = Some(i);
            break;
        }
    }
    let Some(glue_idx) = last_glue else {
        return; // no inter-word break → single word → nothing to do
    };
    // Final word = the run of Box widths after this Glue to the end of
    // the (terminator-free) item stream. Trailing-padding Boxes count
    // toward the width but that only makes the word read as wider, which
    // is the safe direction (it won't *cause* a false runt).
    let final_word_w: f32 = items[glue_idx + 1..]
        .iter()
        .filter_map(|it| match it {
            Item::Box { width, .. } => Some(*width),
            _ => None,
        })
        .sum();
    if final_word_w == 0.0 || final_word_w >= RUNT_THRESHOLD_PT {
        return;
    }
    // Don't double-insert if rule 1 already made this space
    // non-breaking (the item before the Glue is already a Penalty, so
    // the Glue is not a legal break anyway).
    if matches!(items[glue_idx - 1], Item::Penalty { .. }) {
        return;
    }
    items.insert(
        glue_idx,
        Item::Penalty {
            width: 0.0,
            penalty: INFINITE_PENALTY,
            flagged: false,
        },
    );
}

/// Runt prevention for hyphen breaks: in the paragraph's final word
/// (`items[word_start..]`), make every flagged (hyphen) penalty whose tail,
/// the Box widths after it to the end of the stream, is narrower than
/// `threshold_pt` infinite. A break there would leave that tail alone on the
/// paragraph's last line ("do- / bře."). Breaks with a wide enough tail stay
/// as they were, so a long final word can still hyphenate.
pub(crate) fn suppress_short_final_hyphen_tails(
    items: &mut [Item],
    word_start: usize,
    threshold_pt: f32,
) {
    let mut tail = 0.0_f32;
    for i in (word_start..items.len()).rev() {
        match &mut items[i] {
            Item::Box { width, .. } => tail += *width,
            Item::Penalty {
                penalty,
                flagged: true,
                ..
            } if tail > 0.0 && tail < threshold_pt => *penalty = INFINITE_PENALTY,
            _ => {}
        }
    }
}

/// `true` iff `segment` requests hyphenation-aware breaking — i.e.
/// `hyphens: auto` is in effect *and* the box-tree walk resolved an
/// ancestor `lang` attribute onto a supported `Lang` variant.
///
/// The function is the single load-bearing predicate for entering the
/// hyphenation code path. The five baseline WASM-parity fixtures have
/// neither condition (default `hyphens: manual`, no `lang` attribute),
/// so this returns `false` for every cluster span in those fixtures.
///
/// Issue 342 — the casing-only `Lang` variants (Turkish / Azerbaijani,
/// resolved for locale-aware `text-transform` tailoring) carry no
/// hyphenation dictionary, so they keep the pre-342 no-hyphenation
/// fast path.
fn can_hyphenate(segment: &InlineSegment) -> bool {
    segment.style.hyphens == HyphensValue::Auto
        && segment.lang.is_some_and(Lang::has_hyphenation_patterns)
}

/// Issue 319 — `true` iff `segment` honours author U+00AD SOFT HYPHEN
/// break hints: `hyphens` is `manual` (the CSS default) or `auto`, and
/// the segment text actually contains at least one soft hyphen.
///
/// Unlike [`can_hyphenate`], this is **lang-independent** — the soft
/// hyphen is an author-placed literal, not a dictionary-derived break,
/// so it works for any `lang` (or none). `hyphens: none` returns `false`
/// (soft hyphens are ignored entirely, CSS Text 3 §6.4).
///
/// Gating the long path on the soft hyphen being *present* keeps every
/// soft-hyphen-free paragraph on the byte-identical pre-Issue-319 fast
/// path (the WASM-parity fixtures contain no U+00AD).
fn honors_soft_hyphen(segment: &InlineSegment) -> bool {
    segment.style.hyphens != HyphensValue::None
        && segment.text.contains(otisk_text::hyphenation::SOFT_HYPHEN)
}

/// Issue 319 — `true` iff this cluster's source codepoint is U+00AD
/// SOFT HYPHEN. Such a cluster shapes to a zero-advance glyph (gid for
/// the soft hyphen) so it is invisible mid-line; the item builder turns
/// it into a flagged hyphenation penalty (a legal break that renders a
/// hyphen glyph only when chosen as a line end) instead of emitting its
/// box.
fn is_soft_hyphen_cluster(c: &Cluster) -> bool {
    c.glyphs.first().and_then(|g| g.codepoint)
        == Some(u32::from(otisk_text::hyphenation::SOFT_HYPHEN))
}

/// Issue 355 — `true` iff `segment` contains at least one zero-width
/// line-break marker the item builder must special-case:
///
/// * **U+200B ZERO WIDTH SPACE** (synthesized by the box-tree builder
///   for `<wbr>`, or author-typed) — a zero-width break *opportunity*:
///   the cluster is suppressed and replaced by an unflagged zero-width
///   `Item::Penalty` (no glyph, no hyphen on break).
/// * **U+2060 WORD JOINER** (+ U+FEFF in its legacy ZWNBSP role —
///   Prince 12 parity scope addition) — the inverse: a zero-width
///   NON-breaking marker that *suppresses* any break opportunity
///   between its neighbours (the Issue 309 non-breaking glue, but
///   zero-width).
///
/// Unlike [`honors_soft_hyphen`] this is **not** gated on `hyphens` —
/// `<wbr>` / U+200B is an explicit author break opportunity and works
/// even under `hyphens: none` (matches browsers; U+00AD does not).
/// Gating the long path on a marker being *present* keeps marker-free
/// paragraphs on the byte-identical fast path (the WASM-parity
/// fixtures contain none of these codepoints).
fn has_zero_width_marker(segment: &InlineSegment) -> bool {
    segment.text.contains(['\u{200B}', '\u{2060}', '\u{FEFF}'])
}

/// Issue 355 — `true` iff this cluster's source codepoint is U+200B
/// ZERO WIDTH SPACE. Shapes as a default-ignorable (zero-advance,
/// invisible) glyph; the item builder suppresses the glyph entirely
/// and emits a zero-width unflagged break penalty in its place, so
/// neither rendering nor text extraction ever sees the U+200B.
fn is_zwsp_cluster(c: &Cluster) -> bool {
    c.glyphs.first().and_then(|g| g.codepoint) == Some(0x200B)
}

/// Issue 355 scope addition — `true` iff this cluster's source
/// codepoint is U+2060 WORD JOINER or U+FEFF ZERO WIDTH NO-BREAK SPACE
/// (the pre-Unicode-3.2 spelling of the same semantics; U+FEFF's BOM
/// role only applies at stream start, which the HTML parser strips).
fn is_word_joiner_cluster(c: &Cluster) -> bool {
    matches!(
        c.glyphs.first().and_then(|g| g.codepoint),
        Some(0x2060 | 0xFEFF)
    )
}

/// Issue 306 — resolve the segment's [`Lang`] *only if* it has a
/// non-empty single-char keep set (Czech / English). Returns `None`
/// for segments with no `lang`, or a `lang` whose keep set is empty
/// (German / French / unsupported) — those segments take the
/// pre-Issue-306 break positions unchanged.
fn keep_lang_of(segment: &InlineSegment) -> Option<Lang> {
    let lang = segment.lang?;
    if lang.single_char_keep_set().is_empty() {
        None
    } else {
        Some(lang)
    }
}

/// Issue 306 — `true` iff `chars` is exactly one alphabetic character
/// that belongs to `lang`'s single-char keep set (matched ASCII-case-
/// insensitively, so an uppercase `K` / `A` / `I` matches the
/// lowercase set entry).
fn is_single_char_keep_word(chars: &[char], lang: Lang) -> bool {
    if chars.len() != 1 {
        return false;
    }
    let c = chars[0].to_ascii_lowercase();
    lang.single_char_keep_set().contains(&c)
}

/// Issue 306 — scan one segment's cluster span for a single-char keep
/// word that is followed by inter-word whitespace (i.e. a word that
/// could be stranded at a line end). Used as the long-path gate so a
/// paragraph with no such word stays on the byte-identical fast path.
///
/// A "word" is a maximal run of non-space clusters; its characters are
/// recovered from each cluster's first glyph `codepoint`. The trailing
/// word (no following space) is intentionally ignored — it can never be
/// the last word on a non-final line.
fn paragraph_has_keep_word(seg_clusters: &[Cluster], segment: &InlineSegment) -> bool {
    let Some(lang) = keep_lang_of(segment) else {
        return false;
    };
    let mut word: Vec<char> = Vec::new();
    for c in seg_clusters {
        if c.is_space {
            if is_single_char_keep_word(&word, lang) {
                return true;
            }
            word.clear();
        } else if let Some(ch) = c
            .glyphs
            .first()
            .and_then(|g| g.codepoint)
            .and_then(char::from_u32)
        {
            word.push(ch);
        } else {
            // A cluster with no recoverable codepoint can't be a
            // single-char keep word; treat it as a multi-char word so
            // the rule doesn't mis-fire.
            word.push('\u{FFFD}');
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Issue 309 — generalized non-breaking glue (number+unit, name initials,
// section refs). Lightweight token classification driven off the same
// `pending_word` accumulation the 306 rule uses, plus a one-word
// look-ahead at the inter-word Glue emit point. A matching pattern makes
// that inter-word space non-breaking (an `INFINITE_PENALTY` before the
// Glue ≡ U+00A0), so common typographic units never break across lines.
// ---------------------------------------------------------------------------

/// Issue 309 — recover the characters of the next "word" (maximal run of
/// non-space clusters) starting at `from` in `seg_clusters`. Used to
/// peek the token *after* an inter-word space so [`should_keep_glue`] can
/// classify the (previous, next) word pair. A cluster with no recoverable
/// codepoint contributes U+FFFD so it can never be mistaken for a unit /
/// abbreviation / digit.
fn peek_next_word(seg_clusters: &[Cluster], from: usize) -> Vec<char> {
    let mut word: Vec<char> = Vec::new();
    let mut i = from;
    while i < seg_clusters.len() && !seg_clusters[i].is_space {
        match seg_clusters[i]
            .glyphs
            .first()
            .and_then(|g| g.codepoint)
            .and_then(char::from_u32)
        {
            Some(ch) => word.push(ch),
            None => word.push('\u{FFFD}'),
        }
        i += 1;
    }
    word
}

/// Issue 309 — currency / leading-symbol set for the number+unit family
/// (`€20`, `$5`, `£3`, `¥100`). Bound to a number on either side.
fn is_currency_symbol(c: char) -> bool {
    matches!(c, '€' | '$' | '£' | '¥' | '₽' | '₹' | '¢')
}

/// Issue 309 — trailing post-number symbols / sign units (`100 %`,
/// `90 °`, `5 ‰`). These read as a unit when they follow a number.
fn is_post_number_unit_symbol(c: char) -> bool {
    matches!(c, '%' | '°' | '‰' | '℃' | '℉')
}

/// Issue 309 — `true` iff every char of `word` is an ASCII / Unicode
/// decimal digit, allowing an embedded decimal / thousands separator
/// (`.` `,`) and a leading sign. Empty / all-separator words are not
/// numbers. Used to recognise the number side of a number+unit pair.
fn word_is_number(word: &[char]) -> bool {
    let mut saw_digit = false;
    for (i, &c) in word.iter().enumerate() {
        if c.is_ascii_digit() {
            saw_digit = true;
        } else if matches!(c, '.' | ',' | '\u{00A0}' | '\u{202F}') {
            // separators are only valid between digits
        } else if (c == '+' || c == '-') && i == 0 {
            // leading sign
        } else {
            return false;
        }
    }
    saw_digit
}

/// Issue 309 — the closed set of measurement-unit tokens that bind to a
/// preceding number (`10 mm`, `5 kg`, `2 ml`). ASCII-case-sensitive
/// matching against the canonical SI / common-unit spellings keeps the
/// rule conservative — an ordinary lowercase word like "in" or "s" is
/// *not* treated as a unit here to avoid false positives on prose; only
/// the unambiguous physical-unit spellings qualify.
fn word_is_unit(word: &[char]) -> bool {
    // Build a short string for the comparison (units are 1–4 chars).
    if word.is_empty() || word.len() > 4 {
        return false;
    }
    // A trailing ASCII `.` (e.g. an abbreviation at sentence end) is
    // allowed but stripped for the lookup so "mm." still matches "mm".
    let end = if word.last() == Some(&'.') {
        word.len() - 1
    } else {
        word.len()
    };
    let s: String = word[..end].iter().collect();
    const UNITS: &[&str] = &[
        // length
        "mm", "cm", "dm", "m", "km", "µm", "nm", "in", "ft", "yd", "mi", // mass
        "mg", "g", "kg", "t", "lb", "oz", // volume
        "ml", "cl", "dl", "l", "L", "m³", "cm³", // area
        "ha", "m²", "cm²", "km²", // time
        "ms", "s", "min", "h", // data
        "B", "kB", "MB", "GB", "TB", "Kb", "Mb", "Gb",
        // freq / power / electrical / temperature-scale
        "Hz", "kHz", "MHz", "GHz", "W", "kW", "MW", "V", "kV", "A", "mA", "Ω", "K", "J", "N", "Pa",
        "bar", "px", "pt", "em",
    ];
    UNITS.contains(&s.as_str())
}

/// Issue 309 — `true` iff `word` is a name initial: a single (upper- or
/// lower-) case letter followed by a literal `.` (`J.`, `A.`). Keeps the
/// initial with the following name token (`J. Tenniel`).
fn word_is_initial(word: &[char]) -> bool {
    word.len() == 2 && word[0].is_alphabetic() && word[1] == '.'
}

/// Issue 309 — the section / reference abbreviations that bind to a
/// following number or `§` (`Fig. 3`, `p. 12`, `No. 5`, `§ 4`). The base
/// set is script-universal; `lang` widens it with locale spellings
/// (Czech `obr.` / `čl.` / `str.`, German `Abb.` / `Nr.` / `S.`).
fn word_is_section_abbrev(word: &[char], lang: Option<Lang>) -> bool {
    // A bare `§` / `¶` / `№` is itself a section sign.
    if word.len() == 1 && matches!(word[0], '§' | '¶' | '№') {
        return true;
    }
    // Otherwise require a trailing `.` (an abbreviation marker).
    if word.last() != Some(&'.') || word.len() < 2 {
        return false;
    }
    let s: String = word[..word.len() - 1].iter().collect();
    // Universal English/Latin abbreviations (case-sensitive on the
    // canonical spelling; `No`/`Nr` capitalised, the rest lowercase).
    const BASE: &[&str] = &[
        "Fig", "fig", "p", "pp", "No", "no", "Nr", "vol", "Vol", "ch", "Ch", "sec", "Sec", "eq",
        "Eq", "ref", "Ref", "art", "Art",
    ];
    if BASE.contains(&s.as_str()) {
        return true;
    }
    match lang {
        Some(Lang::Czech) => matches!(s.as_str(), "obr" | "čl" | "str" | "tab" | "kap" | "s"),
        Some(Lang::German1996) => matches!(s.as_str(), "Abb" | "S" | "Kap" | "Tab" | "Nr"),
        Some(Lang::French) => matches!(s.as_str(), "p" | "fig" | "no" | "vol" | "chap"),
        _ => false,
    }
}

/// Issue 309 — `true` iff the next word is a numeric / section reference
/// that should stay attached to a preceding section abbreviation (a
/// number, or a bare `§` / `№`).
fn word_is_ref_number(word: &[char]) -> bool {
    if word_is_number(word) {
        return true;
    }
    word.len() == 1 && matches!(word[0], '§' | '№' | '¶')
}

// ---------------------------------------------------------------------------
// Issue 353 — ČSN 01 6910 expanded non-breaking rules (locale cs). Same
// penalty-on-glue mechanism as 306/309: a matching (prev, next) pair makes
// the inter-token space non-breaking. Every rule below is gated on
// `lang == Some(Lang::Czech)` inside [`should_keep_glue`], so non-cs (and
// no-`lang`) content keeps the pre-353 break positions byte-for-byte and the
// WASM-parity fast path is untouched (parity fixtures carry no `lang`).
// ---------------------------------------------------------------------------

/// Issue 353 — `true` iff `word` is a bare integer (one or more ASCII
/// digits, no separators / sign). The day / month / year tokens of a
/// numeric date are bare integers; a trailing `.` is handled separately by
/// [`word_is_day_or_month_ordinal`].
fn word_is_bare_integer(word: &[char]) -> bool {
    !word.is_empty() && word.iter().all(char::is_ascii_digit)
}

/// Issue 353 — `true` iff `word` is an ordinal-style date component: one or
/// two ASCII digits followed by a literal `.` (`1.`, `12.`, `20.`). Used for
/// the day / month fields of `1. 1. 2026` and for ordinal+noun (`20. století`).
fn word_is_day_or_month_ordinal(word: &[char]) -> bool {
    let n = word.len();
    if n < 2 || word[n - 1] != '.' {
        return false;
    }
    let digits = &word[..n - 1];
    (1..=2).contains(&digits.len()) && digits.iter().all(char::is_ascii_digit)
}

/// Issue 353 — `true` iff `word` is a Czech month name (any grammatical
/// case the genitive/nominative forms a date uses), matched
/// case-insensitively. Covers both nominative (`leden`) and the genitive
/// date form (`ledna`) for every month.
fn word_is_czech_month(word: &[char]) -> bool {
    if word.is_empty() || word.len() > 9 {
        return false;
    }
    let s: String = word.iter().flat_map(|c| c.to_lowercase()).collect();
    const MONTHS: &[&str] = &[
        "leden",
        "ledna",
        "únor",
        "února",
        "březen",
        "března",
        "duben",
        "dubna",
        "květen",
        "května",
        "červen",
        "června",
        "červenec",
        "července",
        "srpen",
        "srpna",
        "září",
        "říjen",
        "října",
        "listopad",
        "listopadu",
        "prosinec",
        "prosince",
    ];
    MONTHS.contains(&s.as_str())
}

/// Issue 353 — `true` iff `word` is a clock time written without internal
/// spaces: `HH.MM` or `HH:MM` (1–2 hour digits, `.`/`:`, exactly 2 minute
/// digits), optionally with a trailing seconds group. Recognised so a
/// following `h` / `hod` stays attached (`12.30 h`).
fn word_is_time(word: &[char]) -> bool {
    // Split on the first `.`/`:` separator.
    let sep = word.iter().position(|&c| c == ':' || c == '.');
    let Some(sep) = sep else {
        return false;
    };
    let hours = &word[..sep];
    if hours.is_empty() || hours.len() > 2 || !hours.iter().all(char::is_ascii_digit) {
        return false;
    }
    // The remainder is one or more `:`/`.`-separated 2-digit groups.
    let rest = &word[sep..];
    let mut i = 0;
    let mut groups = 0;
    while i < rest.len() {
        if rest[i] != ':' && rest[i] != '.' {
            return false;
        }
        i += 1;
        let g_start = i;
        while i < rest.len() && rest[i].is_ascii_digit() {
            i += 1;
        }
        if i - g_start != 2 {
            return false;
        }
        groups += 1;
    }
    groups >= 1
}

/// Issue 353 — `true` iff `word` is the closed set of Czech time-unit
/// suffixes that bind to a preceding clock time (`12.30 h`, `9.00 hod`).
fn word_is_czech_time_unit(word: &[char]) -> bool {
    matches!(word, ['h'] | ['h', 'o', 'd'] | ['h', 'o', 'd', '.'])
}

/// Issue 353 — `true` iff `word` is a single Roman/Czech letter followed by
/// a literal `.` — one part of a multi-token abbreviation like `s. r. o.`,
/// `a. s.`, `př. n. l.`. (`př.` has two letters, handled by
/// [`word_is_czech_abbrev_part`].)
fn word_is_abbrev_part(word: &[char]) -> bool {
    word.len() == 2 && word[0].is_alphabetic() && word[1] == '.'
}

/// Issue 353 — `true` iff `word` is a part of a known multi-token Czech
/// abbreviation: a single letter + `.` (`s.`, `r.`, `o.`, `a.`, `v.`,
/// `t.`, `n.`, `l.`) or the two-letter `př.`. Conservative: only these
/// abbreviation-part shapes qualify, so ordinary `.`-terminated words don't
/// trigger the rule.
fn word_is_czech_abbrev_part(word: &[char]) -> bool {
    if word_is_abbrev_part(word) {
        return true;
    }
    // `př.` — the only multi-letter part in our abbreviation set.
    let s: String = word.iter().flat_map(|c| c.to_lowercase()).collect();
    s == "př."
}

/// Issue 353 — `true` iff `word` is an ordinary lowercase / capitalised
/// Czech word (a noun the preceding number / ordinal quantifies). Used for
/// `5 mloků`, `200 Kč`, `20. století`. Requires the first char to be
/// alphabetic and the word to contain no digit, so a number+number pair
/// (handled by the date rule) is never mistaken for number+noun.
fn word_is_plain_word(word: &[char]) -> bool {
    !word.is_empty()
        && word[0].is_alphabetic()
        && word.iter().all(|c| c.is_alphabetic() || *c == '.')
}

/// Issue 353 — Czech expanded non-breaking rules. Returns `true` when the
/// (`prev`, `next`) inter-word pair must stay together under ČSN 01 6910 for
/// Czech-locale content. Mirrors the 309 conservatism: only clearly-shaped
/// patterns fire.
fn should_keep_glue_czech(prev: &[char], next: &[char]) -> bool {
    // Dates — numeric `1. 1. 2026`:
    //   day  `1.` + month `1.`   → ordinal + ordinal
    //   month `1.` + year `2026` → ordinal + bare integer
    if word_is_day_or_month_ordinal(prev)
        && (word_is_day_or_month_ordinal(next) || word_is_bare_integer(next))
    {
        return true;
    }
    // Dates — textual `1. ledna 2026`:
    //   day `1.` + month name `ledna`  → ordinal + month
    //   month name `ledna` + year `2026`
    if word_is_day_or_month_ordinal(prev) && word_is_czech_month(next) {
        return true;
    }
    if word_is_czech_month(prev) && word_is_bare_integer(next) {
        return true;
    }
    // Times — `12.30 h` / `12:30 hod`.
    if word_is_time(prev) && word_is_czech_time_unit(next) {
        return true;
    }
    // Multi-token abbreviations — `s. r. o.`, `a. s.`, `př. n. l.`:
    // non-breaking *between* the abbreviation's parts.
    if word_is_czech_abbrev_part(prev) && word_is_czech_abbrev_part(next) {
        return true;
    }
    // Thousands separator — `1 234 567`. A clear digit-group sequence:
    // `next` is a 3-digit group and `prev` is a leading group (1–3 digits).
    // Conservative: both sides must be bare integers, so a bare `1234567`
    // (no spaces) is untouched and two unrelated numbers like a date's day
    // and year never collapse (those carry an ordinal `.` on the day).
    if word_is_bare_integer(prev)
        && (1..=3).contains(&prev.len())
        && word_is_bare_integer(next)
        && next.len() == 3
    {
        return true;
    }
    // Number + noun it quantifies — `5 mloků`, `200 Kč`.
    if word_is_number(prev) && word_is_plain_word(next) {
        return true;
    }
    // Ordinal + noun — `20. století`, `1. díl`.
    if word_is_day_or_month_ordinal(prev) && word_is_plain_word(next) {
        return true;
    }
    false
}

/// Issue 309 — the load-bearing classifier. Given the `prev` word (the
/// token immediately before an inter-word space) and the `next` word
/// (the token immediately after it), return `true` when the space should
/// be non-breaking. `lang` only widens the section-ref abbreviation set;
/// the number+unit + initial families are locale-independent.
///
/// Patterns:
/// * **Number + unit** — `prev` numeric, `next` a unit (`10 mm`); or
///   `prev` numeric, `next` a post-number symbol (`100 %`); or `prev` a
///   currency symbol, `next` numeric (`€ 20`).
/// * **Name initial** — `prev` a single-letter initial `X.`, `next` a
///   capitalised name token (`J. Tenniel`).
/// * **Section ref** — `prev` a section abbreviation, `next` a number or
///   `§` (`Fig. 3`, `§ 4`).
/// * **Issue 353 (cs only)** — dates, times, multi-token abbreviations,
///   number/ordinal + noun. See [`should_keep_glue_czech`].
fn should_keep_glue(prev: &[char], next: &[char], lang: Option<Lang>) -> bool {
    if prev.is_empty() || next.is_empty() {
        return false;
    }
    // Number + unit (universal).
    if word_is_number(prev)
        && (word_is_unit(next) || (next.len() == 1 && is_post_number_unit_symbol(next[0])))
    {
        return true;
    }
    // Currency symbol + number (`€ 20`, `$ 5`).
    if prev.len() == 1 && is_currency_symbol(prev[0]) && word_is_number(next) {
        return true;
    }
    // Name initial + following name token.
    if word_is_initial(prev) && next[0].is_alphabetic() {
        return true;
    }
    // Section / reference abbreviation + number / section sign.
    if word_is_section_abbrev(prev, lang) && word_is_ref_number(next) {
        return true;
    }
    // Issue 353 — Czech-locale expanded rules.
    if lang == Some(Lang::Czech) && should_keep_glue_czech(prev, next) {
        return true;
    }
    false
}

/// Issue 309 — `#[doc(hidden)]` diagnostic shim over [`should_keep_glue`]
/// so the inline-layout tests can pin the keep-glue pattern set directly
/// without driving a full layout pass.
#[doc(hidden)]
#[must_use]
#[cfg(test)]
pub(crate) fn debug_should_keep_glue(prev: &[char], next: &[char], lang: Option<Lang>) -> bool {
    should_keep_glue(prev, next, lang)
}

/// Issues 351/352/354 — test-only flatten observable. Runs the inline
/// flatten pass (including the smart-quote / smart-dash / smart-number
/// substitution post-passes) over `root` and returns the concatenated
/// segment text. Spaces become Glue that never reach the visible glyph
/// stream, so a separator substitution (U+0020 → U+202F) is not observable
/// via shaped-glyph codepoints — this exposes the post-substitution segment
/// text directly so the wiring can be asserted.
#[cfg(test)]
pub(crate) fn debug_flatten_segment_text(
    arena: &BoxArena,
    root: BoxId,
    font_provider: &dyn FontProvider,
    smart_quotes: bool,
    smart_dashes: bool,
    smart_numbers: bool,
) -> String {
    let mut inline_block_fragments = InlineBlockFragments::new();
    let mut out: Vec<InlineSegment> = Vec::new();
    let mut out_of_flow_abs: Vec<BoxId> = Vec::new();
    collect_segments_with_links(
        arena,
        root,
        // Issue 391 — flatten-text observable: the available width only
        // affects an auto-width inline-block's shrink-to-fit (which does
        // not alter the concatenated segment TEXT). A large constant
        // keeps the flatten output identical to the pre-391 helper.
        1.0e6,
        None,
        &std::collections::BTreeMap::new(),
        font_provider,
        &MeasureScope::default(),
        &mut inline_block_fragments,
        smart_quotes,
        smart_dashes,
        smart_numbers,
        &mut out,
        &mut out_of_flow_abs,
    );
    out.iter().map(|s| s.text.as_str()).collect()
}

/// Issue 309 — cheap per-segment pre-check used to decide whether to
/// accumulate `pending_word` for the keep-glue rule (the long path is
/// only entered when a *cluster-level* pattern is actually present, so
/// this is the segment-text-level conservative gate). Returns `true`
/// when the segment text contains any digit, currency symbol, section
/// sign, or a `letter.` initial-shaped sequence — i.e. anything that
/// *could* form a keep-glue pair. Pure-prose segments return `false`,
/// so word tracking (and thus any behavioural change) is skipped.
fn segment_has_keep_glue_candidate(segment: &InlineSegment) -> bool {
    let text = &segment.text;
    if text
        .chars()
        .any(|c| c.is_ascii_digit() || is_currency_symbol(c) || matches!(c, '§' | '¶' | '№' | '%'))
    {
        return true;
    }
    // A `<letter>.` initial or a `<abbr>.` followed by a space → contains
    // a `.` somewhere (cheap necessary condition for the initial / ref
    // families). The full classifier runs at the Glue emit.
    text.contains('.')
}

/// Issue 309 — paragraph-level gate mirroring
/// [`paragraph_has_keep_word`]. Walks one segment's cluster span and
/// returns `true` as soon as an inter-word boundary's (prev, next) word
/// pair matches a keep-glue pattern. The long path is entered only when
/// this fires, so a paragraph with none of these patterns stays on the
/// byte-identical fast path (the WASM-parity baseline keys off this).
fn paragraph_has_keep_glue_pattern(seg_clusters: &[Cluster], segment: &InlineSegment) -> bool {
    let lang = segment.lang;
    let mut word: Vec<char> = Vec::new();
    let mut i = 0usize;
    while i < seg_clusters.len() {
        let c = &seg_clusters[i];
        if c.is_space {
            // Skip the whitespace run, then peek the following word.
            let mut run_end = i + 1;
            while run_end < seg_clusters.len() && seg_clusters[run_end].is_space {
                run_end += 1;
            }
            let next = peek_next_word(seg_clusters, run_end);
            if should_keep_glue(&word, &next, lang) {
                return true;
            }
            word.clear();
            i = run_end;
        } else {
            match c
                .glyphs
                .first()
                .and_then(|g| g.codepoint)
                .and_then(char::from_u32)
            {
                Some(ch) => word.push(ch),
                None => word.push('\u{FFFD}'),
            }
            i += 1;
        }
    }
    false
}

/// Compute the segment-relative byte offsets at which a hyphenation
/// penalty should be inserted (Issue 45).
///
/// Walks `segment.text` word-by-word (split on whitespace), calls the
/// language-specific `Hyphenator::hyphenate` on each word, and
/// translates the returned word-relative offsets into segment-
/// relative offsets the caller can match against `Cluster.byte_offset`.
///
/// Empty input or a segment with no resolved `Lang` returns an empty
/// vector — the caller must check `can_hyphenate` first.
fn compute_hyphenation_break_points(segment: &InlineSegment) -> Vec<usize> {
    let Some(lang) = segment.lang else {
        return Vec::new();
    };
    // Issue 342 — casing-only Lang variants (Turkish / Azerbaijani)
    // carry no dictionary; `can_hyphenate` already gates them out, but
    // stay defensive here.
    let Some(h) = by_variant(lang) else {
        return Vec::new();
    };
    let mut out: Vec<usize> = Vec::new();
    let text = &segment.text;
    let mut word_start: Option<usize> = None;
    let mut iter = text.char_indices();
    loop {
        let next = iter.next();
        let (i, ch) = match next {
            Some((i, ch)) => (i, ch),
            None => {
                if let Some(start) = word_start {
                    push_word_breaks(text, start, text.len(), h, &mut out);
                }
                break;
            }
        };
        if ch.is_whitespace() {
            if let Some(start) = word_start.take() {
                push_word_breaks(text, start, i, h, &mut out);
            }
        } else if word_start.is_none() {
            word_start = Some(i);
        }
    }
    out
}

fn push_word_breaks(
    text: &str,
    start: usize,
    end: usize,
    hyphenator: &otisk_text::Hyphenator,
    out: &mut Vec<usize>,
) {
    let word = &text[start..end];
    // Trim trailing ASCII punctuation that doesn't contribute to a
    // hyphenation pattern lookup. The dictionary's `Standard` already
    // lower-cases internally, but it does NOT strip punctuation, and
    // a word like `"hyphenation."` would carry a different break-
    // point set than `"hyphenation"`. We forward the trimmed slice.
    let trimmed_word = word.trim_matches(|c: char| !c.is_alphabetic());
    if trimmed_word.is_empty() {
        return;
    }
    let trim_offset = word.find(trimmed_word).unwrap_or(0);
    for &b in &hyphenator.hyphenate(trimmed_word) {
        out.push(start + trim_offset + b);
    }
}

/// Pick K-P breaker + demerits per the paragraph's dominant script and
/// the first segment's `text-justify` keyword (Issue 45).
///
/// Returns `(LineBreaker::Greedy, _)` when `text-justify: none` is set
/// on any segment — the issue brief lists this fallback as
/// acceptance criterion #4. Returns
/// `(LineBreaker::KnuthPlass, Demerits { tolerance = script.tolerance(), .. })`
/// otherwise. The default segment carries `text_justify: Auto` and a
/// Latin-script `tolerance == 2.0`, so a paragraph with no `lang`,
/// no hyphenation, no bidi, and no explicit `text-justify` produces
/// the *same* `(KnuthPlass, Demerits::default())` arguments the
/// pre-Issue-45 engine passed to `break_lines` — i.e. the WASM-parity
/// baseline is preserved.
fn choose_breaker_and_demerits(segments: &[InlineSegment]) -> (LineBreaker, Demerits) {
    let any_none = segments
        .iter()
        .any(|s| s.style.text_justify == TextJustifyValue::None);
    if any_none {
        return (LineBreaker::Greedy, Demerits::default());
    }
    // Concatenate every segment's text to feed `dominant_script`. The
    // concatenation is bounded by the paragraph's text size (small
    // even for the densest fixture) so the allocation is fine.
    let combined: String = segments.iter().map(|s| s.text.as_str()).collect();
    let group = dominant_script(&combined);
    let tolerance = group.tolerance();
    // `Demerits::default()` already sets `tolerance = 2.0`. We only
    // perturb the field when the dominant script asks for a
    // different value — preserves byte-identity with the pre-Issue-45
    // baseline for Latin paragraphs.
    let demerits = if (tolerance - Demerits::default().tolerance).abs() < f32::EPSILON {
        Demerits::default()
    } else {
        Demerits {
            tolerance,
            ..Demerits::default()
        }
    };
    let _ = ScriptGroup::Latin; // pull the type into scope for the docs link
    (LineBreaker::KnuthPlass, demerits)
}

/// Shape a single hyphen glyph (`-`, U+002D) through `segment`'s font
/// and return its advance in points (Issue 45). `None` when the font
/// produces no glyphs for `-` (shouldn't happen for any Latin face,
/// but the helper is defensive).
fn hyphen_advance_for(segment: &InlineSegment, font_provider: &dyn FontProvider) -> Option<f32> {
    let (clusters, _handle) = shape_segment_range(
        &InlineSegment {
            text: "-".to_string(),
            style: segment.style.clone(),
            lang: segment.lang,
            page_counter_refs: Vec::new(),
            target_counter_refs: Vec::new(),
            leader_refs: Vec::new(),
            link_box: segment.link_box,
            leading_edge_pt: 0.0,
            trailing_edge_pt: 0.0,
            atomic_block: None,
            atomic_svg: None,
            // Issue 338 — the synthesized hyphen shares the run's
            // vertical-align parent so a keyword-shifted run's break
            // hyphen lands on the run's shifted baseline.
            va_parent: segment.va_parent,
            // Issue 352 — and the run's relative offset (the shaping
            // probe only reads the advance; the offset is inert here).
            rel_offset_pt: segment.rel_offset_pt,
            // Issue 382 — inert for the advance-only hyphen probe.
            decorated_spans: Vec::new(),
        },
        0,
        1,
        rustybuzz::Direction::LeftToRight,
        font_provider,
    );
    clusters.first().map(|c| c.width)
}

// ---------------------------------------------------------------------------
// Line-height resolution.
// ---------------------------------------------------------------------------

/// Compute the line-height in points for a single segment.
///
/// Issue 167 wired the `line-height` cascade end-to-end; Issue 167.A
/// then replaced the pragmatic `font-size * 1.2` for `Normal` with
/// font-metrics-driven resolution. **Issue 403** moved `%`/`em`/`rem`
/// resolution out of this helper and into the compute pass (CSS 2.1
/// §10.8.1 — those forms compute to an absolute length at the
/// *declaring* element and inherit as that length, not symbolically):
/// a [`ComputedStyle`] produced by the cascade only ever carries
/// `Normal`, `Number`, or a `pt`-denominated `Length` here.
///
/// * [`LineHeightValue::Normal`] — UA-defined default. Issue 167.A
///   reads the resolved font's `hhea.ascender + |hhea.descender| +
///   hhea.line_gap` and scales to the run's `font-size` via
///   `unitsPerEm`. Matches Chrome / WeasyPrint (which both compute
///   `normal` from the same metrics). For the bundled Noto Sans
///   (ascender 1069, descender -293, line_gap 0, upem 1000) this
///   resolves to `~1.362 × font-size` — close to but not identical
///   to the pre-Issue-167.A pragmatic `1.2 × font-size`. If the face
///   lookup fails for any reason (no font registered, malformed
///   hhea), falls back to `font-size * 1.2`.
/// * [`LineHeightValue::Number`] — `font-size * n`. Per CSS 2.1 §10.8
///   the number itself is inherited, so descendants scale relative to
///   their own `font-size`.
/// * [`LineHeightValue::Length`] — for cascaded styles always an
///   absolute `pt` length (Issue 403). The `px`/`mm`/`cm`/`in`/`pc`
///   conversions and the `em`/`rem`/`%`-shaped arms below survive as
///   **defensive fallbacks** for hand-constructed [`ComputedStyle`]s
///   (tests build styles directly); resolving those against the run's
///   own font-size is the best available approximation at this layer
///   (no declaring-element / root font-size handle here — which is
///   exactly why the real resolution happens in the compute pass).
/// * [`LineHeightValue::Percent`] / [`LineHeightValue::Calc`] —
///   unreachable for cascaded styles (absolutized at compute time);
///   same defensive own-font-size resolution.
fn line_height_for(style: &ComputedStyle, font_provider: &dyn FontProvider) -> f32 {
    use otisk_style::css::value::LengthUnit;
    match style.line_height {
        LineHeightValue::Normal => {
            normal_line_height_from_metrics(style, font_provider).unwrap_or(style.font_size * 1.2)
        }
        LineHeightValue::Number(n) => style.font_size * n,
        LineHeightValue::Length(l) => match l.unit {
            LengthUnit::Pt => l.value,
            // Everything below is defensive — the compute pass
            // absolutizes cascaded line-height lengths to `pt`
            // (Issue 403); only hand-built styles reach these arms.
            LengthUnit::Px => l.value * otisk_style::computed::compute::PX_TO_PT,
            LengthUnit::Mm => l.value * otisk_style::computed::compute::MM_TO_PT,
            LengthUnit::Cm => l.value * otisk_style::computed::compute::CM_TO_PT,
            LengthUnit::In => l.value * otisk_style::computed::compute::IN_TO_PT,
            LengthUnit::Pc => l.value * otisk_style::computed::compute::PC_TO_PT,
            LengthUnit::Em => l.value * style.font_size,
            LengthUnit::Rem => l.value * style.font_size,
            // Issue 404 — resolve a percent-shaped length like the
            // `Percent` variant below (pre-404 this arm collapsed to
            // the `normal`-ish `font-size * 1.2`); unreachable for
            // cascaded styles, which absolutize to `pt` (Issue 403).
            LengthUnit::Percent => style.font_size * l.value / 100.0,
        },
        LineHeightValue::Percent(p) => style.font_size * p / 100.0,
        // Defensive (see doc above): fold the calc against the run's
        // own font-size, mirroring the compute-pass formula.
        LineHeightValue::Calc(c) => {
            (c.pt + (c.em + c.rem) * style.font_size + c.percent * style.font_size / 100.0).max(0.0)
        }
    }
}

/// Issue 167.A — resolve `line-height: normal` from the font's `hhea`
/// table (with OS/2 sTypo* fallback that `ttf-parser` already handles
/// internally via its `use_typographic_metrics` heuristic for fonts
/// with the `fsSelection.USE_TYPO_METRICS` bit set).
///
/// Formula: `(ascender + |descender| + line_gap) * font-size / upem`.
/// Matches Chrome / WeasyPrint. For Noto Sans Regular this is
/// `(1069 + 293 + 0) / 1000 = 1.362 × font-size`.
///
/// Returns `None` when:
///   * The face lookup fails (no matching registered family — shouldn't
///     happen because the bundled fallback chain always resolves, but
///     defensive against test-only `FontProvider` stubs returning empty).
///   * `unitsPerEm == 0` (malformed face).
///
/// The caller falls back to the pre-Issue-167.A pragmatic `font-size *
/// 1.2` in these cases.
/// Issue 174 — ascent of the glyph's font in points
/// (`ascender * font_size / upem`). Returns 0 when the face is missing
/// or has a degenerate `upem`; the caller treats 0 as "no
/// contribution" when computing the line's max ascent.
fn glyph_ascent_pt(g: &GlyphFragment, font_provider: &dyn FontProvider) -> f32 {
    // Issue 174 — `ascender × font_size ÷ upem`, now via the shared
    // otisk-text helper (`FontFace::ascender_pt`) instead of reaching into
    // the raw `ttf_parser::Face`. A degenerate face (`upem <= 0`) keeps
    // this site's local `0.0` "no contribution" fallback.
    font_provider
        .face(g.font_handle)
        .ascender_pt(g.font_size_pt)
        .unwrap_or(0.0)
}

/// Issue 338 — descent **magnitude** of the glyph's font in points
/// (`|descender| × font_size / upem`). Mirror of [`glyph_ascent_pt`];
/// returns 0 for a degenerate face. Used by the vertical-align
/// line-box-growth pass to size a shifted run's extent below the
/// baseline.
fn glyph_descent_pt(g: &GlyphFragment, font_provider: &dyn FontProvider) -> f32 {
    // Issue 338 — `|descender| × font_size ÷ upem`, via the shared
    // otisk-text helper (`FontFace::descender_pt`). `descender_pt` keeps
    // the font's sign, so take the magnitude here — bit-identical to the
    // old `abs(units) × size ÷ upem` because size and upem are positive.
    // A degenerate face (`upem <= 0`) keeps this site's local `0.0`
    // fallback.
    font_provider
        .face(g.font_handle)
        .descender_pt(g.font_size_pt)
        .map_or(0.0, f32::abs)
}

fn normal_line_height_from_metrics(
    style: &ComputedStyle,
    font_provider: &dyn FontProvider,
) -> Option<f32> {
    // Issue 194 — pick the matching face including font-style. The
    // ascender / line-height metrics differ between regular and
    // italic faces of the same family, so normal_line_height must
    // honour the cascaded style; before this it always returned the
    // regular face's metrics.
    let style_key = match style.font_style {
        otisk_style::css::property::FontStyleValue::Normal => FontStyle::Normal,
        otisk_style::css::property::FontStyleValue::Italic
        | otisk_style::css::property::FontStyleValue::Oblique(_) => FontStyle::Italic,
    };
    let handle = font_provider.lookup(&style.font_family, style.font_weight, style_key)?;
    let face_wrapper = font_provider.face(handle);
    let face = &face_wrapper.face;
    // Issue 167.A — `(ascender + |descender| + line_gap) × font_size ÷ upem`
    // via the shared otisk-text helper, which also carries the
    // `upem <= 0 → None` degenerate-face guard this function returned
    // before (the caller then falls back to `font-size × 1.2`). The three
    // metrics are summed in font units BEFORE the single scale so the op
    // order (`sum × size ÷ upem`) is unchanged.
    let ascender = f32::from(face.ascender());
    let descender_abs = f32::from(face.descender()).abs();
    let line_gap = f32::from(face.line_gap());
    face_wrapper.scale_metric_pt(ascender + descender_abs + line_gap, style.font_size)
}

/// Issue 92 — resolve a [`ComputedStyle::vertical_align`] declaration
/// into a baseline shift in points (positive = raise the glyph above
/// the baseline; negative = drop it).
///
/// Formulae (CSS 2.1 §10.8.1; DEVIATIONS 56.3 pins the fallback
/// constants):
/// * `baseline` → `0.0` (initial value — bit-identical to pre-Issue-92).
/// * `sub` → `-OS/2.ySubscriptYOffset × font-size / upem` of the
///   shaping face when the metric is present and positive (Issue 338;
///   CSS Inline 3 recommends the font's own subscript metrics);
///   `-0.20 × font-size` fallback when absent/zero.
/// * `super` → `+OS/2.ySuperscriptYOffset × font-size / upem`, same
///   gating; `+0.33 × font-size` fallback.
/// * `middle` → parent x-height / 2 − (own ascent − own descent) / 2:
///   aligns the run's content-area midpoint (half-leading cancels out
///   of the midpoint, so the leaded and content-area midpoints agree)
///   with `parent baseline + x-height / 2` (Issue 338). `0.0` when the
///   parent metrics couldn't be resolved.
/// * `text-top` → parent ascent − own ascent (top of the run's content
///   area on the top of the parent's content area). The run's
///   half-leading is ignored — the engine aligns content areas, not
///   leaded boxes (documented in the Issue 338 DEVIATIONS entry).
/// * `text-bottom` → own descent − parent descent (mirror of
///   `text-top` at the bottom edge).
/// * `<length>` → resolve units against the run's own `font-size`
///   (em / rem fold to pt via the standard CSS Values 3 §6.1 ratios).
/// * `<percentage>` → `p / 100 * line-height`.
///
/// `face` is the [`FontFace`] actually shaping the slice (primary or
/// fallback), so the OS/2-metric and own-ascent/descent reads describe
/// the glyphs the shift applies to.
///
/// `line-height` here goes through [`line_height_for`] — Issue 167
/// wired the typed `line_height` field on [`ComputedStyle`], so the
/// percentage resolves against the cascaded value (the default is
/// now `font_size * 1.2`, down from the pre-Issue-167 hard-coded
/// `1.25`).
fn resolve_vertical_align_shift_pt(
    style: &ComputedStyle,
    va_parent: Option<VaParentMetrics>,
    face: &FontFace,
    font_provider: &dyn FontProvider,
) -> f32 {
    use otisk_style::css::property::VerticalAlignValue;
    use otisk_style::css::value::LengthUnit;
    match style.vertical_align {
        // Issue 370 — `top` / `bottom` are table-cell keywords (CSS 2.1
        // §17.5.3). The inline axis treats them as no-shift (the
        // pre-Issue-370 collapse behaviour); the table-cell path
        // consumes them separately.
        VerticalAlignValue::Baseline | VerticalAlignValue::Top | VerticalAlignValue::Bottom => 0.0,
        // Issue 338 — prefer the face's own OS/2 subscript/superscript
        // y-offsets (CSS Inline 3 recommends the font metrics when
        // available; the SVG side already does this via usvg). The
        // bundled Noto Sans carries 75 / 350 (upem 1000) → -0.075 em /
        // +0.35 em. Fonts without usable metrics (absent OS/2 table or
        // zeroed fields) fall back to the engine's pre-Issue-338
        // ratios: 0.20 / 0.33 are the canonical print-engine defaults
        // (PrinceXML and PagedJS both use these). DEVIATIONS 56.3 pins
        // the fallback values so author CSS is portable across UAs.
        VerticalAlignValue::Sub => face
            .subscript_offset_pt(style.font_size)
            .map_or(-0.20 * style.font_size, |o| -o),
        VerticalAlignValue::Super => face
            .superscript_offset_pt(style.font_size)
            .unwrap_or(0.33 * style.font_size),
        // Issue 338 — parent-relative keywords. `va_parent` is `None`
        // when the collector couldn't resolve the parent's face (stub
        // providers) — degrade to no shift, which is the pre-Issue-338
        // collapse behaviour.
        VerticalAlignValue::Middle
        | VerticalAlignValue::TextTop
        | VerticalAlignValue::TextBottom => {
            let Some(parent) = va_parent else {
                return 0.0;
            };
            // Issue 338 — ONE reused `scale = font_size ÷ upem` drives the
            // run's own ascent and descent, so this site takes the shared
            // `FontFace::scale_factor` (preserving the `units × (size ÷
            // upem)` op order). `upem <= 0` keeps the local no-shift (`0.0`)
            // degradation.
            let Some(scale) = face.scale_factor(style.font_size) else {
                return 0.0;
            };
            let own_ascent = f32::from(face.face.ascender()) * scale;
            let own_descent = f32::from(face.face.descender()).abs() * scale;
            match style.vertical_align {
                VerticalAlignValue::Middle => {
                    parent.x_height_pt / 2.0 - (own_ascent - own_descent) / 2.0
                }
                VerticalAlignValue::TextTop => parent.ascent_pt - own_ascent,
                VerticalAlignValue::TextBottom => own_descent - parent.descent_pt,
                _ => unreachable!("outer match arm covers exactly these three keywords"),
            }
        }
        VerticalAlignValue::Length(l) => match l.unit {
            LengthUnit::Pt => l.value,
            LengthUnit::Px => l.value * otisk_style::computed::compute::PX_TO_PT,
            LengthUnit::Mm => l.value * otisk_style::computed::compute::MM_TO_PT,
            LengthUnit::Cm => l.value * otisk_style::computed::compute::CM_TO_PT,
            LengthUnit::In => l.value * otisk_style::computed::compute::IN_TO_PT,
            LengthUnit::Pc => l.value * otisk_style::computed::compute::PC_TO_PT,
            LengthUnit::Em => l.value * style.font_size,
            // `rem` resolves against the document root's font-size; the
            // shape path doesn't carry a root reference today (every
            // existing length grammar resolves `rem` at compute time,
            // not at shape time). Approximate with the run's own
            // `font-size` so the cascade is stable; DEVIATIONS 56.3
            // tracks the root-font-size plumbing follow-up.
            LengthUnit::Rem => l.value * style.font_size,
            // Percentages live on the `Percent` variant — the parser
            // refuses `LengthUnit::Percent` on the `Length` arm. This
            // branch is defensive.
            LengthUnit::Percent => 0.0,
        },
        VerticalAlignValue::Percent(p) => p / 100.0 * line_height_for(style, font_provider),
    }
}

/// Issue 137 — extract the cascaded `direction` of the inline-
/// formatting context's containing block and convert it to the
/// `unicode_bidi::Level` the bidi paragraph-direction override
/// expects.
///
/// CSS Writing Modes 3 §2.1 ("The `direction` Property") makes the
/// cascaded `direction` of a paragraph's containing block the
/// authoritative paragraph-level direction; UAX #9 first-strong-
/// character P2 / P3 auto-detection only applies when CSS doesn't
/// declare one. Returns:
///
/// * `Some(Level::ltr())` — `direction: ltr` (the initial value).
///   Pure-LTR body text under this branch behaves byte-identically to
///   the pre-Issue-137 auto-detection path (UAX #9 also resolves to
///   LTR for pure-Latin paragraphs), so the WASM-parity baseline is
///   preserved. Mixed body text with RTL inline runs still gets per-
///   run RTL handling per UAX #9 X1–X10 — only the outer paragraph
///   direction is pinned to LTR.
/// * `Some(Level::rtl())` — author CSS declared `direction: rtl` (or
///   it inherited from an ancestor `<body>` rule); the bidi helper
///   forces paragraph level 1 and the reorder pass downstream honours
///   the cascade override regardless of the body text's strong-
///   character profile.
fn paragraph_direction_for(arena: &BoxArena, inline_root: BoxId) -> Option<unicode_bidi::Level> {
    let style = style_of(arena, inline_root);
    Some(match style.direction {
        DirectionValue::Ltr => unicode_bidi::Level::ltr(),
        DirectionValue::Rtl => unicode_bidi::Level::rtl(),
    })
}

/// Issue 165 — extract the cascaded [`ComputedStyle`] of the inline-
/// formatting context's containing block. Returned by reference so the
/// caller can read multiple fields (`direction`, `text_align`, …)
/// without re-walking the arena.
fn style_of(arena: &BoxArena, inline_root: BoxId) -> &ComputedStyle {
    match arena.get(inline_root) {
        Box::Block { style, .. }
        | Box::Inline { style, .. }
        | Box::InlineBlock { style, .. }
        | Box::Flex { style, .. }
        | Box::Table { style, .. }
        | Box::Image { style, .. }
        | Box::Svg { style, .. } => style.as_ref(),
        Box::Text { style, .. } => style.as_ref(),
    }
}

/// Issue 165 — resolve a `text-align` keyword to a physical alignment
/// (left / right / center / justify) given the paragraph's bidi
/// direction.
///
/// The CSS Text 3 §7.1 logical-physical mapping:
///
/// | `text-align` | LTR direction | RTL direction |
/// |--------------|---------------|---------------|
/// | `start`      | `Left`        | `Right`       |
/// | `end`        | `Right`       | `Left`        |
/// | `left`       | `Left`        | `Left`        |
/// | `right`      | `Right`       | `Right`       |
/// | `center`     | `Center`      | `Center`      |
/// | `justify`    | `Justify`     | `Justify`     |
///
/// Returned by value; the inline-layout glyph-placement loop branches
/// on the physical value to gate K-P glue stretch (`Justify`) vs.
/// natural inter-word spacing + a line-start offset (`Center` /
/// `Right` — `Left` is the no-offset default).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PhysicalTextAlign {
    Left,
    Right,
    Center,
    Justify,
}

pub(crate) fn resolve_text_align(
    value: TextAlignValue,
    direction: DirectionValue,
) -> PhysicalTextAlign {
    match value {
        TextAlignValue::Justify => PhysicalTextAlign::Justify,
        TextAlignValue::Center => PhysicalTextAlign::Center,
        TextAlignValue::Left => PhysicalTextAlign::Left,
        TextAlignValue::Right => PhysicalTextAlign::Right,
        TextAlignValue::Start => match direction {
            DirectionValue::Ltr => PhysicalTextAlign::Left,
            DirectionValue::Rtl => PhysicalTextAlign::Right,
        },
        TextAlignValue::End => match direction {
            DirectionValue::Ltr => PhysicalTextAlign::Right,
            DirectionValue::Rtl => PhysicalTextAlign::Left,
        },
    }
}

/// Issue 215 — resolve `text-align-last` to the physical alignment
/// applied to the LAST line of a paragraph. Per CSS Text 4 §7.2:
///
/// * `Auto` — defer to the existing CSS Text 3 §7.2 fallback. When
///   the paragraph's `text-align` is `Justify`, the last line is
///   `Start`-aligned (the spec's "last line of a justified
///   paragraph" rule). Every other `text-align` mirrors the
///   paragraph's alignment so the last line is consistent with the
///   rest.
/// * Any other keyword — same semantics as the matching `text-align`
///   value. `MatchParent` is folded to a concrete align at cascade
///   time and never reaches this helper; the arm is defensive.
pub(crate) fn resolve_text_align_last(
    last: TextAlignLastValue,
    para_align: TextAlignValue,
    direction: DirectionValue,
) -> PhysicalTextAlign {
    let effective = match last {
        TextAlignLastValue::Auto => match para_align {
            // CSS Text 3 §7.2: "The last line of a justified
            // paragraph […] is aligned to the start edge."
            TextAlignValue::Justify => TextAlignValue::Start,
            other => other,
        },
        TextAlignLastValue::Start => TextAlignValue::Start,
        TextAlignLastValue::End => TextAlignValue::End,
        TextAlignLastValue::Left => TextAlignValue::Left,
        TextAlignLastValue::Right => TextAlignValue::Right,
        TextAlignLastValue::Center => TextAlignValue::Center,
        TextAlignLastValue::Justify => TextAlignValue::Justify,
        // `MatchParent` is folded at cascade time
        // (`compute.rs` arm under `Property::TextAlignLast`);
        // treat any leak through as `Auto` so the emit path stays
        // deterministic.
        TextAlignLastValue::MatchParent => match para_align {
            TextAlignValue::Justify => TextAlignValue::Start,
            other => other,
        },
    };
    resolve_text_align(effective, direction)
}

// ---------------------------------------------------------------------------
// Issue 308 — `hanging-punctuation` edge-glyph classification (CSS Text 4 §9.2).
// ---------------------------------------------------------------------------

/// Issue 308 — `true` when `c` is an **opening** quote / bracket that
/// may hang into the start margin under `hanging-punctuation: first`
/// (CSS Text 4 §9.2: the `first` flag hangs "an opening bracket or
/// quote at the start of the first formatted line of an element").
///
/// The set follows the General Punctuation / quotation conventions
/// browsers apply for optical margin alignment: ASCII quotes and
/// brackets, the curly opening quotes, guillemets, the CJK / corner
/// brackets, and the prime-free single/double left quotes.
fn is_hang_start_punct(c: char) -> bool {
    matches!(
        c,
        // ASCII straight quotes + opening brackets.
        '"' | '\'' | '(' | '[' | '{'
        // Curly opening quotes (U+2018 ‘, U+201C “) + low-9 openers
        // used as openers in some locales are NOT included (they sit
        // at the baseline-bottom). Single/double high-reversed-9
        // (U+201B, U+201F) act as openers.
        | '\u{2018}' | '\u{201C}' | '\u{201B}' | '\u{201F}'
        // Guillemets (both orientations can open depending on locale).
        | '\u{00AB}' | '\u{2039}'
        // CJK / fullwidth opening brackets + corner brackets.
        | '\u{300C}' | '\u{300E}' | '\u{3008}' | '\u{300A}'
        | '\u{3010}' | '\u{3014}' | '\u{FF08}' | '\u{FF3B}' | '\u{FF5B}'
    )
}

/// Issue 308 — `true` when `c` is a **closing** quote / bracket that
/// may hang into the end margin under `hanging-punctuation: last`
/// (CSS Text 4 §9.2: the `last` flag hangs "a closing bracket or
/// quote at the end of the last formatted line").
fn is_hang_end_close(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | ')'
            | ']'
            | '}'
            | '\u{2019}'
            | '\u{201D}'
            | '\u{00BB}'
            | '\u{203A}'
            | '\u{300D}'
            | '\u{300F}'
            | '\u{3009}'
            | '\u{300B}'
            | '\u{3011}'
            | '\u{3015}'
            | '\u{FF09}'
            | '\u{FF3D}'
            | '\u{FF5D}'
    )
}

/// Issue 308 — `true` when `c` is a **stop / comma** that may hang
/// into the end margin under `hanging-punctuation: force-end` /
/// `allow-end` (CSS Text 4 §9.2: "a stop or comma at the end of a
/// line hangs").
fn is_hang_end_stop(c: char) -> bool {
    matches!(
        c,
        // ASCII / common stops + commas + their fullwidth forms +
        // CJK ideographic full stop / comma.
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '\u{3001}'
            | '\u{3002}'
            | '\u{FF0C}'
            | '\u{FF0E}'
            | '\u{FF01}'
            | '\u{FF1F}'
            | '\u{FF1B}'
            | '\u{FF1A}'
            | '\u{FE50}'
            | '\u{FE51}'
            | '\u{FE52}'
    )
}

/// Issue 308 — resolve the source character of a [`GlyphFragment`] for
/// hanging-punctuation classification. Uses the recorded `codepoint`
/// (the first source codepoint of the cluster), falling back to `None`
/// for synthetic glyphs (page counters, hyphen templates) which we do
/// not hang via this path.
fn glyph_source_char(g: &GlyphFragment) -> Option<char> {
    g.codepoint.and_then(char::from_u32)
}

// ---------------------------------------------------------------------------
// Public entry point.
// ---------------------------------------------------------------------------

/// Lay out the inline content rooted at `inline_root` (which must be a
/// `Box::Inline` or a `Box::Block` whose children are all inline / text).
///
/// `content_width_pt` is the width in points available for line wrapping.
/// The returned [`InlineLayout`] owns its line fragments; the caller (block
/// layout, via [`InlineMeasurer::measure_inline_height`]) reads the height
/// to size the parent block and keeps the fragments for the eventual paint
/// pass (Issue 20+).
///
/// Behaviour:
/// 1. Flatten the subtree into one styled text run per `Box::Text` (per-
///    segment style preserved).
/// 2. Shape each segment with rustybuzz.
/// 3. Stitch all clusters into one K-P item stream.
/// 4. Try [`LineBreaker::KnuthPlass`]; on infeasibility fall back to
///    [`LineBreaker::Greedy`].
/// 5. Walk the breaks, applying each line's adjustment ratio to glue widths
///    so glyph X positions are accurate.
#[must_use]
pub fn measure_inline_block(
    arena: &BoxArena,
    inline_root: BoxId,
    content_width_pt: f32,
    font_provider: &dyn FontProvider,
) -> InlineLayout {
    measure_inline_block_with_links(
        arena,
        inline_root,
        content_width_pt,
        font_provider,
        &std::collections::BTreeMap::new(),
    )
}

/// Issue 53 — variant of [`measure_inline_block`] that threads a
/// `BoxId → LinkTarget` map onto each placed [`GlyphFragment::link_box`]
/// so the page assembler can group glyphs into one
/// [`crate::fragment::LinkFragment`] per `<a href>` ancestor per
/// line. An empty map produces byte-identical output to
/// [`measure_inline_block`] — the WASM-parity baseline keys off this
/// invariant.
#[must_use]
pub fn measure_inline_block_with_links(
    arena: &BoxArena,
    inline_root: BoxId,
    content_width_pt: f32,
    font_provider: &dyn FontProvider,
    link_targets: &std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
) -> InlineLayout {
    measure_inline_block_per_line(
        arena,
        inline_root,
        &LineWidths::Uniform(content_width_pt),
        font_provider,
        link_targets,
    )
}

/// [`measure_inline_block_with_links`] without links, plus the
/// percentage-height basis `cb_height_pt` (`inline_root`'s definite
/// content height) for the atomic replaced elements on its lines. The
/// shape of an inline-block's interior.
pub(crate) fn measure_inline_root(
    arena: &BoxArena,
    inline_root: BoxId,
    content_width_pt: f32,
    cb_height_pt: Option<f32>,
    font_provider: &dyn FontProvider,
    scope: &MeasureScope,
) -> InlineLayout {
    measure_inline_block_per_line_sq(
        arena,
        inline_root,
        &LineWidths::Uniform(content_width_pt),
        cb_height_pt,
        font_provider,
        scope,
        &std::collections::BTreeMap::new(),
        false,
        false,
        false,
    )
}

/// Issue 153 — per-line-width variant of [`measure_inline_block_with_links`].
///
/// The K-P / greedy line-breaker honours the per-line target widths from
/// `line_widths` while keeping every other shaping step
/// (segment-flatten, rustybuzz shape, bidi, hyphenation, glyph placement)
/// byte-identical to the uniform path. A `LineWidths::Uniform(w)` argument
/// is observably identical to the pre-Issue-153 single-width call.
///
/// Callers use this entry point to coordinate the multi-column splitter
/// with the line-breaker: lines whose y-range overlaps an in-column float
/// receive a `column_width − float_intrusion` target, lines outside the
/// float's y-band receive the full `column_width`. The line-breaker then
/// chooses break positions that respect the narrowed edge — no need for
/// the emit-time glyph clip (the clip stays as a defensive fallback only).
/// Issue 307 — return a copy of `line_widths` whose line-0 target is
/// reduced by `indent` (clamped at 0), leaving every other line
/// untouched. The line-breaker uses this so the indented first line of
/// a justified paragraph wraps — and justifies — to the content right
/// edge instead of over-setting `indent` points into the margin. A
/// `Uniform(w)` promotes to a two-entry `PerLine { [w − indent], w }`;
/// a `PerLine` clones its width vector with index 0 shrunk.
fn indent_first_line(line_widths: &LineWidths, indent: f32) -> LineWidths {
    match line_widths {
        LineWidths::Uniform(w) => LineWidths::PerLine {
            widths: vec![(w - indent).max(0.0)],
            fallback: *w,
        },
        LineWidths::PerLine { widths, fallback } => {
            let mut widths = widths.clone();
            if let Some(first) = widths.first_mut() {
                *first = (*first - indent).max(0.0);
            } else {
                widths.push((fallback - indent).max(0.0));
            }
            LineWidths::PerLine {
                widths,
                fallback: *fallback,
            }
        }
    }
}

#[must_use]
pub fn measure_inline_block_per_line(
    arena: &BoxArena,
    inline_root: BoxId,
    line_widths: &LineWidths,
    font_provider: &dyn FontProvider,
    link_targets: &std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
) -> InlineLayout {
    // Issue 351 — public entry point preserves its pre-Issue-351
    // signature; smart quotes default OFF so existing callers + the
    // WASM-parity baseline stay byte-identical. The measurer reaches the
    // smart-quote-enabled path through `measure_inline_block_per_line_sq`.
    // Issue 352 — smart dashes default OFF here for the same reason.
    // Issue 354 — smart numbers default OFF here for the same reason.
    measure_inline_block_per_line_sq(
        arena,
        inline_root,
        line_widths,
        None,
        font_provider,
        &MeasureScope::default(),
        link_targets,
        false,
        false,
        false,
    )
}

/// The four parallel, paragraph-flat arrays [`shape_segments_to_clusters`]
/// hands the line breaker and placement loop (Issue 45 phases 2 + 3).
struct ShapedParagraph {
    /// Every segment's shaped [`Cluster`]s in logical (source) order (RTL
    /// runs reversed back out of rustybuzz's visual order).
    clusters: Vec<Cluster>,
    /// Issue 393 — the per-cluster UAX #9 embedding level, index-parallel
    /// to [`Self::clusters`] (drives the per-line rule L2 visual reorder).
    levels: Vec<u8>,
    /// `(cluster_start, cluster_end_exclusive, segment_index)` per segment
    /// so the hyphenation pass can recover a cluster's owning segment
    /// without re-walking.
    spans: Vec<(usize, usize, usize)>,
    /// The shaped line-end-hyphen advance per segment (or `None` for a
    /// segment that neither hyphenates nor honours soft hyphens).
    hyphen_widths: Vec<Option<f32>>,
}

/// Issue 45 (phases 2 + 3) — shape every segment of the paragraph and
/// stitch the results into the four parallel, paragraph-flat
/// [`ShapedParagraph`] arrays for the line breaker and placement loop.
///
/// Pure code motion out of [`measure_inline_block_per_line_sq`]: the data
/// flow between this and the later phases is exactly the four
/// [`ShapedParagraph`] fields. Pure-LTR paragraphs (the WASM-parity
/// baseline) take the `shape_segment` fast path and fill
/// [`ShapedParagraph::levels`] with `0`, so the L2 pass downstream is a
/// byte-identical no-op.
fn shape_segments_to_clusters(
    segments: &[InlineSegment],
    paragraph_direction: Option<unicode_bidi::Level>,
    font_provider: &dyn FontProvider,
) -> ShapedParagraph {
    let mut all_clusters: Vec<Cluster> = Vec::new();
    // Issue 393 — per-cluster resolved bidi embedding level, parallel to
    // `all_clusters` (one entry per cluster, same index). Even = LTR,
    // odd = RTL. The K-P item stream is built in LOGICAL order (see the
    // RTL reversal below); these levels drive the per-line UAX #9 rule
    // L2 visual reorder that the placement loop applies AFTER the
    // breaker picks line boundaries. Pure-LTR paragraphs fill this with
    // `0` and the L2 pass is a no-op, so the WASM-parity baseline (and
    // every non-bidi golden) stays byte-identical.
    let mut cluster_levels: Vec<u8> = Vec::new();
    // `cluster_spans` records `(cluster_index_start, cluster_index_end_exclusive,
    // segment_index)` for each segment so the hyphenation pass can
    // recover the originating segment without re-walking.
    let mut cluster_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(segments.len());
    let mut hyphen_widths: Vec<Option<f32>> = Vec::with_capacity(segments.len());

    for (seg_idx, seg) in segments.iter().enumerate() {
        let span_start = all_clusters.len();
        let segs = segment_paragraph_with_direction(&seg.text, paragraph_direction);
        if segs.pure_ltr {
            // Fast path — bidi machinery short-circuits when no RTL
            // is present. The legacy `shape_segment` call is byte-
            // identical to pre-Issue-45 for ASCII inputs.
            let (clusters, _handle) = shape_segment(seg, font_provider);
            cluster_levels.resize(all_clusters.len() + clusters.len(), 0);
            all_clusters.extend(clusters);
        } else {
            // Bidi path — shape each run with its matching direction.
            //
            // Issue 393 — the runs are in *logical* order, and we keep
            // the K-P item stream in logical order so the line-breaker
            // measures and breaks the paragraph as it READS (UAX #9: the
            // breaker runs on logical order; visual reordering is the
            // separate, per-line L1/L2 step applied after breaks are
            // chosen). rustybuzz returns an RTL run's clusters in
            // **visual** (already-reversed) order, so for an RTL run we
            // reverse them back to logical order before appending. The
            // placement loop re-applies rule L2 per line to recover the
            // visual order — for a single line (e.g. the `bidi_mixed`
            // golden) the round-trip is a no-op, so that fixture stays
            // byte-identical; for a wrapped RTL paragraph the breaker now
            // sees logical order, so line 1 holds the logically-FIRST
            // content instead of the visually-first (= logically-last)
            // content the pre-393 visual-order stream produced.
            for run in &segs.runs {
                let direction = if run.is_rtl() {
                    rustybuzz::Direction::RightToLeft
                } else {
                    rustybuzz::Direction::LeftToRight
                };
                let (mut clusters, _handle) =
                    shape_segment_range(seg, run.start, run.end, direction, font_provider);
                if run.is_rtl() {
                    // Visual → logical: undo rustybuzz's RTL visual
                    // ordering so the cluster stream reads in source
                    // (logical) order. Each cluster keeps its own
                    // internally-shaped glyphs (cursive joining forms,
                    // marks) intact — only the cluster sequence flips.
                    clusters.reverse();
                }
                cluster_levels.resize(all_clusters.len() + clusters.len(), run.level);
                all_clusters.extend(clusters);
            }
        }
        let span_end = all_clusters.len();
        cluster_spans.push((span_start, span_end, seg_idx));
        // Precompute the hyphen glyph's advance only when this segment
        // could opt into hyphenation. Calling rustybuzz once per
        // segment is acceptable (the segment count is bounded by
        // inline-tree leaves) and lets the hyphenation injector skip
        // segments where the font has no glyph for `-`.
        // Issue 319 — soft-hyphen segments also need the hyphen glyph's
        // advance (the flagged penalty's width, rendered at the line end
        // when the break is chosen). Compute it for either path.
        if can_hyphenate(seg) || honors_soft_hyphen(seg) {
            hyphen_widths.push(hyphen_advance_for(seg, font_provider));
        } else {
            hyphen_widths.push(None);
        }
    }

    ShapedParagraph {
        clusters: all_clusters,
        levels: cluster_levels,
        spans: cluster_spans,
        hyphen_widths,
    }
}

/// Issue 45 — shape the line-end hyphen glyph for segment `seg_idx`.
///
/// Caches nothing itself (the placement loop memoises the result per
/// segment); it shapes a lone `"-"` through the segment's font so the
/// emitted hyphen carries the run's real glyph id plus every style field
/// (colour, size, decoration, link box, keyword/relative baseline
/// shift). Returns `None` when the segment neither hyphenates (Issue 45
/// dictionary breaks) nor honours author soft hyphens (Issue 319).
///
/// Free function (was a closure inside [`measure_inline_block_per_line_sq`]'s
/// placement loop) — it captures only `segments` + `font_provider`.
fn hyphen_template_for(
    seg_idx: usize,
    segments: &[InlineSegment],
    font_provider: &dyn FontProvider,
) -> Option<GlyphFragment> {
    let seg = segments.get(seg_idx)?;
    // Issue 45 (dictionary breaks) + Issue 319 (author soft hyphens)
    // both render a hyphen glyph at the line end when their flagged
    // penalty is chosen as the break.
    if !can_hyphenate(seg) && !honors_soft_hyphen(seg) {
        return None;
    }
    let (clusters, _handle) = shape_segment_range(
        &InlineSegment {
            text: "-".to_string(),
            style: seg.style.clone(),
            lang: seg.lang,
            page_counter_refs: Vec::new(),
            target_counter_refs: Vec::new(),
            leader_refs: Vec::new(),
            link_box: seg.link_box,
            leading_edge_pt: 0.0,
            trailing_edge_pt: 0.0,
            atomic_block: None,
            atomic_svg: None,
            // Issue 338 — keep the line-end hyphen on the owning
            // run's (possibly keyword-shifted) baseline.
            va_parent: seg.va_parent,
            // Issue 352 — and on the run's relative-shifted
            // position (the placement loop applies the offset).
            rel_offset_pt: seg.rel_offset_pt,
            // Issue 382 — inert for the hyphen-glyph template.
            decorated_spans: Vec::new(),
        },
        0,
        1,
        rustybuzz::Direction::LeftToRight,
        font_provider,
    );
    // Issue 96 — `GlyphFragment` is `!Copy`; clone the first cluster's
    // first glyph as the hyphen template.
    clusters.first().and_then(|c| c.glyphs.first().cloned())
}

/// Issue 331 — shape the *synthesized* inter-word space glyph for
/// segment `seg_idx`.
///
/// Shapes `" "` through the segment's font (mirroring
/// [`hyphen_template_for`]) so the template carries the font's real
/// U+0020 glyph id plus every style field (colour, size, decoration,
/// link box) the segment's visible glyphs carry — the PDF emitter's
/// run-grouper then keeps the space inside the surrounding text run and
/// the text-decoration stroke geometry is unchanged. Returns `None` when
/// the font maps `" "` to `.notdef` (gid 0) — showing .notdef would
/// paint a tofu rectangle, so such a segment emits no space glyph
/// (extraction falls back to the legacy gap heuristic).
///
/// Free function (was a closure inside [`measure_inline_block_per_line_sq`]'s
/// placement loop) — it captures only `segments` + `font_provider`.
fn space_template_for(
    seg_idx: usize,
    segments: &[InlineSegment],
    font_provider: &dyn FontProvider,
) -> Option<GlyphFragment> {
    let seg = segments.get(seg_idx)?;
    let (clusters, _handle) = shape_segment_range(
        &InlineSegment {
            text: " ".to_string(),
            style: seg.style.clone(),
            lang: seg.lang,
            page_counter_refs: Vec::new(),
            target_counter_refs: Vec::new(),
            leader_refs: Vec::new(),
            link_box: seg.link_box,
            leading_edge_pt: 0.0,
            trailing_edge_pt: 0.0,
            atomic_block: None,
            atomic_svg: None,
            // Issue 338 — keep the synthesized inter-word space on
            // the owning run's (possibly keyword-shifted) baseline.
            va_parent: seg.va_parent,
            // Issue 352 — and on the run's relative-shifted
            // position (the placement loop applies the offset).
            rel_offset_pt: seg.rel_offset_pt,
            // Issue 382 — inert for the inter-word-space template.
            decorated_spans: Vec::new(),
        },
        0,
        1,
        rustybuzz::Direction::LeftToRight,
        font_provider,
    );
    let template = clusters.first().and_then(|c| c.glyphs.first().cloned())?;
    if template.glyph_id == 0 {
        return None;
    }
    Some(template)
}

/// Issue 377 — shape one repeat of a `leader()` fill `pattern` through
/// segment `seg_idx`'s font and return the pattern's shaped glyphs
/// (x-relative to the repeat start) plus the repeat's total advance.
///
/// The line-placement loop tiles this repeat across the leader's
/// resolved fill width. Returns `None` when the pattern shapes to
/// nothing renderable (all `.notdef`) or to zero advance (a leader could
/// never fill any space then). The glyphs carry the leader segment's
/// full style (colour / size / decoration / link box) so the dots paint
/// in the entry's own colour and participate in text extraction as their
/// literal characters.
///
/// Free function (was a closure inside [`measure_inline_block_per_line_sq`]'s
/// placement loop) — it captures only `segments` + `font_provider`.
fn leader_pattern_template(
    seg_idx: usize,
    pattern: &str,
    segments: &[InlineSegment],
    font_provider: &dyn FontProvider,
) -> Option<(Vec<GlyphFragment>, f32)> {
    let seg = segments.get(seg_idx)?;
    let (clusters, _handle) = shape_segment_range(
        &InlineSegment {
            text: pattern.to_string(),
            style: seg.style.clone(),
            lang: seg.lang,
            page_counter_refs: Vec::new(),
            target_counter_refs: Vec::new(),
            leader_refs: Vec::new(),
            link_box: seg.link_box,
            leading_edge_pt: 0.0,
            trailing_edge_pt: 0.0,
            atomic_block: None,
            atomic_svg: None,
            va_parent: seg.va_parent,
            rel_offset_pt: seg.rel_offset_pt,
            // Issue 382 — inert for the leader-pattern template.
            decorated_spans: Vec::new(),
        },
        0,
        pattern.len(),
        rustybuzz::Direction::LeftToRight,
        font_provider,
    );
    let mut glyphs: Vec<GlyphFragment> = Vec::new();
    let mut advance = 0.0_f32;
    for c in &clusters {
        for g in &c.glyphs {
            let mut g = g.clone();
            g.x += advance;
            advance += g.advance;
            glyphs.push(g);
        }
    }
    // A pattern whose glyphs are all `.notdef`, or whose total
    // advance is zero, can never fill a visible run — bail so the
    // leader simply reserves space (no dots painted).
    if advance <= 0.0 || glyphs.iter().all(|g| g.glyph_id == 0) {
        return None;
    }
    Some((glyphs, advance))
}

/// Issue 351 — internal smart-quote-aware variant of
/// [`measure_inline_block_per_line`]. When `smart_quotes` is `true` the
/// flatten pass rewrites straight ASCII quotes to the cascaded run's
/// locale-correct Unicode forms before shaping. `false` reproduces the
/// public entry point byte-for-byte.
// Eight legitimate inputs (arena/root/widths/fonts/links + the three opt-in
// ČSN substitution flags from Issues 351/352/354); bundling them buys
// nothing over the explicit threading.
#[allow(clippy::too_many_arguments)]
#[must_use]
fn measure_inline_block_per_line_sq(
    arena: &BoxArena,
    inline_root: BoxId,
    line_widths: &LineWidths,
    // GH issue #101: `inline_root`'s definite content height, the
    // percentage-height basis for atomic replaced elements on its lines.
    cb_height_pt: Option<f32>,
    font_provider: &dyn FontProvider,
    // Remembered inline-block results and the deadline of the pass.
    scope: &MeasureScope,
    link_targets: &std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
    smart_quotes: bool,
    smart_dashes: bool,
    smart_numbers: bool,
) -> InlineLayout {
    if scope.out_of_time() {
        return InlineLayout {
            line_fragments: Vec::new(),
            total_height_pt: 0.0,
            inline_block_fragments: InlineBlockFragments::new(),
            out_of_flow_abs: Vec::new(),
            justification_fallback: None,
        };
    }

    // ---- 1. Flatten.
    let mut segments: Vec<InlineSegment> = Vec::new();
    let mut inline_block_fragments = InlineBlockFragments::new();
    // Issue 352 — abs/fixed `Box::Block` descendants captured out of
    // flow by the segment walker (instead of flowing as inline text).
    // Returned on [`InlineLayout::out_of_flow_abs`]; an inline-block
    // interior's captures are positioned against the inline-block's
    // padding box by `inline_block::measure_inline_block_box`.
    let mut out_of_flow_abs: Vec<BoxId> = Vec::new();
    // Issue 391 — the available (line-box) width an auto-width
    // inline-block shrink-to-fits against (CSS 2.1 §10.3.9). The
    // line-0 target is the inline formatting context's content width
    // (`LineWidths::Uniform(w)` → `w`; a `PerLine` IFC uses its first
    // line's target — a faithful proxy for the available width since
    // an atomic inline-block is unbreakable and laid out as a whole).
    let available_width_pt = line_widths.width(0);
    collect_segments_with_links(
        arena,
        inline_root,
        available_width_pt,
        cb_height_pt,
        link_targets,
        font_provider,
        scope,
        &mut inline_block_fragments,
        smart_quotes,
        smart_dashes,
        smart_numbers,
        &mut segments,
        &mut out_of_flow_abs,
    );

    if segments.is_empty() {
        return InlineLayout {
            line_fragments: Vec::new(),
            total_height_pt: 0.0,
            inline_block_fragments,
            out_of_flow_abs,
            justification_fallback: None,
        };
    }

    // Issue 137 — paragraph-level UAX #9 override. The containing
    // block's cascaded `direction` (CSS Writing Modes 3 §2.1) takes
    // precedence over the bidi algorithm's first-strong-character
    // auto-detection. `direction: ltr` is the initial value and the
    // pre-Issue-137 path (the bidi helper's `default_para_level =
    // None` branch); we only force an explicit level when the cascade
    // carries a non-initial value so the WASM-parity baseline stays
    // byte-identical.
    let paragraph_direction = paragraph_direction_for(arena, inline_root);

    // ---- 2 + 3. Shape every segment, stitch clusters into one item list.
    //
    // Issue 45 gates two additive code paths:
    //
    //   a) **Bidi-aware shaping.** If at least one segment contains
    //      RTL codepoints the segment is split into bidi runs
    //      ([`segment_paragraph`]); each run is shaped with its
    //      matching `rustybuzz::Direction`. Pure-LTR paragraphs take
    //      the original [`shape_segment`] fast path (byte-identical
    //      output to the pre-Issue-45 baseline).
    //   b) **Hyphenation-aware item building.** When any segment has
    //      `hyphens: auto` + a resolved [`Lang`] (Issue 44 dictionary
    //      layer), [`build_items_with_hyphenation`] augments the K-P
    //      item stream with `Item::Penalty` entries at language-
    //      correct break points.
    //
    // The five baseline WASM-parity fixtures meet **neither** trigger
    // (no `lang` attribute, no RTL content, default `hyphens: manual`),
    // so they take the same code path the engine took before this
    // issue landed. The SHA-256 gate in `tests/wasm_parity.rs` keys
    // off that invariant.
    //
    // Phases 2 + 3 are the free function `shape_segments_to_clusters`; it
    // returns the four parallel paragraph-flat [`ShapedParagraph`] arrays
    // the breaker and placement phases consume.
    let ShapedParagraph {
        clusters: all_clusters,
        levels: cluster_levels,
        spans: cluster_spans,
        hyphen_widths,
    } = shape_segments_to_clusters(&segments, paragraph_direction, font_provider);

    let mut glyph_stream: Vec<GlyphFragment> = Vec::new();
    let items = build_items_with_hyphenation(
        &all_clusters,
        &segments,
        &cluster_spans,
        &hyphen_widths,
        &inline_block_fragments,
        &mut glyph_stream,
    );

    let (item_to_seg, item_level) = map_items_to_segments(
        &items,
        &segments,
        &cluster_spans,
        &all_clusters,
        &cluster_levels,
    );
    // Spans under `box-decoration-break: clone` repeat their horizontal
    // padding on every line, so a break inside one costs the line before
    // it the right padding and the line after it the left padding. Empty
    // (and the breaker's arithmetic untouched) without such a span.
    let (span_ranges, span_range_index) = decorated_span_ranges(&items, &segments, &item_to_seg);
    let break_padding = clone_break_padding(&span_ranges, items.len());

    // ---- 4. Break.
    //
    // Issue 45 — pick the breaker + tolerance per the paragraph's
    // dominant script and the first segment's `text-justify` keyword.
    // `text-justify: none` falls back to greedy (the issue brief's
    // acceptance bullet); everything else uses K-P with the per-
    // script tolerance from [`ScriptGroup::tolerance`].
    let (breaker, demerits) = choose_breaker_and_demerits(&segments);

    // Issue 165 — resolve the containing block's `text-align` once
    // per paragraph. The keyword is *inherited*, so the root inline
    // box's value already reflects any cascaded declaration. The
    // logical-physical mapping (Start / End → Left / Right based on
    // `direction`) collapses in the emit loop so it only sees the four
    // physical cases (Left / Right / Center / Justify).
    //
    // Issue 307 — resolved here (ahead of the break) rather than after
    // it, so the line-breaker can subtract `text-indent` from line 0's
    // target width below.
    let para_style = style_of(arena, inline_root);

    // Issue 307 — `text-indent` (CSS 2.1 §16.1) shrinks the FIRST line's
    // available width: that line's pen starts at `+indent` (see the
    // emit loop's `x = text_indent_pt` init below), so it has `indent`
    // less room before the content right edge. Pre-Issue-307 the
    // line-breaker received the FULL content width for every line,
    // including line 0; the emit loop then started line 0 at `+indent`
    // and stretched its justify glue to the full width, pushing the
    // first line `indent` points PAST the content edge into the right
    // margin (raster-confirmed: the book's indented first lines ended
    // 14.7 pt — exactly `1.4em` — beyond every other line's flush right
    // edge, vs Chrome which keeps them flush). The first line of every
    // justified paragraph therefore over-set into the margin and the
    // right edge read as ragged.
    //
    // Fix: feed the breaker a line-0 target of `width(0) − indent` so
    // K-P (and the justify glue-fill, which keys off the same per-line
    // target via `br.ratio`) reach the content edge from the indented
    // pen start. Only a POSITIVE indent narrows line 0 — a negative
    // `text-indent` (the hanging-indent list-marker outdent from
    // `box_tree::block`) gives line 0 MORE room and is left untouched,
    // and `indent == 0` is a no-op, so paragraphs without a positive
    // first-line indent keep the pre-Issue-307 break positions
    // byte-for-byte (the WASM-parity baseline keys off this).
    // A percentage counts as zero in an intrinsic width (CSS Text 3 §8.1).
    let indent_base_pt = match line_widths.width(0) {
        w if is_intrinsic_probe_width(w) => 0.0,
        w => w,
    };
    let para_text_indent_pt: f32 = match para_style.text_indent {
        otisk_style::computed::style::SizeValue::Length(p) => p,
        otisk_style::computed::style::SizeValue::Percent(p) => indent_base_pt * (p / 100.0),
        // Issue 368 — calc(p% + offset) text-indent resolves against the
        // first line's width. text-indent allows negative values, so no
        // clamp (unlike width / padding).
        otisk_style::computed::style::SizeValue::Calc { percent, length } => {
            indent_base_pt * (percent / 100.0) + length
        }
        otisk_style::computed::style::SizeValue::Auto => 0.0,
    };
    let break_widths: LineWidths = if para_text_indent_pt > 0.0 {
        indent_first_line(line_widths, para_text_indent_pt)
    } else {
        line_widths.clone()
    };
    // Only a justified paragraph paints shrunk glue. Everything else is set
    // at natural width, so the breaker must not take a line that is too long.
    let justified = para_style.text_align == TextAlignValue::Justify;
    let fit = if justified {
        LineFit::Shrink
    } else {
        LineFit::Natural
    };
    let mut breaks = break_lines_padded(
        &items,
        &break_widths,
        &break_padding,
        breaker,
        fit,
        demerits,
    );
    // Issue 455 — what to do when Knuth–Plass comes back infeasible.
    //
    // Pre-455 this was one line: re-break the WHOLE paragraph with
    // `LineBreaker::Greedy`. Two things were wrong with that. The
    // comment claimed infeasibility was degenerate ("a single
    // overflowing word"); measured, it fires on ordinary Czech prose at
    // an A5 book measure, because the window of line lengths K-P
    // accepts — `[natural − shrink, natural + tolerance · stretch]` —
    // is proportional to the line's inter-word glue and is therefore
    // *narrower than a word*. A four-space line of 10 pt text has
    // ~14 pt of headroom; a Czech word is 12–25 pt. Whenever the last
    // candidate under the ceiling lands further than that short of the
    // measure, no breakpoint is admissible at all. (Worst measured
    // miss: the best candidate sat at ratio 2.012 against a tolerance
    // of 2.0 — 0.6 % over — and the next legal breakpoint was already
    // overfull at −1.94.) And greedy bounds nothing: it takes the last
    // breakpoint that fits and lets justification stretch whatever glue
    // remains, which produced word spaces up to 9.12× natural.
    //
    // The replacement is TeX's model — retry before surrendering:
    //
    //   1. the ordinary pass (above), untouched;
    //   2. one `\emergencystretch` pass, still Knuth–Plass, still
    //      optimal, widening only the feasibility window and only by a
    //      bounded absolute amount (`EMERGENCY_STRETCH_EM`);
    //   3. greedy, only for the genuinely unsettable paragraph (a word
    //      wider than the measure), which no relaxation can rescue —
    //      output must still exist.
    //
    // A fourth step supplies the invariant the retries cannot guarantee
    // on their own: every ratio actually handed to the glue-fill is
    // clamped into the engine's glue band `[-1, tolerance]`. The
    // residual then shows up as a line that stops short of the measure —
    // visible, and honest — instead of being absorbed silently into a
    // gaping word space.
    //
    // All four steps are gated on `breaker == KnuthPlass`, so the
    // deliberate `text-justify: none` greedy path
    // (`choose_breaker_and_demerits`) is untouched, and the clamp is a
    // provable no-op for every paragraph the ordinary pass already
    // settled (K-P admits only `r ∈ [-1, tolerance]`), which is what
    // keeps the WASM-parity baseline byte-identical.
    let mut justification_fallback: Option<JustificationFallback> = None;
    if breaks.is_empty() && breaker == LineBreaker::KnuthPlass {
        let excerpt = || {
            let text: String = segments.iter().map(|s| s.text.as_str()).collect();
            let trimmed = text.trim();
            let mut out: String = trimmed
                .chars()
                .take(JUSTIFY_FALLBACK_EXCERPT_CHARS)
                .collect();
            if trimmed.chars().count() > JUSTIFY_FALLBACK_EXCERPT_CHARS {
                out.push('…');
            }
            out
        };
        // The `em` the emergency stretch is denominated in: the
        // paragraph's first segment's used `font-size`, matching how CSS
        // resolves `em` on the element the text belongs to.
        let em_pt = segments.first().map_or(0.0, |s| s.style.font_size);
        let emergency_stretch = EMERGENCY_STRETCH_EM * em_pt;
        if emergency_stretch > 0.0 {
            let retry = break_lines_padded(
                &items,
                &break_widths,
                &break_padding,
                LineBreaker::KnuthPlass,
                fit,
                Demerits {
                    emergency_stretch,
                    ..demerits
                },
            );
            if !retry.is_empty() {
                breaks = retry;
                justification_fallback = Some(JustificationFallback {
                    emergency_stretch_pt: Some(emergency_stretch),
                    excerpt: excerpt(),
                });
            }
        }
        if breaks.is_empty() {
            // Genuinely unsettable — greedy always produces output.
            breaks = break_lines_padded(
                &items,
                &break_widths,
                &break_padding,
                LineBreaker::Greedy,
                fit,
                demerits,
            );
            justification_fallback = Some(JustificationFallback {
                emergency_stretch_pt: None,
                excerpt: excerpt(),
            });
        }
    }
    // The report names a paragraph whose justification suffered. A ragged
    // line has no glue to spoil, so an unjustified paragraph never carries it.
    let justification_fallback = justification_fallback.filter(|_| justified);
    // Issue 491 — `text-wrap: balance | pretty` re-break the settled
    // paragraph, keeping its line count and forced breaks. A justified
    // paragraph that only settled through the fallbacks above has no
    // in-tolerance setting to improve on, so it keeps that one.
    let wrap_style = match para_style.text_wrap {
        TextWrapValue::Balance => Some(WrapStyle::Balance),
        TextWrapValue::Pretty => Some(WrapStyle::Pretty),
        TextWrapValue::Wrap | TextWrapValue::NoWrap | TextWrapValue::Stable => None,
    };
    if let Some(style) = wrap_style {
        if justification_fallback.is_none() {
            if let Some(rebroken) = rebreak_for_wrap_style(
                &items,
                &break_widths,
                &breaks,
                style,
                justified,
                demerits.tolerance,
                &break_padding,
            ) {
                breaks = rebroken;
            }
        }
    }
    if breaker == LineBreaker::KnuthPlass {
        // The glue-band clamp. `is_finite` guards the paragraph-final
        // break, whose ratio rides the terminator's infinite glue and
        // whose line is set by `text-align-last`, not by justification —
        // clamping it would flip `stretch_glue_line` on and justify the
        // last line.
        for br in &mut breaks {
            if br.ratio.is_finite() {
                br.ratio = br.ratio.clamp(-1.0, demerits.tolerance);
            }
        }
    }

    // ---- 5. Place glyphs.
    //
    // Issue 174 — line box height per CSS 2.1 §10.8.1: each line's
    // height is `max(line-height)` across the inline boxes that
    // contribute to it. Compute the per-line max by walking the items
    // a given line consumed, looking up each item's segment via
    // `item_to_seg`, and reading the segment's resolved line-height
    // (or, for an atomic inline-block, its pre-measured outer
    // height). The first-segment-wide fallback under `base_line_height`
    // stays for lines that contain only padding / glue / penalty
    // items (no glyph-bearing box), which would otherwise collapse to
    // zero — a zero-height line is layout poison if the paragraph
    // ever contains nothing but whitespace.
    let base_line_height = segments
        .first()
        .map_or(0.0, |s| line_height_for(&s.style, font_provider));

    // Issue 313 — the paragraph's baseline-grid step, in points.
    //
    // Read from the INLINE ROOT's style, not per segment: the grid is a
    // property of the block that establishes the inline formatting
    // context. `line-height-step` is inherited, so a `<small>` (or any
    // other font-size change) inside the paragraph carries the same
    // absolutized step as its parent and every line of the paragraph —
    // tall or short — is quantized onto the same rhythm. Reading it per
    // segment would let a nested font-size change re-scale the step and
    // shear the grid apart.
    //
    // `0.0` (the initial value) for every document that does not opt in,
    // which short-circuits the quantization in the placement loop below.
    let grid_step_pt = style_of(arena, inline_root).line_height_step_pt();

    // Issue 313 — **the leading-distribution decision**, expressed as one
    // number: `grid_anchor_pt` (φ) is the distance from a line's shared
    // baseline **up from the bottom edge of its grid cell**.
    //
    // Why an anchor rather than a plain half-leading split? The draft's
    // literal rule — grow the line box to `ceil(H/step)·step` and add
    // `Δ/2` above and `Δ/2` below — puts the baseline at
    // `max_ascent + Δ/2` below the line top. That distance depends on the
    // line's own tallest font, so on a paragraph with a `<small>` or a
    // larger inline run the baselines drift off the grid by the ascent
    // difference: the rhythm survives but the *grid* does not. The issue's
    // acceptance is the grid, so the rule has to fix the baseline's
    // position **within the cell**, not within the growth.
    //
    // The anchor is therefore calibrated so that the block's own
    // reference line — a line set entirely in the block's own font, which
    // is what the overwhelming majority of lines are — lands exactly
    // where the draft's half-leading rule would put it:
    //
    //     H0    = the block's natural line height
    //     used0 = ceil(H0 / step) · step
    //     A0    = the block font's ascent (the engine aligns content-area
    //             tops, so the natural baseline of a uniform line is at
    //             `max_ascent`, not at `half-leading + ascent`)
    //     φ     = used0 − (A0 + (used0 − H0)/2)
    //           = (used0 + H0)/2 − A0
    //
    // i.e. **half-leading, anchored**: the growth of the reference line is
    // split evenly above and below, and every other line box in the block
    // then puts its baseline at the same φ above its own cell bottom —
    // taking more cells when it needs them. Because `used` is always a
    // multiple of the step, `baseline mod step ≡ −φ` for every line in the
    // block, which is exactly the invariant that makes the grid a grid.
    //
    // φ's *absolute* accuracy does not affect grid alignment (it is a
    // constant offset applied to every line, and the page assembler's
    // phase snap re-anchors the block's first baseline anyway) — only its
    // constancy matters. So the fallbacks below are deliberately loose.
    let grid_anchor_pt = if grid_step_pt > 0.0 {
        let root_style = style_of(arena, inline_root);
        let h0 = {
            let h = line_height_for(root_style, font_provider);
            if h > 0.0 {
                h
            } else {
                base_line_height
            }
        };
        let a0 = va_parent_metrics_for(root_style, font_provider)
            .map_or(h0 * 0.8, |m: VaParentMetrics| m.ascent_pt);
        let used0 = snap_line_box_to_step(h0, grid_step_pt);
        ((used0 + h0) * 0.5 - a0).clamp(0.0, used0.max(0.0))
    } else {
        0.0
    };

    let mut line_fragments: Vec<LineFragment> = Vec::with_capacity(breaks.len());
    let mut item_idx = 0_usize;
    let mut y_top = 0.0_f32;

    // The per-segment shaping helpers `hyphen_template_for` (Issue 45),
    // `space_template_for` (Issue 331) and `leader_pattern_template`
    // (Issue 377) are free functions above — they capture only `segments`
    // + `font_provider`, so hoisting them out keeps this placement body
    // (still large) that much shorter. The call sites below thread those
    // two references in explicitly.
    // Issue 331 — memoised `space_template_for` results, computed
    // lazily on the first `word_space` glue a segment contributes so
    // paragraphs without inter-word spaces (single words, CJK, atomic
    // markers) never pay the extra `" "` shape call. Outer `None` =
    // not yet computed; inner `Option` = the template (or `None` for
    // a space-less font).
    let mut space_templates: Vec<Option<Option<GlyphFragment>>> = vec![None; segments.len()];
    /// Which segment owns each item, and each item's bidi level. Called
    /// before the break (the breaker needs the owners to find breaks
    /// inside a `box-decoration-break: clone` span); declared here, next
    /// to the placement loop that reads both maps most.
    fn map_items_to_segments(
        items: &[Item],
        segments: &[InlineSegment],
        cluster_spans: &[(usize, usize, usize)],
        all_clusters: &[Cluster],
        cluster_levels: &[u8],
    ) -> (Vec<Option<usize>>, Vec<u8>) {
        let mut item_to_seg: Vec<Option<usize>> = vec![None; items.len()];
        // Per-item resolved bidi embedding level, parallel to `items`.
        // Box/Glue items inherit the level of the cluster (or
        // collapsed-whitespace run) that produced them, a padding box the
        // level of the cluster next to it; atomic / synthetic terminator
        // items and inserted Penalty items default to `0` (LTR), which
        // keeps them out of every RTL reversal span. The per-line UAX #9
        // L2 reorder in the placement loop reads this to recover visual
        // order from the logical-order item stream. All-zero for a
        // pure-LTR paragraph, so the reorder pass is a no-op there.
        let mut item_level: Vec<u8> = vec![0u8; items.len()];
        // Walk cluster_spans and the items vector together to fill
        // `item_to_seg`. We use the order-preserving observation that
        // `build_items_with_hyphenation` emits clusters in segment
        // order (with optional inserted Penalty items between Boxes
        // inside one segment). The terminator (Glue + Penalty) at
        // paragraph end belongs to the last segment.
        let mut cur_item = 0usize;
        // Issue 399 — flat cluster index up to which space clusters
        // were already folded into an earlier span's merged Glue (a
        // collapsible run straddling segment boundaries; owner = the
        // run's first cluster's segment). Mirrors the builder's
        // `consumed_until` so the counting below and the item stream
        // agree by construction.
        let mut consumed_until = 0usize;
        for (span_pos, &(c_start, c_end, seg_idx)) in cluster_spans.iter().enumerate() {
            // Each non-whitespace cluster produces exactly one
            // `Item::Box`; a *run* of consecutive `is_space` clusters
            // collapses to one `Item::Glue` (CSS Text 3 §4.1.1, see
            // `build_items`). The hyphenation builder may also insert
            // standalone `Item::Penalty` entries between Boxes.
            //
            // We expand the cluster span back into "items this span
            // should consume" by counting one item per Box and one
            // item per whitespace *run* — where a run's scope is the
            // Issue 399 cross-boundary rule ([`collapsible_run_end`]),
            // NOT this span; then we walk that many Box/Glue items,
            // attributing every interleaved Penalty to the same
            // segment.
            // Issue 319 — a soft-hyphen cluster (U+00AD) honoured by its
            // segment emits at most an interleaved `Item::Penalty` (never
            // a Box/Glue), so it must NOT count toward `expected_items` —
            // otherwise the counter would expect a Box/Glue slot that the
            // builder never produced and steal the next segment's item.
            let span_soft_hyphen = honors_soft_hyphen(&segments[seg_idx]);
            // Issue 355 — suppressed zero-width markers (U+200B break
            // opportunities, U+2060 / U+FEFF word joiners) emit at most
            // an interleaved `Item::Penalty` (never a Box/Glue), so —
            // like the soft hyphen above — they must NOT count toward
            // `expected_items`.
            let span_zero_width = has_zero_width_marker(&segments[seg_idx]);
            // Issue 399 — preserved-whitespace emit policy (Issue 175)
            // produces one Box/Glue per PRESERVED cluster, not one per
            // run; count per the same policy the builder applies.
            let span_ws = segments[seg_idx].style.white_space;
            let mut expected_items = 0usize;
            // Issue 393 — the bidi level of each Box/Glue slot this span
            // produces, in emit order. The consumption block below
            // assigns these onto `item_level` in lockstep with
            // `item_to_seg`. A slot's level is the level of the cluster
            // that produced it (a collapsed-whitespace run takes its
            // first cluster's level — a run is contiguous so every
            // cluster in it shares one level).
            let mut slot_levels: Vec<u8> = Vec::new();
            let mut k = c_start.max(consumed_until);
            while k < c_end {
                if all_clusters[k].is_space {
                    if span_ws.preserves_spaces() {
                        // `pre` / `pre-wrap` — one Box (Pre) / Glue
                        // (PreWrap) per preserved space cluster; a
                        // preserved newline emits Glue+Penalty, still
                        // exactly one Box/Glue slot.
                        slot_levels.push(cluster_levels[k]);
                        k += 1;
                        expected_items += 1;
                    } else if span_ws.preserves_newlines() && is_newline_cluster(&all_clusters[k]) {
                        // `pre-line` forced break — Glue+Penalty, one
                        // Box/Glue slot.
                        slot_levels.push(cluster_levels[k]);
                        k += 1;
                        expected_items += 1;
                    } else {
                        // Collapsible run — ONE Glue, merged across
                        // segment boundaries per the Issue 399 scope
                        // rule and owned by THIS span (the run's first
                        // cluster). Continuation clusters folded into
                        // an earlier span's Glue never reach here (the
                        // `consumed_until` skip above).
                        slot_levels.push(cluster_levels[k]);
                        let run_end =
                            collapsible_run_end(all_clusters, cluster_spans, segments, span_pos, k);
                        consumed_until = run_end;
                        k = run_end.min(c_end);
                        expected_items += 1;
                    }
                } else if span_soft_hyphen && is_soft_hyphen_cluster(&all_clusters[k]) {
                    // Suppressed soft hyphen — no Box/Glue slot.
                    k += 1;
                } else if span_zero_width
                    && (is_zwsp_cluster(&all_clusters[k])
                        || is_word_joiner_cluster(&all_clusters[k]))
                {
                    // Suppressed zero-width marker — no Box/Glue slot.
                    k += 1;
                } else {
                    slot_levels.push(cluster_levels[k]);
                    k += 1;
                    expected_items += 1;
                }
            }
            // Issue 265 — atomic inline `<svg>` segments have NO
            // clusters but DO emit one synthetic `Item::Box` of the
            // segment's outer width. Claim exactly that one slot so
            // `item_to_seg` resolves to the correct segment for the
            // line-emit loop's `atomic_svg_placements` dispatch. Without
            // this claim the *next* segment's expected-items counter
            // would steal the slot and the atomic SVG would never get
            // emitted onto the line.
            //
            // Issue 339 — atomic inline-block segments are clusterless
            // too (their `text` is empty; the K-P builder materialises
            // the pre-shaped sub-glyphs into one synthetic `Item::Box`)
            // and need the same one-slot claim: without it the next
            // segment steals the box item and every `item_to_seg`
            // consumer that dispatches on `seg.atomic_block` — the
            // Issue 174 outer-height line contribution, the Issue 338
            // keyword-shift extents, the Issue 308 hang-edge skip, and
            // the Issue 339 placement/inset dispatch — silently never
            // fires for inline-blocks. (The edges around an atomic box
            // are part of the same item.)
            let seg = &segments[seg_idx];
            if expected_items == 0 && (seg.atomic_svg.is_some() || seg.atomic_block.is_some()) {
                expected_items = 1;
            }
            // The builder brackets a text span's clusters with its
            // segment's padding boxes (leading before, trailing after).
            // They hold no cluster but they are Box items, so each claims
            // a slot of this segment; uncounted, they would push the
            // span's last cluster onto the next segment.
            if seg.atomic_svg.is_none() && seg.atomic_block.is_none() {
                if seg.leading_edge_pt != 0.0 {
                    let level = slot_levels.first().copied().unwrap_or(0);
                    slot_levels.insert(0, level);
                    expected_items += 1;
                }
                if seg.trailing_edge_pt != 0.0 {
                    let level = slot_levels.last().copied().unwrap_or(0);
                    slot_levels.push(level);
                    expected_items += 1;
                }
            }
            let mut consumed = 0usize;
            while consumed < expected_items && cur_item < items.len() {
                item_to_seg[cur_item] = Some(seg_idx);
                match &items[cur_item] {
                    Item::Box { .. } | Item::Glue { .. } => {
                        // Issue 393 — stamp the slot's bidi level onto
                        // this Box/Glue item. Atomic-marker spans claim a
                        // synthetic slot with no recorded level (the
                        // `expected_items == 0` bump above) — those keep
                        // the `0` (LTR) default, which leaves them out of
                        // every RTL reversal span (an atomic replaced
                        // box is direction-neutral for L2 here).
                        if let Some(lvl) = slot_levels.get(consumed) {
                            item_level[cur_item] = *lvl;
                        }
                        consumed += 1;
                    }
                    Item::Penalty { .. } => {
                        // Inserted hyphenation penalty — does not
                        // consume a Box/Glue slot.
                    }
                }
                cur_item += 1;
            }
            // Issue 319 — claim any Penalty items the builder emitted
            // immediately AFTER this span's last Box/Glue (a trailing
            // soft hyphen before whitespace / end-of-segment). They
            // belong to this segment so the line-end hyphen template
            // resolves to its font. Stop at the next Box/Glue.
            while cur_item < items.len() && matches!(items[cur_item], Item::Penalty { .. }) {
                item_to_seg[cur_item] = Some(seg_idx);
                cur_item += 1;
            }
        }
        // Paragraph terminator (final Glue + Penalty) belongs to the
        // last segment (or none if no segments).
        let last_seg = segments.len().checked_sub(1);
        while cur_item < items.len() {
            item_to_seg[cur_item] = last_seg;
            cur_item += 1;
        }
        (item_to_seg, item_level)
    }

    let physical_align = resolve_text_align(para_style.text_align, para_style.direction);
    // Issue 215 — resolve `text-align-last` for the LAST line of
    // this paragraph. `Auto` defers to CSS Text 3 §7.2 (justify →
    // start; else mirror `text-align`). Computed once per paragraph;
    // the per-line emit loop branches on `is_last_line`.
    let physical_align_last = resolve_text_align_last(
        para_style.text_align_last,
        para_style.text_align,
        para_style.direction,
    );
    let last_line_index = breaks.len().saturating_sub(1);
    // Issue 308 — resolve `hanging-punctuation` (CSS Text 4 §9.2) once
    // per paragraph. `is_none()` (the initial `none`) keeps the entire
    // feature inert so the emit byte stream stays byte-identical to the
    // pre-Issue-308 path (WASM-parity gate). A non-`none` value lights
    // up the per-line edge-glyph hang in the emit loop below.
    let hang: HangingPunctuationValue = para_style.hanging_punctuation;
    let hang_active = !hang.is_none();
    // Issue 165 / 215 — the K-P glue stretch is gated per line via
    // `stretch_glue_line` inside the emit loop below (`Justify`
    // resolves to fill-line, anything else to natural spacing). The
    // per-line variant lets the LAST line follow `text-align-last`
    // even when the paragraph as a whole is justified.

    // Issue 185 — `text-indent` (CSS 2.1 §16.1) is applied to the
    // first line of the block-level inline-formatting context. We
    // resolve `Percent` against the first line's width because that's
    // the containing block's content-width here (the value taffy
    // assigned to this block). The first line's pen starts at
    // `indent` instead of `0.0`; every other line starts flush at the
    // block's content edge.
    // Issue 307 — the emit pen-start indent is the same value the
    // line-breaker subtracted from line 0's target above; reuse it so
    // the two never diverge.
    let text_indent_pt: f32 = para_text_indent_pt;
    for (line_index, br) in breaks.iter().enumerate() {
        // Issue 215 — branch the effective alignment per line. Every
        // line except the last uses the paragraph's `text-align`;
        // the LAST line is governed by the resolved
        // `text-align-last` (which under `Auto` collapses to the
        // CSS Text 3 §7.2 fallback — justify → start, else mirror
        // `text-align`).
        let is_last_line = line_index == last_line_index;
        let effective_align = if is_last_line {
            physical_align_last
        } else {
            physical_align
        };
        // Issue 377 — a line carrying a `leader()` gives ALL its slack
        // to the leader (the leader pre-scan below clears this flag once
        // it confirms a leader is present), so ordinary word glue keeps
        // its natural width on TOC lines even under `text-align: justify`
        // (GCPM/Prince behaviour, task 3).
        //
        // The last line of a justified paragraph is otherwise set at
        // natural width, but the breaker may have taken it too long on the
        // strength of its shrink; then it shrinks like the lines above it.
        let shrink_only_line =
            justified && !matches!(effective_align, PhysicalTextAlign::Justify) && br.ratio < 0.0;
        let mut stretch_glue_line = (matches!(effective_align, PhysicalTextAlign::Justify)
            || shrink_only_line)
            && br.ratio.is_finite();
        // The breakpoints this line starts after (none for the first
        // line) and ends at. A line that opens inside clone spans starts
        // after their left padding (the breaker measured it so).
        let prev_break = line_index.checked_sub(1).map(|p| breaks[p].position);
        let mut x = match prev_break {
            None => text_indent_pt,
            Some(p) => break_padding.get(p).map_or(0.0_f32, |pad| pad.after),
        };
        let mut line_glyphs: Vec<GlyphFragment> = Vec::new();
        // Issue 352 — per-glyph `position: relative` VERTICAL offset,
        // index-aligned with `line_glyphs` (every push below appends a
        // matching entry). Applied as a post-pass right before the
        // `LineFragment` lands, AFTER the §10.8.1 baseline-alignment
        // and Issue 338 line-growth passes have settled `y_offset_pt`
        // — a relative shift is pure paint and must not perturb the
        // shared baseline or the line box height (CSS 2.1 §9.4.3).
        // All-zero (and the apply loop a no-op) for every paragraph
        // without a relative inline — the WASM-parity baseline keys
        // off the gated `+=` staying untouched.
        let mut line_glyph_rel_dy: Vec<f32> = Vec::new();
        // Issue 265 — atomic inline `<svg>` placements on this line.
        // Populated by the emit loop below whenever an `Item::Box`
        // belongs to an `atomic_svg` segment. Empty for every line
        // without an inline `<svg>` — the WASM-parity baseline keys
        // off this default.
        let mut line_atomic_svg: Vec<AtomicSvgPlacement> = Vec::new();
        // Issue 338 — vertical-align keyword shift per recorded
        // placement, parallel to `line_atomic_svg` (index-aligned).
        // Kept out of the public `AtomicSvgPlacement` struct: the
        // shift is fully folded into `baseline_top_pt` by the patch
        // below, so downstream consumers never need it.
        let mut line_atomic_svg_shifts: Vec<f32> = Vec::new();
        // Issue 352 — per-placement relative-position vertical offset,
        // parallel to `line_atomic_svg` (folded into `baseline_top_pt`
        // by the same post-loop patch the Issue 338 shift uses).
        let mut line_atomic_svg_rel_dy: Vec<f32> = Vec::new();
        // Issue 339 — atomic inline-block placements on this line, for
        // the page assembler's background/border emit. `top_pt` is
        // patched after the line height settles (same pattern as the
        // SVG `baseline_top_pt`); the parallel meta vec carries each
        // placement's `(baseline_offset, vertical-align shift,
        // relative-position dy — Issue 352)` triple for that patch.
        // Empty for every line without an atomic inline-block.
        let mut line_atomic_block: Vec<AtomicBlockPlacement> = Vec::new();
        let mut line_atomic_block_meta: Vec<(f32, f32, f32)> = Vec::new();
        // Issue 339 — the segment index of the most recently recorded
        // atomic inline-block placement. An atomic segment can emit a
        // SECOND `Item::Box` (its trailing padding) right after the
        // main box; recording per segment (not per item) keeps that
        // synthetic box from producing a duplicate placement.
        let mut last_atomic_block_seg: Option<usize> = None;
        // GH issue #47 — atomic replaced placements spliced out of an
        // inline-block's INTERIOR layout, pinned to the enclosing
        // `line_atomic_block` entry (by index) plus a fixed offset
        // inside that box. Materialised into `line_atomic_svg` at the
        // very end of the line, once the box's own `x` (after the
        // line's `text-align` shift) and `top_pt` (after the baseline
        // settles) are final — so the interior element rides its
        // inline-block exactly like the spliced sub-glyphs do, and the
        // §16.2 distribution that placed it INSIDE the box (the
        // interior's own emit loop) composes with the one that placed
        // the box on this line. Empty for every inline-block without a
        // replaced descendant, i.e. the entire pre-#47 corpus.
        let mut line_ib_interior: Vec<InteriorAtomicReplaced> = Vec::new();
        // Issue 382 — per-decorated-span horizontal extent on THIS line
        // fragment. One entry per styled `Box::Inline` (background /
        // border) whose glyphs land on this line, in document order
        // (outermost ancestor first — the chain on each segment is
        // already outermost-first, and `record_span_extent` preserves
        // first-seen order). Each entry names the span's glyphs on this
        // line; the settle pass at the end of the line measures them
        // once every horizontal shift has landed and the line's shared
        // baseline is known. Empty for every line without a decorated
        // span — the WASM-parity baseline keys off this default (the
        // post-pass is skipped and no fragment is produced).
        let mut line_span_extents: Vec<LineSpanExtent> = Vec::new();
        // Record that the line glyph at `glyph` belongs to every span of
        // `chain` (a segment's decorated spans, outermost first). Extends
        // an existing entry for the same box (the span spans several
        // runs / glyphs on the line) or pushes a new one in first-seen
        // (document) order so nesting paints outer-before-inner.
        let record_span_extent =
            |extents: &mut Vec<LineSpanExtent>, chain: &[DecoratedSpan], glyph: usize| {
                for (depth, span) in chain.iter().enumerate() {
                    if let Some(e) = extents.iter_mut().find(|e| e.span.box_id == span.box_id) {
                        e.first_glyph = e.first_glyph.min(glyph);
                        e.last_glyph = e.last_glyph.max(glyph);
                    } else {
                        extents.push(LineSpanExtent {
                            span: *span,
                            first_glyph: glyph,
                            last_glyph: glyph,
                            depth,
                        });
                    }
                }
            };
        // Issue 174 — compute the max line-height across every item
        // that contributes a glyph to this line. Items walked: every
        // `Item::Box` in `[item_idx .. br.position]` whose seg_idx is
        // known and which carries at least one glyph (so synthetic
        // padding boxes from Issue 172 contribute zero). The line's
        // own atomic inline-block carries an explicit `outer_height_pt`
        // we honour instead of the segment's font-line-height.
        let mut per_line_height = 0.0_f32;
        // Issue 338 — per-line extents of `vertical-align: middle |
        // text-top | text-bottom`-shifted boxes, as `(above_baseline,
        // below_baseline)` pairs in pt. Fed to the post-`max_ascent`
        // line-box-growth pass (CSS 2.1 §10.8: the line box must
        // contain every shifted box). Empty for every line without a
        // keyword-shifted box — the WASM-parity baseline keys off this
        // default (the growth pass is skipped entirely).
        let mut line_va_extents: Vec<(f32, f32)> = Vec::new();
        {
            let mut probe = item_idx;
            while probe < br.position {
                if let Item::Box { glyph_indices, .. } = &items[probe] {
                    if let Some(seg_idx) = item_to_seg.get(probe).copied().flatten() {
                        let seg = &segments[seg_idx];
                        // Issue 265 — atomic inline `<svg>` segments
                        // carry no clusters and no glyphs but DO
                        // contribute to per-line height (the SVG's
                        // outer height raises the line box per CSS 2.1
                        // §10.8.1). Account for the marker BEFORE the
                        // `!glyph_indices.is_empty()` short-circuit so
                        // a line containing only a single inline SVG
                        // still gets a non-zero line height.
                        if let Some(atomic_svg) = &seg.atomic_svg {
                            if atomic_svg.outer_height_pt > per_line_height {
                                per_line_height = atomic_svg.outer_height_pt;
                            }
                            // Issue 338 — a keyword-shifted SVG box
                            // spans `[baseline − outer_h − s, baseline
                            // − s]` (top-down): `outer_h + s` above
                            // the baseline, `−s` below it.
                            if atomic_svg.baseline_shift_pt != 0.0 {
                                let s = atomic_svg.baseline_shift_pt;
                                line_va_extents.push((atomic_svg.outer_height_pt + s, -s));
                            }
                        }
                        // Issue 338 — keyword-shifted inline-block box:
                        // un-shifted it spans `baseline_offset` above /
                        // `outer_h − baseline_offset` below the
                        // baseline; the shift raises both edges.
                        //
                        // Issue 339 — a padded/bordered inline-block
                        // records the same extents even un-shifted: its
                        // `baseline_offset` includes the top inset, so
                        // without the growth pass the decorated box
                        // would poke above the line's glyph-ascent top
                        // (and its bottom inset below the line bottom).
                        // Inset-free boxes keep the 338-only gate so
                        // their line geometry stays byte-identical.
                        if let Some(atomic) = &seg.atomic_block {
                            if atomic.baseline_shift_pt != 0.0 || atomic.has_insets {
                                let s = atomic.baseline_shift_pt;
                                let outer_h = inline_block_fragments
                                    .get(&atomic.box_id)
                                    .map_or(0.0, |f| f.outer_height_pt);
                                line_va_extents.push((
                                    atomic.baseline_offset_pt + s,
                                    (outer_h - atomic.baseline_offset_pt) - s,
                                ));
                            }
                        }
                        // Issue 338 — keyword-shifted glyph run: each
                        // glyph's content area spans `ascent + shift`
                        // above / `descent − shift` below the shared
                        // baseline (the shift is already stamped on
                        // `GlyphFragment::baseline_shift_pt`).
                        // `va_parent.is_some()` is the exact "a keyword
                        // shift was applied" predicate — suppressed
                        // container-own-text runs stay out.
                        if seg.atomic_block.is_none()
                            && seg.atomic_svg.is_none()
                            && seg.va_parent.is_some()
                        {
                            for gi in glyph_indices.clone() {
                                if let Some(g) = glyph_stream.get(gi) {
                                    line_va_extents.push((
                                        glyph_ascent_pt(g, font_provider) + g.baseline_shift_pt,
                                        glyph_descent_pt(g, font_provider) - g.baseline_shift_pt,
                                    ));
                                }
                            }
                        }
                    }
                    if !glyph_indices.is_empty() {
                        if let Some(seg_idx) = item_to_seg.get(probe).copied().flatten() {
                            let seg = &segments[seg_idx];
                            let contribution = if let Some(atomic) = &seg.atomic_block {
                                // Issue 339 — a shifted or decorated
                                // inline-block already pushed its full
                                // `(above, below)` extents pair above;
                                // the growth pass sizes the line from
                                // the baseline out (CSS 2.1 §10.8), so
                                // adding the outer height AGAIN here
                                // would double-count the top inset
                                // (61.344pt instead of 46.344pt on the
                                // audit probe). Only the extent-free
                                // box (zero insets, no keyword shift)
                                // takes the plain Issue 174 outer-
                                // height max.
                                if atomic.baseline_shift_pt != 0.0 || atomic.has_insets {
                                    0.0
                                } else {
                                    inline_block_fragments
                                        .get(&atomic.box_id)
                                        .map_or(0.0, |f| f.outer_height_pt)
                                }
                            } else {
                                line_height_for(&seg.style, font_provider)
                            };
                            if contribution > per_line_height {
                                per_line_height = contribution;
                            }
                        }
                    }
                }
                probe += 1;
            }
        }
        if per_line_height <= 0.0 {
            per_line_height = base_line_height;
        }
        // CSS Text 3 §4.1.1 — "Any sequence of collapsible spaces and
        // tabs immediately preceding or following a segment break is
        // removed." At the START of a line box (i.e. immediately after
        // a soft or forced break, which includes the first line of
        // every block / anonymous block), any leading collapsible
        // whitespace is trimmed. The line-breaker emitted those
        // spaces as `Item::Glue`; without this skip they advance the
        // pen position and the line starts with a visible indent —
        // the `.mine/prince-compare/invoice-plain` `<aside>` inline-
        // text-after-`</address>` regression.
        //
        // We only skip leading Glue (whitespace). Item::Penalty at
        // line start is meaningless on its own but harmless to leave
        // — the breakpoint loop ignores penalties on emit anyway.
        while item_idx < br.position {
            if matches!(&items[item_idx], Item::Glue { .. }) {
                item_idx += 1;
            } else {
                break;
            }
        }
        // Issue 331 — index of the line's LAST content-bearing
        // `Item::Box` (non-empty `glyph_indices`, or an atomic inline
        // `<svg>` marker box). A `word_space` glue only emits its
        // space glyph when content FOLLOWS it on the same line — a
        // trailing source space before a forced break (`<br>`,
        // `white-space: pre*` newline) must NOT emit one: the line
        // break itself is the word boundary (extractors infer a
        // newline from the Tm y-jump), matching the Issue 330
        // hyphenated-line-end rule of "no space at line ends".
        // `None` when the line carries no content box at all.
        let mut last_content_box: Option<usize> = None;
        {
            let mut probe = item_idx;
            while probe < br.position {
                if let Item::Box { glyph_indices, .. } = &items[probe] {
                    let is_content = !glyph_indices.is_empty()
                        || item_to_seg
                            .get(probe)
                            .copied()
                            .flatten()
                            .is_some_and(|s| segments[s].atomic_svg.is_some());
                    if is_content {
                        last_content_box = Some(probe);
                    }
                }
                probe += 1;
            }
        }
        // Issue 308 — pre-scan this line's item range to resolve the
        // end-hang (CSS Text 4 §9.2 `last` / `force-end` / `allow-end`)
        // BEFORE laying glyphs down, so a justified line can stretch its
        // glue to land the *text* (not the hanging stop / quote) flush
        // at the content edge. The hang glyph then spills past the edge.
        //
        // `end_hang_advance` is the advance of the line's final glyph
        // when it is a hangable end-edge glyph; `0.0` otherwise (and
        // always `0.0` under the inert `none` default). `line_sum_stretch`
        // is the total glue stretch in the line range, used to bump the
        // K-P justify ratio so the extra `end_hang_advance` of fill is
        // distributed across the same glue the breaker scored.
        let mut end_hang_advance = 0.0_f32;
        let mut line_sum_stretch = 0.0_f32;
        let mut end_hang_is_hyphen = false;
        if hang_active {
            // Walk the line's items; remember the last glyph-bearing box
            // (its final glyph is the line-end edge glyph) and accumulate
            // glue stretch. Atomic-block / atomic-svg boxes are skipped
            // as edge candidates (they are not punctuation).
            let mut last_edge_char: Option<(char, f32)> = None;
            let mut probe = item_idx;
            while probe < br.position {
                match &items[probe] {
                    Item::Box {
                        glyph_indices,
                        width,
                    } => {
                        let is_atomic =
                            item_to_seg.get(probe).copied().flatten().is_some_and(|s| {
                                segments[s].atomic_block.is_some()
                                    || segments[s].atomic_svg.is_some()
                            });
                        if !is_atomic {
                            if let Some(g) = glyph_indices
                                .clone()
                                .last()
                                .and_then(|i| glyph_stream.get(i))
                            {
                                if let Some(c) = glyph_source_char(g) {
                                    last_edge_char = Some((c, g.advance));
                                } else {
                                    last_edge_char = None;
                                }
                            } else if !glyph_indices.is_empty() {
                                last_edge_char = None;
                            }
                            let _ = width;
                        }
                    }
                    Item::Glue { stretch, .. } => {
                        line_sum_stretch += *stretch;
                    }
                    Item::Penalty { .. } => {}
                }
                probe += 1;
            }
            // A hyphenation break at line end (Issue 45) places a hyphen
            // glyph AFTER the loop; `force-end` / `allow-end` lets it
            // hang into the end margin too (CSS Text 4 §9.2 — "the
            // hyphenation character"). Detect it here so the justify
            // fill accounts for the hyphen's advance.
            if hang.hangs_end() {
                if let Some(Item::Penalty { width, .. }) = items.get(br.position) {
                    if *width > 0.0 {
                        end_hang_advance = *width;
                        end_hang_is_hyphen = true;
                    }
                }
            }
            if !end_hang_is_hyphen {
                if let Some((c, adv)) = last_edge_char {
                    let hangs = (hang.last && is_hang_end_close(c))
                        || (hang.hangs_end() && is_hang_end_stop(c));
                    if hangs {
                        end_hang_advance = adv;
                    }
                }
            }
        }
        // Issue 308 — bump the justify ratio so the glue fills the
        // `end_hang_advance` the breaker reserved inside the line: the
        // text reaches the content edge and the hang glyph spills past
        // it. Only meaningful on a justified line with stretchable glue.
        let hang_extra_ratio = if end_hang_advance > 0.0 && line_sum_stretch > 1e-3 {
            end_hang_advance / line_sum_stretch
        } else {
            0.0
        };
        // Issue 377 — leader pre-scan. A `leader()` placeholder is a
        // non-collapsing `Item::Box` carrying a single zero-ink glyph
        // tagged [`GlyphFragment::leader`]. Find every leader box in
        // this line's item range and, for each, the natural advance of
        // everything that follows it on the line (other boxes' widths +
        // glue at natural width + the line-end hyphen, if any). At emit
        // the leader's fill width is `line_target − x − right_natural`,
        // so the content AFTER the leader (the folio) lands flush at the
        // content edge while ALL the line's slack goes to the leader and
        // ordinary word glue stays at its natural width (GCPM/Prince
        // leader behaviour, spec task 3). When two or more leaders share
        // a line the available space is split equally between them
        // (spec task 4 — GCPM is loose, this is Prince-compatible).
        //
        // `leader_count` and `leader_seen_before` let each leader claim
        // its 1/N share: the i-th leader fills up to the i-th of N evenly
        // spaced stops between the line start and the flush-right folio.
        let mut leader_count = 0usize;
        {
            let mut probe = item_idx;
            while probe < br.position {
                if let Item::Box { glyph_indices, .. } = &items[probe] {
                    if glyph_indices
                        .clone()
                        .next()
                        .and_then(|i| glyph_stream.get(i))
                        .is_some_and(|g| g.leader.is_some())
                    {
                        leader_count += 1;
                    }
                }
                probe += 1;
            }
        }
        // Issue 377 — on a leader line, suppress the K-P justify stretch
        // of ordinary word glue: ALL the slack flows into the leader fill
        // below, so inter-word spacing stays at its natural width (task 3).
        if leader_count > 0 {
            stretch_glue_line = false;
        }
        // Natural advance of items in `(probe, br.position)` — the space
        // a leader at `probe` must NOT consume so the trailing folio
        // stays flush-right. Recomputed per leader hit in the loop.
        let right_natural_after = |after: usize| -> f32 {
            let mut sum = 0.0_f32;
            let mut p = after + 1;
            while p < br.position {
                match &items[p] {
                    Item::Box { width, .. } | Item::Glue { width, .. } => sum += *width,
                    Item::Penalty { .. } => {}
                }
                p += 1;
            }
            // A hyphenation break at line end adds its glyph width.
            if let Some(Item::Penalty { width, .. }) = items.get(br.position) {
                if *width > 0.0 {
                    sum += *width;
                }
            }
            sum
        };
        let leader_line_target = line_widths.width(line_index as u32);
        let mut leader_seen = 0usize;
        // Issue 393 — record each emitted item's visual run on this line
        // as `(logical_x_start, advance, level, glyph_lo, glyph_hi)` so
        // the post-loop UAX #9 rule L2 reorder can flip the x-positions
        // of contiguous RTL spans into visual order. The item stream is
        // in LOGICAL order (the breaker measured it that way); each item
        // occupies `[logical_x_start, logical_x_start + advance)` and
        // contributed `line_glyphs[glyph_lo..glyph_hi]`. The recorder
        // uses a one-iteration-deferred `pending` so the early `continue`
        // arms (leader / atomic SVG / atomic inline-block) are captured
        // too: at the top of each iteration `x` and `line_glyphs.len()`
        // already reflect the *previous* item's full contribution. Empty
        // / all-LTR levels make the L2 pass a no-op, so non-bidi lines
        // (the whole WASM-parity corpus) keep byte-identical x positions.
        let mut line_runs: Vec<(f32, f32, u8, usize, usize)> = Vec::new();
        let line_origin_x = x;
        let mut pending_run: Option<(f32, usize, u8)> = None;
        // Pen position before the glue the line ends with, if it does.
        let mut trailing_glue_x: Option<f32> = None;
        while item_idx < br.position {
            match &items[item_idx] {
                Item::Box { .. } => trailing_glue_x = None,
                Item::Glue { .. } => {
                    trailing_glue_x.get_or_insert(x);
                }
                Item::Penalty { .. } => {}
            }
            // Issue 393 — finalize the previous item's run span now that
            // `x` / `line_glyphs` reflect its full contribution. A run
            // that advanced the pen by nothing AND emitted no glyph (an
            // `Item::Penalty`, or a zero-width box) is dropped: keeping
            // it would insert a spurious level-0 zero-width entry that
            // could split a contiguous RTL span and defeat the L2
            // reversal. Such items don't move the pen, so dropping them
            // leaves the x-accumulation invariant intact.
            if let Some((x_before, glyph_lo, level)) = pending_run.take() {
                let glyph_hi = line_glyphs.len();
                if x - x_before != 0.0 || glyph_hi != glyph_lo {
                    line_runs.push((x_before, x - x_before, level, glyph_lo, glyph_hi));
                }
            }
            pending_run = Some((
                x,
                line_glyphs.len(),
                item_level.get(item_idx).copied().unwrap_or(0),
            ));
            match &items[item_idx] {
                Item::Box {
                    glyph_indices,
                    width,
                } => {
                    // Issue 377 — leader placeholder box. The single
                    // tagged glyph paints nothing; replace it with the
                    // dot-leader fill. ALL the line's slack flows here:
                    // we set the fill so the content AFTER the leader
                    // (the folio) lands flush at the content edge, and
                    // every ordinary word glue keeps its natural width.
                    let leader_tag = glyph_indices
                        .clone()
                        .next()
                        .and_then(|i| glyph_stream.get(i))
                        .and_then(|g| g.leader.clone());
                    if let Some(tag) = leader_tag {
                        leader_seen += 1;
                        // Where the trailing content must end (flush
                        // right): the line target minus everything that
                        // follows the leader at natural width.
                        let right_edge = leader_line_target - right_natural_after(item_idx);
                        // Multiple leaders split the run between the
                        // leader's start `x` and `right_edge` into equal
                        // shares; the i-th leader fills up to its stop.
                        let span = (right_edge - x).max(0.0);
                        let n = leader_count.max(1) as f32;
                        let share_end = x + span * (leader_seen as f32 / n);
                        // Honour the optional min-width (one pattern
                        // repeat is the implicit minimum). When the line
                        // is too tight, the leader still reserves the
                        // minimum (the folio is pushed past the edge
                        // rather than colliding with the title).
                        let seg_idx_opt = item_to_seg.get(item_idx).copied().flatten();
                        let pat_tmpl = seg_idx_opt.and_then(|si| {
                            leader_pattern_template(si, &tag.pattern, &segments, font_provider)
                        });
                        let repeat_adv = pat_tmpl.as_ref().map_or(0.0, |(_, a)| *a);
                        let min_fill = tag.min_width.unwrap_or(repeat_adv).max(0.0);
                        let fill_w = (share_end - x).max(min_fill);
                        if let (Some(si), Some((glyphs, adv))) = (seg_idx_opt, &pat_tmpl) {
                            if *adv > 0.0 && fill_w > 0.0 {
                                let seg_rel = segments[si].rel_offset_pt;
                                // Issue 377 — align dot repeats to a grid
                                // measured from the line's RIGHT edge so
                                // the dots line up vertically across TOC
                                // entries (the classic typesetting rule).
                                // The rightmost repeat ends at `right_edge`
                                // (the lattice origin shared by every
                                // entry); repeats tile leftward until they
                                // would start before the leader's left
                                // edge `x`. Partial repeats at the left
                                // are clipped (we only emit a repeat whose
                                // glyphs all sit within `[x, fill_end]`).
                                let fill_end = x + fill_w;
                                // Snap the lattice to `right_edge`: the
                                // number of whole repeats that fit between
                                // the leader start and the right edge.
                                let n_repeats = ((right_edge - x) / *adv).floor().max(0.0);
                                // First (leftmost) repeat start on the
                                // right-edge lattice that is >= x.
                                let mut rep_start = right_edge - n_repeats * *adv;
                                while rep_start + *adv <= fill_end + 0.01 {
                                    if rep_start >= x - 0.01 {
                                        for g in glyphs {
                                            let mut gx = rep_start + g.x;
                                            if seg_rel.0 != 0.0 {
                                                gx += seg_rel.0;
                                            }
                                            line_glyphs.push(GlyphFragment {
                                                x: gx,
                                                // The fill glyphs are real
                                                // pattern characters — they
                                                // carry their own codepoint
                                                // so extraction recovers the
                                                // dots. Clear the leader tag
                                                // so they are never re-
                                                // interpreted as placeholders.
                                                leader: None,
                                                ..g.clone()
                                            });
                                            line_glyph_rel_dy.push(seg_rel.1);
                                        }
                                    }
                                    rep_start += *adv;
                                }
                            }
                        }
                        // Advance the pen to the leader's right edge so
                        // the folio that follows is flush-right. When the
                        // min-width path widened the fill past the edge,
                        // honour the wider fill (no overlap).
                        x += fill_w;
                        item_idx += 1;
                        continue;
                    }
                    // Issue 265 — when this `Item::Box` belongs to an
                    // atomic-inline `<svg>` segment, record an
                    // `AtomicSvgPlacement` pinned at `x` with the
                    // SVG's outer dims, instead of placing glyphs.
                    // The page assembler emits one `Fragment::Image`
                    // per placement so the SVG carrier appears at the
                    // correct line-baseline-aligned position. The
                    // `baseline_top_pt` is recomputed after the per-
                    // line height settles (see post-loop fix-up
                    // below); for now record `0.0` and patch it.
                    let mut atomic_svg_here: Option<&AtomicSvgMarker> = None;
                    // Issue 352 — the owning segment's accumulated
                    // `position: relative` paint offset. `(0.0, 0.0)`
                    // outside a relative inline; every application
                    // below is gated on a non-zero component so the
                    // float arithmetic stays literally the pre-352
                    // expression on the WASM-parity corpus.
                    let mut seg_rel = (0.0_f32, 0.0_f32);
                    // Left edge of an atomic box: its item opens with the
                    // margins and paddings before the box.
                    let mut atomic_x = x;
                    if let Some(seg_idx) = item_to_seg.get(item_idx).copied().flatten() {
                        let seg = &segments[seg_idx];
                        atomic_svg_here = seg.atomic_svg.as_ref();
                        seg_rel = seg.rel_offset_pt;
                        if seg.leading_edge_pt != 0.0 {
                            atomic_x += seg.leading_edge_pt;
                        }
                    }
                    if let Some(marker) = atomic_svg_here {
                        line_atomic_svg.push(AtomicSvgPlacement {
                            box_id: marker.box_id,
                            image_idx: marker.image_idx,
                            // Issue 352 — a relative-shifted atomic
                            // SVG moves as one box (paint only; the
                            // pen advance below stays unshifted).
                            x: if seg_rel.0 != 0.0 {
                                atomic_x + seg_rel.0
                            } else {
                                atomic_x
                            },
                            // Patched below once per_line_height is
                            // known. `outer_h_pt` is recorded
                            // verbatim; the page assembler subtracts
                            // it from the line baseline to get the
                            // SVG's outer-top y-coordinate.
                            baseline_top_pt: 0.0,
                            outer_w_pt: marker.outer_width_pt,
                            outer_h_pt: marker.outer_height_pt,
                        });
                        // Issue 338 — record the vertical-align
                        // keyword shift for the patch below (`0.0`
                        // for every non-keyword SVG).
                        line_atomic_svg_shifts.push(marker.baseline_shift_pt);
                        // Issue 352 — and the relative dy for the
                        // same patch.
                        line_atomic_svg_rel_dy.push(seg_rel.1);
                        x += width;
                        item_idx += 1;
                        continue;
                    }
                    // Issue 339 — atomic inline-block box. Record the
                    // outer-rect placement for the page assembler's
                    // background/border emit, once per segment, and inset
                    // the spliced sub-glyphs by `border.left +
                    // padding.left` so the interior starts at the
                    // content-box edge instead of the border edge.
                    // `glyph_pen_x` is a bit-identical copy of `x`
                    // for every non-atomic box.
                    let mut glyph_pen_x = x;
                    // GH issue #47 — `true` when this `Item::Box` belongs
                    // to an atomic inline-block segment, i.e. the glyphs
                    // it carries were spliced out of a sub-layout whose
                    // coordinates are already content-box relative. The
                    // re-basing below keys off it.
                    let mut atomic_block_item = false;
                    if let Some(seg_idx) = item_to_seg.get(item_idx).copied().flatten() {
                        if let Some(atomic) = segments[seg_idx].atomic_block.as_ref() {
                            atomic_block_item = true;
                            if last_atomic_block_seg != Some(seg_idx) {
                                last_atomic_block_seg = Some(seg_idx);
                                let outer_h = inline_block_fragments
                                    .get(&atomic.box_id)
                                    .map_or(0.0, |f| f.outer_height_pt);
                                line_atomic_block.push(AtomicBlockPlacement {
                                    box_id: atomic.box_id,
                                    // Issue 352 — a relative-shifted
                                    // inline-block moves as one box
                                    // (decoration here, sub-glyphs via
                                    // the shared glyph push below).
                                    x: if seg_rel.0 != 0.0 {
                                        atomic_x + seg_rel.0
                                    } else {
                                        atomic_x
                                    },
                                    // Patched below once the line's
                                    // baseline settles.
                                    top_pt: 0.0,
                                    outer_w_pt: atomic.outer_width_pt,
                                    outer_h_pt: outer_h,
                                });
                                line_atomic_block_meta.push((
                                    atomic.baseline_offset_pt,
                                    atomic.baseline_shift_pt,
                                    // Issue 352 — relative dy, folded
                                    // into `top_pt` by the patch.
                                    seg_rel.1,
                                ));
                                glyph_pen_x = atomic_x + atomic.content_inset_left_pt;
                                // GH issue #47 — carry the interior's
                                // atomic replaced placements (an `<img>`
                                // / inline `<svg>` inside the
                                // inline-block, at any nesting depth —
                                // a nested inline-block has already
                                // spliced its own interior into these
                                // lines by the same rule) out into this
                                // line, anchored to the box just pushed.
                                // Gated on the interior actually holding
                                // one, so the pre-#47 corpus allocates
                                // nothing and emits byte-identically.
                                let interior = inline_block_fragments.get(&atomic.box_id);
                                if interior.is_some_and(|f| {
                                    f.inline_layout
                                        .line_fragments
                                        .iter()
                                        .any(|l| !l.atomic_svg_placements.is_empty())
                                }) {
                                    let fragment = interior.expect("checked above");
                                    let ib_style = arena.get(atomic.box_id).style();
                                    let inset_top =
                                        ib_style.border.top.width + ib_style.padding.top;
                                    let block_index = line_atomic_block.len() - 1;
                                    for interior_line in &fragment.inline_layout.line_fragments {
                                        for p in &interior_line.atomic_svg_placements {
                                            line_ib_interior.push(InteriorAtomicReplaced {
                                                block_index,
                                                box_id: p.box_id,
                                                image_idx: p.image_idx,
                                                dx: atomic.content_inset_left_pt + p.x,
                                                dy: inset_top
                                                    + interior_line.y_top
                                                    + p.baseline_top_pt,
                                                w: p.outer_w_pt,
                                                h: p.outer_h_pt,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Issue 382 — the decorated `Box::Inline` ancestors
                    // (outermost-first) of this box's segment. Empty
                    // outside any decorated span (the WASM-parity
                    // corpus), so the per-glyph extent recording below
                    // is skipped entirely.
                    let glyph_spans: &[DecoratedSpan] = item_to_seg
                        .get(item_idx)
                        .copied()
                        .flatten()
                        .map_or(&[][..], |si| segments[si].decorated_spans.as_slice());
                    // For a text item the stream's x values are paragraph
                    // pen positions, so the item is re-based on its own
                    // first glyph before being laid down at this line's
                    // pen.
                    //
                    // GH issue #47 — an atomic inline-block's spliced
                    // sub-glyphs are NOT paragraph pen positions: they
                    // are already relative to the inline-block's content
                    // box, whose origin is `0.0`. Re-basing them on the
                    // first glyph subtracted whatever the interior's own
                    // formatting had put in front of it — its
                    // `text-align` offset (CSS 2.1 §16.2) and its
                    // `text-indent` — so a `text-align: center`
                    // inline-block set its interior flush left, and an
                    // interior line mixing an `<img>` with text pulled
                    // the text back under the image. The content-box
                    // origin is the correct base. Inert for a
                    // flush-start interior, whose first glyph sits at
                    // `0.0` anyway.
                    let base_x = if atomic_block_item {
                        0.0
                    } else {
                        glyph_indices
                            .clone()
                            .next()
                            .and_then(|i| glyph_stream.get(i))
                            .map_or(0.0, |g| g.x)
                    };
                    for gi in glyph_indices.clone() {
                        if let Some(g) = glyph_stream.get(gi) {
                            // Issue 352 — gated relative dx so the
                            // arithmetic is literally the pre-352
                            // expression for the zero-offset corpus.
                            let mut gx = glyph_pen_x + (g.x - base_x);
                            if seg_rel.0 != 0.0 {
                                gx += seg_rel.0;
                            }
                            // The glyph about to be pushed belongs to
                            // every enclosing decorated span. The span
                            // box runs from its first glyph's pen-x to
                            // its last glyph's right edge on this line
                            // (CSS 2.1 §10.6.1); horizontal padding is
                            // folded in by the settle pass.
                            if !glyph_spans.is_empty() {
                                record_span_extent(
                                    &mut line_span_extents,
                                    glyph_spans,
                                    line_glyphs.len(),
                                );
                            }
                            // Issue 96 — `GlyphFragment` is `!Copy`; explicit
                            // `.clone()` keeps the spread call site obvious.
                            line_glyphs.push(GlyphFragment { x: gx, ..g.clone() });
                            line_glyph_rel_dy.push(seg_rel.1);
                        }
                    }
                    x += width;
                }
                Item::Glue {
                    width,
                    stretch,
                    shrink,
                    word_space,
                } => {
                    // Issue 165 — gate K-P glue stretch on the
                    // resolved `text-align`. `Justify` keeps the
                    // pre-Issue-165 path (byte-identical to the
                    // unconditional `adjust * br.ratio` behaviour);
                    // every other alignment zeroes the ratio so the
                    // line emits with natural inter-word spacing.
                    // Issue 215 — `stretch_glue_line` already folds
                    // the per-line `text-align-last` override
                    // (justify's last line is `Start` under `Auto`).
                    let effective = if stretch_glue_line {
                        // Issue 308 — when this justified line has an
                        // end-hanging stop / quote / hyphen, distribute
                        // its advance (`hang_extra_ratio`) across the
                        // same stretchable glue the breaker scored so the
                        // text reaches the content edge and the hang
                        // glyph spills into the end margin. `0.0` under
                        // the inert `none` default and on non-justified
                        // lines, so the legacy fill is byte-identical.
                        // Gate the hang bump on a non-`none` value so the
                        // float arithmetic is *literally* the pre-Issue-308
                        // expression under the default (no reassociation).
                        let eff_ratio = if shrink_only_line {
                            br.ratio.max(-1.0)
                        } else if hang_extra_ratio != 0.0 {
                            br.ratio + hang_extra_ratio
                        } else {
                            br.ratio
                        };
                        let adjust = if eff_ratio >= 0.0 { *stretch } else { *shrink };
                        width + adjust * eff_ratio
                    } else {
                        *width
                    };
                    // Issue 331 — emit the font's real (zero-ink) space
                    // glyph into every inter-word gap so PDF text
                    // extraction recovers a genuine U+0020 word
                    // boundary via ToUnicode instead of per-reader gap
                    // heuristics (which degrade worst on justified
                    // text with stretched glue). Conditions:
                    //
                    //   * the glue collapsed from real source
                    //     whitespace (`word_space` — synthetic
                    //     terminator / forced-newline fill glue never
                    //     emits one);
                    //   * content FOLLOWS on this line
                    //     (`last_content_box`) — trailing spaces
                    //     before a forced break stay glyph-less, the
                    //     Tm y-jump is the boundary there. Leading
                    //     glue was already trimmed above.
                    //
                    // The glyph sits at the gap's start with the
                    // EFFECTIVE (stretched / shrunk) gap as its
                    // advance, so the recorded extent matches what
                    // justify actually set — alignment-mode agnostic
                    // (justify stretch, ragged, center, hanging-
                    // punctuation / text-indent shifted lines all
                    // reuse the same pen `x`).
                    if *word_space && last_content_box.is_some_and(|b| item_idx < b) {
                        if let Some(seg_idx) = item_to_seg.get(item_idx).copied().flatten() {
                            let entry = &mut space_templates[seg_idx];
                            if entry.is_none() {
                                *entry =
                                    Some(space_template_for(seg_idx, &segments, font_provider));
                            }
                            // Issue 352 — keep the zero-ink space on
                            // its run's relative-shifted position so
                            // extraction-facing geometry stays
                            // coherent with the visible glyphs.
                            let seg_rel = segments[seg_idx].rel_offset_pt;
                            if let Some(Some(template)) = entry {
                                // Issue 96 — `GlyphFragment` is `!Copy`;
                                // clone per emitted space.
                                line_glyphs.push(GlyphFragment {
                                    x: if seg_rel.0 != 0.0 { x + seg_rel.0 } else { x },
                                    advance: effective,
                                    codepoint: Some(0x20),
                                    is_word_space: true,
                                    ..template.clone()
                                });
                                line_glyph_rel_dy.push(seg_rel.1);
                            }
                        }
                    }
                    x += effective;
                }
                Item::Penalty { .. } => {}
            }
            item_idx += 1;
        }
        // Issue 393 — finalize the last item's run span (the deferred
        // recorder only flushes at the *next* iteration top). Same
        // empty-run drop as inside the loop.
        if let Some((x_before, glyph_lo, level)) = pending_run.take() {
            let glyph_hi = line_glyphs.len();
            if x - x_before != 0.0 || glyph_hi != glyph_lo {
                line_runs.push((x_before, x - x_before, level, glyph_lo, glyph_hi));
            }
        }
        // Issue 393 — UAX #9 rule L2 visual reorder. The item stream was
        // laid out in LOGICAL order above (so the breaker measured and
        // broke the paragraph as it reads); now reorder this line's runs
        // into visual order for x-positioning. L2: from the highest
        // embedding level down to 1, reverse every contiguous run of
        // items whose level is >= that level. Reversing a contiguous
        // span keeps each run's advance but flips their sequence, so we
        // re-lay the spans left-to-right from the line origin and shift
        // each run's glyphs by the delta between its new and old
        // x-start. For a pure-LTR line every level is 0, the loop body
        // never fires, and `visual_order` stays the identity — so the
        // glyph x positions are byte-identical to the pre-393 emit (the
        // WASM-parity baseline + every non-bidi golden key off this). A
        // single mixed line (e.g. the `bidi_mixed` golden) round-trips
        // back to exactly the rustybuzz visual order it had before, so
        // it stays byte-identical too; only a wrapped RTL paragraph sees
        // a change (each line now reordered independently after the
        // logical-order break).
        if !line_runs.is_empty() {
            let max_level = line_runs.iter().map(|r| r.2).max().unwrap_or(0);
            if max_level >= 1 {
                let mut visual_order: Vec<usize> = (0..line_runs.len()).collect();
                for lvl in (1..=max_level).rev() {
                    let mut i = 0;
                    while i < visual_order.len() {
                        if line_runs[visual_order[i]].2 >= lvl {
                            let mut j = i + 1;
                            while j < visual_order.len() && line_runs[visual_order[j]].2 >= lvl {
                                j += 1;
                            }
                            visual_order[i..j].reverse();
                            i = j;
                        } else {
                            i += 1;
                        }
                    }
                }
                // Re-lay the runs in visual order and shift each run's
                // glyphs by `new_x_start - old_x_start`. Accumulating the
                // advances in visual order reproduces the same f32
                // running sum the pre-393 pen produced (which walked the
                // already-visual cluster stream), so single-line / LTR
                // output is bit-for-bit unchanged.
                let mut vx = line_origin_x;
                for &ri in &visual_order {
                    let (old_x, adv, _lvl, glyph_lo, glyph_hi) = line_runs[ri];
                    let delta = vx - old_x;
                    if delta != 0.0 {
                        for g in &mut line_glyphs[glyph_lo..glyph_hi] {
                            g.x += delta;
                        }
                    }
                    vx += adv;
                }
            }
        }
        // Issue 45 — if the chosen breakpoint is an `Item::Penalty`
        // with non-zero width (a hyphenation point), emit the hyphen
        // glyph at the line end. The width comes from the penalty
        // itself, not from a separate glyph metric, so the line's
        // total width agrees with what K-P consumed when scoring
        // candidate breaks.
        if let Some(Item::Penalty { width, .. }) = items.get(br.position) {
            if *width > 0.0 {
                if let Some(seg_idx) = item_to_seg.get(br.position).copied().flatten() {
                    if let Some(template) = hyphen_template_for(seg_idx, &segments, font_provider) {
                        // Issue 96 — `template` is `!Copy`; clone here so the
                        // spread builds a fresh `GlyphFragment` per line.
                        // Issue 330 — tag the synthesized break hyphen so the
                        // PDF emitter wraps it in an `/ActualText <FEFF00AD>`
                        // marked-content span (soft hyphen for extraction).
                        // Both the dictionary (Issue 45) and the author
                        // U+00AD soft-hyphen (Issue 319) penalties land here,
                        // so both get the same ActualText treatment.
                        // Issue 352 — the break hyphen stays on its
                        // run's relative-shifted position.
                        let seg_rel = segments[seg_idx].rel_offset_pt;
                        // The hyphen is part of the word it breaks, so
                        // it sits inside the word's decorated spans.
                        record_span_extent(
                            &mut line_span_extents,
                            &segments[seg_idx].decorated_spans,
                            line_glyphs.len(),
                        );
                        line_glyphs.push(GlyphFragment {
                            x: if seg_rel.0 != 0.0 { x + seg_rel.0 } else { x },
                            is_break_hyphen: true,
                            ..template
                        });
                        line_glyph_rel_dy.push(seg_rel.1);
                    }
                }
            }
        }
        // The width the breaker needs to set this line again: a positive
        // indent narrows its measure, a negative one does not widen it.
        let natural_width_pt = trailing_glue_x.unwrap_or(x) - line_origin_x.min(0.0)
            + match items.get(br.position) {
                Some(Item::Penalty { width, .. }) => *width,
                _ => 0.0,
            }
            + break_padding.get(br.position).map_or(0.0, |pad| pad.before);
        // A line that ends inside clone spans closes with their right
        // padding, after the break hyphen if there is one; the pen width
        // the alignment below reads includes both.
        if let Some(pad) = break_padding.get(br.position) {
            if pad.before > 0.0 {
                let hyphen = match items.get(br.position) {
                    Some(Item::Penalty { width, .. }) => *width,
                    _ => 0.0,
                };
                x += hyphen + pad.before;
            }
        }
        // Skip the breakpoint item itself.
        item_idx = item_idx.saturating_add(1);

        // Issue 308 — line-START hang (CSS Text 4 §9.2 `first`). When
        // the line's first glyph is an opening quote / bracket, shift
        // every glyph (and atomic placement) LEFT by that glyph's
        // advance so it paints at a negative x — hanging into the start
        // margin — and the following text aligns flush at the content
        // start edge. `0.0` start-shift under the inert `none` default
        // so the legacy positions are byte-identical. Applied here,
        // before the Right/Center re-alignment, so its math sees the
        // start-trimmed pen width.
        let mut start_hang_advance = 0.0_f32;
        if hang_active && hang.first {
            // The first emitted glyph is the leftmost (boxes are placed
            // left→right and the first non-trimmed box began at the pen
            // start). Find the glyph with the smallest x.
            if let Some(first_glyph) = line_glyphs
                .iter()
                .min_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
            {
                if let Some(c) = glyph_source_char(first_glyph) {
                    if is_hang_start_punct(c) {
                        start_hang_advance = first_glyph.advance;
                    }
                }
            }
            if start_hang_advance > 0.0 {
                for g in &mut line_glyphs {
                    g.x -= start_hang_advance;
                }
                for p in &mut line_atomic_svg {
                    p.x -= start_hang_advance;
                }
                // Issue 339 — inline-block placements shift with their
                // sub-glyphs.
                for p in &mut line_atomic_block {
                    p.x -= start_hang_advance;
                }
                // The pen width shrinks by the hung advance for the
                // Right/Center leftover math below.
                x -= start_hang_advance;
            }
        }

        // Issue 165 — for non-`Justify`, non-`Left` alignments,
        // shift every glyph by the leftover space (or half of it for
        // `Center`). `Left` is the no-offset default; `Justify`
        // already filled the line via the K-P stretch above.
        // Issue 215 — the LAST line consults `effective_align`,
        // which is `text-align-last` resolved (justify → start under
        // `Auto`); the rest of the paragraph keeps using
        // `physical_align`.
        // Issue 308 — `end_hang_advance` is subtracted from the line's
        // pen width so an end-hanging stop / quote does not count toward
        // the used width; the optical end edge (the text before the
        // hang glyph) aligns flush and the hang glyph spills past it.
        let aligned_width = (x - end_hang_advance).max(0.0);
        match effective_align {
            PhysicalTextAlign::Left | PhysicalTextAlign::Justify => {}
            PhysicalTextAlign::Right => {
                let target = line_widths.width(line_index as u32);
                let leftover = (target - aligned_width).max(0.0);
                if leftover > 0.0 {
                    for g in &mut line_glyphs {
                        g.x += leftover;
                    }
                    // Issue 265 — atomic-SVG placements shift with the
                    // line for `text-align: right` so the SVG stays in
                    // its logical place within the run.
                    for p in &mut line_atomic_svg {
                        p.x += leftover;
                    }
                    // Issue 339 — inline-block placements likewise.
                    for p in &mut line_atomic_block {
                        p.x += leftover;
                    }
                }
            }
            PhysicalTextAlign::Center => {
                let target = line_widths.width(line_index as u32);
                let leftover = (target - aligned_width).max(0.0);
                if leftover > 0.0 {
                    let offset = leftover * 0.5;
                    for g in &mut line_glyphs {
                        g.x += offset;
                    }
                    for p in &mut line_atomic_svg {
                        p.x += offset;
                    }
                    // Issue 339 — inline-block placements likewise.
                    for p in &mut line_atomic_block {
                        p.x += offset;
                    }
                }
            }
        }

        // Issue 174 — CSS 2.1 §10.8.1 baseline alignment. The line's
        // shared baseline sits at `y_top + max(ascender)` over every
        // glyph that contributes to it. Each glyph's PDF baseline is
        // emitted as `engine_y + own_ascent`; to put smaller-font
        // glyphs onto the same baseline as the line's tallest segment
        // we bake a per-glyph offset of `max_ascent - own_ascent` into
        // `GlyphFragment::y_offset_pt`. The page assembler adds it
        // back when constructing `PlacedGlyph::y`. For uniform-font
        // lines every glyph's `own_ascent == max_ascent`, so the
        // offset is 0 and the pre-Issue-174 byte stream is preserved
        // (the WASM-parity baseline keys off this default).
        let mut max_ascent_pt = 0.0_f32;
        for g in &line_glyphs {
            // Issue 331 — the synthesized zero-ink space glyph never
            // *determines* the shared baseline: a whitespace-only
            // segment (e.g. the inter-element gap between two smaller-
            // font spans) can carry a larger font than every visible
            // glyph on the line, and letting its invisible space raise
            // `max_ascent` would shift the rendered baseline — a
            // visual change the space-glyph emit must never cause.
            if g.is_word_space {
                continue;
            }
            let a = glyph_ascent_pt(g, font_provider);
            if a > max_ascent_pt {
                max_ascent_pt = a;
            }
        }
        if max_ascent_pt > 0.0 {
            for g in &mut line_glyphs {
                let own = glyph_ascent_pt(g, font_provider);
                let offset = max_ascent_pt - own;
                if offset.abs() > f32::EPSILON {
                    g.y_offset_pt = offset;
                }
            }
        }

        // Issue 338 — line-box growth for vertical-align keyword
        // shifts (CSS 2.1 §10.8: "the line box height is the distance
        // between the uppermost box top and the lowermost box
        // bottom"). A `middle` / `text-top` / `text-bottom`-shifted
        // box may poke above the line's shared baseline-ascent or
        // below its descent capacity; grow the line on the overflowing
        // side(s) instead of letting the box paint into the
        // neighbouring line. The pass is gated on `line_va_extents`
        // being non-empty, so every keyword-free line (the entire
        // WASM-parity corpus) skips it and keeps pre-Issue-338 byte
        // identity.
        //
        // `base_baseline_pt` mirrors the Issue 265 baseline rule
        // below: the shared text baseline at `max_ascent_pt`, or the
        // line's full height when the line carries no glyph. Growing
        // the top by `va_top_extra_pt` moves the baseline down within
        // the line (all glyphs gain the extra as `y_offset_pt`);
        // growing the bottom only extends `per_line_height`.
        let base_baseline_pt = if max_ascent_pt > 0.0 {
            max_ascent_pt
        } else {
            per_line_height
        };
        let mut va_top_extra_pt = 0.0_f32;
        if !line_va_extents.is_empty() {
            let below_capacity_pt = (per_line_height - base_baseline_pt).max(0.0);
            let mut va_bottom_extra_pt = 0.0_f32;
            for &(above, below) in &line_va_extents {
                va_top_extra_pt = va_top_extra_pt.max(above - base_baseline_pt);
                va_bottom_extra_pt = va_bottom_extra_pt.max(below - below_capacity_pt);
            }
            va_top_extra_pt = va_top_extra_pt.max(0.0);
            va_bottom_extra_pt = va_bottom_extra_pt.max(0.0);
            if va_top_extra_pt > 0.0 {
                for g in &mut line_glyphs {
                    g.y_offset_pt += va_top_extra_pt;
                }
            }
            per_line_height += va_top_extra_pt + va_bottom_extra_pt;
        }
        // Issue 313 — baseline-grid quantization. With a non-zero
        // `line-height-step` the line box's used block size is rounded UP
        // to a whole number of grid cells and the line's shared baseline
        // is placed `grid_anchor_pt` (φ) above the cell bottom — see the
        // long note on `grid_anchor_pt` for why that, and not a bare
        // half-leading split, is the rule.
        //
        // Running it HERE — after the Issue 338 vertical-align growth
        // pass, before the baseline is published — means the quantum sees
        // the line's *final* natural height, so a keyword-shifted box on
        // the line cannot poke out of its grid cell.
        //
        // Two constraints size the cell:
        //   * `used ≥ ceil(natural / step)` — the line's own content fits;
        //   * `used ≥ ceil((natural_baseline + φ) / step)` — the ascent
        //     above the anchored baseline fits, which is what lets a
        //     19pt run inside a 10pt paragraph take two cells instead of
        //     colliding with the line above.
        // The resulting shift is therefore never negative: a line's
        // baseline only ever moves DOWN inside its (grown) box.
        //
        // `grid_step_pt` is `0.0` for every document that does not set
        // the property, so nothing below runs, no glyph is touched, no
        // height changes, and the byte-identity gate holds.
        let mut grid_baseline_shift_pt = 0.0_f32;
        if grid_step_pt > 0.0 {
            let natural_baseline_pt = base_baseline_pt + va_top_extra_pt;
            let mut used = snap_line_box_to_step(per_line_height, grid_step_pt);
            let need = natural_baseline_pt + grid_anchor_pt;
            if used < need {
                used = snap_line_box_to_step(need, grid_step_pt);
            }
            let shift = (used - grid_anchor_pt) - natural_baseline_pt;
            if shift > 0.0 {
                for g in &mut line_glyphs {
                    g.y_offset_pt += shift;
                }
                grid_baseline_shift_pt = shift;
            }
            per_line_height = used.max(per_line_height);
        }
        // Issue 265 — settle each atomic-SVG placement's `baseline_top_pt`
        // now that the line's height is known. The SVG's bottom edge
        // touches the line's text baseline (CSS Inline 3 §3.2 / SVG 2
        // §8.5 MVP — bottom-of-viewport baseline). The text baseline
        // sits at `y_top + max_ascent_pt` (CSS 2.1 §10.8.1). For SVGs
        // shorter than the line, the SVG's outer-top is therefore
        // `max_ascent_pt - outer_h_pt` below `y_top`; for SVGs at
        // least as tall as `max_ascent_pt` (e.g. a 20 pt SVG on a
        // 16 pt-font line whose ascender is ~13 pt) we clamp to `0.0`
        // so the SVG sits flush at the line's top.
        //
        // `max_ascent_pt` may be 0 when the line carries no glyph (a
        // single inline SVG on its own line); in that case the SVG's
        // intrinsic height drove `per_line_height` and the SVG
        // bottom = `y_top + per_line_height`, so `baseline_top_pt = 0`
        // (top of line).
        //
        // Issue 338 — `va_top_extra_pt` moves the baseline down by the
        // line's top growth, and each placement subtracts its own
        // vertical-align keyword shift (positive shift = raise = a
        // smaller top offset). Both are `0.0` on keyword-free lines,
        // keeping the Issue 265 arithmetic bit-identical.
        //
        // Issue 313 — `grid_baseline_shift_pt` moves the baseline down
        // onto its grid cell's anchor; `0.0` without a
        // `line-height-step`, so the expression is unchanged for every
        // pre-313 document.
        let baseline_y_pt = base_baseline_pt + va_top_extra_pt + grid_baseline_shift_pt;
        for ((p, shift), rel_dy) in line_atomic_svg
            .iter_mut()
            .zip(line_atomic_svg_shifts.iter())
            .zip(line_atomic_svg_rel_dy.iter())
        {
            p.baseline_top_pt = (baseline_y_pt - p.outer_h_pt - shift).max(0.0);
            // Issue 352 — relative-position paint offset, applied after
            // the clamp so the shift is exact (a relative box may move
            // outside its line box by design, CSS 2.1 §9.4.3).
            if *rel_dy != 0.0 {
                p.baseline_top_pt += rel_dy;
            }
        }
        // Issue 339 — settle each inline-block placement's outer-top
        // offset. The box's internal baseline (`baseline_offset` below
        // its outer top — top inset + first-line ascent) coincides
        // with the line's shared baseline; an Issue 338 keyword shift
        // raises the whole box. For boxes with insets the growth pass
        // above already guaranteed `baseline_y_pt >= baseline_offset +
        // shift`, so the top lands inside the line box. Inset-free
        // boxes (whose extents stay out of the growth pass to keep
        // their pre-339 line geometry byte-identical) normally land at
        // `top >= 0` too, because their `baseline_offset` is exactly
        // the interior primary ascent, which the spliced sub-glyphs
        // already contributed to `max_ascent`; a face-size mismatch
        // between the inline-block's own style and its tallest child
        // can compute a slightly negative top — a background-only
        // badge then paints marginally above the line, mirroring where
        // the v1 baseline proxy puts the box.
        for (p, (baseline_offset, shift, rel_dy)) in line_atomic_block
            .iter_mut()
            .zip(line_atomic_block_meta.iter())
        {
            p.top_pt = baseline_y_pt - baseline_offset - shift;
            // Issue 352 — relative-position paint offset (gated; the
            // zero-offset corpus keeps the pre-352 expression).
            if *rel_dy != 0.0 {
                p.top_pt += rel_dy;
            }
        }
        // GH issue #47 — now that each inline-block's placed `x` (after
        // this line's `text-align` distribution) and `top_pt` (after the
        // baseline settle just above) are final, materialise the
        // replaced elements spliced out of their interiors. They join
        // the line's own atomic placements, so the page assembler emits
        // them through the single `atomic_svg_placements` path with no
        // knowledge that they came from a sub-layout. Appended AFTER the
        // `line_atomic_svg` patch loop: their y is the inline-block's,
        // not this line's baseline. Empty for the whole pre-#47 corpus.
        for it in &line_ib_interior {
            let Some(block) = line_atomic_block.get(it.block_index) else {
                continue;
            };
            line_atomic_svg.push(AtomicSvgPlacement {
                box_id: it.box_id,
                image_idx: it.image_idx,
                x: block.x + it.dx,
                baseline_top_pt: block.top_pt + it.dy,
                outer_w_pt: it.w,
                outer_h_pt: it.h,
            });
        }
        // Issue 352 — apply the per-glyph relative-position vertical
        // offset LAST, after the §10.8.1 baseline alignment and the
        // Issue 338 growth pass settled `y_offset_pt`: a relative
        // shift is pure paint and must not move the shared baseline
        // or grow the line box (CSS 2.1 §9.4.3). `line_glyph_rel_dy`
        // is index-aligned with `line_glyphs` by construction (every
        // push site appends both).
        debug_assert_eq!(line_glyphs.len(), line_glyph_rel_dy.len());
        for (g, dy) in line_glyphs.iter_mut().zip(line_glyph_rel_dy.iter()) {
            if *dy != 0.0 {
                g.y_offset_pt += *dy;
            }
        }
        // Issue 382 — settle each decorated span's per-line-fragment
        // box now that the line's shared baseline (`baseline_y_pt`) is
        // known. The painted box's height is the span's own content
        // area (`ascent + descent`, CSS 2.1 §10.6.1 — NOT the line
        // height), centred on the baseline; vertical padding extends it
        // on both sides WITHOUT moving the line (inline box model, CSS
        // 2.1 §10.8).
        //
        // Horizontally the box is the hull of the span's glyphs at their
        // final x, widened to take in the margin boxes of the spans nested
        // in it (they sit between its edge and the glyphs), plus its
        // own padding where it has one: under `box-decoration-break:
        // slice` (the initial value) the left padding only on the span's
        // first fragment and the right padding only on its last (CSS 2.1
        // §10.6.1, CSS Fragmentation 3 §6.2: the box is one flow that
        // wraps); under `clone` both on every fragment (the pen left room
        // for them at every break inside the span). The flags tell the
        // page assembler which side rails and corners to paint. Empty
        // for every line without a decorated span — the WASM-parity
        // corpus keeps the empty `Vec` (no fragment).
        let mut line_span_decorations: Vec<InlineSpanDecoration> =
            Vec::with_capacity(line_span_extents.len());
        if !line_span_extents.is_empty() {
            // `(left, right, first_fragment, last_fragment)` per extent,
            // settled deepest span first.
            let mut settled: Vec<Option<(f32, f32, bool, bool)>> =
                vec![None; line_span_extents.len()];
            let mut order: Vec<usize> = (0..line_span_extents.len()).collect();
            order.sort_by_key(|&i| std::cmp::Reverse(line_span_extents[i].depth));
            for &i in &order {
                let e = &line_span_extents[i];
                let mut lo = f32::INFINITY;
                let mut hi = f32::NEG_INFINITY;
                for g in line_glyphs
                    .get(e.first_glyph..=e.last_glyph)
                    .unwrap_or_default()
                {
                    lo = lo.min(g.x);
                    hi = hi.max(g.x + g.advance);
                }
                for (inner, inner_box) in line_span_extents.iter().zip(&settled) {
                    let nested = inner.depth > e.depth
                        && inner.first_glyph >= e.first_glyph
                        && inner.last_glyph <= e.last_glyph;
                    if let (true, Some((l, r, first, last))) = (nested, *inner_box) {
                        lo = lo.min(if first {
                            l - inner.span.margin_left_pt
                        } else {
                            l
                        });
                        hi = hi.max(if last {
                            r + inner.span.margin_right_pt
                        } else {
                            r
                        });
                    }
                }
                if hi <= lo {
                    continue;
                }
                let (first, last) = span_range_index
                    .get(&e.span.box_id)
                    .and_then(|&at| span_ranges.get(at))
                    .map_or((true, true), |r| r.fragment_ends(prev_break, br.position));
                if first || e.span.clone {
                    lo -= e.span.pad_left_pt;
                }
                if last || e.span.clone {
                    hi += e.span.pad_right_pt;
                }
                settled[i] = Some((lo, hi, first, last));
            }
            for (e, settled) in line_span_extents.iter().zip(settled) {
                let Some((lo, hi, first_fragment, last_fragment)) = settled else {
                    continue;
                };
                let h =
                    e.span.ascent_pt + e.span.descent_pt + e.span.pad_top_pt + e.span.pad_bot_pt;
                let top_pt = baseline_y_pt - e.span.ascent_pt - e.span.pad_top_pt;
                line_span_decorations.push(InlineSpanDecoration {
                    box_id: e.span.box_id,
                    x: lo,
                    top_pt,
                    w: hi - lo,
                    h,
                    first_fragment,
                    last_fragment,
                });
            }
        }
        line_fragments.push(LineFragment {
            y_top,
            glyphs: line_glyphs,
            atomic_svg_placements: line_atomic_svg,
            atomic_block_placements: line_atomic_block,
            inline_span_decorations: line_span_decorations,
            // Issue 313 — publish the shared baseline so the page
            // assembler can phase-align the block onto the page grid
            // without re-deriving font metrics.
            baseline_offset_pt: if max_ascent_pt > 0.0 {
                baseline_y_pt
            } else {
                0.0
            },
            natural_width_pt,
        });
        y_top += per_line_height;
    }

    // CSS Inline 3 §5 — `text-box-trim` on this block (or on the block
    // ancestors whose first / last formatted line this is).
    trim_text_box(
        arena,
        inline_root,
        font_provider,
        &mut line_fragments,
        &mut y_top,
    );

    InlineLayout {
        total_height_pt: y_top,
        line_fragments,
        inline_block_fragments,
        out_of_flow_abs,
        justification_fallback,
    }
}

/// A decorated span with the first and last glyph-bearing items it owns.
/// A break strictly between the two falls inside the span. A line holds
/// the span's first fragment when it starts before `first_item`, and its
/// last fragment when it ends after `last_item`.
#[derive(Clone, Copy, Debug)]
struct SpanRange {
    span: DecoratedSpan,
    first_item: usize,
    last_item: usize,
}

impl SpanRange {
    /// Whether the line from break `start` (`None` for the paragraph's
    /// first line) to break `end` holds the span's first / last fragment.
    fn fragment_ends(&self, start: Option<usize>, end: usize) -> (bool, bool) {
        (
            start.is_none_or(|a| self.first_item > a),
            self.last_item < end,
        )
    }
}

/// `true` for a span whose line fragments each repeat a horizontal
/// padding.
fn repeats_horizontal_padding(span: &DecoratedSpan) -> bool {
    span.clone && (span.pad_left_pt > 0.0 || span.pad_right_pt > 0.0)
}

/// Every decorated span in the paragraph, in first-seen order (an
/// ancestor before the spans nested in it), and the position of each in
/// that list by box. The list is what gets walked, so every walk runs in
/// the same order on every target; the map is only ever looked up, which
/// keeps a paragraph with many decorated spans linear. Both empty when the
/// paragraph has no decorated span.
fn decorated_span_ranges(
    items: &[Item],
    segments: &[InlineSegment],
    item_to_seg: &[Option<usize>],
) -> (Vec<SpanRange>, FxHashMap<BoxId, usize>) {
    let mut ranges: Vec<SpanRange> = Vec::new();
    let mut index: FxHashMap<BoxId, usize> = FxHashMap::default();
    if segments.iter().all(|s| s.decorated_spans.is_empty()) {
        return (ranges, index);
    }
    for (i, item) in items.iter().enumerate() {
        let Item::Box { glyph_indices, .. } = item else {
            continue;
        };
        if glyph_indices.is_empty() {
            continue;
        }
        let Some(seg) = item_to_seg.get(i).copied().flatten() else {
            continue;
        };
        for span in &segments[seg].decorated_spans {
            if let Some(&at) = index.get(&span.box_id) {
                ranges[at].last_item = i;
            } else {
                index.insert(span.box_id, ranges.len());
                ranges.push(SpanRange {
                    span: *span,
                    first_item: i,
                    last_item: i,
                });
            }
        }
    }
    (ranges, index)
}

/// The breaker's per-item [`BreakPadding`]: a break inside a clone span
/// with horizontal padding gives the line before it the span's right
/// padding and the line after it the left padding, summed over nested
/// spans. Empty when no span repeats a padding.
fn clone_break_padding(ranges: &[SpanRange], item_count: usize) -> Vec<BreakPadding> {
    if !ranges.iter().any(|r| repeats_horizontal_padding(&r.span)) {
        return Vec::new();
    }
    let mut padding = vec![BreakPadding::default(); item_count];
    for r in ranges
        .iter()
        .filter(|r| repeats_horizontal_padding(&r.span))
    {
        // `get_mut` because a one-item span has an empty (inverted) range.
        let Some(inside) = padding.get_mut(r.first_item + 1..r.last_item) else {
            continue;
        };
        for p in inside {
            p.before += r.span.pad_right_pt;
            p.after += r.span.pad_left_pt;
        }
    }
    padding
}

// ---------------------------------------------------------------------------
// InlineMeasurer implementation with memoisation.
// ---------------------------------------------------------------------------

/// `InlineMeasurer` backed by [`measure_inline_block`].
///
/// Memoises by `(BoxId, available_width.to_bits())`. Cache lookups are
/// O(1); cache misses re-shape + re-break.
///
/// The cache is keyed by `f32::to_bits` rather than `f32` because `f32`
/// is not `Eq` (NaN ≠ NaN). taffy's measure closure is deterministic
/// about which `f32` values it passes in (`MaxContent` always resolves to
/// the same number), so bit-identity is the right notion here.
pub struct EngineInlineMeasurer<'a> {
    arena: &'a BoxArena,
    font_provider: &'a dyn FontProvider,
    /// `(BoxId, f32 bit-pattern)` → [`InlineLayout`]. We store the full
    /// layout (not just height) so a future paint pass can reuse it
    /// without re-running shaping. `FxHashMap`: keyed on small integer
    /// tuples, looked up by key and never iterated for output, so the
    /// faster hasher is output-neutral (WASM byte-parity unaffected).
    cache: FxHashMap<(BoxId, u32), InlineLayout>,
    /// Issue 62 — for each `BoxId`, the most recent width
    /// (`f32::to_bits`) the inline measurer was invoked at. taffy's
    /// flex algorithm may call the measure callback multiple times per
    /// block (intrinsic-min, intrinsic-max, definite). The page
    /// assembler later needs to look up the *final* (post-layout)
    /// inline layout, but `tree.layout(node).size.width` is taffy's
    /// rounded value — it does not always agree, bit-for-bit, with
    /// the width the measure callback received. Recording the last
    /// width here gives the assembler a stable BoxId-keyed handle that
    /// is byte-identical to the cache key.
    ///
    /// Multi-column documents call `measure_inline_height_for`
    /// directly after the page-width pass, so the recorded width is
    /// the column width (not the page width) — which is exactly what
    /// the assembler wants for column descendants too.
    ///
    /// `BTreeMap` so iteration is deterministic.
    last_width_by_box: std::collections::BTreeMap<BoxId, u32>,
    /// GH issue #101: per inline-formatting-context root, its definite
    /// content height in points: the percentage-height basis of atomic
    /// replaced elements (`<svg>`, `<img>`) on its lines. Set by the
    /// layout driver through
    /// [`InlineMeasurer::set_percent_height_basis`]; absent means the
    /// height is indefinite and a percentage height computes to `auto`.
    percent_height_basis: std::collections::BTreeMap<BoxId, f32>,
    /// Issue 53 — `<a href>` link targets, keyed by the inline-`<a>`
    /// box. Threaded onto every shaped glyph via
    /// [`measure_inline_block_with_links`] so the page assembler can
    /// later group glyphs into per-anchor link rectangles.
    ///
    /// Empty map (default for the [`Self::new`] constructor preserved
    /// for every test) skips the link-propagation walk entirely —
    /// the WASM-parity baseline keys off the resulting byte-identical
    /// output.
    link_targets: std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
    /// Issue 351 — when `true`, the inline flatten pass rewrites straight
    /// ASCII quotes to the cascaded run's locale-correct ČSN forms before
    /// shaping. Default `false` (both constructors) keeps every shaped
    /// glyph byte-identical to the pre-Issue-351 baseline; the page
    /// assembler flips it on from `RenderOptions::smart_quotes`.
    smart_quotes: bool,
    /// Issue 352 — when `true`, the inline flatten pass rewrites ASCII
    /// dash / ellipsis trigger patterns to their ČSN §C Unicode forms
    /// before shaping. Default `false` (both constructors) keeps every
    /// shaped glyph byte-identical to the pre-Issue-352 baseline; the page
    /// assembler flips it on from `RenderOptions::smart_dashes`.
    smart_dashes: bool,
    /// Issue 354 — when `true`, the inline flatten pass rewrites a regular
    /// space used as a thousands separator (`1 234 567`) to a U+202F NARROW
    /// NO-BREAK SPACE before shaping. Default `false` (both constructors)
    /// keeps every shaped glyph byte-identical to the pre-Issue-354
    /// baseline; the page assembler flips it on from
    /// `RenderOptions::smart_numbers`.
    smart_numbers: bool,
    /// Inline-block results shared by every measurement of this measurer,
    /// and the deadline they all observe.
    scope: MeasureScope,
}

impl<'a> EngineInlineMeasurer<'a> {
    /// Stop measuring once `deadline` passes. Measurements made after that
    /// return an empty layout and [`Self::timed_out`] says so; the caller
    /// must then discard the layout and report the timeout.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Option<LayoutDeadline>) -> Self {
        self.scope.set_deadline(deadline);
        self
    }

    /// Whether the deadline cut a measurement short.
    #[must_use]
    pub fn timed_out(&self) -> bool {
        self.scope.timed_out()
    }

    /// Construct a measurer borrowing the arena and the font provider for
    /// the duration of one layout pass.
    #[must_use]
    pub fn new(arena: &'a BoxArena, font_provider: &'a dyn FontProvider) -> Self {
        Self {
            arena,
            font_provider,
            cache: FxHashMap::default(),
            last_width_by_box: std::collections::BTreeMap::new(),
            percent_height_basis: std::collections::BTreeMap::new(),
            link_targets: std::collections::BTreeMap::new(),
            smart_quotes: false,
            smart_dashes: false,
            smart_numbers: false,
            scope: MeasureScope::default(),
        }
    }

    /// Issue 53 — construct a measurer that propagates `<a href>`
    /// link membership onto every shaped glyph. Pass the BoxId-keyed
    /// link-target map from
    /// [`otisk_box_tree::build::BuildResult::link_targets`].
    ///
    /// An empty map is observably identical to [`Self::new`] — the
    /// link-propagation walk short-circuits and the glyph cache
    /// contains the same byte-for-byte values it would have without
    /// the hyperlink plumbing.
    #[must_use]
    pub fn with_link_targets(
        arena: &'a BoxArena,
        font_provider: &'a dyn FontProvider,
        link_targets: std::collections::BTreeMap<BoxId, crate::fragment::LinkTarget>,
    ) -> Self {
        Self {
            arena,
            font_provider,
            cache: FxHashMap::default(),
            last_width_by_box: std::collections::BTreeMap::new(),
            percent_height_basis: std::collections::BTreeMap::new(),
            link_targets,
            smart_quotes: false,
            smart_dashes: false,
            smart_numbers: false,
            scope: MeasureScope::default(),
        }
    }

    /// Issue 354 — builder-style toggle for ČSN thin-space thousands
    /// substitution. Chains off either constructor like
    /// [`Self::with_smart_dashes`]. `false` (the default) leaves every
    /// shaped glyph byte-identical to the pre-Issue-354 baseline.
    #[must_use]
    pub fn with_smart_numbers(mut self, enabled: bool) -> Self {
        self.smart_numbers = enabled;
        self
    }

    /// Issue 352 — builder-style toggle for ČSN smart-dash + ellipsis
    /// substitution. Chains off either constructor like
    /// [`Self::with_smart_quotes`]. `false` (the default) leaves every
    /// shaped glyph byte-identical to the pre-Issue-352 baseline.
    #[must_use]
    pub fn with_smart_dashes(mut self, enabled: bool) -> Self {
        self.smart_dashes = enabled;
        self
    }

    /// Issue 351 — builder-style toggle for ČSN smart-quote substitution.
    /// Chains off either constructor:
    /// `EngineInlineMeasurer::with_link_targets(..).with_smart_quotes(true)`.
    /// `false` (the default) leaves every shaped glyph byte-identical to
    /// the pre-Issue-351 baseline.
    #[must_use]
    pub fn with_smart_quotes(mut self, enabled: bool) -> Self {
        self.smart_quotes = enabled;
        self
    }

    /// Return a reference to a previously-computed [`InlineLayout`] without
    /// triggering a re-shape. Useful for tests that want to inspect the
    /// glyph stream after `measure_inline_height` ran.
    #[must_use]
    pub fn cached(&self, block: BoxId, available_width_pt: f32) -> Option<&InlineLayout> {
        self.cache.get(&(block, available_width_pt.to_bits()))
    }

    /// Issue 62 — return the cached [`InlineLayout`] for `block` at the
    /// **most recent** width the measurer was invoked at for that box.
    ///
    /// taffy's flex algorithm may call the measure callback at several
    /// trial widths (intrinsic-min, intrinsic-max, the resolved
    /// definite); the page assembler wants the entry at the *final*
    /// width, which is the one recorded last. Looking up by `BoxId`
    /// alone avoids two pitfalls:
    ///
    /// 1. **Taffy rounding.** `tree.layout(node).size.width` is taffy's
    ///    rounded f32 (e.g. 454.0 for a content area whose actual width
    ///    is 453.5433); the measure callback received the un-rounded
    ///    value. A `cached(box, rect.w - padding - border)` lookup
    ///    therefore misses for blocks whose width is auto-stretched
    ///    against a non-integer page content width.
    /// 2. **Explicit `width: <pt>`.** When the author sets
    ///    `width: 200pt` on a block, the measurer was called at 200pt
    ///    (minus padding/border) and the cache key is exactly that.
    ///    The assembler used to look up at the *page* content width;
    ///    that lookup missed for narrow blocks and the page emitted an
    ///    empty content stream — DEVIATION 45.6.
    ///
    /// Returns `None` only when the measurer was never invoked for
    /// `block` (e.g. an empty inline-only block that taffy's measure
    /// closure short-circuited).
    #[must_use]
    pub fn cached_for_box(&self, block: BoxId) -> Option<&InlineLayout> {
        let bits = *self.last_width_by_box.get(&block)?;
        self.cache.get(&(block, bits))
    }

    /// Issue 455 — every inline block whose FINAL layout had to leave
    /// the optimal Knuth–Plass path, in ascending `BoxId` order, paired
    /// with how it was rescued.
    ///
    /// Reads through [`Self::cached_for_box`] rather than iterating the
    /// whole cache on purpose: the cache also holds the intrinsic-size
    /// probes taffy and the table auto-layout drive (a min-content probe
    /// runs at a ~0 pt width, where *every* paragraph is infeasible), and
    /// those measurements are not what the reader sees. Only the entry at
    /// the last-invoked width — the one the assembler paints — can raise
    /// the diagnostic. `last_width_by_box` is a `BTreeMap`, so iteration
    /// order is deterministic, which the diagnostic ordering depends on.
    #[must_use]
    pub fn justification_fallbacks(&self) -> Vec<(BoxId, JustificationFallback)> {
        self.last_width_by_box
            .keys()
            .filter_map(|&block| {
                let layout = self.cached_for_box(block)?;
                layout.justification_fallback.clone().map(|fb| (block, fb))
            })
            .collect()
    }

    /// Issue 370 — the first-line baseline of a cell's cached inline
    /// content, measured **down from the content-box top** in points.
    ///
    /// CSS 2.1 §17.5.3 baseline-aligned cell positioning aligns the
    /// first text baseline of each baseline-aligned cell in a row. The
    /// table-layout pass needs each cell's first baseline (relative to
    /// the cell's content-box top) to compute the per-cell content shift
    /// `dy`. The baseline of the first line is
    /// `line_fragments[0].y_top + max(glyph_ascent)` over the first
    /// line's glyphs (Issue 174's shared-baseline convention).
    ///
    /// Returns `None` when no inline layout is cached at
    /// `available_width_pt`, when the first line has no glyphs, or when
    /// the first line's faces are all degenerate — the caller then
    /// treats the cell as having no baseline contribution (it does not
    /// participate in the row's baseline alignment).
    #[must_use]
    pub fn first_baseline_for(&self, block: BoxId, available_width_pt: f32) -> Option<f32> {
        let layout = self.cached(block, available_width_pt)?;
        let line = layout.line_fragments.first()?;
        let max_ascent = line
            .glyphs
            .iter()
            .map(|g| glyph_ascent_pt(g, self.font_provider))
            .fold(0.0_f32, f32::max);
        if max_ascent <= 0.0 {
            return None;
        }
        Some(line.y_top + max_ascent)
    }

    /// Issue 298 — public wrapper around the private max-content
    /// measurement. The page assembler uses it to size `width: auto`
    /// floats shrink-to-fit (CSS 2.1 §10.3.5) so a floated single-glyph
    /// `::first-letter` drop cap carries a tight exclusion zone instead
    /// of the full content width taffy stretches a `Box::Block` to.
    /// Returns the natural content width in points (no padding/border).
    pub fn max_content_width_for(&mut self, block: BoxId) -> f32 {
        self.measure_inline_max_content_width(block)
    }

    /// Force the measurer to produce an [`InlineLayout`] for `block` at
    /// `available_width_pt`, populating the cache. The Issue 37
    /// multi-column post-pass calls this with the per-column width so
    /// the splitter can read column-width-shaped line fragments out of
    /// the cache without re-implementing shaping. Returns the resulting
    /// total height in points (the same value
    /// [`InlineMeasurer::measure_inline_height`] returns).
    pub fn measure_inline_height_for(&mut self, block: BoxId, available_width_pt: f32) -> f32 {
        self.layout_for(block, available_width_pt).total_height_pt
    }

    /// Issue 153 — produce an [`InlineLayout`] for `block` shaped with
    /// per-line target widths. The result is NOT cached (per-line
    /// width inputs differ per float placement; mixing them into the
    /// `(BoxId, width_bits)` cache key isn't possible without an
    /// extension of the cache key).
    ///
    /// Used by the multi-column splitter to re-shape an inline-bearing
    /// descendant of a column that intersects an in-column float so
    /// the line-breaker chooses break points at `column_width −
    /// float_intrusion` for lines inside the float's y-band and at
    /// `column_width` outside.
    #[must_use]
    pub fn layout_per_line(&self, block: BoxId, line_widths: &LineWidths) -> InlineLayout {
        measure_inline_block_per_line_sq(
            self.arena,
            block,
            line_widths,
            self.percent_height_basis.get(&block).copied(),
            self.font_provider,
            &self.scope,
            &self.link_targets,
            self.smart_quotes,
            self.smart_dashes,
            self.smart_numbers,
        )
    }

    fn layout_for(&mut self, block: BoxId, available_width_pt: f32) -> &InlineLayout {
        let bits = available_width_pt.to_bits();
        let key = (block, bits);
        // Issue 62 — record the most-recent invocation width per box
        // so the assembler can look up the cached layout by `BoxId`
        // alone (sidestepping taffy's rounded `rect.w`). See
        // [`Self::cached_for_box`].
        self.last_width_by_box.insert(block, bits);
        // Use `entry().or_insert_with` to avoid double-lookup; the
        // closure captures `link_targets` by reference so the
        // `with_links` shape stays in sync with the new constructor.
        let arena = self.arena;
        let font_provider = self.font_provider;
        let link_targets = &self.link_targets;
        let scope = &self.scope;
        let smart_quotes = self.smart_quotes;
        let smart_dashes = self.smart_dashes;
        let smart_numbers = self.smart_numbers;
        let cb_height_pt = self.percent_height_basis.get(&block).copied();
        self.cache.entry(key).or_insert_with(|| {
            // Issue 351 — route through the per-line `_sq` core so the
            // measurer's smart-quote flag reaches the flatten pass. A
            // uniform width reproduces `measure_inline_block_with_links`
            // byte-for-byte when `smart_quotes` is off.
            measure_inline_block_per_line_sq(
                arena,
                block,
                &LineWidths::Uniform(available_width_pt),
                cb_height_pt,
                font_provider,
                scope,
                link_targets,
                smart_quotes,
                smart_dashes,
                smart_numbers,
            )
        })
    }
}

impl<'a> InlineMeasurer for EngineInlineMeasurer<'a> {
    fn measure_inline_height(&mut self, block: BoxId, available_width_pt: f32) -> f32 {
        self.layout_for(block, available_width_pt).total_height_pt
    }

    fn out_of_time(&self) -> bool {
        self.scope.out_of_time()
    }

    /// GH issue #101: record `block`'s percentage-height basis. The
    /// shaped-line cache is keyed on width alone, so a changed basis
    /// drops every cached layout of `block`; the next measure re-runs
    /// with the new basis and the assembler paints that result.
    fn set_percent_height_basis(&mut self, block: BoxId, basis_pt: Option<f32>) {
        let previous = match basis_pt {
            Some(h) => self.percent_height_basis.insert(block, h),
            None => self.percent_height_basis.remove(&block),
        };
        if previous.map(f32::to_bits) != basis_pt.map(f32::to_bits) {
            self.cache.retain(|(b, _), _| *b != block);
        }
    }

    /// Issue 272 — shape the inline content at a very large width so the
    /// line-breaker keeps the entire content on a single line, then
    /// return the rightmost glyph's `x + advance` over every line as the
    /// max-content width. The shaped-line cache key is the width in
    /// `f32::to_bits`, so this measurement does not clobber the
    /// pre-existing cached entry for the production width — both stay
    /// resident and are returned without re-shaping when later passes
    /// ask for the same width again.
    ///
    /// Used by the taffy bridge measure closure for `position: absolute`
    /// elements with `width: auto` and only one of `left` / `right`
    /// specified (CSS 2.1 §10.3.7 shrink-to-fit). taffy 0.10 has no
    /// native shrink-to-fit for absolute children, so we pre-compute
    /// the intrinsic content width here and feed it back to taffy via
    /// the measure callback.
    fn measure_inline_max_content_width(&mut self, block: BoxId) -> f32 {
        let layout = self.layout_for(block, UNBOUNDED_WIDTH_PT);
        widest_line_natural_width(layout)
    }

    /// Issue 361 (task 4) — shape the inline content at a near-zero
    /// width so the line-breaker places one unbreakable unit (word, or
    /// syllable + hyphen under `hyphens: auto`) per line, then return
    /// the widest line's natural span. That widest unit IS the CSS
    /// Sizing 3 §5.1 min-content inline size: no soft-wrap opportunity
    /// can make the content narrower.
    ///
    /// Same alignment-safe span measurement as the max-content probe
    /// (per-line `max(x + advance) − min(x)`), and the same cache
    /// behaviour: the probe entry keys off the probe width's bits, so
    /// the production-width entry stays resident.
    ///
    /// Feeds the taffy measure closure's `AvailableSpace::MinContent`
    /// arm — taffy's automatic-minimum-size resolution for flex items
    /// (CSS Flexbox 1 §4.5) — and is the shared min-content source for
    /// Issue 391's §10.3.9 shrink-to-fit.
    fn measure_inline_min_content_width(&mut self, block: BoxId) -> f32 {
        let layout = self.layout_for(block, NARROW_WIDTH_PT);
        widest_line_natural_width(layout)
    }
}

/// Line width of the max-content probe. Well past any realistic page width
/// but clear of `f32::INFINITY` (the line-breaker refuses it) and of
/// `f32::MAX` (it overflows the K-P penalty arithmetic).
const UNBOUNDED_WIDTH_PT: f32 = 1.0e6;

/// Line width of the min-content probe. Not 0.0: a small positive width
/// keeps the K-P badness arithmetic on its ordinary overflowing-line path,
/// where every word becomes its own line.
pub(crate) const NARROW_WIDTH_PT: f32 = 0.01;

/// What a percentage width of a replaced element resolves against on a line
/// of this width: nothing in the max-content probe, whose width is not a
/// containing block's. In the min-content probe such an element may shrink
/// to nothing (CSS Sizing 3 §5.2.2), which the probe's own width gives.
pub(crate) fn percentage_base_width_pt(available_width_pt: f32) -> Option<f32> {
    (available_width_pt != UNBOUNDED_WIDTH_PT).then_some(available_width_pt)
}

/// Whether a line of this width belongs to one of the two intrinsic-width
/// probes rather than to a layout that gets painted.
pub(crate) fn is_intrinsic_probe_width(width_pt: f32) -> bool {
    width_pt == UNBOUNDED_WIDTH_PT || width_pt == NARROW_WIDTH_PT
}

/// The widest line's **natural content width** over a shaped
/// [`InlineLayout`]: the largest [`LineFragment::natural_width_pt`].
///
/// The glyphs' positions cannot stand in for it. They leave out inline
/// padding and the part of an inline-block its text does not fill, and
/// `text-align: right` or `center` moves them by the free space, which at
/// the unbounded probe width costs `f32` 1/16 pt of precision: enough for
/// a box sized that way to wrap its own content.
///
/// A line that holds only a replaced element measures 0: the callers read
/// that as "no inline content" and size the box another way.
///
/// Shared by the max-content (unbounded-width probe, Issue 272/280)
/// and min-content (near-zero-width probe, Issue 361) measurements.
pub(crate) fn widest_line_natural_width(layout: &InlineLayout) -> f32 {
    layout
        .line_fragments
        .iter()
        .filter(|l| !(l.glyphs.is_empty() && l.atomic_block_placements.is_empty()))
        .map(|l| l.natural_width_pt)
        .fold(0.0_f32, f32::max)
}

/// Issue 391 — intrinsic content widths of an inline subtree, measured
/// directly from a `&dyn FontProvider` (no `EngineInlineMeasurer`
/// needed, so [`crate::inline_block::measure_inline_block_box`] can call
/// it during the segment-collection walk).
///
/// * **max-content** — shape at an effectively unbounded width so the
///   line-breaker keeps everything on one line; the widest line's
///   natural span is the preferred (max-content) inline size
///   (CSS Sizing 3 §5.1, mirrors [`measure_inline_max_content_width`]).
/// * **min-content** — shape at a near-zero width so each unbreakable
///   unit (word, or syllable + hyphen under `hyphens: auto`) lands on
///   its own line; the widest such unit is the preferred-minimum
///   (min-content) inline size (mirrors
///   [`measure_inline_min_content_width`]).
///
/// Both probes route through [`measure_inline_block_with_links`] (the
/// same shaping pipeline the production measure uses), so the result is
/// deterministic and byte-stable.
///
/// `cb_height_pt` is `inline_root`'s definite content height, the
/// percentage-height basis of its atomic replaced elements (an
/// `<svg height="100%">` is as wide as that height makes it).
#[must_use]
pub(crate) fn inline_intrinsic_widths(
    arena: &BoxArena,
    inline_root: BoxId,
    cb_height_pt: Option<f32>,
    font_provider: &dyn FontProvider,
    scope: &MeasureScope,
) -> (f32, f32) {
    let max_layout = measure_inline_root(
        arena,
        inline_root,
        UNBOUNDED_WIDTH_PT,
        cb_height_pt,
        font_provider,
        scope,
    );
    let min_layout = measure_inline_root(
        arena,
        inline_root,
        NARROW_WIDTH_PT,
        cb_height_pt,
        font_provider,
        scope,
    );
    // Every line counts, one with a replaced element alone too: nothing but
    // this measure sizes the interior of an inline-block.
    let widest = |layout: &InlineLayout| {
        layout
            .line_fragments
            .iter()
            .map(|l| l.natural_width_pt)
            .fold(0.0_f32, f32::max)
    };
    (widest(&min_layout), widest(&max_layout))
}

/// [`inline_intrinsic_widths`] on its own, outside any layout pass.
#[cfg(test)]
pub(crate) fn intrinsic_widths_alone(
    arena: &BoxArena,
    inline_root: BoxId,
    font_provider: &dyn FontProvider,
) -> (f32, f32) {
    let scope = MeasureScope::default();
    inline_intrinsic_widths(arena, inline_root, None, font_provider, &scope)
}

/// Issue 325 — `font-optical-sizing` / auto-`opsz` helper coverage.
///
/// These pin the **parity-critical** negative path: faces without an
/// `opsz` axis (every bundled + example font today) get the cascaded
/// variation tuple back unchanged, so existing output is byte-
/// identical. The positive path (a real `opsz` axis is threaded from
/// font-size) is covered by the end-to-end integration test once an
/// `opsz`-bearing font is bundled — no shipped face carries one.
#[cfg(test)]
mod opsz_tests {
    use super::*;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontOpticalSizingValue;
    use otisk_style::AtomString;
    use otisk_text::DEFAULT_FAMILY;

    /// Resolve the bundled static Latin face (no `fvar`/`opsz` axis)
    /// through a real lookup, so the cache's intern table is populated.
    fn bundled_handle(provider: &BundledFontProvider) -> FontHandle {
        provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled provider resolves the default family")
    }

    #[test]
    fn opsz_axis_range_is_none_for_a_face_without_opsz() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        assert_eq!(opsz_axis_range(&provider.face(handle).face), None);
    }

    #[test]
    fn effective_axes_unchanged_when_face_has_no_opsz_axis() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let face = &provider.face(handle).face;
        // optical-sizing defaults to `auto`; a non-default weight maps
        // to a `wght` entry (Issue 155). No `opsz` axis on the face →
        // no `opsz` is added, even though optical-sizing is auto.
        let mut style = ComputedStyle::default();
        assert_eq!(style.font_optical_sizing, FontOpticalSizingValue::Auto);
        style.font_variation_axes.insert(*b"wght", 600.0);
        style.font_size = 48.0;
        let eff = effective_variation_axes(&style, face);
        assert_eq!(eff, style.font_variation_axes);
        assert!(!eff.contains_key(b"opsz"));
    }

    #[test]
    fn effective_axes_empty_for_plain_static_text() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let face = &provider.face(handle).face;
        let style = ComputedStyle::default();
        // No author variations, optical-sizing auto, no opsz axis →
        // empty tuple → the shaper's byte-identical fast path.
        assert!(effective_variation_axes(&style, face).is_empty());
    }
}
