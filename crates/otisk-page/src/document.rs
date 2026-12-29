//! Issue 35: multi-page document type.
//!
//! Phase 1 (`SPECIFICATION.md` §7) produced exactly one [`Page`] per
//! render — any content past the bottom margin was dropped and counted
//! into a single [`PageWarning::OverflowTruncated`]. Phase 2 turns that
//! into a real page-flow loop, so the page assembler now emits a
//! sequence of [`Page`]s. [`Document`] is the value type that sequence
//! flows through: the page-tree owner ([`super::layout_document`]
//! produces it, `crate::pdf::emit::emit` consumes it).
//!
//! ## Why a struct (not just `Vec<Page>`)?
//!
//! Three reasons the wrapper carries its weight:
//!
//! 1. The PDF emitter wants to write **one** `/Pages` tree with one
//!    aggregated `/Count` and a `/Kids` array — i.e. a document-level
//!    view, not a per-page one. Threading `&[Page]` through the emit
//!    signature would force every call site to compute the count
//!    independently.
//! 2. Aggregating per-page warnings ([`PageWarning::OverflowTruncated`]
//!    on a 10-page document is most usefully expressed as one
//!    document-level total, not ten separate page-level entries the
//!    pipeline has to sum up).
//! 3. Phase 4's PDF/X-4 `OutputIntent` / XMP plumbing is document-scoped
//!    (one intent for the whole file). A `Document` is the natural seam
//!    for it; this issue introduces the type so the next phase can
//!    extend it without an emit-signature churn.
//!
//! ## Determinism
//!
//! [`Document::pages`] preserves the page-flow loop's emission order
//! (first page first); the warnings vec preserves emission order too.
//! Identical input → identical [`Document`] — verified by the
//! `determinism_format_page_byte_identical` page-level test (one page
//! is the byte-equality floor) and by the WASM parity SHA-256
//! comparisons across the whole pipeline.

use std::collections::BTreeMap;

use super::geometry::PageSize;
use super::warning::PageWarning;
use super::Page;
use otisk_dom::NodeId;

/// Issue 53 — one entry in the document-wide id-position map.
///
/// Records where an HTML element with an `id` attribute landed in
/// the page-flow loop. The PDF emit pass resolves internal
/// `href="#id"` annotations against this map: missing ids drop the
/// annotation (no destination); present ids emit a `/Dest [page
/// /XYZ x y null]` array.
///
/// Coordinates are page-relative, in points, **engine y-down** —
/// the emit pass flips to PDF's y-up when writing the `/XYZ` array.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ElementPosition {
    /// 0-based page index (matches [`Document::pages`] indexing).
    pub page_idx: usize,
    /// Page-relative top-left X of the originating box, in points.
    pub x: f32,
    /// Page-relative top-left Y of the originating box, in points
    /// (engine y-down).
    pub y: f32,
}

