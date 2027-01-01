//! Box tree construction: turns `(Document, StyleMap)` into the
//! [`BoxArena`] the layout engine consumes (SPECIFICATION.md §5.1).
//!
//! Each element's computed `display` picks its box:
//!
//! * `block` → [`Box::Block`]
//! * `inline` → [`Box::Inline`]; `inline-block` → [`Box::InlineBlock`]
//! * `flex` / `inline-flex` and `grid` / `inline-grid` → [`Box::Flex`]
//!   (grid shares the flex carrier, so there is no `Box::Grid`)
//! * `table` / `inline-table` → [`Box::Table`], with the internal table
//!   roles built inside it
//! * `<img>` and inline `<svg>` → [`Box::Image`] / [`Box::Svg`]
//! * `display: none` → no box; subtree pruned (CSS Display Level 3 §2)
//! * Text nodes → [`Box::Text`], wrapped in an anonymous block when the
//!   parent also has block children (CSS 2.1 §9.2.1.1).
//!
//! The builder also resolves generated content (`::before` / `::after`,
//! via [`build::build_with_resolver_and_pseudos`]), fetches and decodes
//! images and inline SVG through the asset resolver, and collects the
//! out-of-flow content that pagination places later: footnotes
//! (`float: footnote`), figure floats, endnotes and headings.
//!
//! ## Determinism
//!
//! `build()` walks the DOM in document order and pushes boxes onto a
//! `Vec`. Byte-equal `(Document, StyleMap)` → byte-equal [`BoxArena`].
//! The [`format_box_tree`] snapshot helper renders the arena to a
//! stable string for regression tests.
//!
//! ## Module layout
//!
//! * [`mod@tree`]: data types ([`Box`], [`BoxArena`], [`BoxId`]).
//! * [`mod@build`]: DOM → box-tree builder, [`build()`].
//! * `cmyk_jpeg` (hidden, for the PDF emitter): the ICC profile of a CMYK JPEG, as an `<img>` and
//!   inside an SVG.
//! * [`mod@anon`]: anonymous-block wrapping for mixed block/inline
//!   children of a block parent.
//! * `block`, `flex`, `inline`, `table`: one private constructor per
//!   formatting context, dispatched from the builder.

pub mod anon;
pub mod build;
#[doc(hidden)]
pub mod cmyk_jpeg;
pub mod tree;

// Per-FC box-tree constructors. Each module owns the construction of
// one CSS formatting context (block, flex and grid, table, inline).
// Dispatched from `build::emit_node`'s `match effective_display`.
mod block;
mod flex;
mod inline;
mod table;

#[cfg(test)]
mod tests;

pub use build::{
    build, build_with_resolver, build_with_resolver_and_pseudos,
    build_with_resolver_pseudos_and_fonts, folio_placeholder_digits_for_max_pages, BuildResult,
    EndnoteEntry, FloatEntry, FootnoteEntry, HeadingEntry, ImageBuildError, ImageErrorKind,
    DEFAULT_FOLIO_PLACEHOLDER_DIGITS,
};
pub use tree::{
    format_box_tree, Box, BoxArena, BoxId, DocumentImage, IccPoolEntry, ImageId, LinkTarget,
    TableKind,
};
