//! The layout engine: consumes the
//! [`BoxArena`](otisk_box_tree::BoxArena) and produces a [`LayoutTree`]
//! (a deterministic `BoxId → Rect (pt, page-relative)` map) and the
//! paint-ready [`fragment`] types that page assembly and the PDF emitter
//! consume.
//!
//! Block, flex and grid geometry come from `taffy`, wrapped with
//! engine-side passes for what taffy cannot express on its own (margin
//! collapse, percentage sizes against an indefinite parent, `margin:
//! auto`, absolute positioning). Inline content is shaped and broken into
//! lines here.
//!
//! ## Module layout
//!
//! * [`mod@block`]: entry points [`block::layout`] and
//!   [`block::layout_with_inline_measure`]; the [`LayoutTree`] /
//!   [`Rect`] types; the [`block::InlineMeasurer`] trait inline content is
//!   measured through.
//! * [`mod@taffy_bridge`]: translation from the box tree to taffy
//!   `NodeId`s with a `Style` derived from each box's
//!   [`ComputedStyle`](otisk_style::computed::ComputedStyle).
//! * [`mod@inline`]: the inline formatting context (rustybuzz shaping,
//!   [`mod@knuth_plass`] line breaking, [`mod@bidi`] reordering, font
//!   fallback), and [`mod@inline_block`] for atomic inlines.
//! * [`mod@table`]: CSS 2.1 §17 automatic table layout.
//! * [`mod@multi_column`]: `column-count` / `column-gap` / column breaks.
//! * [`mod@margin_collapse`]: collapses adjacent margins per CSS 2.1
//!   §8.3.1 (taffy does not).
//! * [`mod@bfc`]: the shared block-formatting-context predicate (CSS 2.1
//!   §9.4.1), used by margin collapse (BFC boundaries stop collapsing)
//!   and float containment (only BFC roots cover their floats' bottoms).
//! * [`mod@float_band`]: the shared band-based float placement core (CSS
//!   2.1 §9.5.1), used by page assembly and margin collapse so
//!   side-by-side floats paint and measure consistently.
//! * [`mod@auto_margin`], [`mod@abs_pos_solver`]: post-passes for
//!   `margin: auto` and absolutely positioned boxes.
//!
//! Percentage heights resolve against a *definite* containing-block
//! height (see `size_value_to_dim_height` in [`mod@taffy_bridge`]);
//! against an indefinite parent they compute to `auto` per CSS 2.1
//! §10.5.

pub mod abs_pos_solver;
pub mod auto_margin;
pub mod bfc;
pub mod bidi;
pub mod block;
pub mod blur;
// Fragment types (Fragment, LinkFragment, PlacedGlyph, borders, …) are the
// output of layout, so they live here. `page::fragment` re-exports them for
// source compatibility (page + pdf assemble/emit fragments).
pub mod float_band;
pub mod fragment;
pub mod inline;
pub mod inline_block;
pub mod knuth_plass;
pub mod margin_collapse;
mod measure_scope;
pub mod multi_column;
/// GH issues #30 / #36 — the shared rounded-rectangle geometry every
/// paint backend traces and tests `border-radius` with.
pub mod path;
/// Empty. It held the percentage-width post-pass, which nothing outside
/// this crate could call; taffy now resolves percentage widths during
/// layout. Kept only so the module path stays in the public surface
/// until the next major release.
#[deprecated(
    since = "3.1.0",
    note = "empty: percentage widths are resolved during layout; there is nothing to replace it with"
)]
pub mod percent {}
/// GH issue #32 — CSS replaced-element sizing for an inline `<svg>`
/// element: CSS `width` / `height` over the SVG presentation
/// attributes, percentages and a bare `viewBox` resolved against the
/// containing block, the CSS 2.1 §10.3.2 300 × 150 default as the floor.
mod svg_size;
pub mod table;
pub mod taffy_bridge;
/// GH issue #31 — CSS 2.1 §16.2 `text-align` over inline-level replaced
/// elements (`<img>`, `inline-block` `<svg>`), which are laid out as
/// block-shaped taffy leaves and so miss the inline pipeline's
/// per-line re-alignment.
mod text_align_replaced;

#[cfg(test)]
mod inline_tests;
#[cfg(test)]
mod tests;

pub use block::{
    layout, layout_with_inline_measure, InlineMeasurer, LayoutTree, NoopInlineMeasurer, Rect,
};

/// CSS pixel → PDF point conversion factor (Issue 225).
///
/// CSS Values 3 §5.2 anchors `1 CSS px = 1/96 in`. PDF user space is
/// `1 pt = 1/72 in`. So `1 px = 72/96 = 0.75 pt`. The engine had used a
/// `1 px = 1 pt` simplification through Phase 2 — readable in the
/// Issue 42 brief — but that produced images 4/3× larger than every
/// CSS-compliant renderer and broke Prince / Chrome parity. This
/// helper centralises the spec-correct factor so future intrinsic-
/// pixel → point conversions never re-invent the wrong constant.
#[must_use]
#[inline]
pub fn px_to_pt(px: f32) -> f32 {
    px * (72.0 / 96.0)
}
#[cfg(any(test, feature = "test-support"))]
pub use inline::BundledFontProvider;
pub use inline::{
    measure_inline_block, EngineInlineMeasurer, FontFace, FontHandle, FontProvider, FontStyle,
    GlyphFragment, InlineLayout, LineFragment,
};
pub use measure_scope::LayoutDeadline;