/// A laid-out PDF document — a sequence of [`Page`]s plus document-
/// scoped metadata.
///
/// The page-flow loop in [`super::assemble::layout_document`] is the
/// canonical producer. Constructing one by hand (e.g. in tests) is
/// fine too — every field is `pub` because the type is a plain data
/// carrier with no enforced invariants beyond "`pages` is in emission
/// order".
#[derive(Clone, Debug)]
pub struct Document {
    /// All pages in the document, in emission (paint) order. Always
    /// non-empty after [`super::assemble::layout_document`] returns —
    /// the loop emits at least one (possibly empty) page so a document
    /// with no content still produces a structurally valid PDF.
    pub pages: Vec<Page>,
    /// Per-document page size. Every entry in [`Self::pages`] shares
    /// this size; Phase 2 has no per-page size variation (a future
    /// "first page is landscape" feature would lift the field onto
    /// [`Page`] and leave this as the default).
    pub page_size: PageSize,
    /// Document-level warnings aggregated across every page. Phase 2's
    /// only producer is [`PageWarning::OverflowTruncated`] — collapsed
    /// into a single entry whose `n` is the sum of dropped fragments
    /// across all pages.
    pub warnings: Vec<PageWarning>,
    /// Issue 52 — DOM-node-id → 0-based page index map for every
    /// element whose computed style declares a non-empty `string-set`.
    /// Empty for documents that declare no `string-set` properties —
    /// the WASM-parity baseline fixtures hit this branch. The
    /// margin-box resolver folds (string_set_captures, this map) into
    /// the per-page rolling string map.
    ///
    /// Determinism: the page-flow loop walks boxes in document order
    /// and records each box's resolved page index; identical layout
    /// input → identical map.
    pub string_set_node_pages: BTreeMap<NodeId, usize>,
    /// Issue 53 — document-wide map of HTML `id` attribute values
    /// to their resolved page-flow position. Populated by the page-
    /// flow loop as each box that carries an `id` is placed. The
    /// PDF emit pass consumes this when resolving internal
    /// `href="#id"` link annotations: missing ids drop the
    /// annotation (no destination), present ids produce a `/Dest
    /// [page /XYZ x y null]` array.
    ///
    /// `BTreeMap` keeps both iteration order and lookup
    /// deterministic. Empty for documents without any HTML `id`
    /// attribute — the WASM-parity baseline fixtures hit this
    /// branch.
    pub element_positions: BTreeMap<String, ElementPosition>,
    /// Issue 54 — document-wide outline / bookmark list. One
    /// entry per captured `<h1>`–`<h6>` element in document
    /// order, with the heading's resolved `(page_idx, x, y)`
    /// folded in by the page-flow loop. The PDF emit pass
    /// consumes this list to build the `/Outlines` tree: items
    /// nest via a stack walk on `level` (a heading at level `L`
    /// is the parent of every following heading at level `L' >
    /// L` until another heading at level `<= L` closes the
    /// scope).
    ///
    /// Empty for documents without any heading element — in
    /// that case the PDF catalog omits the `/Outlines` entry
    /// entirely so the produced bytes stay byte-identical to
    /// the pre-Issue-54 baseline (the WASM-parity SHA-256 gate
    /// keys off this invariant).
    pub outline: Vec<OutlineEntry>,
    /// Issue 314 — the document's baseline-grid step in points, or
    /// `0.0` when the document has no baseline grid.
    ///
    /// `line-height-step` is an *inherited element* property, so it can
    /// in principle differ per subtree; the facing-page register needs
    /// one number for the whole document, and this is it: the step of
    /// the outermost box in document order that declares a positive
    /// one. For the shape this is built for — `body { line-height-step:
    /// 12pt }` on a book — that is the body's step, inherited by
    /// everything below it.
    ///
    /// The producer is the page assembler; the consumer is
    /// [`crate::at_page::apply_per_page_geometry`], which quantises the
    /// per-page content translation onto this step so an `@page :first`
    /// / `:left` / `:right` rule with a different **top** margin cannot
    /// slide one page of a spread off the shared baseline ladder.
    ///
    /// `0.0` (every document that does not set `line-height-step` —
    /// including every WASM-parity baseline fixture and every visual
    /// golden) makes that consumer a strict no-op.
    pub baseline_grid_step_pt: f32,
}

/// Issue 54 — one resolved entry in the PDF outline / bookmark
/// list.
///
/// Produced by the page-flow loop by folding
/// [`otisk_box_tree::HeadingEntry`] with each box's resolved
/// page-flow position. The PDF emit pass consumes the list in
/// document order to build the `/Outlines` tree via a stack walk
/// on `level`.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineEntry {
    /// 1..=6 — the originating HTML heading's level.
    pub level: u8,
    /// Heading text (whitespace-collapsed + trimmed).
    pub title: String,
    /// 0-based page index the heading landed on (matches
    /// [`Document::pages`] indexing).
    pub page_idx: usize,
    /// Page-relative X of the heading's top-left, in points.
    pub x: f32,
    /// Page-relative Y of the heading's top-left, in points
    /// (engine y-down; the emit pass flips to PDF y-up when
    /// writing the `/Dest` array).
    pub y: f32,
}
