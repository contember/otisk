//! Pagination and page assembly: turns the layout output into a
//! [`Document`] of paint-ready [`Page`]s.
//!
//! * [`assemble`]: the multi-page flow loop ([`layout_document`]) and
//!   per-page fragment assembly. Content past a page's bottom margin
//!   flows to the next page; what cannot be placed is reported as
//!   [`PageWarning::OverflowTruncated`].
//! * [`at_page`]: the `@page` rules that apply to each page, including
//!   `:first` / `:left` / `:right` overrides.
//! * [`margin_box`]: the `@page` margin boxes (headers / footers).
//! * [`page_counter`], [`target_counter`]: `counter(page)` /
//!   `counter(pages)` and `target-counter()` substitution once page
//!   numbers are known.
//! * `raster` (feature `raster-preview`): a second paint backend that
//!   rasterises a page's fragments to RGBA8 with tiny-skia.
//!
//! Coordinates are page-relative points with `+y` growing **downward**
//! from the page's top-left corner; the PDF emitter flips to PDF's y-up.
//! Fragments are kept in a deterministic, box-id traversal order.

pub mod assemble;
pub mod at_page;
pub mod document;
pub mod layout_probe;
// Fragment types moved down to `layout` (their producer); re-exported here so
// `page::fragment::*` paths across page / pdf / pipeline resolve unchanged.
pub use otisk_layout::fragment;
// Page-geometry value types peeled into the `otisk-geom` leaf crate so the
// CSS `@page` parser (style) can depend on them without depending on
// `page`. Re-exported as `otisk::page::geometry` (and at the page root
// below) so all `crate::geometry::*` / `crate::{Margins,…}`
// sites resolve unchanged.
pub use otisk_geom as geometry;
mod gradient_geom;
pub mod margin_box;
pub mod page_counter;
/// Issue 297 — raster preview paint backend (tiny-skia → RGBA8). Gated
/// behind the `raster-preview` Cargo feature so the default PDF build
/// and the `wasm_parity` SHA-256 baselines are untouched.
#[cfg(feature = "raster-preview")]
pub mod raster;
pub mod target_counter;
pub mod warning;

#[cfg(test)]
mod artwork_tests;
#[cfg(test)]
mod tests;

pub use assemble::{format_page, layout_document, layout_page, Page};
pub use at_page::{
    apply_per_page_geometry, named_page_strip_size, resolve_named_page_geometry,
    resolve_page_background_color, resolve_page_geometry, resolve_page_marks_bleed,
};
pub use document::{Document, ElementPosition, OutlineEntry};
pub use fragment::{
    BorderEdge, BorderEdges, BorderFragment, Fragment, LinkFragment, LinkTarget, PlacedGlyph,
    RectFragment,
};
pub use geometry::{Bleed, Insets, Margins, MarksSpec, Orientation, PageSize};
pub use margin_box::{
    emit_margin_boxes, resolve_margin_boxes_for_page, BodyFontDefaults, ResolvedMarginBox,
};
pub use page_counter::substitute_page_counters;
pub use target_counter::substitute_target_counters;
pub use warning::PageWarning;

// Re-export `GlyphFragment` from the inline layer so callers of this
// module get the full fragment surface from one import path. The glyph
// type itself lives in `layout::inline` where shaping produces it.
pub use otisk_layout::inline::GlyphFragment;
