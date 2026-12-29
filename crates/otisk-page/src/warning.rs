//! Page-level warnings.
//!
//! Issue 26 will fold these into the proper `Diagnostic` surface
//! (`crate::diag`); for Phase 1 they live alongside the [`super::Page`]
//! so the page assembler can attach them without a circular dependency.

/// A non-fatal observation made by the page assembler.
///
/// Deliberately **exhaustive** (no `#[non_exhaustive]`): the engine
/// pipeline's `page_warning_to_diagnostic` matches every variant so a new
/// one surfaces as a compile error there (forcing a `Diagnostic` mapping)
/// rather than being silently dropped. This is an internal workspace crate
/// (`publish = false`), so there is no external-semver reason to keep the
/// enum open — later phases simply add the variant and fix the match.
///
/// Issue 455 dropped the `Copy` derive: `JustificationFallback` names the
/// affected paragraph by an owned excerpt, and every existing consumer
/// either matches by reference or moves the value, so nothing depended on
/// the implicit copy.
#[derive(Clone, Debug, PartialEq)]
pub enum PageWarning {
    /// `n` fragments were past the page's bottom margin and dropped.
    /// `n >= 1` whenever the variant is emitted — the assembler does
    /// not produce a zero-count warning.
    OverflowTruncated(u32),
    /// Issue 350 — `n` `<table>` wrappers nested inside `display:
    /// inline-block` interiors were dropped from the output. The v1
    /// inline-block sub-pass (Issue 173) lays out inline content only;
    /// a block formatting context inside an inline-block is a deferred
    /// follow-up, so the nested table contributes no fragments. The
    /// warning replaces the pre-350 silent disappearance (tables in
    /// block-bearing table CELLS render fully and don't count here).
    /// `n >= 1` whenever the variant is emitted.
    NestedTableInInlineBlock(u32),
    /// Issue 357 — `n` boxes declared a percent `margin-*` /
    /// `padding-*` in a layout context that still reads the plain-pt
    /// computed edges and therefore resolves the percent side to `0`:
    /// inline-level boxes (the inline shaping walk), `display:
    /// inline-block` atoms (the Issue 173 sub-pass), and
    /// table-internal boxes (cells / rows / captions in the custom
    /// table pass). Block-level percent margins/padding resolve fully
    /// (taffy + `LayoutTree::used_edges`); this warning replaces the
    /// pre-357 silent drop for the residual contexts. `n >= 1`
    /// whenever the variant is emitted.
    PercentEdgeUnsupportedContext(u32),
    /// Issue 455 — a justified paragraph had no feasible Knuth–Plass
    /// line break at the advertised tolerance, so the line breaker left
    /// the optimal path and the paragraph's inter-word glue was clamped
    /// into the engine's band (⅔× to 2× the natural space). One warning
    /// per affected paragraph; pumps into `W0033 JustificationFallback`.
    JustificationFallback {
        /// A short prefix of the paragraph's text, so the author can
        /// tell *which* paragraph is affected.
        excerpt: String,
        /// The bounded `\emergencystretch` (in points) that made a
        /// Knuth–Plass solution exist, or `None` when even that failed
        /// and the paragraph was set greedily.
        emergency_stretch_pt: Option<f32>,
    },
    /// GH #188 — a named page (`@page <name>`) of a smaller size than the
    /// layout strip carries content that was laid out past its own page
    /// box, so the part beyond the edge is cut off. The strip is as large
    /// as the largest named page the document uses; flowing content on a
    /// smaller page breaks at the strip's height and width, not its own.
    /// One warning per affected page; pumps into `W0041
    /// NamedPageContentOverflow`.
    NamedPageContentOverflow {
        /// 1-based index of the page.
        page_index_1_based: u32,
        /// The page's name, `None` for an unnamed page in a document that
        /// uses named pages.
        page_name: Option<String>,
    },
    /// Issue 314 — a page whose `@page :first` / `:left` / `:right`
    /// rule resolved a **top** margin that differs from the bare
    /// `@page` by an amount that is not a whole number of
    /// `line-height-step` steps. Honouring it verbatim would slide
    /// that page off the shared baseline ladder and break register
    /// with its facing neighbour, so the engine sank the page's
    /// content to the next whole step instead. One warning per
    /// *distinct* requested shift, not per page; pumps into `W0034
    /// BaselineGridPageShift`.
    BaselineGridPageShift {
        /// 1-based index of the FIRST page the adjustment fired on.
        page_index_1_based: u32,
        /// The margin delta the stylesheet asked for, in points
        /// (per-page `margin-top` minus the bare `@page` one).
        declared_shift_pt: f32,
        /// The delta actually applied — `declared_shift_pt` rounded up
        /// to a whole number of steps.
        applied_shift_pt: f32,
        /// The document's baseline-grid step, in points.
        step_pt: f32,
    },
}
