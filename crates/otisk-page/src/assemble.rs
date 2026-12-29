//! Single-page assembly + multi-page page-flow loop.
//!
//! Phase 1 (Issue 19) produced exactly one [`Page`] per render, dropping
//! anything past the bottom margin and counting the drops into
//! [`PageWarning::OverflowTruncated`]. Issue 35 (Phase 2) replaces that
//! truncation with a real page-flow loop: [`layout_document`] walks the
//! laid-out tree and opens a new page whenever the current one overflows.
//!
//! The split between the two entry points is structural rather than
//! algorithmic — [`layout_page`] is a thin convenience wrapper that
//! pulls the first page out of [`layout_document`]'s output. Every test
//! that pinned the Phase 1 single-page contract still calls
//! [`layout_page`] and observes the same coordinates; the byte-identity
//! gate (WASM parity SHA-256 + visual regression goldens) keys off this
//! invariant.
//!
//! ## Page-flow algorithm (Phase 2 basic)
//!
//! 1. Run the block + inline layout exactly once at the page's content
//!    width. The output is a flat `BoxId → Rect` map in a single, very
//!    tall vertical strip — the same layout the Phase 1 truncated.
//! 2. Walk the top-level block children of the synthetic root box
//!    (the page-flow elements) in document order. For each:
//!    * Honour `break-before: page` — close the current page if it has
//!      any content and open a fresh one before the child is placed.
//!    * **Block-level break:** if the child's box would straddle a page
//!      boundary *and* its full height fits on a single fresh page,
//!      shift the entire subtree down to the next page boundary.
//!    * Otherwise leave the child where layout placed it; the line-by-
//!      line fallback below handles a too-tall block.
//!    * Honour `break-after: page` — close the current page after the
//!      child is placed.
//!
//!    The per-subtree shift is accumulated in `flow_offset_y` so every
//!    descendant of a shifted top-level block moves together.
//! 3. Emit fragments. Block boxes (backgrounds, borders) land on the
//!    page their (shifted) top-left lives on. Inline glyphs are
//!    partitioned **line by line** — every [`otisk_layout::inline::LineFragment`]
//!    lands on the page its `y_top` lives on, so a tall paragraph
//!    naturally splits at line granularity even without a forced
//!    `break-*` declaration.
//! 4. Cap the page count at `max_pages`. Anything past the cap is
//!    counted as overflow and surfaced as one document-level
//!    [`PageWarning::OverflowTruncated`].
//!
//! ## What this is *not* (Phase 3 / 4 work)
//!
//! * No widow / orphan control — a paragraph that splits across a page
//!   boundary may leave a single line orphaned on the previous page.
//! * No break-*inside*-an-inline-run logic — a single glyph can't be
//!   split. (Lines are the smallest unit the loop honours; if one line
//!   is taller than the whole content area the line is emitted alone
//!   on its page and the rest of the document continues below.)
//! * No table-cell-aware breaking — Issue 39 (table layout) extends
//!   this for the basic case; Issue 39+ for spanning cells.
//! * No float-aware breaking — Phase 3+.
//!
//! ## Determinism
//!
//! No `HashMap` in the hot path. The block walk consumes
//! [`otisk_layout::LayoutTree`]'s `boxes` field (a `BTreeMap` keyed
//! by `BoxId`) in ascending order; inline glyphs are emitted in their
//! `LineFragment` / glyph order; the per-subtree flow-offset is
//! computed by a deterministic walk of the top-level block children.
//! Byte-equal input ⇒ byte-equal `Vec<Page>` output, including the page
//! boundaries.

use std::collections::BTreeMap;

use otisk_box_tree::tree::{Box, BoxArena, BoxId, TableKind};
use otisk_layout::block::{self, layout_with_table_sizes, Rect};
use otisk_layout::inline::{EngineInlineMeasurer, FontProvider, GlyphFragment as InlineGlyph};
use otisk_layout::multi_column::{
    apply_balanced_container_heights, compute_column_layouts, redistribute_lines, ColumnLayout,
    LinePlacement,
};
use otisk_layout::table::{compute_table_layouts, CollapsedEdge, CollapsedEdges, TableLayout};
use otisk_style::computed::style::{Border, BorderRadii, BorderStyle, CornerRadius};
use otisk_style::css::property::{
    BlendMode, BoxDecorationBreakValue, BreakValue, InlineDecorationLayerValue,
    OverprintPolicyValue,
};

use super::at_page::PageBase;
use super::document::{Document, ElementPosition};
use super::fragment::{
    BackgroundImageFragment, BackgroundTile, BlendGroup, BlendGroupId, BorderEdge, BorderEdges,
    BorderFragment, Fragment, LinkFragment, LinkTarget, PlacedGlyph, RectFragment, ShadowFragment,
    SoftMask, SoftMaskId,
};
use super::geometry::{Bleed, Insets, Margins, MarksSpec, PageSize};
use super::layout_probe::{LayoutProbe, ProbedBox, ProbedLine, StripRect};
use super::warning::PageWarning;

// ── Structural submodules (Issue: assemble.rs split; pure code motion) ──
mod breaks;
mod clip;
mod collapsed_borders;
mod debug;
mod floats;
/// Issue 234 (M2) — mask layer geometry. `pub(crate)` rather than
/// glob-re-exported like its siblings because nothing paints a mask
/// yet: plan issue M3 is the first consumer, and until then the module
/// path is how the unit tests reach it.
pub(crate) mod mask;
// Issue 314 — `at_page::apply_per_page_geometry` quantises its per-page
// content translation onto the same [`grid::BaselineGrid`] the
// assembler phases blocks against, so the two can never disagree about
// where the ladder is. That is the only reason this submodule is
// crate-visible rather than private to `assemble`.
pub(crate) mod grid;
mod notes;
pub(crate) mod paint_order;
mod placement;
mod tables;

pub(crate) use breaks::*;
pub(crate) use clip::*;
pub(crate) use collapsed_borders::*;
pub(crate) use debug::*;
pub(crate) use floats::*;
pub(crate) use notes::*;
pub(crate) use paint_order::*;
pub(crate) use placement::*;
pub(crate) use tables::*;

/// One page worth of paint-ready output.
///
/// `fragments` is in document order — block before inline children,
/// background before border, glyphs in line-then-x order within a
/// paragraph. Issue 21 walks the vector directly when emitting PDF
/// content-stream operators.
#[derive(Clone, Debug)]
pub struct Page {
    /// Page trim-box dimensions in points.
    pub size: PageSize,
    /// Per-page margins. Issue 50 — when an `@page :first`, `@page :left`,
    /// or `@page :right` rule overrides the bare `@page` margins on a
    /// specific page, this field reflects the resolved value for that
    /// page. Otherwise this is the document-wide margin set (bare
    /// `@page` / builder / default). The page-flow loop reads the bare
    /// margins when slicing the content strip; per-page overrides are
    /// folded in as a fragment-position delta at assembly time so the
    /// strip stays unsplit. Issue 51 (margin boxes) consumes this
    /// field too.
    pub margins: Margins,
    /// All paint primitives for this page, in document order.
    pub fragments: Vec<Fragment>,
    /// Issue 80 — parallel to [`Self::fragments`], one entry per fragment
    /// recording the **innermost** enclosing `mix-blend-mode` group
    /// (`None` if no ancestor declares a non-`Normal` blend mode). The
    /// PDF emit pass consults this to route each fragment into either
    /// the page's outer content stream or into a form XObject's
    /// content stream. Empty (or all-`None`) when no element on the
    /// page opens a group (a non-`Normal` `mix-blend-mode`, a paintable
    /// mask or an `opacity` below 1) — the WASM-parity baseline fixtures
    /// all hit this branch and the produced bytes stay byte-identical to
    /// the pre-Issue-80 emit.
    pub fragment_blend_owners: Vec<Option<crate::fragment::BlendGroupId>>,
    /// Issue 80 — every content transparency group on this page, in id
    /// order (the order their contents first appear on the page; a group
    /// comes after the group it sits in). Empty when no element on the
    /// page declares a non-`Normal` `mix-blend-mode`, a paintable CSS mask
    /// or an `opacity` below 1 (the WASM-parity baseline fast path).
    pub blend_groups: Vec<crate::fragment::BlendGroup>,
    /// Issue 234 (M3) — every resolved CSS Masking 1 soft mask on this
    /// page, indexed by
    /// [`crate::fragment::SoftMaskId`]. A [`crate::fragment::BlendGroup`]
    /// references one by id; the backends build the coverage plane from the
    /// descriptor through the shared `otisk_image::coverage_plane`.
    ///
    /// Empty for every document that declares no mask — which is the
    /// short-circuit the whole emit path keys off, so a mask-free render
    /// allocates nothing new and stays byte-identical (masking plan §5.4).
    pub soft_masks: Vec<crate::fragment::SoftMask>,
    /// Non-fatal observations the assembler made — see
    /// [`PageWarning`]. Empty when nothing was dropped or otherwise
    /// noteworthy.
    pub warnings: Vec<PageWarning>,
    /// Issue 55 — per-side bleed amounts in points. The trim area
    /// (== [`Self::size`]) is unchanged; this expands the MediaBox at
    /// PDF emit time so a body that paints to the page edge can extend
    /// through the bleed region on press. Initial value is
    /// [`Bleed::ZERO`] — the WASM-parity baseline keys off the
    /// resulting `MediaBox == TrimBox` byte invariant.
    pub bleed: Bleed,
    /// Issue 55 — printer's-mark toggles for this page. Initial value
    /// is [`MarksSpec::NONE`]; when both flags are off the PDF emit
    /// pass skips every mark-related write.
    pub marks: MarksSpec,
    /// Issue 90 (55.2) — `background-color` declared on `@page`. When
    /// `Some`, the PDF emit pass prepends a fill rectangle covering
    /// the MediaBox (TrimBox + bleed) to the page's content stream
    /// so the background extends through the bleed area rather than
    /// being clipped to the trim. `None` keeps the WASM-parity
    /// baseline byte-identical (no prepend, no extra fill op).
    ///
    /// Issue 124 — widened from `Rgb` to typed [`Color`](otisk_style::css::value::Color) so a
    /// `@page { background-color: cmyk(...) }` declaration survives
    /// end-to-end. The emit pass keys off the variant: `Color::Rgb`
    /// preserves the legacy `r g b rg` prepend (the `bleed_per_side`
    /// WASM-parity fixture relies on this), while the `Color::Cmyk` /
    /// `Color::Named` / `Color::Spot` arms route through the Issue 97
    /// rect-fill dispatcher (`set_fill_for_intent_color`).
    pub background_color: Option<otisk_style::css::value::Color>,
    /// Issue 100 / 126 — per-side `art-box-*` insets (in points)
    /// shrinking the ArtBox inward from the TrimBox. PDF/X-4 §6.3
    /// requires `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`; the
    /// initial value is [`Insets::ZERO`], which keeps
    /// `ArtBox == TrimBox` and the WASM-parity baseline
    /// byte-identical (the per-page ArtBox dict entry is still
    /// emitted, but it carries the TrimBox extents verbatim and
    /// matches what readers infer when only TrimBox is present).
    ///
    /// Issue 100 shipped a single `f32` (uniform inset) under the
    /// `art-box: <length>` shorthand. Issue 126 widened to four
    /// per-side values mirroring [`Bleed`] so the four `art-box-top`
    /// / `art-box-right` / `art-box-bottom` / `art-box-left`
    /// longhands map 1:1 onto the struct. The shorthand path is
    /// preserved by routing `art-box: <length>` through
    /// [`Insets::uniform`] at parse time — every WASM-parity fixture
    /// keeps producing byte-identical output (none declares
    /// `art-box`, so the field stays at [`Insets::ZERO`]).
    pub art_inset: Insets,
    /// Issue 127 / 284 — per-side `crop-box-*` insets (in points)
    /// shrinking the CropBox inward from the MediaBox. PDF 32000-1
    /// §14.11.2 requires `MediaBox ⊇ CropBox`; PDF/X-4 §6.3 allows
    /// the `/CropBox` dict entry to be omitted, in which case
    /// readers default it to MediaBox.
    ///
    /// `None` means the author did not declare a `crop-box` (or
    /// `crop-box-*` longhand) on `@page` — the PDF emit pass skips
    /// the `/CropBox` write entirely, preserving the WASM-parity
    /// baseline byte-identical (none of the 52 fixtures declares
    /// `crop-box`). `Some(insets)` means the author declared the
    /// descriptor; CropBox is derived from MediaBox by shrinking
    /// inward per-side at PDF emit time, the explicit `/CropBox`
    /// dict entry is written, and the `MediaBox ⊇ CropBox` arm of
    /// `crate::pdf::emit::validate_box_invariants` becomes live.
    pub crop_inset: Option<Insets>,
    /// Issue 318 — `true` when this page exists **only** because a
    /// forced `break-before: recto | verso` (or the `break-after` form)
    /// had to skip a page of the wrong side to land the following
    /// content on the requested one.
    ///
    /// The page is a real page: it sits in the `/Pages` tree, it counts
    /// for `counter(page)` / `counter(pages)`, and a `target-counter()`
    /// folio reference resolving across it is correct precisely because
    /// it is counted. What it does **not** carry is running heads and
    /// folios — [`crate::margin_box::emit_margin_boxes`] skips a page
    /// with this flag set, which is near-universal house practice for
    /// the blank verso facing a chapter opening. That is also why the
    /// flag is explicit rather than inferred from "no fragments": a page
    /// that merely happens to be empty is not the same thing as one the
    /// binding forced into existence.
    ///
    /// `false` for every page of every document that does not use the
    /// two keywords, which is every fixture and every visual golden that
    /// shipped before Issue 318.
    pub is_inserted_blank: bool,
    /// Named pages (CSS Paged Media 3 §3.2–3.3) — the used `page` name
    /// of the first box on this page, or `None` for an unnamed page. The
    /// per-page `@page` cascade resolves `@page <name>` rules for it
    /// (size, margins, bleed, marks, …). `None` for every page of a
    /// document that sets no `page` property.
    pub name: Option<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            size: PageSize::A4,
            margins: Margins::DEFAULT,
            fragments: Vec::new(),
            fragment_blend_owners: Vec::new(),
            blend_groups: Vec::new(),
            soft_masks: Vec::new(),
            warnings: Vec::new(),
            bleed: Bleed::ZERO,
            marks: MarksSpec::NONE,
            background_color: None,
            art_inset: Insets::ZERO,
            // Issue 127 — `None` means no `crop-box` declared; PDF
            // emit pass omits the `/CropBox` dict entry, preserving
            // the WASM-parity baseline (52 fixtures don't declare
            // `crop-box`).
            crop_inset: None,
            // Issue 318 — only the page-flow loop can know a page was
            // conjured by a `recto` / `verso` break; a hand-built page
            // never is.
            is_inserted_blank: false,
            name: None,
        }
    }
}

/// Default `max_pages` used by [`layout_page`] (single-page wrapper) and
/// the Phase 1 page-tests. The pipeline plumbs the real value from
/// `crate::options::ResourceLimits`; this constant is what the
/// page-level integration tests (which don't have a `RenderOptions`)
/// use to exercise the loop.
pub const DEFAULT_MAX_PAGES: u32 = 100;

// ---------------------------------------------------------------------------
// Issue 343 — intra-stage deadline for the page assembler.
// ---------------------------------------------------------------------------

/// Issue 343 — wall-clock deadline handle the pipeline threads into the
/// page assembler so the `max_render_seconds` resource limit can
/// interrupt a long-running assembly *between iterations of its bounded
/// loops* (footnote-area reservation passes, per-page footnote
/// assignment, endnotes continuation pages), not only at the next
/// pipeline stage boundary. All three loops are structurally bounded
/// today (`MAX_RESERVATION_PASSES`, `max_pages`); the deadline is
/// defence-in-depth against a future regression making one iteration
/// pathologically expensive.
///
/// Mirrors the pipeline's private `Stopwatch` (see
/// `crates/otisk/src/pipeline.rs`): `std::time::Instant::now()` panics
/// on `wasm32-unknown-unknown` (the Issue 31 parity build strips the
/// `__wbindgen_*` host imports std's clock shim needs), so on that
/// target the inner instant is compiled out and [`Self::expired`]
/// always returns `false` — the deadline is a deliberate no-op and the
/// host enforces its own limit, exactly like the documented
/// `max_render_seconds` WASM carve-out in
/// `.plans/pdfx4-engine/DEVIATIONS.md`. The WASM-parity SHA-256
/// baseline is therefore untouched by construction.
///
/// ## Comparison semantics
///
/// The deadline expires once **whole elapsed seconds ≥ `max_seconds`**.
/// This is deliberately one second stricter than the pipeline's
/// inter-stage `check_time` (`elapsed > max`, which tolerates
/// sub-second overruns by design): a `max_seconds = 0` deadline is
/// *already expired* on construction, which gives tests a
/// deterministic, sleep-free way to exercise the in-loop abort path.
/// Any render that stays under its budget (`elapsed < max`) sees
/// identical behaviour from both guards — under the limit this is a
/// pure no-op guard insertion.
#[derive(Clone, Copy, Debug)]
pub struct AssembleDeadline {
    #[cfg(not(target_arch = "wasm32"))]
    started: std::time::Instant,
    max_seconds: u64,
}

impl AssembleDeadline {
    /// Start a deadline that expires `max_seconds` whole seconds from
    /// now (see the type docs for the exact comparison semantics).
    #[must_use]
    pub fn new(max_seconds: u64) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            started: std::time::Instant::now(),
            max_seconds,
        }
    }

    /// Whole seconds elapsed since construction. Always `0` on
    /// `wasm32-unknown-unknown` (no clock — see the type docs).
    fn elapsed_secs(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.started.elapsed().as_secs()
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// `true` once the budget is exhausted (`elapsed_secs() >=
    /// max_seconds`). Never `true` on `wasm32-unknown-unknown` — the
    /// target has no clock, so the assembler-side guard is inert there
    /// (the host enforces its own deadline; see the type docs).
    #[must_use]
    pub fn expired(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.elapsed_secs() >= self.max_seconds
        }
        #[cfg(target_arch = "wasm32")]
        {
            // Keep the field "used" on the clock-less target so the
            // wasm32 build stays warning-free.
            let _ = self.max_seconds;
            false
        }
    }

    /// The deadline the inline measurements observe. It passes once the
    /// budget is *exceeded* by a whole second, the pipeline's `check_time`
    /// boundary, so a render that finishes within that second is not
    /// refused from inside layout. `None` when there is no clock or the
    /// budget is too long to express.
    fn layout_deadline(&self) -> Option<otisk_layout::LayoutDeadline> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let budget = std::time::Duration::from_secs(self.max_seconds.saturating_add(1));
            self.started
                .checked_add(budget)
                .map(otisk_layout::LayoutDeadline::at)
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }
}

/// Bail with [`AssembleTimeout`] when the deadline cut one of `measurer`'s
/// measurements short: every layout made from then on is meaningless.
fn check_measurer_deadline(
    measurer: &EngineInlineMeasurer<'_>,
    deadline: Option<&AssembleDeadline>,
) -> Result<(), AssembleTimeout> {
    match deadline {
        Some(d) if measurer.timed_out() => Err(AssembleTimeout {
            elapsed_secs: d.elapsed_secs(),
            max_seconds: d.max_seconds,
        }),
        _ => Ok(()),
    }
}

/// Issue 343 — error returned when an [`AssembleDeadline`] expires
/// inside the page assembler. Carries the observed elapsed time and the
/// configured budget; the pipeline maps it onto the standard
/// `RenderError::ResourceLimit` time-limit diagnostic via the
/// [`std::fmt::Display`] impl below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssembleTimeout {
    /// Whole wall-clock seconds elapsed when the deadline tripped.
    pub elapsed_secs: u64,
    /// The configured `max_render_seconds` budget.
    pub max_seconds: u64,
}

impl std::fmt::Display for AssembleTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Mirrors the pipeline's inter-stage `check_time` message
        // verbatim so callers surface ONE canonical time-limit
        // diagnostic regardless of which guard tripped.
        write!(
            f,
            "render took {}s, exceeds configured max_render_seconds {}",
            self.elapsed_secs, self.max_seconds
        )
    }
}

impl std::error::Error for AssembleTimeout {}

/// Issue 343 — bail with [`AssembleTimeout`] when `deadline` has
/// expired. `None` (every caller that doesn't thread a pipeline
/// deadline — [`layout_page`], [`layout_document`],
/// [`layout_document_with_links`] and the direct test entry points)
/// never fails, which is what keeps those wrappers infallible.
fn check_assemble_deadline(deadline: Option<&AssembleDeadline>) -> Result<(), AssembleTimeout> {
    match deadline {
        Some(d) if d.expired() => Err(AssembleTimeout {
            elapsed_secs: d.elapsed_secs(),
            max_seconds: d.max_seconds,
        }),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Issue 292 / 343 — footnote-area reservation fixed-point driver.
// ---------------------------------------------------------------------------

/// Issue 292 — two reservation vectors compare equal when every page's
/// band agrees within half a point — below that the body break can't
/// shift, so it is a fixed point for pagination purposes.
pub(crate) const RESERVE_EPS: f32 = 0.5;

/// Issue 292 — hard cap on footnote-area reservation passes. Each pass
/// re-paginates the whole body flow, so the cap also bounds the
/// assembler's worst-case work on a pathological oscillating fixture.
pub(crate) const MAX_RESERVATION_PASSES: usize = 6;

/// Issue 292 — element-wise `|a[i] - b[i]| <= RESERVE_EPS` over the
/// longer of the two vectors (missing entries read as `0.0`).
pub(crate) fn reservations_match(a: &[f32], b: &[f32]) -> bool {
    let n = a.len().max(b.len());
    (0..n).all(|i| {
        let av = a.get(i).copied().unwrap_or(0.0);
        let bv = b.get(i).copied().unwrap_or(0.0);
        (av - bv).abs() <= RESERVE_EPS
    })
}

/// Issue 292 — element-wise max over the longer of the two vectors
/// (missing entries read as `0.0`). The deterministic "never paint over
/// body content" resolution for both the 2-cycle and the unsettled
/// fallback.
pub(crate) fn elementwise_max(a: &[f32], b: &[f32]) -> Vec<f32> {
    let n = a.len().max(b.len());
    (0..n)
        .map(|i| {
            a.get(i)
                .copied()
                .unwrap_or(0.0)
                .max(b.get(i).copied().unwrap_or(0.0))
        })
        .collect()
}

/// Issue 343 — how [`run_reservation_passes`] terminated. Pre-343 the
/// `!settled` fallback was only observable through a debug `eprintln!`;
/// returning the outcome makes all three terminations assertable in
/// unit tests with synthetic reservation vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReservationOutcome {
    /// The reservation a flow was paginated against equals what its
    /// footnotes need (within [`RESERVE_EPS`]) — clean fixed point with
    /// no over-reservation gap. The common, stable case.
    FixedPoint,
    /// The classic footnote-near-boundary ping-pong: `needed` wanted to
    /// send the iteration back to a state it already paginated two
    /// steps ago (reserved → needed → reserved → …). Resolved
    /// deterministically toward the non-overlapping side by
    /// re-paginating once against the element-wise max of the two
    /// cycle endpoints.
    TwoCycleResolved,
    /// Neither a fixed point nor a clean 2-cycle within
    /// [`MAX_RESERVATION_PASSES`] (a longer cycle or drift). Fell back
    /// to the safe over-reserving side: the element-wise max of the
    /// last reservation and what the last flow needs, so the emitted
    /// band can never paint over body content.
    Unsettled,
}

/// Issue 292 / 343 — bounded fixed-point iteration over the per-page
/// footnote-area reservation, extracted from the Issue 292 inline loop
/// so the 2-cycle detector and the `!settled` fallback are
/// unit-testable with synthetic `paginate` / `measure` closures.
///
/// `pagination` is the pass-1 state (paginated against zero
/// reservation); `paginate` re-flows the body against a reservation
/// vector; `measure` reports the per-page band heights a flowed state's
/// footnotes actually need. The pass sequence, the comparison epsilon
/// and the resolution rules are byte-for-byte the pre-343 algorithm —
/// the only addition is the Issue 343 deadline check at the head of
/// every pass (the reservation loop is one of the three audited
/// intra-stage loops `max_render_seconds` could not previously
/// interrupt).
///
/// # Errors
///
/// Returns [`AssembleTimeout`] when `deadline` expires at a pass head
/// or inside `measure` (whose footnote-assignment walk carries its own
/// per-page guard).
pub(crate) fn run_reservation_passes<S>(
    mut pagination: S,
    deadline: Option<&AssembleDeadline>,
    mut paginate: impl FnMut(&[f32]) -> S,
    mut measure: impl FnMut(&S) -> Result<Vec<f32>, AssembleTimeout>,
) -> Result<(S, ReservationOutcome), AssembleTimeout> {
    // `reserved` is the band vector the current state was paginated
    // against; `needed` is what its footnotes actually require. Start
    // from the pass-1 flow (paginated against zero).
    let mut reserved: Vec<f32> = Vec::new();
    let mut needed = measure(&pagination)?;
    // Remember the prior reservation to spot a 2-cycle (state N+2
    // == state N): the classic footnote-near-boundary ping-pong.
    let mut prev_reserved: Vec<f32> = Vec::new();
    let mut outcome = ReservationOutcome::Unsettled;
    for _ in 0..MAX_RESERVATION_PASSES {
        // Issue 343 — honour the pipeline deadline between passes.
        check_assemble_deadline(deadline)?;
        if reservations_match(&reserved, &needed) {
            // Fixed point — the flow reserves exactly what its
            // footnotes need, no over-reservation gap.
            outcome = ReservationOutcome::FixedPoint;
            break;
        }
        if !prev_reserved.is_empty() && reservations_match(&prev_reserved, &needed) {
            // 2-cycle: `needed` wants to send us back to a state we
            // already paginated (reserved → needed → reserved → …).
            // Resolve deterministically toward the non-overlapping
            // side by reserving the element-wise max of the two
            // cycle endpoints, then re-paginate once against it.
            let resolved = elementwise_max(&reserved, &needed);
            pagination = paginate(&resolved);
            outcome = ReservationOutcome::TwoCycleResolved;
            break;
        }
        prev_reserved = std::mem::take(&mut reserved);
        reserved = needed;
        pagination = paginate(&reserved);
        needed = measure(&pagination)?;
    }
    if outcome == ReservationOutcome::Unsettled {
        // See [`ReservationOutcome::Unsettled`] — over-reserve so the
        // band can never paint over body content.
        let resolved = elementwise_max(&reserved, &needed);
        pagination = paginate(&resolved);
    }
    Ok((pagination, outcome))
}

/// Assemble one page from an already-built box tree.
///
/// Convenience wrapper around [`layout_document`] that returns the first
/// page of the produced document and drops the rest. Every Phase 1
/// caller (page tests, the single-page hello-world deliverable) goes
/// through this — the output is byte-identical to the pre-Issue-35
/// single-pass assembler whenever the content fits, which is what the
/// WASM-parity SHA-256s pin.
///
/// Anything past the bottom margin is dropped, **not** broken onto a
/// second page — the truncation diagnostic the Phase 1 contract emitted
/// is still produced. Use [`layout_document`] directly for the new
/// multi-page flow.
#[must_use]
pub fn layout_page(
    arena: &BoxArena,
    page_size: PageSize,
    margins: Margins,
    font_provider: &dyn FontProvider,
) -> Page {
    // `max_pages = 1` reproduces the Phase 1 truncation contract — the
    // page-flow loop emits exactly one page and folds overflow into the
    // single-page warning. The WASM-parity SHA-256s and every snapshot
    // test keys off this.
    let doc = layout_document(arena, page_size, margins, font_provider, 1);
    let mut warnings = doc.warnings.clone();
    let mut page = doc.pages.into_iter().next().unwrap_or_else(|| Page {
        size: page_size,
        margins,
        fragments: Vec::new(),
        fragment_blend_owners: Vec::new(),
        blend_groups: Vec::new(),
        soft_masks: Vec::new(),
        warnings: Vec::new(),
        bleed: Bleed::ZERO,
        marks: MarksSpec::NONE,
        background_color: None,
        art_inset: Insets::ZERO,
        // Issue 127 — see [`Self::crop_inset`]; layout emits `None`
        // so the WASM-parity baseline stays byte-identical.
        crop_inset: None,
        // Issue 318 — the single-page wrapper has nowhere to insert a
        // blank into.
        is_inserted_blank: false,
        name: None,
    });
    // Fold the document-level overflow tally into the page's own
    // warnings vec so the Phase 1 single-page contract — "the truncated
    // Page carries the OverflowTruncated diagnostic" — survives the
    // refactor.
    page.warnings.append(&mut warnings);
    page
}

/// Assemble a multi-page [`Document`] from an already-built box tree.
///
/// The page-flow loop is the Phase 2 multi-page replacement for the
/// Phase 1 single-pass assembler. Walks the laid-out tree, partitions
/// content across pages, honours `break-before` / `break-after: page`,
/// and caps the total page count at `max_pages`. See the module-level
/// docstring for the algorithm and its current limits.
#[must_use]
pub fn layout_document(
    arena: &BoxArena,
    page_size: PageSize,
    margins: Margins,
    font_provider: &dyn FontProvider,
    max_pages: u32,
) -> Document {
    // Convenience wrapper preserving the pre-Issue-53 signature. Tests
    // and crate-private callers that don't carry an `<a href>` /
    // `id`-attribute map (every page-tests fixture before Issue 53)
    // funnel through this entry point and pay zero overhead — the
    // empty link maps short-circuit the link-emission path.
    layout_document_with_links(
        arena,
        page_size,
        margins,
        font_provider,
        max_pages,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &[],
        &[],
        &[],
        &[],
        &[],
        None,
        false,
        false,
        false,
    )
}

/// Issue 53 — multi-page page-flow loop with hyperlink + id-position
/// tracking.
///
/// Extends [`layout_document`] with:
///
/// * `link_targets` — `BoxId → LinkTarget` lookup from
///   [`otisk_box_tree::build::BuildResult::link_targets`]. Each
///   descendant inline run of a key produces one `Fragment::Link`.
/// * `element_ids` — `BoxId → id-string` lookup from
///   [`otisk_box_tree::build::BuildResult::element_ids`]. Each
///   key's resolved page-flow position lands in the returned
///   [`Document::element_positions`].
/// * `heading_outline` (Issue 54) — ordered list of `<h1>`–`<h6>`
///   captures from [`otisk_box_tree::build::BuildResult::heading_outline`].
///   Each entry's `dom_node` is resolved against the doc-order
///   walk to a `(page_idx, x, y)` position; the resolved tuples
///   land in [`Document::outline`] in source order. Headings whose
///   originating box was dropped from the tree (e.g.
///   `display: none` applied via cascade in a way that the
///   builder still captured) are skipped — the heading produces
///   no bookmark.
///
/// Empty maps + empty slice produce byte-identical output to
/// [`layout_document`] — the WASM-parity baseline keys off this
/// invariant (none of the five baseline fixtures contains an
/// `<a href>`, an `id`-link target, or any heading element).
///
/// Determinism: per-page `LinkFragment`s appear in document order
/// (the same order the underlying glyph fragments are emitted in);
/// `element_positions` is a `BTreeMap` so iteration is also
/// deterministic. The heading-position map is also a `BTreeMap` so
/// the outline assembly walks in deterministic NodeId order.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn layout_document_with_links(
    arena: &BoxArena,
    page_size: PageSize,
    margins: Margins,
    font_provider: &dyn FontProvider,
    max_pages: u32,
    link_targets: &BTreeMap<BoxId, LinkTarget>,
    element_ids: &BTreeMap<BoxId, String>,
    heading_outline: &[otisk_box_tree::HeadingEntry],
    footnotes: &[otisk_box_tree::FootnoteEntry],
    endnotes: &[otisk_box_tree::EndnoteEntry],
    floats: &[otisk_box_tree::FloatEntry],
    page_rules: &[otisk_style::css::ParsedPageRule],
    endnotes_at_rule: Option<&otisk_style::css::ParsedEndnotesAtRule>,
    smart_quotes: bool,
    smart_dashes: bool,
    smart_numbers: bool,
) -> Document {
    // Issue 343 — thin infallible wrapper: with no deadline the
    // assembler's intra-stage time guards never fire (see
    // `check_assemble_deadline`), so the `Result` is structurally `Ok`.
    // Every pre-343 caller (tests, the `layout_document` /
    // `layout_page` wrappers) keeps its signature byte-for-byte.
    match layout_document_with_links_and_deadline(
        arena,
        page_size,
        margins,
        font_provider,
        max_pages,
        link_targets,
        element_ids,
        heading_outline,
        footnotes,
        endnotes,
        floats,
        page_rules,
        endnotes_at_rule,
        smart_quotes,
        smart_dashes,
        smart_numbers,
        None,
    ) {
        Ok(document) => document,
        // `None` deadline can never expire — see `check_assemble_deadline`.
        Err(timeout) => unreachable!("page assembly timed out without a deadline: {timeout}"),
    }
}

// Issue 196 — pending `overflow: hidden` clip envelopes.
// Each entry carries (box_id, clip_rect_pdf_strip,
// per_page_snapshot_lengths). When the loop encounters the
// first non-descendant block of `box_id`, the assembler
// retroactively inserts `ClipBegin` at every recorded snapshot
// index and appends `ClipEnd` at the current page lengths —
// wrapping ALL fragments emitted between the start of the
// container's subtree and now in a single q/cm/Q envelope per
// page.
struct PendingClip {
    box_id: BoxId,
    clip_x: f32,
    clip_w: f32,
    clip_h: f32,
    // Issue 363 — the container's top edge in content-strip y.
    // The injection pass derives each late-allocated page's
    // `ClipBegin` y from it (`top_strip - page_idx *
    // content_height + margins.top` — usually negative on
    // continuation pages, the rect hangs down from above).
    top_strip: f32,
    // Issue 363 — the clip rect's bottom edge in content-strip y
    // (`top_strip + clip_h`). The per-box / per-line cull gates
    // in the doc-order loop drop descendant content that starts
    // at/below this edge: it can never be visible (CSS Overflow
    // 3 §2.1), so it must not paint — and must not allocate the
    // phantom pages the Prince-parity audit caught.
    bottom_strip: f32,
    // Issue 363 — number of pages that existed when `snapshots`
    // was recorded. Pages allocated after that point were
    // created by the clipped subtree itself, so the injection
    // pass wraps their ENTIRE fragment list in the envelope
    // (the old snapshot-only loop left them without a
    // `ClipBegin`, painting hidden content unclipped).
    snap_pages: usize,
    // (page_idx, snapshot_length) — the position to insert
    // ClipBegin on each page. clip_y is per-page (taken from
    // `locate(shifted_y, ...)` at the page).
    snapshots: Vec<(usize, usize, f32)>,
    // The group the container's own paint belongs to (named by the box
    // that opened it): the clip wraps its children, which paint in that
    // scope (or are invoked from it), so the marker pair goes there. See
    // `insert_envelope`.
    owner: Option<BoxId>,
    // The padding-edge radii, inset from the container's border radius.
    // CSS Backgrounds 3 §5.3: an `overflow` clip follows the
    // rounded corners, so a rounded container emits
    // `ClipBeginInset … ClipPathEnd` instead of the plain rect.
    // `None` for containers without rounded outer corners keeps the rect envelope.
    radii: Option<BorderRadii>,
}
// The begin / end marker pair for one page of an `overflow: hidden`
// envelope: the plain rect, or the rounded one when the container
// has rounded corners.
fn overflow_clip_markers(clip: &PendingClip, clip_y: f32) -> (Fragment, Fragment) {
    match clip.radii {
        Some(radii) => (
            Fragment::ClipBeginInset {
                x: clip.clip_x,
                y: clip_y,
                w: clip.clip_w,
                h: clip.clip_h,
                radii: Some(radii),
            },
            Fragment::ClipPathEnd,
        ),
        None => (
            Fragment::ClipBegin {
                x: clip.clip_x,
                y: clip_y,
                w: clip.clip_w,
                h: clip.clip_h,
            },
            Fragment::ClipEnd,
        ),
    }
}
// Paint a replaced element's image fragment, wrapped in its rounded
// content-edge clip when it has one (see `replaced_content_clip`).
fn push_replaced_content(
    rounded: Option<(f32, f32, f32, f32, BorderRadii)>,
    image: Fragment,
    push: &mut dyn FnMut(Fragment),
) {
    let Some((x, y, w, h, radii)) = rounded else {
        push(image);
        return;
    };
    push(Fragment::ClipBeginInset {
        x,
        y,
        w,
        h,
        radii: Some(radii),
    });
    push(image);
    push(Fragment::ClipPathEnd);
}
// Issue 196 + 363 — inject one `ClipBegin … ClipEnd` envelope per
// page touched by a closed `overflow: hidden` container. Shared by
// the in-loop pop (first non-descendant box) and the end-of-doc
// flush. Two phases:
//   1. pages with a recorded snapshot get `ClipBegin` at the
//      snapshot index (walked in reverse-page order so lower-page
//      insertions don't shift indices not yet visited);
//   2. (Issue 363) pages allocated AFTER the snapshot — by the
//      container's own overflowing lines or by descendants — get
//      the envelope around their whole fragment list: everything
//      on them was pushed by the clipped subtree. Empty pages
//      (slot-ensured, nothing painted) are skipped.
fn inject_pending_clip(
    pf: &mut [Vec<Fragment>],
    po: &mut [Vec<Option<BoxId>>],
    mut clip: PendingClip,
    content_height: f32,
    margins: Margins,
) {
    let mut snapshots = std::mem::take(&mut clip.snapshots);
    snapshots.sort_by_key(|(p, _, _)| std::cmp::Reverse(*p));
    for (page_idx, snap, clip_y) in snapshots {
        if page_idx >= pf.len() || snap > pf[page_idx].len() {
            continue;
        }
        let (begin, end) = overflow_clip_markers(&clip, clip_y);
        insert_envelope(pf, po, page_idx, snap, clip.owner, begin, end);
    }
    for page_idx in clip.snap_pages..pf.len() {
        if pf[page_idx].is_empty() {
            continue;
        }
        let clip_y = clip.top_strip - page_idx as f32 * content_height + margins.top;
        let (begin, end) = overflow_clip_markers(&clip, clip_y);
        insert_envelope(pf, po, page_idx, 0, clip.owner, begin, end);
    }
}

/// `filter: blur()` σ in points for a filter list: independent Gaussians
/// compose into one with the variances added, so `blur(a) blur(b)` is
/// σ = √(a² + b²). Other filter functions are not drawn (yet) and add
/// nothing. Held to [`FILTER_BLUR_SIGMA_MAX`]; `0.0` for none.
fn filter_blur_sigma(filter: &otisk_style::css::property::FilterValue) -> f32 {
    let var: f32 = filter
        .functions
        .iter()
        .filter_map(|f| match f {
            otisk_style::css::property::FilterFunction::Blur(s) if s.is_finite() && *s > 0.0 => {
                Some(s * s)
            }
            _ => None,
        })
        .sum();
    var.sqrt().min(FILTER_BLUR_SIGMA_MAX)
}

/// Largest `filter: blur()` σ, in points: far past any visible effect
/// (the content is a uniform haze long before), small enough that the
/// halo's geometry stays in range.
const FILTER_BLUR_SIGMA_MAX: f32 = 1000.0;

/// What a box that opens a transparency group asks for. Recorded once,
/// when the walk reaches the box; turned into one [`BlendGroup`] on each
/// page the box's group has fragments on by [`materialise_page_groups`].
struct GroupSpec {
    mode: BlendMode,
    // CSS `opacity`, `1.0` when the group only blends or masks.
    alpha: f32,
    // The enclosing group's box, `None` for the page's own stream.
    parent: Option<BoxId>,
    mask: Option<GroupMask>,
    // `filter: blur()` σ in points, `0.0` for none.
    blur_sigma: f32,
}

/// A group's CSS mask: resolved on the box's own page when the walk met
/// it, and resolved again for any other page the group lands on, because
/// the mask's rects are in that page's frame.
struct GroupMask {
    place: GroupMaskPlace,
    first_page: usize,
    first: SoftMask,
}

/// Where a masked box sits, in the terms `mask::resolve_soft_mask` takes.
#[derive(Clone, Copy)]
struct GroupMaskPlace {
    padding: otisk_style::computed::style::Edges,
    margin: otisk_style::computed::style::Edges,
    x: f32,
    // The box's top in content-strip y; placed on a page as `locate` does.
    y_strip: f32,
    w: f32,
    h: f32,
}

impl GroupMaskPlace {
    fn resolve(
        &self,
        style: &otisk_style::computed::style::ComputedStyle,
        arena: &BoxArena,
        page_idx: usize,
        content_height: f32,
        margins: Margins,
        page_size: PageSize,
    ) -> Option<SoftMask> {
        let page_y = self.y_strip - page_idx as f32 * content_height + margins.top;
        mask::resolve_soft_mask(
            style,
            arena,
            self.padding,
            self.margin,
            self.x,
            page_y,
            self.w,
            self.h,
            page_size.width(),
            page_size.height(),
        )
    }
}

/// One page's fragment owners, groups and soft masks, as `Page` holds them.
type PageGroups = (Vec<Option<BlendGroupId>>, Vec<BlendGroup>, Vec<SoftMask>);

/// Turn one page's owners (the box whose group each fragment paints in)
/// into that page's `BlendGroupId`s, allocating a [`BlendGroup`] for every
/// group with something on the page, its enclosing groups first.
///
/// A box whose paint runs over a page break so gets a group on each page,
/// with its alpha, blend mode and mask; before, the group lived on the
/// page the box started on only, and its contents on later pages painted
/// outside it (or in an unrelated group with the same index there).
/// `mask_on(box, page)` resolves a mask for a page other than the one
/// the walk resolved it on. Bounding boxes are left empty for
/// [`group_bboxes`].
fn materialise_page_groups(
    page_idx: usize,
    owners: &[Option<BoxId>],
    specs: &BTreeMap<BoxId, GroupSpec>,
    mask_on: &dyn Fn(BoxId, usize) -> Option<SoftMask>,
) -> PageGroups {
    fn allocate(
        b: BoxId,
        page_idx: usize,
        specs: &BTreeMap<BoxId, GroupSpec>,
        mask_on: &dyn Fn(BoxId, usize) -> Option<SoftMask>,
        ids: &mut BTreeMap<BoxId, BlendGroupId>,
        groups: &mut Vec<BlendGroup>,
        masks: &mut Vec<SoftMask>,
    ) -> Option<BlendGroupId> {
        if let Some(&id) = ids.get(&b) {
            return Some(id);
        }
        let spec = specs.get(&b)?;
        let parent = spec
            .parent
            .and_then(|p| allocate(p, page_idx, specs, mask_on, ids, groups, masks));
        let mask = spec.mask.as_ref().and_then(|m| {
            let resolved = if m.first_page == page_idx {
                Some(m.first.clone())
            } else {
                mask_on(b, page_idx)
            }?;
            masks.push(resolved);
            Some(SoftMaskId(masks.len() - 1))
        });
        let id = BlendGroupId(groups.len());
        groups.push(BlendGroup {
            id,
            mode: spec.mode,
            mask,
            alpha: spec.alpha,
            parent,
            bbox_x: 0.0,
            bbox_y: 0.0,
            bbox_w: 0.0,
            bbox_h: 0.0,
            blur_sigma: spec.blur_sigma,
        });
        ids.insert(b, id);
        Some(id)
    }
    let mut ids: BTreeMap<BoxId, BlendGroupId> = BTreeMap::new();
    let mut groups: Vec<BlendGroup> = Vec::new();
    let mut masks: Vec<SoftMask> = Vec::new();
    let resolved = owners
        .iter()
        .map(|owner| {
            owner.and_then(|b| {
                allocate(
                    b,
                    page_idx,
                    specs,
                    mask_on,
                    &mut ids,
                    &mut groups,
                    &mut masks,
                )
            })
        })
        .collect();
    (resolved, groups, masks)
}

/// Measure every group's box: the union of what it paints, after the
/// transforms inside its stream, and of its child groups.
///
/// The PDF clips a form XObject to its `/BBox` (the preview clips its
/// layer the same way), so the box has to hold all of it: a translated
/// child of a `mix-blend-mode` element, or an `opacity` element with no
/// paint of its own around a child that has one, would otherwise vanish.
/// This walks the page as the PDF emitter does (a `q` per `*Begin`, a `Q`
/// per `*End`, one stream per group, each starting at identity, fragments
/// routed by owner) and unions each fragment's transformed bounds into its
/// group's box, then each child group's box, under the transform where the
/// child is entered, into its parent's.
fn group_bboxes(page: &mut Page) {
    const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let n = page.blend_groups.len();
    if n == 0 {
        return;
    }
    let page_h = page.size.height();
    // `m` then `n` in PDF's row-vector convention.
    let concat = |m: [f32; 6], k: [f32; 6]| -> [f32; 6] {
        [
            m[0] * k[0] + m[1] * k[2],
            m[0] * k[1] + m[1] * k[3],
            m[2] * k[0] + m[3] * k[2],
            m[2] * k[1] + m[3] * k[3],
            m[4] * k[0] + m[5] * k[2] + k[4],
            m[4] * k[1] + m[5] * k[3] + k[5],
        ]
    };
    // An engine y-down rect under PDF matrix `m`, back in engine y-down.
    let map_rect = |(x, y, w, h): (f32, f32, f32, f32), m: [f32; 6]| {
        let (y0, y1) = (page_h - y - h, page_h - y);
        let pts = [(x, y0), (x + w, y0), (x, y1), (x + w, y1)]
            .map(|(px, py)| (m[0] * px + m[2] * py + m[4], m[1] * px + m[3] * py + m[5]));
        let min_x = pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let max_x = pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
        let min_y = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let max_y = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        (min_x, page_h - max_y, max_x - min_x, max_y - min_y)
    };
    let union = |g: &mut BlendGroup, (x, y, w, h): (f32, f32, f32, f32)| {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return;
        }
        if g.bbox_w <= 0.0 && g.bbox_h <= 0.0 {
            (g.bbox_x, g.bbox_y, g.bbox_w, g.bbox_h) = (x, y, w.max(0.0), h.max(0.0));
            return;
        }
        let x0 = g.bbox_x.min(x);
        let y0 = g.bbox_y.min(y);
        let x1 = (g.bbox_x + g.bbox_w).max(x + w);
        let y1 = (g.bbox_y + g.bbox_h).max(y + h);
        (g.bbox_x, g.bbox_y, g.bbox_w, g.bbox_h) = (x0, y0, x1 - x0, y1 - y0);
    };
    let mut stacks: Vec<Vec<[f32; 6]>> = vec![vec![IDENTITY]; n + 1];
    let mut entered_under: Vec<Option<[f32; 6]>> = vec![None; n];
    let mut path: Vec<usize> = Vec::new();
    for i in 0..page.fragments.len() {
        path.clear();
        let mut cursor = page.fragment_blend_owners.get(i).copied().flatten();
        while let Some(id) = cursor {
            if id.0 >= n || path.contains(&id.0) {
                break;
            }
            path.push(id.0);
            cursor = page.blend_groups[id.0].parent;
        }
        path.reverse();
        for (depth, &gid) in path.iter().enumerate() {
            if entered_under[gid].is_none() {
                let parent_scope = if depth == 0 { 0 } else { path[depth - 1] + 1 };
                entered_under[gid] = stacks[parent_scope].last().copied();
            }
        }
        let scope = path.last().map_or(0, |g| g + 1);
        let top = *stacks[scope].last().unwrap_or(&IDENTITY);
        match &page.fragments[i] {
            Fragment::TransformBegin { matrix } => stacks[scope].push(concat(*matrix, top)),
            Fragment::ClipBegin { .. }
            | Fragment::ClipBeginInset { .. }
            | Fragment::ClipBeginPolygon { .. }
            | Fragment::OpacityBegin { .. } => stacks[scope].push(top),
            Fragment::TransformEnd
            | Fragment::ClipEnd
            | Fragment::ClipPathEnd
            | Fragment::OpacityEnd
                if stacks[scope].len() > 1 =>
            {
                stacks[scope].pop();
            }
            frag => {
                if let (Some(&gid), Some(rect)) =
                    (path.last(), paint_order::fragment_paint_bbox(frag))
                {
                    let mapped = if top == IDENTITY {
                        rect
                    } else {
                        map_rect(rect, top)
                    };
                    union(&mut page.blend_groups[gid], mapped);
                }
            }
        }
    }
    // Children were allocated after their parents, so walking ids
    // downwards folds each grandchild in before its parent is read.
    for gid in (0..n).rev() {
        // A `filter: blur()` group's box, complete now, grows by its
        // blur's reach (3σ) so the halo is not clipped, before it is
        // folded into its parent's.
        let g = &mut page.blend_groups[gid];
        if g.blur_sigma > 0.0 && (g.bbox_w > 0.0 || g.bbox_h > 0.0) {
            let reach = 3.0 * g.blur_sigma;
            g.bbox_x -= reach;
            g.bbox_y -= reach;
            g.bbox_w += 2.0 * reach;
            g.bbox_h += 2.0 * reach;
        }
        let (Some(parent), Some(under)) = (page.blend_groups[gid].parent, entered_under[gid])
        else {
            continue;
        };
        if parent.0 >= n {
            continue;
        }
        let g = page.blend_groups[gid];
        if g.bbox_w <= 0.0 && g.bbox_h <= 0.0 {
            continue;
        }
        let rect = (g.bbox_x, g.bbox_y, g.bbox_w, g.bbox_h);
        let mapped = if under == IDENTITY {
            rect
        } else {
            map_rect(rect, under)
        };
        union(&mut page.blend_groups[parent.0], mapped);
    }
}

/// Wrap `pf[page_idx][at..]` in `begin` … `end`, keeping the page's owner
/// list (`fragment_blend_owners`) in step.
///
/// The PDF emitter routes every fragment to a blend group's stream by its
/// owner, so a marker inserted without one shifts every later fragment
/// into its neighbour's group: a clipped box followed by a
/// `mix-blend-mode` element lost everything after the clip that way. Both
/// markers take `owner`, the scope of the box the envelope belongs to
/// (recorded when it was queued), so its `q` and its `Q` land in the
/// stream its contents paint in, not in a child group that happens to
/// paint first.
fn insert_envelope(
    pf: &mut [Vec<Fragment>],
    po: &mut [Vec<Option<BoxId>>],
    page_idx: usize,
    at: usize,
    owner: Option<BoxId>,
    begin: Fragment,
    end: Fragment,
) {
    let aligned = po
        .get(page_idx)
        .is_some_and(|o| o.len() == pf[page_idx].len());
    pf[page_idx].insert(at, begin);
    pf[page_idx].push(end);
    if aligned {
        po[page_idx].insert(at, owner);
        po[page_idx].push(owner);
    }
}

/// Issue 343 — [`layout_document_with_links`] with an optional
/// intra-stage [`AssembleDeadline`] threaded from the pipeline's
/// `max_render_seconds` resource limit.
///
/// The deadline is checked at the head of the three bounded loops the
/// Prince 16 parity audit flagged as time-limit blind spots:
///
/// 1. the Issue 292 footnote-area reservation fixed-point passes,
/// 2. the per-page footnote assignment walk
///    (`assign_footnotes_to_pages` step 4), and
/// 3. the endnotes continuation-page loop (`emit_endnotes_section`).
///
/// `None` (or a deadline that never expires — every `wasm32` build, see
/// [`AssembleDeadline`]) makes this function behave byte-identically to
/// [`layout_document_with_links`]: the guards are cheap comparisons
/// with zero layout effect. An expired deadline aborts the assembly
/// deterministically with [`AssembleTimeout`], which the pipeline maps
/// onto the standard `max_render_seconds` resource-limit diagnostic.
///
/// # Errors
///
/// Returns [`AssembleTimeout`] when `deadline` expires inside one of
/// the three guarded loops.
#[allow(clippy::too_many_arguments)]
pub fn layout_document_with_links_and_deadline(
    arena: &BoxArena,
    page_size: PageSize,
    margins: Margins,
    font_provider: &dyn FontProvider,
    max_pages: u32,
    link_targets: &BTreeMap<BoxId, LinkTarget>,
    element_ids: &BTreeMap<BoxId, String>,
    heading_outline: &[otisk_box_tree::HeadingEntry],
    footnotes: &[otisk_box_tree::FootnoteEntry],
    endnotes: &[otisk_box_tree::EndnoteEntry],
    floats: &[otisk_box_tree::FloatEntry],
    page_rules: &[otisk_style::css::ParsedPageRule],
    endnotes_at_rule: Option<&otisk_style::css::ParsedEndnotesAtRule>,
    smart_quotes: bool,
    smart_dashes: bool,
    smart_numbers: bool,
    deadline: Option<&AssembleDeadline>,
) -> Result<Document, AssembleTimeout> {
    layout_document_probed(
        arena,
        page_size,
        margins,
        PageBase::unpinned(page_size, margins),
        font_provider,
        max_pages,
        link_targets,
        element_ids,
        heading_outline,
        footnotes,
        endnotes,
        floats,
        page_rules,
        endnotes_at_rule,
        smart_quotes,
        smart_dashes,
        smart_numbers,
        deadline,
        None,
    )
}

/// GH #174: [`layout_document_with_links_and_deadline`] that also fills a
/// [`LayoutProbe`] with the geometry it placed the probe's boxes at, for
/// the layout report. `None` is exactly the wrapper above.
///
/// `page_size` and `margins` shape the content strip; `page_base` is what
/// [`crate::apply_per_page_geometry`] will start from, so the flow can tell
/// how large each page and its bleed will be.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn layout_document_probed(
    arena: &BoxArena,
    page_size: PageSize,
    margins: Margins,
    page_base: PageBase,
    font_provider: &dyn FontProvider,
    max_pages: u32,
    link_targets: &BTreeMap<BoxId, LinkTarget>,
    element_ids: &BTreeMap<BoxId, String>,
    heading_outline: &[otisk_box_tree::HeadingEntry],
    footnotes: &[otisk_box_tree::FootnoteEntry],
    endnotes: &[otisk_box_tree::EndnoteEntry],
    floats: &[otisk_box_tree::FloatEntry],
    page_rules: &[otisk_style::css::ParsedPageRule],
    endnotes_at_rule: Option<&otisk_style::css::ParsedEndnotesAtRule>,
    // Issue 351 — opt-in ČSN smart-quote substitution from
    // `RenderOptions::smart_quotes`. `false` (the [`layout_document`]
    // wrapper + every pre-Issue-351 caller) keeps the inline measurer's
    // shaped glyphs byte-identical to the WASM-parity baseline.
    smart_quotes: bool,
    // Issue 352 — opt-in ČSN §C smart-dash + ellipsis substitution from
    // `RenderOptions::smart_dashes`. `false` (the [`layout_document`]
    // wrapper + every pre-Issue-352 caller) keeps the inline measurer's
    // shaped glyphs byte-identical to the WASM-parity baseline.
    smart_dashes: bool,
    // Issue 354 — opt-in ČSN thin-space thousands substitution from
    // `RenderOptions::smart_numbers`. `false` (the [`layout_document`]
    // wrapper + every pre-Issue-354 caller) keeps the inline measurer's
    // shaped glyphs byte-identical to the WASM-parity baseline.
    smart_numbers: bool,
    // Issue 343 — intra-stage `max_render_seconds` deadline; `None`
    // keeps the assembler infallible (every pre-343 caller).
    deadline: Option<&AssembleDeadline>,
    // GH #174: the layout report's sidecar; `None` records nothing.
    mut probe: Option<&mut LayoutProbe>,
) -> Result<Document, AssembleTimeout> {
    let content_width = page_size.width() - margins.left - margins.right;
    let content_height = page_size.height() - margins.top - margins.bottom;
    let max_pages = max_pages.max(1) as usize;
    if let Some(probe) = probe.as_deref_mut() {
        probe.begin(content_height, margins, max_pages);
    }

    // ---- 1. Layout once. The tree carries every box's y in a single
    //         very tall content strip; the page partition is a post-pass.
    //
    // Issue 53 — the measurer threads `link_targets` onto every shaped
    // glyph's `link_box` field so the page assembler can later group
    // glyphs into per-anchor link rectangles. An empty `link_targets`
    // map (every WASM-parity baseline fixture) short-circuits the
    // propagation walk and produces byte-identical glyphs.
    let mut measurer =
        EngineInlineMeasurer::with_link_targets(arena, font_provider, link_targets.clone())
            .with_smart_quotes(smart_quotes)
            .with_smart_dashes(smart_dashes)
            .with_smart_numbers(smart_numbers)
            .with_deadline(deadline.and_then(AssembleDeadline::layout_deadline));

    // ---- 1a. Issue 39 — table pre-pass.
    //
    // Resolve every `Box::Table { kind: Wrapper }` to a `(width,
    // height)` pair so the taffy bridge can emit the wrapper as a
    // block leaf with explicit dimensions. The pre-pass populates the
    // inline measurer's cache for every cell at page-width AND at the
    // resolved column widths — the emit walk later reads cell content
    // out of that cache without re-shaping.
    //
    // Non-table documents pay nothing — the pre-pass walks the arena
    // once and returns an empty vector.
    let table_layouts: Vec<TableLayout> =
        compute_table_layouts(arena, content_width, &mut measurer);
    check_measurer_deadline(&measurer, deadline)?;
    let mut table_sizes: BTreeMap<BoxId, (f32, f32)> = BTreeMap::new();
    for tl in &table_layouts {
        table_sizes.insert(tl.wrapper, (tl.width, tl.height));
    }
    let table_layout_for_wrapper: BTreeMap<BoxId, usize> = table_layouts
        .iter()
        .enumerate()
        .map(|(i, tl)| (tl.wrapper, i))
        .collect();
    // For each cell / caption / row, the index of the owning table
    // layout — built so the emit walk can locate the table layout
    // when iterating an arbitrary `BoxId` in `tree.boxes` order.
    let mut cell_to_table: BTreeMap<BoxId, usize> = BTreeMap::new();
    for (i, tl) in table_layouts.iter().enumerate() {
        for cell_id in tl.cells.keys() {
            cell_to_table.insert(*cell_id, i);
        }
        for row_id in tl.rows.keys() {
            cell_to_table.insert(*row_id, i);
        }
        if let Some(cap) = tl.caption {
            cell_to_table.insert(cap.caption_id, i);
        }
    }

    let mut tree = layout_with_table_sizes(arena, content_width, &table_sizes, &mut measurer);
    check_measurer_deadline(&measurer, deadline)?;

    // ---- 1a-2. Issue 37 multi-column post-pass. Walk every block in
    //         the laid-out tree and, for those with `column-count > 1`,
    //         re-shape the inline content at the per-column width and
    //         compute per-line column placements. The emit walk later
    //         re-routes lines via this map; non-multi-column blocks
    //         remain byte-identical to the Phase 2 single-column path
    //         (verified by the WASM parity SHA-256s for the 5 baseline
    //         fixtures).
    //
    // Issue 151 — re-ordered to run BEFORE `compute_float_placements`
    // so the float-anchor pass can consult the column geometry of any
    // multi-column ancestor of a float. A float declared inside a
    // `column-count: N` container anchors to its DECLARING column's
    // edge (CSS Multi-column §3.5) rather than to the container's
    // outer edge — see [`compute_float_placements`] for the column
    // lookup.
    let mut column_layouts: Vec<ColumnLayout> = compute_column_layouts(arena, &tree, &mut measurer);

    // Issue 359 — pin every auto-height multi-column container's strip
    // rect to the balanced (column-compacted) height the splitter just
    // resolved, and re-stack the flow below it. The taffy pass sized
    // each container as its UN-compacted single-column strip (N× the
    // painted extent), so every following sibling inherited a flow
    // position pages past the last painted column (the Prince 15
    // parity audit's probe 3c/3cc: three fully blank pages before the
    // `after` sibling). Runs BEFORE float placement / pagination so
    // every downstream consumer (float baselines, break heuristics,
    // footnote reservation, the emit walk) sees one consistent strip.
    // No-multicol documents return immediately (`column_layouts` is
    // empty) — the WASM-parity baseline keys off that byte-identical
    // fast path.
    apply_balanced_container_heights(arena, &mut tree, &column_layouts);

    // Issue 191 — build a `BoxId → (container_strip_y, y_in_container,
    // outer_width)` map so the per-box loop can override a spanner's
    // strip-y with its column-relocated position. The spanner's taffy
    // rect is its in-flow position (inside what used to be a column);
    // we move it to the container's content-box top + the splitter's
    // recorded `y_in_container` so the spanner paints across the full
    // container width between column batches.
    let spanner_overrides: BTreeMap<BoxId, (f32, f32, f32)> = {
        let mut m: BTreeMap<BoxId, (f32, f32, f32)> = BTreeMap::new();
        for cl in &column_layouts {
            let container_rect = match tree.boxes.get(&cl.container) {
                Some(r) => *r,
                None => continue,
            };
            for sp in &cl.spanners {
                m.insert(
                    sp.box_id,
                    (container_rect.y, sp.y_in_container, sp.outer_width),
                );
            }
        }
        m
    };

    // ---- 1b. Issue 57 — figure-float placement.
    //
    // After taffy lays out every block in normal flow, compute each
    // figure float's target rect against the containing-block's left
    // or right margin. The float's y-top is the bigger of (its taffy
    // y) and (the bottom of the previous same-side float in document
    // order) — CSS 2.1 §9.5.1.
    //
    // Issue 151 — `column_layouts` is consulted here: a float whose
    // nearest block ancestor is a multi-column container anchors to
    // the EDGE OF THE DECLARING COLUMN, not to the container's outer
    // edge. The declaring column is determined by source order
    // (Issue 151 Phase 7 scope: float as first / pre-content child
    // of the multi-column container → column 0; later floats fall
    // through to the column the next in-flow line would land in).
    //
    // Empty `floats` slice short-circuits the whole pass: no
    // placements, no exclusion zones, no per-line narrowing. The
    // WASM-parity baseline keys off this fast path.
    //
    // Issue 298 — pre-measure the shrink-to-fit width of every
    // `width: auto` float (CSS 2.1 §10.3.5). Taffy stretches a
    // `Box::Block` float to the full containing width; for a float
    // that's wrong (a float never fills its container) and for the
    // `::first-letter` drop cap it is catastrophic — the floated
    // single-glyph block then narrows the WHOLE measure and its
    // originating paragraph's lines never indent around the cap
    // (symptom A). We feed `compute_float_placements` a tight
    // border-box width (max-content extent + horizontal padding +
    // border) so the exclusion zone matches the float's real ink.
    // Floats with an explicit `width` are absent from the map and keep
    // taffy's resolved width verbatim — the gallery's figure floats
    // (all explicit-width) and the WASM-parity baseline are unchanged.
    // Issue 349 — the pre-measure now also consults BLOCK / TABLE
    // children (CSS 2.1 §10.3.5 "preferred width" covers all content,
    // not just inline runs): a `width: auto` float wrapping a table
    // previously kept taffy's stretched containing-block width, so the
    // float never shrank around the table and its exclusion zone
    // swallowed the whole measure. `float_block_pref_width` returns 0
    // for floats without block-level children, so the pure-inline
    // drop-cap path (and every pre-349 fixture) is byte-identical.
    // Floats whose width came from the new block/table path are
    // recorded in `float_block_shrink` — the emit walk clamps their
    // PAINTED border-box too (pre-349 nothing painted for this shape,
    // so no fixture depends on the stretched paint width).
    let mut float_block_shrink: std::collections::BTreeSet<BoxId> =
        std::collections::BTreeSet::new();
    let float_shrink_to_fit: BTreeMap<BoxId, f32> = {
        let mut m: BTreeMap<BoxId, f32> = BTreeMap::new();
        for entry in floats {
            let style = arena.get(entry.box_id).style();
            if !matches!(style.width, otisk_style::computed::style::SizeValue::Auto) {
                continue;
            }
            // A figure float wrapping a block-level `<img>` has no
            // inline content of its own; `max_content_width_for`
            // returns 0 for such blocks, so we only clamp floats that
            // actually carry inline text (the drop cap) or — Issue 349
            // — block/table children with a measurable preferred
            // width. The `> 0.0` guard leaves image-only auto floats
            // on taffy's width.
            let inline_w = measurer.max_content_width_for(entry.box_id);
            let block_w = otisk_layout::table::float_block_pref_width(
                arena,
                entry.box_id,
                content_width,
                &mut measurer,
            );
            let content_w = inline_w.max(block_w);
            if content_w > 0.0 {
                // Issue 357 — used (percent-resolved) padding.
                let padding = tree.used_padding(entry.box_id, style);
                let border_box = content_w
                    + padding.left
                    + padding.right
                    + style.border.left.width
                    + style.border.right.width;
                m.insert(entry.box_id, border_box);
                // Both measures count an inline-block, so a float that
                // holds nothing else has them equal, but for rounding.
                if block_w > 0.0 && block_w + 0.01 >= inline_w {
                    float_block_shrink.insert(entry.box_id);
                }
            }
        }
        m
    };
    // Issue 303 — drop-cap vertical alignment. A floated `::first-letter`
    // drop cap must align its CAP-HEIGHT (top of the uppercase glyph)
    // with the top of its paragraph's first body line — the standard
    // drop-cap convention Chrome produces — instead of riding the
    // float's CSS 2.1 §9.5.1 "non-float baseline" lift (which raises
    // the cap a few points above the first line). We compute a per-cap
    // PAINT offset `delta_y` here (the cap's float box keeps its
    // exclusion-zone role for line narrowing) so the cap glyph descends
    // to land its cap-height on the first line's cap-height.
    //
    // The offset is derived entirely from font metrics + the float's
    // own padding, so it is independent of the float's nf-baseline lift
    // (which `compute_float_placements` would otherwise bake into
    // `delta_y`). See `compute_float_placements` for how the value is
    // consumed. The map is empty for documents without any floated
    // `::first-letter` (every WASM-parity fixture), so the baseline
    // stays byte-identical.
    let drop_cap_paint_delta_y: BTreeMap<BoxId, f32> = {
        let mut m: BTreeMap<BoxId, f32> = BTreeMap::new();
        for entry in floats {
            if !entry.drop_cap {
                continue;
            }
            let style = arena.get(entry.box_id).style();
            // Cap glyph metrics from the cap's own cached inline layout.
            let Some(cap_inline) = measurer.cached_for_box(entry.box_id) else {
                continue;
            };
            let Some(cap_line0) = cap_inline.line_fragments.first() else {
                continue;
            };
            let Some(cap_g0) = cap_line0.glyphs.first() else {
                continue;
            };
            let cap_face = &font_provider.face(cap_g0.font_handle).face;
            let cap_upem = f32::from(cap_face.units_per_em());
            if cap_upem <= 0.0 {
                continue;
            }
            let cap_size = cap_g0.font_size_pt;
            let cap_ascent = f32::from(cap_face.ascender()) * cap_size / cap_upem;
            // Cap-height: prefer the OS/2 sCapHeight metric (top of an
            // unaccented uppercase glyph). Fall back to 0.7×ascent when
            // the face omits it (rare; matches the common
            // cap-height ≈ 0.7em heuristic).
            let cap_cap_height = cap_face
                .capital_height()
                .map(|c| f32::from(c) * cap_size / cap_upem)
                .unwrap_or(cap_ascent * 0.7);
            // The cap glyph's ink-top (cap-height line) measured down
            // from the float box's content-box top:
            //   content_inset_y + line.y_top + (ascent − cap_height)
            // Issue 357 — used (percent-resolved) padding.
            let content_inset_y =
                tree.used_padding(entry.box_id, style).top + style.border.top.width;
            let cap_top_within_box =
                content_inset_y + cap_line0.y_top + (cap_ascent - cap_cap_height);

            // Body first-line cap-height offset (down from the body
            // line-box top). The body line box top coincides with the
            // float's natural taffy `rect.y` (the float sits immediately
            // before the body text in normal flow), so aligning the cap
            // ink-top to the body's ink cap-top is equivalent to setting
            // the cap's PAINT `delta_y` to
            //   (body_ascent − body_cap_height) − cap_top_within_box.
            // We read the body metrics from the originating paragraph's
            // resolved style (the cap inherits its font from the
            // pseudo-element, NOT the body, so the body face must come
            // from the paragraph). `drop_cap_body_cap_offset` returns
            // `0.0` when the paragraph face can't be resolved, which
            // aligns the cap ink-top with the body line-box top instead.
            let body_delta = drop_cap_body_cap_offset(arena, &entry.box_id, font_provider);
            let delta_y = body_delta - cap_top_within_box;
            m.insert(entry.box_id, delta_y);
        }
        m
    };
    let (float_placements, exclusion_zones) = compute_float_placements(
        arena,
        &tree,
        floats,
        &column_layouts,
        &float_shrink_to_fit,
        &drop_cap_paint_delta_y,
    );

    // ---- 1c. Issue 153 — multi-column ↔ line-breaker coordination.
    //
    // For every multi-column container whose columns are intruded by an
    // in-column float (CSS Multi-column §3.5 — the float lives inside a
    // single declaring column under Issue 151), re-shape each affected
    // descendant inline-bearing block's lines with per-line target
    // widths derived from the float's y-band intersected with the
    // declaring column. Lines whose y-range overlaps the float wrap at
    // `column_width − float_intrusion`; lines outside resume at the
    // full `column_width`.
    //
    // Pre-Issue-153 the engine shaped every column at a uniform width
    // and clipped overflowing glyphs at emit time — visible as
    // truncated tail glyphs (e.g. "flo" instead of "float") at the
    // float's left edge (Phase 6 Issue 136.B, deferred to Phase 7
    // after the fix-part2 whole-block-narrow attempt broke column
    // text distribution). This pass keeps the column splitter's text-
    // distribution intact (each line still belongs to the column the
    // single-uniform-width pass assigned it to) but re-runs the K-P
    // shaping at the correct per-line target widths, so the line-
    // breaker selects break points that fit the narrowed edge.
    //
    // Empty `exclusion_zones` short-circuits the whole pass — the
    // WASM-parity baseline keys off this byte-identical fast path.
    if !exclusion_zones.is_empty() {
        reshape_columns_for_in_column_floats(
            arena,
            &tree,
            &measurer,
            &mut column_layouts,
            &exclusion_zones,
            &float_placements,
        );
    }
    // `BoxId → ColumnLayout index` for the descendant lookup the emit
    // walk performs. The container of a multi-column flow is a block
    // ancestor of every inline-bearing line we need to re-route.
    let container_for_block: BTreeMap<BoxId, usize> = {
        let mut m: BTreeMap<BoxId, usize> = BTreeMap::new();
        for (i, cl) in column_layouts.iter().enumerate() {
            // Every descendant inline block sits behind the column-width
            // override. We index by `inline_overrides` keys so the emit
            // walk can pick up blocks that produced zero lines (rare —
            // empty inline-only block — but the lookup still routes them
            // through the column-emit path so siblings line up).
            for b in cl.inline_overrides.keys() {
                m.insert(*b, i);
            }
        }
        m
    };

    // ---- 2. Compute per-block flow offsets.
    //
    // Walk every laid-out block in document order (i.e. BoxId order —
    // `box_tree::build`'s depth-first walk emits IDs in that order).
    // Each block records the running `flow_offset_y` that applies to
    // it; a `break-before: page` advances the offset *before* the box
    // is recorded, a `break-after: page` advances it *after* so the
    // next box in document order starts on a fresh page.
    //
    // The block-level implicit break checks whether the (offset-adjusted)
    // box would straddle a page boundary AND fits on a fresh page; if
    // both hold we push it forward by the gap between its current top
    // and the next page top. A box taller than `content_height` skips
    // the heuristic — line-by-line breaking will split it on the page
    // where layout placed it.
    //
    // Children inherit their parent block's offset by default; the
    // running offset only moves when a block declares an explicit
    // forced break (or the implicit "next page would fit" heuristic
    // fires). This is the simplest model that satisfies the Phase 2
    // spec — siblings later in document order automatically inherit
    // their predecessor's accumulated offset, so a forced break deep
    // in the tree propagates to every later sibling without an
    // additional pass.
    let mut block_order: Vec<BoxId> = Vec::new();
    collect_blocks_in_doc_order(arena, arena.root, &mut block_order);

    // Issue 298 — per-block extra height contributed by float narrowing.
    // A float-narrowed inline block renders TALLER than taffy measured
    // it (the narrowed lines pack less text, so the prose spills onto
    // more lines). Pre-298 nothing reserved that surplus, so the next
    // block rode up over the narrowed paragraph's tail (the opening
    // drop-cap paragraph overlapping "So she …" and the page-6 "New
    // Zealand …" text-over-text — symptom C). The pagination closure
    // adds the surplus to its running flow offset AFTER each affected
    // block so every later sibling drops below the real tail.
    //
    // The surplus must be measured against the FLOWED zones (so a block
    // sees exactly the floats the emit walk will narrow it with — which
    // depends on each float's flow offset). That is circular with
    // pagination, so we hold the per-block surplus in a `RefCell` the
    // closure reads, run a first pass (surplus empty), recompute the
    // surplus from that pass's offsets, and re-paginate. The surplus
    // shifts the float and the block it narrows by the SAME accumulated
    // offset, so their relative geometry — hence the surplus itself — is
    // stable across the re-pagination (a single corrective pass settles).
    // Empty for float-free documents, so the WASM-parity baseline keeps
    // its byte-identical pagination.
    let narrow_extra_cell: std::cell::RefCell<BTreeMap<BoxId, f32>> =
        std::cell::RefCell::new(BTreeMap::new());
    let compute_narrow_extras = |block_offsets: &BTreeMap<BoxId, f32>| -> BTreeMap<BoxId, f32> {
        if exclusion_zones.is_empty() {
            return BTreeMap::new();
        }
        // Flowed zones for THIS flow (each float's content-strip band +
        // its own flow offset) — identical to the frame the emit walk
        // narrows in.
        let flowed: Vec<FloatPlacement> = exclusion_zones
            .iter()
            .map(|z| {
                let off = block_offsets.get(&z.box_id).copied().unwrap_or(0.0);
                let mut zf = z.clone();
                zf.y_top += off;
                zf.y_bot += off;
                zf
            })
            .collect();
        let mut m: BTreeMap<BoxId, f32> = BTreeMap::new();
        for &b in &block_order {
            if float_placements.contains_key(&b) || container_for_block.contains_key(&b) {
                continue;
            }
            if !has_inline_children(arena, b) {
                continue;
            }
            let Some(rect) = tree.boxes.get(&b).copied() else {
                continue;
            };
            let off = block_offsets.get(&b).copied().unwrap_or(0.0);
            let Some(inline) = measurer.cached_for_box(b) else {
                continue;
            };
            // Block top in the SAME flowed frame as the zones.
            let extra = narrow_height_extra(
                b,
                rect.x,
                rect.w,
                rect.y + off,
                rect.h,
                inline,
                &flowed,
                &measurer,
            );
            if extra > 1e-3 {
                m.insert(b, extra);
            }
        }
        m
    };

    // Issue 195 part D — multi-column container outgoing shift.
    // After the column-span splitter resolves spanners + balanced
    // segments, the container's effective vertical extent
    // (`resolved_height`) may differ from the taffy-computed `rect.h`
    // (taffy laid out children sequentially without column knowledge).
    // We need every subsequent sibling block to shift by
    // `(resolved_height - rect.h)` so the gap closes / opens
    // correctly. We apply the shift LAZILY — recording it as a
    // pending value when we record the container's own offset, then
    // bumping `flow_offset_y` the first time we encounter a non-
    // descendant block. That keeps the container's own descendants
    // (paragraphs etc.) at their column-routed positions while
    // pulling outer flow up/down.
    let column_layout_by_container: BTreeMap<BoxId, usize> = column_layouts
        .iter()
        .enumerate()
        .map(|(i, cl)| (cl.container, i))
        .collect();
    // Issue 359 — every descendant of a multi-column container, mapped
    // to its container. The pagination loop below makes descendants
    // inherit the CONTAINER's flow offset verbatim and skip the
    // page-break bookkeeping: their taffy rects live in the
    // UN-balanced single-column strip (N× the painted extent), while
    // the emit re-routes their lines via `LinePlacement` against the
    // container's offset — running the implicit-break heuristics on
    // the phantom strip positions only accumulated spurious
    // `flow_offset_y` bumps that leaked to the first block AFTER the
    // container. Empty for documents without multi-column content
    // (the WASM-parity baseline keys off this byte-identical path).
    let mc_descendant_to_container: BTreeMap<BoxId, BoxId> = {
        let mut m: BTreeMap<BoxId, BoxId> = BTreeMap::new();
        fn stamp(arena: &BoxArena, id: BoxId, container: BoxId, out: &mut BTreeMap<BoxId, BoxId>) {
            if let Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } = arena.get(id)
            {
                for &c in children {
                    out.insert(c, container);
                    stamp(arena, c, container, out);
                }
            }
        }
        for cl in &column_layouts {
            stamp(arena, cl.container, cl.container, &mut m);
        }
        m
    };
    let ancestor_map_early = build_block_ancestor_map(arena, &tree);
    // Issue 490 — `position: absolute` subtrees and the box each was laid
    // out against. Empty for documents without absolute positioning.
    let out_of_flow = OutOfFlow::build(arena);

    // Named pages (CSS Paged Media 3 §3.2). Every in-flow block gets a
    // START and an END page value: its own `page: <name>`, or for `auto`
    // the start value of its first in-flow child and the end value of its
    // last one (its used value, the nearest named ancestor's, when it has
    // none). A forced break separates two in-flow SIBLINGS whose values
    // differ (the end of the first, the start of the next): never a parent
    // from its first child, so a padded `auto` wrapper around a named page
    // opens no page of its own. Empty when no box sets `page`, which keeps
    // the page flow below byte-identical for every other document.
    let page_values: BTreeMap<BoxId, (Option<String>, Option<String>)> = {
        use otisk_style::css::property::PageValue;
        let any_named = block_order
            .iter()
            .any(|b| matches!(arena.get(*b).style().page, PageValue::Named(_)));
        let mut values: BTreeMap<BoxId, (Option<String>, Option<String>)> = BTreeMap::new();
        if any_named {
            let in_flow = |b: BoxId| b != arena.root && out_of_flow.anchor(b).is_none();
            // Used values, top-down (block_order is document order: parents first).
            let mut used: BTreeMap<BoxId, Option<String>> = BTreeMap::new();
            for &b in &block_order {
                let value = match &arena.get(b).style().page {
                    PageValue::Named(name) => Some(name.clone()),
                    PageValue::Auto => {
                        let mut at = arena.parent(b);
                        let mut found = None;
                        while let Some(p) = at {
                            if let Some(v) = used.get(&p) {
                                found = v.clone();
                                break;
                            }
                            if let PageValue::Named(name) = &arena.get(p).style().page {
                                found = Some(name.clone());
                                break;
                            }
                            at = arena.parent(p);
                        }
                        found
                    }
                };
                used.insert(b, value);
            }
            // Start / end values, bottom-up.
            let mut children: BTreeMap<BoxId, Vec<BoxId>> = BTreeMap::new();
            for &b in &block_order {
                if !in_flow(b) {
                    continue;
                }
                if let Some(p) = arena.parent(b) {
                    children.entry(p).or_default().push(b);
                }
            }
            for &b in block_order.iter().rev() {
                let own = used.get(&b).cloned().flatten();
                let value = if matches!(arena.get(b).style().page, PageValue::Named(_)) {
                    (own.clone(), own)
                } else {
                    let kids = children.get(&b);
                    let start = kids
                        .and_then(|k| k.first())
                        .and_then(|c| values.get(c))
                        .map_or_else(|| own.clone(), |v| v.0.clone());
                    let end = kids
                        .and_then(|k| k.last())
                        .and_then(|c| values.get(c))
                        .map_or_else(|| own.clone(), |v| v.1.clone());
                    (start, end)
                };
                values.insert(b, value);
            }
        }
        values
    };
    // The previous in-flow sibling of every in-flow block (same parent).
    let previous_in_flow_sibling: BTreeMap<BoxId, BoxId> = {
        let mut previous: BTreeMap<BoxId, BoxId> = BTreeMap::new();
        if !page_values.is_empty() {
            let mut last_child: BTreeMap<BoxId, BoxId> = BTreeMap::new();
            for &b in &block_order {
                if b == arena.root || out_of_flow.anchor(b).is_some() {
                    continue;
                }
                if let Some(p) = arena.parent(b) {
                    if let Some(prev) = last_child.insert(p, b) {
                        previous.insert(b, prev);
                    }
                }
            }
        }
        previous
    };
    let mut pending_clips: Vec<PendingClip> = Vec::new();
    // Issue 229 — pending `clip-path` shape envelopes. Same lazy-
    // injection model as `pending_clips` but the boundary path is a
    // CSS basic-shape rather than a rectangular padding box. For
    // `inset()` we record the absolute rect + optional rounded-corner
    // radii (already resolved to BorderRadii); for `polygon()` we
    // record the points list pre-translated into absolute page
    // space. The per-page snapshot tuple is `(page_idx, snap, dy)`
    // where `dy` shifts each per-page emit's y onto the right page.
    enum PendingClipShape {
        Inset {
            x: f32,
            w: f32,
            h: f32,
            radii: Option<otisk_style::computed::style::BorderRadii>,
        },
        Polygon {
            // Box-local points (engine y-down, box-origin at 0,0).
            local_points: Vec<(f32, f32)>,
            fill_rule: otisk_style::css::property::FillRule,
            // Box width / height used for the per-page x/y translate.
            x: f32,
        },
    }
    struct PendingClipPath {
        box_id: BoxId,
        shape: PendingClipShape,
        // `(page_idx, snap, clip_y)` — `clip_y` is the page-relative
        // y of the box's top edge on that page.
        snapshots: Vec<(usize, usize, f32)>,
        // As `PendingClip::snap_pages`.
        snap_pages: usize,
        // Divided artwork only: the `clip_y` of page 0. The pages its
        // content opened after the snapshot get the shape too.
        top_strip: Option<f32>,
        // As `PendingClip::owner`.
        owner: Option<BoxId>,
    }
    let mut pending_clip_paths: Vec<PendingClipPath> = Vec::new();
    // CSS Transforms 1 §6: a `transform` applies to the element and its
    // whole subtree. `TransformBegin` goes in when the box's own paint is
    // done (at the snapshot taken before it, where the matrix is known);
    // `TransformEnd` waits here until the walk leaves the subtree, like
    // the other envelopes.
    struct PendingTransform {
        box_id: BoxId,
        // What the matrix is built from. Each page gets its own matrix:
        // the origin, in content-strip y, is placed on that page the way
        // `locate` places any strip y, so a box that runs onto the next
        // page turns about the same point there.
        list: otisk_style::css::property::TransformList,
        origin_x: f32,
        origin_y_strip: f32,
        box_w: f32,
        box_h: f32,
        page_h: f32,
        content_height: f32,
        margin_top: f32,
        // The group the box's *parent* paints into: the envelope belongs
        // to the scope that invokes the box's own group (if it has one), so
        // the group, its `/BBox` and its soft mask are all placed by the
        // transform.
        owner: Option<BoxId>,
        // Pages that received a `TransformBegin` when the box painted.
        wrapped: Vec<usize>,
        // `(page, index)`: pages that existed before the box but where it
        // had painted nothing yet. If the subtree painted there after
        // `index`, those fragments get an envelope from `index` when it
        // closes.
        deferred: Vec<(usize, usize)>,
        // `pages_fragments.len()` at that moment; pages from here on were
        // allocated by the subtree and are wrapped whole when it closes.
        page_count: usize,
    }
    impl PendingTransform {
        fn matrix_on(&self, page_idx: usize) -> [f32; 6] {
            let origin_y_on_page =
                self.origin_y_strip - page_idx as f32 * self.content_height + self.margin_top;
            compose_transform_matrix(
                &self.list,
                self.origin_x,
                self.page_h - origin_y_on_page,
                self.box_w,
                self.box_h,
            )
        }
    }
    let mut pending_transforms: Vec<PendingTransform> = Vec::new();
    // Which kind of envelope a pending entry is, in the order entries of
    // one box close: the clip (snapshot after the box's own paint) first,
    // the transform (outermost) last. See `close_envelopes`.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum EnvelopeKind {
        Clip,
        ClipPath,
        Transform,
    }
    fn inject_pending_clip_path(
        pf: &mut [Vec<Fragment>],
        po: &mut [Vec<Option<BoxId>>],
        cp: PendingClipPath,
        content_height: f32,
    ) {
        let mut snapshots = cp.snapshots;
        if let Some(top) = cp.top_strip {
            snapshots.extend(
                (cp.snap_pages..pf.len())
                    .filter(|page| !pf[*page].is_empty())
                    .map(|page| (page, 0, top - page as f32 * content_height)),
            );
        }
        snapshots.sort_by_key(|(p, _, _)| std::cmp::Reverse(*p));
        for (page_idx, snap, clip_y) in snapshots {
            if page_idx >= pf.len() || snap > pf[page_idx].len() {
                continue;
            }
            let begin_fragment = match &cp.shape {
                PendingClipShape::Inset { x, w, h, radii } => Fragment::ClipBeginInset {
                    x: *x,
                    y: clip_y,
                    w: *w,
                    h: *h,
                    radii: *radii,
                },
                PendingClipShape::Polygon {
                    local_points,
                    fill_rule,
                    x,
                } => {
                    let translated: Vec<(f32, f32)> = local_points
                        .iter()
                        .map(|(px, py)| (px + x, py + clip_y))
                        .collect();
                    Fragment::ClipBeginPolygon {
                        points: translated,
                        fill_rule: *fill_rule,
                    }
                }
            };
            insert_envelope(
                pf,
                po,
                page_idx,
                snap,
                cp.owner,
                begin_fragment,
                Fragment::ClipPathEnd,
            );
        }
    }
    // Close a transform envelope: `TransformEnd` on every page that got a
    // `TransformBegin`, and the whole of each page the subtree allocated
    // afterwards wrapped in its own pair. A `TransformBegin` still last on
    // its page wraps nothing and is dropped rather than closed.
    //
    // Each marker also goes into the page's owner list, at its index, when
    // that list is in step with the fragments: the PDF emitter routes a
    // fragment to a blend group's stream by its owner, and a `q cm` / `Q`
    // pair split across two streams would leave both unbalanced.
    fn inject_pending_transform(
        pf: &mut [Vec<Fragment>],
        po: &mut [Vec<Option<BoxId>>],
        t: &PendingTransform,
    ) {
        fn close(
            pf: &mut [Vec<Fragment>],
            po: &mut [Vec<Option<BoxId>>],
            page_idx: usize,
            owner: Option<BoxId>,
        ) {
            let aligned = po
                .get(page_idx)
                .is_some_and(|o| o.len() == pf[page_idx].len());
            if matches!(pf[page_idx].last(), Some(Fragment::TransformBegin { .. })) {
                pf[page_idx].pop();
                if aligned {
                    po[page_idx].pop();
                }
                return;
            }
            pf[page_idx].push(Fragment::TransformEnd);
            if aligned {
                po[page_idx].push(owner);
            }
        }
        for &page_idx in &t.wrapped {
            if page_idx < pf.len() {
                close(pf, po, page_idx, t.owner);
            }
        }
        for &(page_idx, at) in &t.deferred {
            if page_idx >= pf.len() || pf[page_idx].len() <= at {
                continue;
            }
            insert_envelope(
                pf,
                po,
                page_idx,
                at,
                t.owner,
                Fragment::TransformBegin {
                    matrix: t.matrix_on(page_idx),
                },
                Fragment::TransformEnd,
            );
        }
        for page_idx in t.page_count..pf.len() {
            if pf[page_idx].is_empty() {
                continue;
            }
            let aligned = po
                .get(page_idx)
                .is_some_and(|o| o.len() == pf[page_idx].len());
            pf[page_idx].insert(
                0,
                Fragment::TransformBegin {
                    matrix: t.matrix_on(page_idx),
                },
            );
            if aligned {
                po[page_idx].insert(0, t.owner);
            }
            close(pf, po, page_idx, t.owner);
        }
    }
    // Close every pending envelope whose box `closable` says the walk has
    // left, innermost first across all three kinds.
    //
    // The order matters for the `*Begin` markers only (the `*End`s all
    // land together at the page tail, where their order changes nothing):
    // each `*Begin` is inserted at an index recorded earlier, and an
    // insertion shifts everything after it. Inserting innermost first
    // (latest box in document order, and within one box the latest
    // snapshot first) means every insertion lands at or before the ones
    // already made, so no recorded index goes stale and the envelopes
    // nest.
    #[allow(clippy::too_many_arguments)]
    fn close_envelopes(
        clips: &mut Vec<PendingClip>,
        clip_paths: &mut Vec<PendingClipPath>,
        transforms: &mut Vec<PendingTransform>,
        seq_of: &BTreeMap<BoxId, usize>,
        closable: &dyn Fn(BoxId) -> bool,
        pf: &mut [Vec<Fragment>],
        po: &mut [Vec<Option<BoxId>>],
        content_height: f32,
        margins: Margins,
    ) {
        loop {
            let mut best: Option<(usize, EnvelopeKind)> = None;
            let tops = [
                (clips.last().map(|c| c.box_id), EnvelopeKind::Clip),
                (clip_paths.last().map(|c| c.box_id), EnvelopeKind::ClipPath),
                (transforms.last().map(|t| t.box_id), EnvelopeKind::Transform),
            ];
            for (box_id, kind) in tops {
                let Some(box_id) = box_id.filter(|&b| closable(b)) else {
                    continue;
                };
                let seq = seq_of.get(&box_id).copied().unwrap_or(0);
                let better = match best {
                    None => true,
                    Some((s, k)) => seq > s || (seq == s && kind < k),
                };
                if better {
                    best = Some((seq, kind));
                }
            }
            let Some((_, kind)) = best else {
                break;
            };
            match kind {
                EnvelopeKind::Clip => {
                    if let Some(clip) = clips.pop() {
                        inject_pending_clip(pf, po, clip, content_height, margins);
                    }
                }
                EnvelopeKind::ClipPath => {
                    if let Some(cp) = clip_paths.pop() {
                        inject_pending_clip_path(pf, po, cp, content_height);
                    }
                }
                EnvelopeKind::Transform => {
                    if let Some(t) = transforms.pop() {
                        inject_pending_transform(pf, po, &t);
                    }
                }
            }
        }
    }

    // Issue 195 part D + 196 — true parent map (box → direct parent)
    // for the descendant check. `ancestor_map_early` maps each block
    // to ITSELF (the nearest block ancestor including self) which
    // doesn't let us walk up the tree, so we build a real
    // BoxId → Option<BoxId> parent map from the arena's children
    // relationships.
    let parent_map: BTreeMap<BoxId, BoxId> = {
        let mut m: BTreeMap<BoxId, BoxId> = BTreeMap::new();
        fn walk(
            arena: &BoxArena,
            id: BoxId,
            parent: Option<BoxId>,
            out: &mut BTreeMap<BoxId, BoxId>,
        ) {
            if let Some(p) = parent {
                out.insert(id, p);
            }
            match arena.get(id) {
                Box::Block { children, .. }
                | Box::Inline { children, .. }
                | Box::Flex { children, .. }
                | Box::Table { children, .. } => {
                    for &c in children {
                        walk(arena, c, Some(id), out);
                    }
                }
                _ => {}
            }
        }
        walk(arena, arena.root, None, &mut m);
        m
    };

    let is_descendant_of = |descendant: BoxId, ancestor: BoxId| -> bool {
        if descendant == ancestor {
            return true;
        }
        let mut cur = descendant;
        for _ in 0..1024 {
            match parent_map.get(&cur).copied() {
                Some(p) if p == ancestor => return true,
                Some(p) => cur = p,
                None => return false,
            }
        }
        false
    };

    // Issue 57 — figure-float reclaim. Taffy lays out a `float: left|right`
    // element as a normal block, which reserves vertical space for it in
    // the flow. Spec semantics: the float is REMOVED from normal flow, so
    // subsequent siblings must reclaim that vertical space (and then the
    // inline pipeline narrows their lines around the float's exclusion
    // zone). We snap the FIRST non-float-descendant block that follows a
    // top-level float in document order back to the float's taffy y;
    // every later block in the same flow inherits that adjusted
    // `flow_offset_y` and shifts up accordingly. Float descendants
    // short-circuit the loop and inherit the float's offset verbatim
    // (the float's break-* rules don't propagate into normal flow).
    //
    // Empty `floats` slice short-circuits the bookkeeping (the
    // WASM-parity baseline keys off this byte-identical fast path).
    let float_top_set: std::collections::BTreeSet<BoxId> =
        floats.iter().map(|e| e.box_id).collect();
    // Issue 298 — the float's PLACED content-strip top (`target_y` from
    // `compute_float_placements`, after the CSS 2.1 §9.5.1 same-side
    // stacking + non-float-baseline lift). The float reclaim below snaps
    // the following in-flow block to this y (not the float's raw taffy
    // y): taffy stacks a float below the preceding block's UN-reclaimed
    // height, so when an earlier float (e.g. the drop cap inside the
    // opening paragraph) was itself reclaimed, the next float's taffy y
    // sits too low and the paragraph beside it starts partway down the
    // float — leaving the float's top unwrapped and its lower half
    // overlapped by text (the page-4 `fig-right` Alice engraving). Empty
    // for float-free documents (the WASM-parity baseline never reads it).
    let float_placed_top: BTreeMap<BoxId, f32> = floats
        .iter()
        .filter_map(|e| float_placements.get(&e.box_id).map(|p| (e.box_id, p.y_top)))
        .collect();
    // Issue 334 — the float's PLACED content-strip bottom. A block that
    // itself establishes a BFC may not overlap floats (CSS 2.1 §9.5);
    // the anchor consumption below positions such a block at the
    // pending float sequence's bottom band instead of the float top.
    let float_placed_bot: BTreeMap<BoxId, f32> = floats
        .iter()
        .filter_map(|e| float_placements.get(&e.box_id).map(|p| (e.box_id, p.y_bot)))
        .collect();
    // Issue 334 — each top-level float's nearest BFC-establishing
    // ancestor (CSS 2.1 §9.4.1, via the Issue 333 shared predicate),
    // excluding the synthetic root. A float's reclaim anchor must NOT
    // leak across this boundary: an `overflow: hidden` wrapper contains
    // its floats (and, post-Issue-333, its auto height covers them), so
    // a block following the WRAPPER positions against the wrapper's
    // bottom — never against the float's top inside it. Floats without
    // a BFC ancestor (the common body-level figure float) carry no
    // entry and keep the document-wide anchor reach.
    let float_bfc_scope: BTreeMap<BoxId, BoxId> = floats
        .iter()
        .filter_map(|e| {
            let mut cur = parent_map.get(&e.box_id).copied();
            while let Some(pid) = cur {
                if pid == arena.root {
                    return None;
                }
                if otisk_layout::bfc::establishes_bfc(arena, pid) {
                    return Some((e.box_id, pid));
                }
                cur = parent_map.get(&pid).copied();
            }
            None
        })
        .collect();
    let float_top_ancestor: BTreeMap<BoxId, BoxId> = if float_top_set.is_empty() {
        BTreeMap::new()
    } else {
        let mut m: BTreeMap<BoxId, BoxId> = BTreeMap::new();
        stamp_float_top_ancestor(arena, arena.root, None, &float_top_set, &mut m);
        m
    };
    // Issue 292.A — set of blocks that contain at least one other block
    // (in `block_order`) as a descendant, i.e. "splittable containers"
    // such as a `<section>` wrapping `<h2>` + `<p>` children. The
    // footnote-area reservation break (below) must NOT bounce such a
    // container wholesale onto the next page: doing so drags its entire
    // subtree across the page boundary even when only its last child
    // overlaps the reserved band, leaving a large gap (the Issue 292
    // over-eager whole-section move). Instead we skip the container and
    // let the specific child block whose box overlaps the band bounce on
    // its own — splitting the container at a child boundary, exactly as
    // CSS `break-inside: auto` permits. Leaf content blocks (paragraphs,
    // headings) are absent from this set and still bounce normally.
    //
    // The regular implicit page-boundary break (the pre-Issue-292 path)
    // is intentionally left alone — it keeps a fitting block together,
    // which is the established behaviour the goldens bake in.
    let block_container_set: std::collections::BTreeSet<BoxId> = {
        let mut s = std::collections::BTreeSet::new();
        for &b in &block_order {
            let mut cur = b;
            // Mark every block ancestor of `b` (walk the parent chain,
            // recording ancestors that are themselves blocks).
            for _ in 0..1024 {
                match parent_map.get(&cur).copied() {
                    Some(p) => {
                        if matches!(
                            arena.get(p),
                            Box::Block { .. }
                                | Box::Flex { .. }
                                | Box::Table {
                                    kind: TableKind::Wrapper,
                                    ..
                                }
                        ) {
                            s.insert(p);
                        }
                        cur = p;
                    }
                    None => break,
                }
            }
        }
        s
    };

    // Issue 315 — keep-with-next ("keep heading with next"). A block that
    // declares `break-after: avoid` (the UA default for `h1`–`h6`, CSS
    // Fragmentation 3 §5.1), OR whose following in-flow block declares
    // `break-before: avoid`, must NOT be the last in-flow box at a
    // page/column bottom while that following block starts on the next
    // fragment — the heading would be stranded alone. We precompute, for
    // every block, the BoxId of the next in-flow content block in
    // document order (the block whose top establishes the position the
    // following content lands at) and whether keep-with-next applies
    // across that boundary. The pagination loop then bounces such a
    // heading to the next fragment when its body would otherwise start a
    // page later than the heading.
    //
    // "Next in-flow content block" = the next block in `block_order` that
    // is neither the heading's own descendant (a heading's own subtree
    // moves with it) nor a top-level float (out of normal flow). We only
    // care about LEAF headings (a heading is content, not a splittable
    // container); container blocks split at child boundaries and never
    // strand. Empty when no block in the document carries an `Avoid`
    // break on either edge — every WASM-parity / golden fixture without a
    // heading-keep then keeps the established flow byte-identical.
    let keep_with_next: std::collections::BTreeSet<BoxId> = {
        let mut s = std::collections::BTreeSet::new();
        // index in block_order → next in-flow non-descendant block.
        for (i, &b) in block_order.iter().enumerate() {
            // A splittable container is not a heading-style leaf; skip.
            if block_container_set.contains(&b) {
                continue;
            }
            // Floated boxes are out of flow.
            if float_top_set.contains(&b) {
                continue;
            }
            // Find the next in-flow content block after `b`.
            let next = block_order[i + 1..].iter().copied().find(|&nb| {
                !is_descendant_of(nb, b)
                    && !float_top_set.contains(&nb)
                    // The next box must itself establish a flow position
                    // (have a laid-out rect). Containers are fine here —
                    // their top is where the following content begins.
                    && tree.boxes.contains_key(&nb)
            });
            let Some(next) = next else { continue };
            let b_style = arena.get(b).style();
            let next_style = arena.get(next).style();
            // Issue 356 — shared predicate with the column splitter's
            // keep-with-next marking, so the two frames can't diverge.
            if otisk_layout::multi_column::keep_with_next_between(b_style, next_style) {
                s.insert(b);
            }
        }
        s
    };
    // Map each keep-with-next block to its following in-flow block, so the
    // pagination loop can read the follower's natural top without
    // re-scanning. Built only for the blocks in `keep_with_next`.
    let keep_with_next_follower: BTreeMap<BoxId, BoxId> = {
        let mut m = BTreeMap::new();
        for (i, &b) in block_order.iter().enumerate() {
            if !keep_with_next.contains(&b) {
                continue;
            }
            if let Some(next) = block_order[i + 1..].iter().copied().find(|&nb| {
                !is_descendant_of(nb, b)
                    && !float_top_set.contains(&nb)
                    && tree.boxes.contains_key(&nb)
            }) {
                m.insert(b, next);
            }
        }
        m
    };

    // Issue 361 — flex wrap-row atomicity (Prince 15 parity: "fragmentation
    // for multi-line flex row containers"). A `flex-direction: row` +
    // `flex-wrap: wrap` container lays its items out in LINES (CSS
    // Flexbox 1 §9.4); the generic block machinery fragments the items
    // individually in document order, so a wrap row whose first item fits
    // the page but whose second straddles got TORN — item A on page N,
    // item B on page N+1, row alignment broken. We treat each flex line
    // as a keep-together unit:
    //
    //   * **Row membership is derived from taffy's computed geometry** —
    //     items sharing a cross-axis band (their border-box y-ranges
    //     overlap) form one line. taffy 0.10 computes the line breaking;
    //     the bands reconstruct its assignment exactly because lines
    //     stack: every item of line k+1 starts at/below line k's cross
    //     end (taffy's `align-content` stacking).
    //   * **A straddling row moves whole** to the next page top, with the
    //     same anti-stall rule as Issue 316 (`avoid_block_bounce_delta`):
    //     a row TALLER than a page is bounced at most once (top-aligned
    //     on a fresh page) and then splits line-by-line as a last resort.
    //   * **Members are pinned to their row's offset** — every item and
    //     item-descendant inherits the row's resolved flow offset
    //     verbatim and skips the per-block break machinery (implicit
    //     break / keep-with-next / reservation / orphans-widows), so
    //     nothing inside a row can shear its items apart.
    //
    // Out of scope, by design (documented in the issue):
    //   * **`flex-wrap: nowrap` containers keep the pre-361 behaviour** —
    //     a single line's items are columns side-by-side; tearing them at
    //     a page boundary is column-like and acceptable for v1. They are
    //     absent from this map, so every existing nowrap fixture
    //     (`flexbox_row`, the invoice letterhead) is byte-identical.
    //   * **Column-direction flex** — items stack vertically like blocks;
    //     the generic block machinery already fragments them at item
    //     boundaries, so no flex-specific arm is needed (control test:
    //     `issue_361_column_direction_flex_keeps_generic_fragmentation`).
    //
    // Both maps are EMPTY for every document without a row-direction
    // wrap flex container — the WASM-parity baseline keys off this
    // byte-identical fast path.
    struct FlexRowBand {
        /// Strip y of the row band's top edge (min member border-box top).
        top: f32,
        /// Band height (max member border-box bottom − `top`).
        height: f32,
    }
    let mut flex_wrap_rows: Vec<FlexRowBand> = Vec::new();
    let mut flex_row_of_member: BTreeMap<BoxId, usize> = BTreeMap::new();
    {
        // Stamp `id`'s whole subtree as belonging to row `row_idx`.
        fn stamp_row(
            arena: &BoxArena,
            id: BoxId,
            row_idx: usize,
            out: &mut BTreeMap<BoxId, usize>,
        ) {
            out.insert(id, row_idx);
            if let Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } = arena.get(id)
            {
                for &c in children {
                    stamp_row(arena, c, row_idx, out);
                }
            }
        }
        for &b in &block_order {
            let Box::Flex { children, .. } = arena.get(b) else {
                continue;
            };
            let style = arena.get(b).style();
            if !matches!(
                style.flex.direction,
                otisk_style::css::property::FlexDirectionValue::Row
                    | otisk_style::css::property::FlexDirectionValue::RowReverse
            ) || style.flex.wrap == otisk_style::css::property::FlexWrapValue::Nowrap
            {
                continue;
            }
            // A wrap container nested inside an outer wrap row moves with
            // the OUTER row (its members are already stamped); re-stamping
            // them to inner rows would let an inner row bounce on its own
            // and tear the outer one. Likewise a container inside a
            // multi-column flow inherits the container offset wholesale
            // (Issue 359) — the column splitter owns its fragmentation.
            if flex_row_of_member.contains_key(&b) || mc_descendant_to_container.contains_key(&b) {
                continue;
            }
            // In-flow items with laid-out rects, ordered by cross-axis
            // position (ties broken by BoxId for determinism). Out-of-flow
            // children are not flex items (CSS Flexbox 1 §4.1).
            let mut items: Vec<(f32, f32, BoxId)> = children
                .iter()
                .filter_map(|&c| {
                    let cs = arena.get(c).style();
                    if cs.position != otisk_style::css::property::PositionValue::Static
                        && cs.position != otisk_style::css::property::PositionValue::Relative
                    {
                        return None;
                    }
                    let r = tree.boxes.get(&c)?;
                    Some((r.y, r.y + r.h, c))
                })
                .collect();
            items.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
            // Group into cross-axis bands. Lines stack top-to-bottom, so a
            // new band starts when an item's top clears the running band's
            // bottom (0.5pt tolerance for f32 noise — same order as the
            // Issue 350 STRADDLE_EPS_PT).
            let mut bands: Vec<(f32, f32, Vec<BoxId>)> = Vec::new();
            for (top, bot, id) in items {
                match bands.last_mut() {
                    Some((band_top, band_bot, ids)) if top < *band_bot - 0.5 => {
                        if top < *band_top {
                            *band_top = top;
                        }
                        if bot > *band_bot {
                            *band_bot = bot;
                        }
                        ids.push(id);
                    }
                    _ => bands.push((top, bot, vec![id])),
                }
            }
            for (band_top, band_bot, ids) in bands {
                let row_idx = flex_wrap_rows.len();
                flex_wrap_rows.push(FlexRowBand {
                    top: band_top,
                    height: (band_bot - band_top).max(0.0),
                });
                for id in ids {
                    stamp_row(arena, id, row_idx, &mut flex_row_of_member);
                }
            }
        }
    }

    // Issue 292 — the block pagination is wrapped in a closure so it can
    // be run twice: pass 1 with the full `content_height` on every page
    // (`reserved` all-zero / empty), then pass 2 with each page's
    // footnote-area band height reserved so body content stops above the
    // notes instead of painting over them. `reserved[p]` is the footnote
    // band height on page `p`; pages without footnotes (or a `reserved`
    // shorter than the page index) keep the full `content_height`, so
    // footnote-free documents are byte-identical (the WASM-parity
    // baseline). The closure borrows the document-order block list and
    // all the float / column bookkeeping read-only and returns a fresh
    // `block_offsets` map each call — all loop-local mutable state
    // (`flow_offset_y`, `pending_container_shift`, `pending_float_anchor`)
    // is declared inside so successive passes don't bleed into each other.
    // Issue 294 — a `paginate` pass returns the per-block flow offsets
    // AND a per-block line-split record. `line_split_shifts[box]` =
    // `(split_y_top_local, delta)` for any inline-bearing leaf block that
    // straddled a footnote-reservation band and was split at a line break
    // rather than bounced wholesale: lines whose local `y_top >=
    // split_y_top_local` are shifted down by `delta` (onto the next
    // page), exactly as the line emit applies it below. Empty for every
    // footnote-free document (the reservation never fires) and for any
    // page whose footnote-bearing block fits without splitting — the
    // WASM-parity baseline keys off this empty fast path.
    struct PaginationResult {
        block_offsets: BTreeMap<BoxId, f32>,
        line_split_shifts: BTreeMap<BoxId, LineSplits>,
        /// GH #191: how much taller a box ends up than its laid-out
        /// `rect.h` because lines inside it were moved down to the next
        /// page: the split box itself and every auto-height ancestor that
        /// contains it. The emit paints backgrounds, borders and clips,
        /// and the layout report measures, from the grown height. Empty
        /// for a document with no line split.
        box_growth: BTreeMap<BoxId, f32>,
        /// Issue 318 — 0-based indices of the pages a forced `recto` /
        /// `verso` break SKIPPED, and which therefore exist only to make
        /// the following content land on the requested side. Empty for
        /// every document that does not use the two keywords, which is
        /// every fixture and every visual golden that shipped before
        /// Issue 318.
        blank_pages: std::collections::BTreeSet<usize>,
    }

    // Issue 313 — the block's FIRST text baseline, measured **down from
    // its own border-box top**, or `None` when the block carries no text
    // and therefore does not participate in the baseline grid.
    //
    // Two sources, because a multi-column container's lines never live in
    // its own cached inline layout:
    //   * ordinary inline-bearing block → its cached `InlineLayout`'s
    //     line 0 (`y_top + baseline_offset_pt`, both published by
    //     `otisk-layout`);
    //   * multi-column container → the topmost line of its FIRST column
    //     in the splitter's own per-line placement map. Because every
    //     line box and therefore the balanced column height are integer
    //     multiples of the step, snapping that one line puts every line
    //     of every column of the container on the grid at once — which
    //     is what makes two adjacent columns register.
    //
    // A block with borders / padding / an image / a table and no text
    // returns `None` and is deliberately left where box layout put it
    // (Issue 317 owns heading and footnote snapping).
    let grid_first_baseline =
        |box_id: BoxId, style: &otisk_style::computed::style::ComputedStyle| -> Option<f32> {
            let inset = tree.used_padding(box_id, style).top + style.border.top.width;
            if let Some(&idx) = column_layout_by_container.get(&box_id) {
                let cl = column_layouts.get(idx)?;
                let mut best: Option<f32> = None;
                for ((block, line_idx), p) in &cl.placements {
                    if p.batch_index != 0 || p.column_index != 0 {
                        continue;
                    }
                    let Some(line) = cl
                        .inline_overrides
                        .get(block)
                        .and_then(|inline| inline.line_fragments.get(*line_idx))
                    else {
                        continue;
                    };
                    if line.baseline_offset_pt <= 0.0 {
                        continue;
                    }
                    let y = p.pre_spanner_offset + p.y_in_column + line.baseline_offset_pt;
                    best = Some(best.map_or(y, |b: f32| b.min(y)));
                }
                return best.map(|y| inset + y);
            }
            let line = has_inline_children(arena, box_id)
                .then(|| measurer.cached_for_box(box_id))
                .flatten()?
                .line_fragments
                .first()?;
            if line.baseline_offset_pt <= 0.0 {
                return None;
            }
            Some(inset + line.y_top + line.baseline_offset_pt)
        };

    // Issue 313 — how far the block at `rect_y + flow_offset_y` must move
    // DOWN so its first baseline lands on the page's baseline grid.
    //
    // Always `0.0` when `line-height-step` is unset (the initial value),
    // which is what keeps the whole issue byte-identical by default. The
    // function is idempotent: re-running it on an already-snapped block
    // returns `0.0`, so the assembler can call it again after a later
    // pass has bounced the block without risking a double shift.
    let grid_phase_delta = |box_id: BoxId,
                            style: &otisk_style::computed::style::ComputedStyle,
                            top_after_offset: f32|
     -> f32 {
        let step_pt = style.line_height_step_pt();
        if step_pt <= 0.0 {
            return 0.0;
        }
        let Some(first_baseline) = grid_first_baseline(box_id, style) else {
            return 0.0;
        };
        let baseline_strip = top_after_offset + first_baseline;
        grid::BaselineGrid::for_page_content_top(baseline_strip, content_height, step_pt)
            .map_or(0.0, |g| g.phase_delta(baseline_strip))
    };

    // Issue 313 — extra downward shift so the TAIL of a line-split block
    // re-acquires the grid on the page it lands on.
    //
    // The Issue 292/294 footnote reservation and the Issue 305
    // orphans/widows clamp move a block's tail lines to the next page top
    // by an additive delta aimed at the page boundary. That boundary is
    // the grid origin of the receiving page, but the tail's own first
    // baseline sits an arbitrary distance below it, so the tail would
    // otherwise land off-phase. `baseline_strip_after_shift` is where the
    // tail's first baseline would land with the un-corrected delta.
    //
    // `0.0` without a `line-height-step`, so both split paths keep their
    // pre-313 arithmetic bit-for-bit.
    let grid_tail_delta = |style: &otisk_style::computed::style::ComputedStyle,
                           baseline_strip_after_shift: f32|
     -> f32 {
        let step_pt = style.line_height_step_pt();
        if step_pt <= 0.0 {
            return 0.0;
        }
        grid::BaselineGrid::for_page_content_top(
            baseline_strip_after_shift,
            content_height,
            step_pt,
        )
        .map_or(0.0, |g| g.phase_delta(baseline_strip_after_shift))
    };
    // GH #191: whether a box's height follows its content, so lines moved
    // down inside it make it taller. A box with a fixed or capped height
    // keeps it, and its moved lines overflow.
    let grows_with_content = |id: BoxId| {
        let style = arena.get(id).style();
        matches!(style.height, otisk_style::computed::style::SizeValue::Auto)
            && matches!(
                style.max_height,
                otisk_style::computed::style::SizeValue::Auto
            )
    };
    // GH #191 review: a `flex-direction: row; flex-wrap: nowrap` container
    // sets its items side by side, like columns. The flow walk visits them
    // one after another, so whatever moves the flow inside one item (a
    // line split, a block moved to the next page) would push the next
    // item down beside it. Each item instead starts from the row's start,
    // and the row ends where its longest item ends. Wrap rows are Issue
    // 361's keep-together units and are pinned separately.
    let is_nowrap_row_flex = |id: BoxId| {
        let Box::Flex { .. } = arena.get(id) else {
            return false;
        };
        let style = arena.get(id).style();
        matches!(
            style.flex.direction,
            otisk_style::css::property::FlexDirectionValue::Row
                | otisk_style::css::property::FlexDirectionValue::RowReverse
        ) && style.flex.wrap == otisk_style::css::property::FlexWrapValue::Nowrap
            && !flex_row_of_member.contains_key(&id)
            && !mc_descendant_to_container.contains_key(&id)
            // An absolutely positioned row, or one inside such a box, is
            // out of flow: it takes its containing block's offset, and the
            // flow it sits in moves nothing inside it.
            && out_of_flow.root(id).is_none()
    };
    let paginate = |reserved: &[f32]| -> PaginationResult {
        let usable_height = |page: usize| -> f32 {
            let r = reserved.get(page).copied().unwrap_or(0.0);
            (content_height - r).max(0.0)
        };
        let mut block_offsets: BTreeMap<BoxId, f32> = BTreeMap::new();
        let mut line_split_shifts: BTreeMap<BoxId, LineSplits> = BTreeMap::new();
        // Issue 318 — pages skipped by a forced `recto` / `verso` break.
        // Local to the pass so a re-paginate (the Issue 292 footnote
        // fixed point, the Issue 298 float corrective pass) recomputes
        // the set against the flow it actually settled on rather than
        // accumulating stale indices from an earlier pass.
        let mut blank_pages: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut flow_offset_y: f32 = 0.0;
        // Issue 334 — the FIRST top-level float of the current pending
        // float sequence (in document order) whose reclaim hasn't yet
        // fired on a non-descendant sibling. `Some` means the next
        // non-descendant in-flow block should snap back to that float's
        // placed top (CSS 2.1 §9.5.1: following content begins beside
        // the FIRST float of a sequence and narrows around the whole
        // band). Pre-334 this was a single slot OVERWRITTEN by each
        // successive float, so content after a sequence snapped to the
        // LAST float's top, losing the band beside the earlier floats.
        let mut pending_float_anchor: Option<(BoxId, f32)> = None;
        // Issue 334 — the max placed bottom (content-strip y) across
        // the pending sequence's floats. Consumed when the anchoring
        // block itself establishes a BFC: such a block may not overlap
        // floats (CSS 2.1 §9.5), so it lands BELOW the sequence instead
        // of beside it (the engine's supported subset places it past
        // the band rather than narrowing it beside the floats).
        let mut pending_anchor_seq_bot: f32 = f32::NEG_INFINITY;
        let mut pending_container_shift: Option<(BoxId, f32)> = None;
        // Issue 294 — a line-split on the current block defers its
        // `flow_offset_y` bump until after the block's own offset is
        // recorded (so head lines stay on the page, later blocks shift).
        let mut pending_split_bump: Option<f32> = None;
        let mut box_growth: BTreeMap<BoxId, f32> = BTreeMap::new();
        // GH #191 review: open nowrap row flex containers, innermost last:
        // (container, the flow offset its items start from, the furthest
        // an item has ended so far).
        let mut flex_rows_open: Vec<(BoxId, Option<f32>, f32)> = Vec::new();
        // Issue 361 — resolved flow offset per flex wrap row (index into
        // `flex_wrap_rows`). Decided ONCE at the row's first member in
        // document order; every later member inherits it verbatim.
        // Empty for documents without row-direction wrap flex containers
        // (the WASM-parity baseline's byte-identical fast path).
        let mut flex_row_offsets: BTreeMap<usize, f32> = BTreeMap::new();

        for box_id in &block_order {
            let Some(rect) = tree.boxes.get(box_id).copied() else {
                continue;
            };
            let style = arena.get(*box_id).style();
            let is_root = *box_id == arena.root;

            // Issue 195 part D — apply the pending container shift the
            // moment we leave the container's subtree.
            if let Some((container_id, delta)) = pending_container_shift {
                if !is_descendant_of(*box_id, container_id) {
                    flow_offset_y += delta;
                    pending_container_shift = None;
                }
            }

            // GH #191 review: side-by-side flex items (see
            // `is_nowrap_row_flex`). Leaving a row continues the flow below
            // its longest item, and the container grows to reach it.
            while let Some(&(row, row_start, row_end)) = flex_rows_open.last() {
                if is_descendant_of(*box_id, row) {
                    break;
                }
                flex_rows_open.pop();
                flow_offset_y = flow_offset_y.max(row_end);
                // Measured from where its items started, not from its
                // recorded offset, so only what moved inside the row
                // counts.
                if let Some(start) = row_start.filter(|_| grows_with_content(row)) {
                    let moved = flow_offset_y - start;
                    if moved > 1e-3 {
                        *box_growth.entry(row).or_default() += moved;
                    }
                }
            }
            // Each item starts where the first one did.
            if let Some((row, start, row_end)) = flex_rows_open.last_mut() {
                if parent_map.get(box_id) == Some(row) {
                    match *start {
                        None => *start = Some(flow_offset_y),
                        Some(row_start) => {
                            *row_end = row_end.max(flow_offset_y);
                            flow_offset_y = row_start;
                        }
                    }
                }
            }
            if is_nowrap_row_flex(*box_id) {
                flex_rows_open.push((*box_id, None, f32::NEG_INFINITY));
            }

            // Issue 334 — drop the pending anchor the moment the walk
            // leaves the float's BFC-establishing ancestor (CSS 2.1
            // §9.4.1): the wrapper contains its floats, so they must
            // not anchor anything outside it. Checked for EVERY box
            // (including later floats, which then start a fresh
            // sequence below). Floats without a BFC ancestor keep the
            // pre-334 document-wide reach.
            if let Some((fbox, _)) = pending_float_anchor {
                if let Some(&scope) = float_bfc_scope.get(&fbox) {
                    if !is_descendant_of(*box_id, scope) {
                        pending_float_anchor = None;
                        pending_anchor_seq_bot = f32::NEG_INFINITY;
                    }
                }
            }
            // Issue 57 — descendant of a top-level float (but not the float
            // itself). The float's offset is already in `block_offsets`; the
            // descendant inherits it verbatim and we skip the page-break
            // bookkeeping (a floated element's break-* rules don't propagate
            // into normal flow). Top-level floats fall through to the normal
            // path so their offset is recorded against `flow_offset_y`.
            let float_top = float_top_ancestor.get(box_id).copied();
            if let Some(ft) = float_top {
                if ft != *box_id {
                    if let Some(parent_off) = block_offsets.get(&ft).copied() {
                        block_offsets.insert(*box_id, parent_off);
                    }
                    continue;
                }
            }

            // Issue 359 — descendant of a multi-column container: inherit
            // the container's flow offset verbatim and skip the page-break
            // bookkeeping. The emit walk positions every column-routed
            // line as `container.y + block_offsets[container] + batch
            // math` (see the `LinePlacement` branch of the glyph emit),
            // so a descendant's own offset is never read there — but its
            // taffy rect lives in the UN-balanced single-column strip,
            // and letting it run the implicit-break / keep / reservation
            // heuristics on those phantom positions accumulated spurious
            // `flow_offset_y` bumps that leaked to the first block AFTER
            // the container (part of the Issue 359 blank-page probe).
            // Column-frame fragmentation for these blocks is handled by
            // the splitter itself (Issues 305/316/356).
            if let Some(&container) = mc_descendant_to_container.get(box_id) {
                if let Some(container_off) = block_offsets.get(&container).copied() {
                    block_offsets.insert(*box_id, container_off);
                }
                continue;
            }

            // Issue 361 — member of a flex wrap row (an item of a
            // `flex-direction: row; flex-wrap: wrap` container, or one of
            // its descendants). The row is the keep-together unit: its
            // page is decided ONCE, at the first member in document
            // order, and every member is pinned to that offset — items
            // are side-by-side, so the per-block break machinery (which
            // assumes vertically stacked content and bumps the running
            // `flow_offset_y`) would shear them apart. The decision
            // itself reuses the Issue 316 bounce rule: a row that FITS a
            // page but straddles moves whole to the next page top; a row
            // TALLER than a page is bounced at most once (top-aligned on
            // a fresh page) and then splits line-by-line as a last
            // resort — `avoid_block_bounce_delta`'s at-fresh-top guard is
            // the anti-stall. The bounce delta is added to the running
            // `flow_offset_y`, so later rows AND the first block after
            // the container shift down by the same amount (the
            // container's content grew past its taffy height).
            if let Some(&row_idx) = flex_row_of_member.get(box_id) {
                let row_off = match flex_row_offsets.get(&row_idx) {
                    Some(&off) => off,
                    None => {
                        let band = &flex_wrap_rows[row_idx];
                        let band_top = band.top + flow_offset_y;
                        if let Some(delta) =
                            avoid_block_bounce_delta(band_top, band.height, content_height, true)
                        {
                            flow_offset_y += delta;
                        }
                        flex_row_offsets.insert(row_idx, flow_offset_y);
                        flow_offset_y
                    }
                };
                block_offsets.insert(*box_id, row_off);
                continue;
            }

            // Issue 490 — an absolutely positioned box, or anything inside
            // one, is out of flow (CSS 2.1 §9.3.1): it takes the flow
            // offset of the box it was laid out against and skips every
            // in-flow page-break rule below. Bouncing it to the next page
            // (the block-level implicit break) used to move a full-bleed
            // header band off its frame's page, and because the bounce
            // bumps the running `flow_offset_y`, it pushed every LATER
            // in-flow block down too: a footer band straddling the page
            // bottom added a whole page. `break-*` properties do not apply
            // to out-of-flow boxes either. Which page the subtree paints
            // on is decided in the emit walk (`placement`).
            if let Some(anchor) = out_of_flow.anchor(*box_id) {
                let anchor_off = block_offsets.get(&anchor).copied().unwrap_or(flow_offset_y);
                block_offsets.insert(*box_id, anchor_off);
                continue;
            }

            // Issue 57 — apply the pending float-reclaim. We're on the FIRST
            // non-float-descendant block in document order after the float;
            // snap `flow_offset_y` so this block's visual y equals the
            // float's taffy y (i.e. the block lands inside the float's
            // exclusion strip, where the inline pipeline can then narrow its
            // lines around the float).
            //
            // Issue 93 (57.2) — a subsequent top-level float MUST NOT consume
            // this anchor. Two `float: left` boxes both have the
            // `pending_float_anchor` triggered after the first; if the
            // second pulled `flow_offset_y` down to the first float's taffy y,
            // its own y would collapse onto the first's (the stacking the
            // placement pass computes would then be undone). Leave the anchor
            // pending and let the next non-float block consume it.
            if !is_root && !float_top_set.contains(box_id) {
                if let Some((fbox, float_taffy_y)) = pending_float_anchor.take() {
                    // Issue 57 / 298 — snap the following in-flow block to
                    // the float's top so it wraps the float, but NEVER
                    // pull it above the accumulated flow. Two corrections
                    // over the pre-298 `flow_offset_y = float_taffy_y -
                    // rect.y`:
                    //   1. Anchor to the float's PLACED content-strip top
                    //      (`float_placed_top`), not its raw taffy y.
                    //      Taffy stacks a float below the preceding
                    //      block's UN-reclaimed height; when an earlier
                    //      float (the drop cap inside the opening
                    //      paragraph) was reclaimed, this float's taffy y
                    //      sits a float-height too low.
                    //   2. Clamp with `.max(flow_offset_y)` so the block
                    //      never rides UP over the preceding block's real
                    //      (float-narrowed, hence taller) bottom — the
                    //      preceding paragraph may itself wrap the float's
                    //      top, so the next paragraph must resume below
                    //      that, not at the float's top edge. Without the
                    //      clamp the opening drop-cap paragraph and the
                    //      `fig-right`-wrapping paragraph overlapped.
                    //
                    // Issue 334 — `fbox` is the FIRST float of the
                    // sequence (the set-site below no longer overwrites
                    // a pending anchor), so the block lands beside the
                    // sequence's top band and the per-line narrowing
                    // wraps it around every float of the band. A block
                    // that itself establishes a BFC may not overlap
                    // floats (CSS 2.1 §9.5); the engine's supported
                    // subset positions it BELOW the sequence's lowest
                    // placed bottom instead of narrowing it beside the
                    // band.
                    if otisk_layout::bfc::establishes_bfc(arena, *box_id)
                        && pending_anchor_seq_bot.is_finite()
                    {
                        let below_offset = pending_anchor_seq_bot + flow_offset_y - rect.y;
                        flow_offset_y = below_offset.max(flow_offset_y);
                    } else {
                        let placed_top_offset = float_placed_top
                            .get(&fbox)
                            .map_or(float_taffy_y, |yt| yt + flow_offset_y)
                            - rect.y;
                        flow_offset_y = placed_top_offset.max(flow_offset_y);
                    }
                    pending_anchor_seq_bot = f32::NEG_INFINITY;
                }
            }

            // `break-before: page` advances `flow_offset_y` so the box
            // starts at the next page boundary. We skip it on the
            // synthetic root box (no page to close before it), on the
            // very first content box (a `break-before: page` on the first
            // top-level child would otherwise open a blank page 0), AND
            // when the cursor is already at the top of a fresh page —
            // Issue 268, CSS Fragmentation 3 §3.1 "Forced breaks at the
            // start of a block whose start position is already a
            // fragmentation-context-relative origin do not create new
            // fragments". Without the page-top gate, sequences of full-
            // page-height siblings each carrying `page-break-before:
            // always` (the canonical Prince / WeasyPrint paged-media
            // idiom) emit one empty page between every two real pages,
            // because the previous sibling's bottom already landed
            // exactly on a page boundary and the forced break would
            // unconditionally advance one more page.
            let break_before_absolute_y = rect.y + flow_offset_y;
            // Issue 419 — FRESH_TOP_EPSILON (not 1e-3) so a cursor a
            // previous bounce placed PAGE_BOUNDARY_OVERSHOOT past the
            // boundary still reads as "at a fresh page top" and the
            // forced break doesn't open a spurious blank page.
            let cursor_at_fresh_page_top = content_height > 0.0
                && (break_before_absolute_y % content_height).abs() < FRESH_TOP_EPSILON;
            // Issue 318 — `break-before: recto | verso`. Unlike `page`
            // this can advance TWO pages, leaving the skipped one blank;
            // `resolve_side_break` owns that arithmetic (and the binding
            // direction) so the loop only has to apply the answer.
            //
            // Note the deliberate absence of the `break_before_absolute_y
            // > 1e-3` first-box guard the `page` arm carries. That guard
            // exists so a `break-before: page` on the document's first
            // child cannot open a leading blank; for a *side* break a
            // leading blank is sometimes the whole point (`verso` on the
            // first box asks for exactly that), and `resolve_side_break`
            // already returns `None` for the `recto`-on-page-1 case,
            // which is where a spurious blank would actually hurt.
            let requested_side = if is_root {
                None
            } else {
                match style.break_before {
                    BreakValue::Recto => Some(PageSide::Recto),
                    BreakValue::Verso => Some(PageSide::Verso),
                    _ => None,
                }
            };
            let side_break = requested_side.and_then(|side| {
                resolve_side_break(
                    break_before_absolute_y,
                    content_height,
                    side,
                    cursor_at_fresh_page_top,
                )
            });
            // Named pages — the end value of the previous in-flow sibling
            // against this block's start value. A `recto` / `verso` side
            // break already starts a new page, so it keeps its own arm.
            let page_name_changes = !is_root
                && side_break.is_none()
                && previous_in_flow_sibling
                    .get(box_id)
                    .is_some_and(|previous| {
                        page_values.get(previous).map(|v| &v.1)
                            != page_values.get(box_id).map(|v| &v.0)
                    });
            if !is_root
                && (style.break_before == BreakValue::Page || page_name_changes)
                && break_before_absolute_y > 1e-3
                && !cursor_at_fresh_page_top
            {
                flow_offset_y =
                    advance_to_next_page(rect.y + flow_offset_y, content_height) - rect.y;
            } else if let Some(sb) = side_break {
                if let Some(blank) = sb.blank_page {
                    blank_pages.insert(blank as usize);
                }
                flow_offset_y = sb.target_y - rect.y;
            } else if !is_root {
                // Block-level implicit break — only for boxes that fit on
                // a fresh page. A box taller than `content_height` falls
                // back to line-by-line breaking on whatever page it lands
                // on.
                let top_after_offset = rect.y + flow_offset_y;
                let bot_after_offset = top_after_offset + rect.h;
                let current_page_idx = page_index_for(top_after_offset, content_height);
                // Issue 350 — a block whose bottom lands within rounding of a page
                // boundary FILLS the page and must NOT be treated as straddling. The
                // old `page_index_for_bottom` 1e-3pt epsilon was far too tight for
                // accumulated f32 error over many summed line heights: a paragraph
                // that fits a page exactly (bot ≈ N·content_height) tipped to page
                // N+1 and got spuriously bounced wholesale to the next page, leaving
                // an empty page + a stranded `::first-letter` drop cap (czech-book
                // pages 3/32). Compare the bottom to the page edge with a sub-line
                // tolerance instead.
                let current_page_bottom = (current_page_idx as f32 + 1.0) * content_height;
                const STRADDLE_EPS_PT: f32 = 0.5;
                let block_straddles = bot_after_offset > current_page_bottom + STRADDLE_EPS_PT;
                // Issue 294 — on a page that carries a footnote reservation,
                // a splittable container (a `<section>` wrapping `<h2>` +
                // `<p>`) must NOT be bounced wholesale by the implicit
                // page-boundary break: that drags the whole section across
                // the boundary and leaves the ~75pt gap above the band that
                // Issue 294 fixes (the section's first lines should flow
                // onto this page, splitting at a line break, with only the
                // tail moving on). We skip the container here and let its
                // child blocks bounce / line-split on their own (CSS
                // `break-inside: auto`, the same child-boundary policy
                // Issue 292.A applies to the reservation break). The skip is
                // gated on this page actually reserving footnote space, so
                // every footnote-free page keeps the established
                // whole-container break the goldens bake in (byte-identical
                // — the WASM-parity baseline never reserves anything).
                let reserved_on_page = reserved
                    .get(current_page_idx as usize)
                    .copied()
                    .unwrap_or(0.0)
                    > 1e-3;
                let skip_container_break = reserved_on_page && block_container_set.contains(box_id);
                // Issue 350 (real root cause) — a SPLITTABLE inline-bearing
                // paragraph that fits a fresh page but straddles the space
                // left on THIS page must NOT be whole-bounced. The
                // whole-bounce is correct for an atomic / replaced block
                // (an image), a `break-inside: avoid` block, and a block
                // with no inline line content — none of those can be split
                // at a line boundary. But for a normal `<p>` of running
                // text (CSS Fragmentation 3 §3.1, `break-inside: auto`)
                // bouncing it whole leaves the current page nearly empty
                // (only the preceding chapter heading) and dumps the
                // paragraph — drop cap and all — on the next page
                // (czech-book pages 3/32). The correct behaviour is to fill
                // the current page from the paragraph's natural top and
                // continue on the next, exactly what the taller-than-a-page
                // (`rect.h > content_height`) path already does via the
                // later line-emit `locate` split. So we SKIP the bounce for
                // such a block and let that same line-split (constrained by
                // the Issue 305 orphans/widows clamp below) handle the
                // boundary. The skip is gated on real inline line content
                // (`has_inline_children` + a cached `InlineLayout` with ≥2
                // line fragments — a single-line block can't be split and
                // would just sit at the bottom edge, so keep the bounce for
                // it) and on `break-inside != avoid`, so every
                // non-splittable block keeps the established whole-bounce
                // the goldens bake in.
                let splittable_inline_bearing = style.break_inside != BreakValue::Avoid
                    && has_inline_children(arena, *box_id)
                    && measurer
                        .cached_for_box(*box_id)
                        .is_some_and(|inline| inline.line_fragments.len() >= 2);
                // Issue 419 — the not-at-fresh-top gate tolerates
                // FRESH_TOP_EPSILON (a block an earlier bounce placed
                // PAGE_BOUNDARY_OVERSHOOT past the page top is flush,
                // not re-bounceable), and the bounce itself overshoots
                // the boundary so the additive move cannot land ULPs
                // short and re-straddle (see PAGE_BOUNDARY_OVERSHOOT).
                if rect.h > 0.0
                    && rect.h <= content_height
                    && block_straddles
                    && top_after_offset
                        > current_page_idx as f32 * content_height + FRESH_TOP_EPSILON
                    && !skip_container_break
                    && !splittable_inline_bearing
                {
                    let next_page_top = (current_page_idx as f32 + 1.0) * content_height;
                    flow_offset_y += next_page_top - top_after_offset + PAGE_BOUNDARY_OVERSHOOT;
                }
            }

            // Issue 315 — keep-with-next. After the implicit page-boundary
            // break above has settled this block's own position, check
            // whether it is a keep-with-next heading that would be stranded
            // as the LAST in-flow box on its page while its following
            // in-flow block starts on the next page. If so, bounce the
            // heading itself to the next fragment so heading + ≥1 body line
            // stay together (CSS Fragmentation 3 §5.1 "break-after: avoid").
            //
            // The follower's natural top in the current flow is `next.y +
            // flow_offset_y` (siblings inherit the accumulated offset; the
            // heading's own `break-after` advance has not yet fired). When
            // the heading's page index differs from the follower's, the
            // heading is stranded. We move the heading to its own next page
            // top, but ONLY when:
            //   * the heading itself fits on a fresh page (`rect.h <=
            //     content_height`) — a heading TALLER than a page can never
            //     keep with anything and bouncing it would loop forever
            //     (degenerate case: the spec's "heading taller than a
            //     page");
            //   * the heading is not already at a fresh page top — bouncing
            //     a heading that is the first thing on its page would loop
            //     (and is pointless: two consecutive keep-with-next
            //     headings each at a page top can't both keep with the
            //     other, so we leave the second where it is).
            // These two gates are what make the bounce idempotent: after a
            // single bounce the heading sits at a fresh page top and the
            // re-entry is suppressed.
            if !is_root
                && keep_with_next.contains(box_id)
                && rect.h > 0.0
                && rect.h <= content_height
            {
                let head_top = rect.y + flow_offset_y;
                let head_bot = head_top + rect.h;
                let head_page = page_index_for(head_top, content_height);
                let head_bot_page = page_index_for_bottom(head_bot, content_height);
                // Issue 419 — FRESH_TOP_EPSILON brackets the overshoot
                // an earlier bounce left (see PAGE_BOUNDARY_OVERSHOOT),
                // so an already-bounced heading is never re-bounced.
                let at_fresh_page_top =
                    (head_top - head_page as f32 * content_height).abs() < FRESH_TOP_EPSILON;
                // The heading must not itself straddle a boundary (then the
                // implicit break already moved it / it line-splits) — it is
                // a leaf that fits, so head_page == head_bot_page here.
                if !at_fresh_page_top && head_page == head_bot_page {
                    if let Some(&follower) = keep_with_next_follower.get(box_id) {
                        if let Some(frect) = tree.boxes.get(&follower).copied() {
                            // The follower's natural top assuming the
                            // heading stays put (it inherits the heading's
                            // accumulated offset). The follower "starts on
                            // the next fragment" — leaving the heading
                            // stranded — when EITHER its top already lands
                            // on a later page, OR its own implicit break
                            // would bounce it there (its bottom crosses the
                            // page boundary while it fits a fresh page, the
                            // same heuristic the block-level break applies
                            // when this follower is reached). We replicate
                            // that decision here so a follower whose top is
                            // still on `head_page` but whose body overflows
                            // is correctly recognised as starting on the
                            // next page.
                            let follower_top = frect.y + flow_offset_y;
                            let follower_top_page = page_index_for(follower_top, content_height);
                            let follower_bot = follower_top + frect.h;
                            let follower_bot_page =
                                page_index_for_bottom(follower_bot, content_height);
                            // Issue 419 — mirrors the implicit break's
                            // FRESH_TOP_EPSILON gate (this replicates
                            // that decision for the follower).
                            let follower_bounces = frect.h > 0.0
                                && frect.h <= content_height
                                && follower_bot_page > follower_top_page
                                && follower_top
                                    > follower_top_page as f32 * content_height + FRESH_TOP_EPSILON;
                            // GH #191 review: a follower whose lines split
                            // at the page break also starts on the next
                            // page when its first `orphans` lines do not
                            // fit this one, since the orphans clamp then
                            // moves the whole block (it may be taller than
                            // a page, which `follower_bounces` excludes).
                            let fstyle = arena.get(follower).style();
                            let follower_orphans_move = fstyle.break_inside != BreakValue::Avoid
                                && has_inline_children(arena, follower)
                                && measurer.cached_for_box(follower).is_some_and(|inline| {
                                    let n = inline.line_fragments.len();
                                    let kept = usize::from(fstyle.orphans.max(1)).min(n);
                                    kept > 0 && {
                                        let origin = follower_top
                                            + tree.used_padding(follower, fstyle).top
                                            + fstyle.border.top.width;
                                        origin + line_box_bottom(inline, kept - 1)
                                            > (head_page as f32 + 1.0) * content_height
                                                + LINE_FIT_EPS_PT
                                    }
                                });
                            let follower_starts_later = follower_top_page > head_page
                                || follower_bounces
                                || follower_orphans_move;
                            if follower_starts_later {
                                // Stranded: heading is the last in-flow box
                                // on `head_page`, body on a later page. Push
                                // the heading to its own next page top so it
                                // travels with the body.
                                // Issue 419 — overshoot so the additive
                                // move cannot land the heading ULPs
                                // short of the boundary and re-strand it
                                // (see PAGE_BOUNDARY_OVERSHOOT).
                                let next_page_top = (head_page as f32 + 1.0) * content_height;
                                flow_offset_y += next_page_top - head_top + PAGE_BOUNDARY_OVERSHOOT;
                            }
                        }
                    }
                }
            }

            // Issue 316 — `break-inside: avoid` (CSS Fragmentation 3
            // §5.2). A block so marked must NOT be split across a page
            // boundary. After the implicit block-level break and the
            // keep-with-next bounce have settled this block's position,
            // check whether it still straddles a page boundary:
            //   * a block that FITS a fragment but straddles is bounced
            //     WHOLE to the next page top (the common pull-quote /
            //     sidebar / figure+caption case). For a leaf or a
            //     non-reserved-page container the implicit break above
            //     already did this; this catch-all also covers a
            //     container on a reserved (footnote) page and any block
            //     the implicit break's `skip_container_break` gate left
            //     straddling;
            //   * a block TALLER than a fragment can't be kept whole, so
            //     it splits as a LAST RESORT — but the split must start
            //     top-aligned on a fresh page, so we bounce it to the
            //     next page top (once) before the line-by-line fallback
            //     splits it there.
            // `avoid_block_bounce_delta` returns `None` (no shift) for
            // every block whose `break_inside` is not `Avoid`, so a
            // document without `break-inside: avoid` is byte-identical —
            // and the at-fresh-top guard inside makes the bounce
            // idempotent (no infinite loop for the taller-than-page
            // case).
            if !is_root && style.break_inside == BreakValue::Avoid {
                let top_after_offset = rect.y + flow_offset_y;
                if let Some(delta) =
                    avoid_block_bounce_delta(top_after_offset, rect.h, content_height, true)
                {
                    flow_offset_y += delta;
                }
            }

            // Issue 313 — baseline-grid phase snap.
            //
            // `otisk-layout` already quantized every line box of a
            // grid-bearing block to an integer multiple of the step, so
            // the block's *internal* rhythm is right; what is still
            // arbitrary is its PHASE — where its first baseline sits
            // relative to the page's grid. Fix it here, the one point in
            // the engine that knows both the block's position in the
            // flowed strip and the page partition.
            //
            // Placement in the per-block sequence is deliberate: this
            // runs AFTER every whole-block *bounce* (`break-before`, the
            // implicit page-boundary break, Issue 315 keep-with-next,
            // `break-inside: avoid`) so the block's page is already
            // settled and the snap cannot be undone, and BEFORE the
            // Issue 292/294 footnote reservation split and the Issue 305
            // orphans/widows clamp so those measure the *snapped*
            // geometry when choosing a line to break at.
            //
            // Because the delta is folded into `flow_offset_y` (not into
            // this block alone) every following sibling inherits it, so
            // the rhythm accumulates down the page instead of being
            // re-paid by each block.
            //
            // Scope — only blocks that actually carry text lines are
            // snapped. A bordered/padded block, an image or a table is
            // left exactly where box layout put it (Issue 317 owns
            // heading/footnote snapping, and the wider `line-grid` /
            // `line-snap` surface is out of scope). That cannot lose the
            // grid for the text AROUND such a box: the snap is per block,
            // so the next text block simply re-acquires the phase — an
            // off-grid figure costs at most one sub-step gap under it,
            // never a desynchronised page.
            //
            // Every gate below is inert at `line-height-step: 0` (the
            // initial value), which is what makes this whole issue a
            // strict no-op for documents that do not opt in.
            if !is_root {
                flow_offset_y += grid_phase_delta(*box_id, style, rect.y + flow_offset_y);
            }

            // Issue 292 — footnote-area reservation. If page `p`'s usable
            // content height is reduced (this page carries footnotes), a
            // block whose bottom edge would extend into the reserved band at
            // the page bottom moves to the next page — exactly mirroring the
            // implicit-break heuristic above but measuring against the
            // page's *usable* bottom (`page_top + content_height -
            // reserved[p]`) rather than the raw page boundary. Gated, like
            // the implicit break, on the block being short enough to fit on
            // a fresh page (a block taller than a fresh page's usable height
            // falls back to line-by-line breaking on whatever page it lands)
            // and on it not already sitting at a fresh page top (so a block
            // that is the first thing on its page is never bounced — that
            // would loop). Pages with no reservation (`reserved[p] == 0`,
            // i.e. every page of a footnote-free document) skip the body of
            // the `if` and stay byte-identical to the pre-Issue-292 flow.
            // Issue 292.A — a splittable container (a block that wraps
            // other blocks, e.g. a `<section>`) is NOT bounced wholesale:
            // dragging its whole subtree across the boundary when only its
            // tail overlaps the band is the over-reservation gap this
            // follow-up fixes. We skip it here and let the specific child
            // block that overlaps the band bounce on its own (splitting the
            // container at a child boundary, CSS `break-inside: auto`).
            if !is_root && rect.h > 0.0 && !block_container_set.contains(box_id) {
                let top_after_offset = rect.y + flow_offset_y;
                let page = page_index_for(top_after_offset, content_height) as usize;
                let reserved_here = reserved.get(page).copied().unwrap_or(0.0);
                if reserved_here > 1e-3 {
                    let page_top = page as f32 * content_height;
                    let usable_bottom = page_top + usable_height(page);
                    let bot_after_offset = top_after_offset + rect.h;
                    // Issue 419 — FRESH_TOP_EPSILON brackets the
                    // overshoot an earlier bounce left (see
                    // PAGE_BOUNDARY_OVERSHOOT), keeping this gate
                    // idempotent for already-bounced blocks.
                    let at_fresh_page_top = (top_after_offset - page_top).abs() < FRESH_TOP_EPSILON;
                    let next_page_usable = usable_height(page + 1);
                    let crosses = bot_after_offset > usable_bottom + 1e-3;
                    if crosses && !at_fresh_page_top {
                        // Issue 294 — before bouncing the whole block onto
                        // the next page (the Issue 292 behaviour, which
                        // leaves a gap above the footnote band when the
                        // block doesn't fit in the remaining usable
                        // space), try to SPLIT it at a line break. An
                        // inline-bearing block (a paragraph / heading) whose
                        // first lines fit above the reserved band keeps
                        // those lines on this page; the lines that would
                        // overlap the band flow onto the next page. This is
                        // the same line-granularity fragmentation the
                        // non-footnote path already does implicitly (a tall
                        // paragraph spans page boundaries because each line
                        // is `locate`d by its own y), now made to respect
                        // the per-page usable bottom. The footnote whose
                        // call lands on the splitting paragraph follows the
                        // page its call line ends up on (resolved in
                        // `assign_footnotes_to_pages` from this split
                        // record).
                        // Issue 305 — apply the cascaded `orphans` /
                        // `widows` to WHERE the line-split lands. The
                        // geometry (`line_split_index`) names the first
                        // line that overlaps the band; the constraint
                        // may pull that break earlier (so ≥`widows`
                        // lines carry over) or reject it entirely (so
                        // the whole block bounces, keeping ≥`orphans`
                        // lines together on the next page). `None` from
                        // `orphans_widows_split_index` falls through to
                        // the whole-block bounce below.
                        let inline_ref = has_inline_children(arena, *box_id)
                            .then(|| measurer.cached_for_box(*box_id))
                            .flatten();
                        let split = inline_ref.and_then(|inline| {
                            let (natural_k, _) =
                                line_split_index(inline, top_after_offset, usable_bottom)?;
                            let n = inline.line_fragments.len();
                            let k = orphans_widows_split_index(
                                natural_k,
                                n,
                                style.orphans,
                                style.widows,
                            )?;
                            let line = inline.line_fragments.get(k)?;
                            Some((k, line.y_top, line.baseline_offset_pt))
                        });
                        let mut split_applied = false;
                        if let Some((k, split_y_top_local, split_baseline_local)) = split {
                            if k >= 1 {
                                // Lines `0..k` stay on `page`; line `k` and
                                // after shift to the next page top. The
                                // block's own offset is unchanged (its head
                                // lines stay put); record the split so the
                                // line emit shifts the tail, and bump
                                // `flow_offset_y` AFTER recording this
                                // block's offset so every SUBSEQUENT block
                                // continues below the tail on the next page.
                                // Issue 419 — overshoot so the shifted
                                // tail floors onto the next page despite
                                // f32 rounding (see
                                // PAGE_BOUNDARY_OVERSHOOT), matching the
                                // Issue 305 orphan/widow tail shift.
                                let next_page_top = (page as f32 + 1.0) * content_height;
                                let split_strip_y = top_after_offset + split_y_top_local;
                                let delta = next_page_top - split_strip_y + PAGE_BOUNDARY_OVERSHOOT;
                                // Issue 313 — re-phase the tail onto the
                                // receiving page's grid (a no-op without a
                                // `line-height-step`).
                                let inset =
                                    tree.used_padding(*box_id, style).top + style.border.top.width;
                                let delta = delta
                                    + grid_tail_delta(
                                        style,
                                        split_strip_y + inset + split_baseline_local + delta,
                                    );
                                if delta > 0.0 {
                                    line_split_shifts.insert(
                                        *box_id,
                                        LineSplits::single(split_y_top_local, delta),
                                    );
                                    // The deferred-bump fires after the
                                    // unconditional `block_offsets.insert`
                                    // below, so this block keeps `flow_offset_y`
                                    // and the next sees `+ delta`.
                                    pending_split_bump = Some(delta);
                                    split_applied = true;
                                }
                            }
                        }
                        // No usable split (the block has no inline lines,
                        // or not even its first line fits above the band):
                        // fall back to the Issue 292 whole-block bounce,
                        // gated as before on fitting a fresh page.
                        if !split_applied && rect.h <= next_page_usable + 1e-3 {
                            // Issue 419 — overshoot so the additive move
                            // cannot land the block ULPs short of the
                            // boundary and re-straddle the reserved band
                            // (see PAGE_BOUNDARY_OVERSHOOT).
                            let next_page_top = (page as f32 + 1.0) * content_height;
                            flow_offset_y +=
                                next_page_top - top_after_offset + PAGE_BOUNDARY_OVERSHOOT;
                        }
                    }
                }
            }

            // Issue 305 — orphans/widows at an IMPLICIT page boundary.
            //
            // A short inline-bearing block (`rect.h <= content_height`)
            // that crosses a page boundary used to be bounced wholesale
            // by the block-level implicit break above, so it could never
            // strand a line. Two cases now reach the line-by-line
            // `locate` split here and must be constrained:
            //   * a block TALLER than one page (the original
            //     `line_by_line` fallback);
            //   * Issue 350 (real root cause) — a SPLITTABLE
            //     inline-bearing block that FITS a fresh page but
            //     straddles the space left on this page. The implicit
            //     break above now SKIPS the whole-bounce for such a
            //     block (`splittable_inline_bearing`), so its lines flow
            //     line-by-line across the boundary exactly like the tall
            //     case, and the first crossing can equally leave fewer
            //     than `orphans` lines at the page bottom or carry fewer
            //     than `widows` over.
            // We constrain the FIRST crossing here (the common
            // single-break case) the same way the footnote path
            // constrains its reservation split — pulling the break
            // earlier (≥`widows` carry over) or, when no split is legal,
            // shifting the whole block to the next page (≥`orphans` stay
            // together). Gated so it only fires when the natural break
            // would actually VIOLATE a constraint, leaving every
            // well-behaved split (≥`orphans` before, ≥`widows` after)
            // byte-identical to the pre-Issue-305 flow — including every
            // footnote-free WASM-parity fixture whose paragraphs fit on
            // a page and (when non-straddling) never line-split.
            let fits_page_splittable = rect.h > 0.0
                && rect.h <= content_height
                && style.break_inside != BreakValue::Avoid
                && has_inline_children(arena, *box_id)
                && measurer
                    .cached_for_box(*box_id)
                    .is_some_and(|inline| inline.line_fragments.len() >= 2);
            if pending_split_bump.is_none()
                && !line_split_shifts.contains_key(box_id)
                && !is_root
                && (rect.h > content_height || fits_page_splittable)
            {
                if let Some(inline) = has_inline_children(arena, *box_id)
                    .then(|| measurer.cached_for_box(*box_id))
                    .flatten()
                {
                    let n = inline.line_fragments.len();
                    // Line positions are local to the content box, below
                    // the block's top padding and border (the line emit
                    // adds the same inset).
                    let inset = tree.used_padding(*box_id, style).top + style.border.top.width;
                    let grid = style.line_height_step_pt() > 0.0;
                    let mut splits = LineSplits::default();
                    // The first line of the piece being placed, and
                    // whether the whole block was already moved once.
                    let mut from = 0_usize;
                    let mut bounced = false;
                    // GH #191: walk every page break the block crosses,
                    // not only the first. Each pass places one piece:
                    // the lines from `from` on, starting on `page`.
                    while from < n {
                        let origin = rect.y + flow_offset_y + inset + splits.total();
                        let y_top = |i: usize| origin + inline.line_fragments[i].y_top;
                        let page = page_index_for(y_top(from), content_height) as usize;
                        let page_bottom = (page as f32 + 1.0) * content_height;
                        // The first line whose TOP lands on the next page:
                        // where the `locate`-by-top emit breaks on its own.
                        // Only a top clearly past the boundary counts. A
                        // top a hair above it is still on this page for
                        // `locate`, so that line must be moved explicitly
                        // (it then reads as straddling below).
                        let top_k = (from..n).find(|&i| y_top(i) >= page_bottom + 1e-3);
                        // GH #191: the first line whose BOTTOM runs past the
                        // page bottom. A line box is monolithic (CSS
                        // Fragmentation 3 §4.1), so one that starts on this
                        // page but does not fit it belongs to the next. The
                        // top rule alone left such a line straddling the
                        // page edge, the block overshot the content bottom,
                        // and every later block moved down by the overshoot,
                        // page after page.
                        let bottom_k = (from..n).find(|&i| {
                            origin + line_box_bottom(inline, i) > page_bottom + LINE_FIT_EPS_PT
                        });
                        // A line straddles exactly when the bottom rule
                        // breaks earlier than the top rule (no top break
                        // counts as "after the last line"). Without one
                        // both agree and the break is where it always was.
                        let straddles = match (bottom_k, top_k) {
                            (Some(b), Some(t)) => b < t,
                            (Some(_), None) => true,
                            (None, _) => false,
                        };
                        let Some(natural_k) = (if straddles { bottom_k } else { top_k }) else {
                            break;
                        };
                        // Issue 305: orphans and widows, counted within
                        // this piece. Skipped when neither asks for more
                        // than one line and no line has to move.
                        let clamped = if straddles || style.orphans > 1 || style.widows > 1 {
                            orphans_widows_split_index(
                                natural_k - from,
                                n - from,
                                style.orphans,
                                style.widows,
                            )
                            .map(|k| k + from)
                        } else {
                            Some(natural_k)
                        };
                        let k = match clamped {
                            Some(k) => k,
                            // No legal split on this page for the block's
                            // first piece: move the whole block to the next
                            // page so at least `orphans` lines stay
                            // together, then place it again from there.
                            // Only when it isn't already at a fresh page
                            // top (else it would loop) and when the page
                            // boundary genuinely splits it.
                            None if from == 0 && !bounced => {
                                bounced = true;
                                let top_after_offset = rect.y + flow_offset_y;
                                let block_page =
                                    page_index_for(top_after_offset, content_height) as usize;
                                let block_page_bottom = (block_page as f32 + 1.0) * content_height;
                                // Issue 419 — FRESH_TOP_EPSILON (not
                                // 1e-3) so a block this bounce already
                                // overshot past the boundary is read as
                                // flush and never re-bounced.
                                let at_fresh_page_top =
                                    (top_after_offset - block_page as f32 * content_height).abs()
                                        < FRESH_TOP_EPSILON;
                                if !at_fresh_page_top && (natural_k >= 1 || straddles) {
                                    // Overshoot the boundary by a sub-typographic
                                    // amount so the bounced block floors onto the
                                    // next page despite f32 rounding (see
                                    // PAGE_BOUNDARY_OVERSHOOT): without it the
                                    // block lands 1 ULP short and its first line
                                    // is stranded (the one-line orphan).
                                    flow_offset_y += block_page_bottom - top_after_offset
                                        + PAGE_BOUNDARY_OVERSHOOT;
                                    // Issue 313: back onto the receiving
                                    // page's grid (a no-op without a
                                    // `line-height-step`). The pieces are
                                    // placed from here, and their splits
                                    // turn off the later phase snap.
                                    flow_offset_y +=
                                        grid_phase_delta(*box_id, style, rect.y + flow_offset_y);
                                    continue;
                                }
                                natural_k
                            }
                            // A later piece already starts at a page top:
                            // there is nowhere better to put it, so the
                            // geometry decides.
                            None => natural_k,
                        };
                        if k <= from {
                            // Not even the piece's first line fits a page
                            // (a line taller than the page): nothing a
                            // split can fix.
                            break;
                        }
                        // A split the top-rule emit would not make on its
                        // own (a straddling line, or the widows clamp
                        // pulled it earlier) moves the tail to the next
                        // page top. Issue 313: with a baseline grid every
                        // break also re-phases the tail onto the receiving
                        // page's grid, so it is recorded even when the
                        // emit would break there by itself.
                        if Some(k) != top_k || grid {
                            let line = &inline.line_fragments[k];
                            let split_strip_y = y_top(k);
                            // Overshoot the boundary by a sub-typographic
                            // amount so the shifted tail floors onto the
                            // next page despite f32 rounding (see
                            // PAGE_BOUNDARY_OVERSHOOT).
                            let to_page_top =
                                (page_bottom - split_strip_y + PAGE_BOUNDARY_OVERSHOOT).max(0.0);
                            let delta = to_page_top
                                + grid_tail_delta(
                                    style,
                                    split_strip_y + line.baseline_offset_pt + to_page_top,
                                );
                            if delta > 0.0 {
                                splits.push(line.y_top, delta);
                            }
                        }
                        from = k;
                    }
                    if !splits.is_empty() {
                        pending_split_bump = Some(splits.total());
                        line_split_shifts.insert(*box_id, splits);
                    }
                }
            }

            // Issue 313 — second, idempotent phase snap.
            //
            // The Issue 292 footnote reservation and the Issue 305
            // orphans/widows clamp above can BOUNCE the whole block to
            // the next page top after the first snap ran, which lands it
            // at `page_top + PAGE_BOUNDARY_OVERSHOOT` — a position with
            // no relation to the grid. Re-running the snap re-acquires
            // the phase; on a block neither pass touched it returns
            // `0.0` and changes nothing (`phase_delta` is a no-op on an
            // already-aligned baseline).
            //
            // Suppressed when this block recorded a LINE split: the
            // split's tail delta was measured against the block's
            // current top, so shifting the block afterwards would land
            // the tail short of the page boundary it was aimed at. Such
            // a block keeps the phase the first snap gave it, and its
            // tail — which starts a fresh page — is re-phased by the
            // grid-aware tail delta computed at the split site.
            if !is_root && pending_split_bump.is_none() && !line_split_shifts.contains_key(box_id) {
                flow_offset_y += grid_phase_delta(*box_id, style, rect.y + flow_offset_y);
            }

            // Issue 313 — re-phase a block's lines across an IMPLICIT page
            // crossing.
            //
            // A paragraph taller than the space left on its page is not
            // bounced or split by any of the passes above: its lines are
            // simply `locate`d one by one, each landing on whatever page
            // its own strip y falls in. That preserves the *strip* phase,
            // which is only the same as the *page* phase when the page
            // content height happens to be an exact multiple of the step
            // — for a real book trim (158 mm ≈ 447.87 pt on a 12 pt grid)
            // it never is, so every page a paragraph spills onto would
            // inherit the previous page's phase and drift off the grid.
            //
            // The fix reuses the Issue 294 line-split plumbing: record the
            // first line whose baseline lands on a later page together
            // with the shift that puts it back on the grid. The emit walk
            // already moves every line at or after that y_top down by the
            // delta, and the deferred bump carries the same delta to
            // every following block, so the whole page below the crossing
            // stays in register.
            //
            // Since GH #191 the implicit-break pass above records a split
            // at every page break of a grid-bearing block, so this pass only
            // runs for blocks that pass leaves alone. It re-phases the first
            // crossing only; the Issue 292/294 footnote split also records
            // a single split.
            if !is_root && pending_split_bump.is_none() && !line_split_shifts.contains_key(box_id) {
                if let Some(inline) = has_inline_children(arena, *box_id)
                    .then(|| measurer.cached_for_box(*box_id))
                    .flatten()
                    .filter(|_| style.line_height_step_pt() > 0.0)
                {
                    let inset = tree.used_padding(*box_id, style).top + style.border.top.width;
                    let base = rect.y + flow_offset_y + inset;
                    let mut lines = inline
                        .line_fragments
                        .iter()
                        .filter(|l| l.baseline_offset_pt > 0.0)
                        .map(|l| (l.y_top, base + l.y_top + l.baseline_offset_pt));
                    if let Some((_, first_baseline)) = lines.next() {
                        let first_page = page_index_for(first_baseline, content_height);
                        let crossing =
                            lines.find(|&(_, b)| page_index_for(b, content_height) > first_page);
                        if let Some((y_top_local, baseline)) = crossing {
                            // The straddling line box is moved WHOLE onto
                            // the next page first (its top may still be a
                            // hair above the boundary — `locate` keys off
                            // the top, so without this its baseline would
                            // paint below the page's content box), then
                            // phase-corrected onto that page's grid. The
                            // overshoot mirrors every other bounce site
                            // (see PAGE_BOUNDARY_OVERSHOOT).
                            let next_page_top = (f32::from(u16::try_from(first_page).unwrap_or(0))
                                + 1.0)
                                * content_height;
                            let line_top_strip = base + y_top_local;
                            let to_page_top =
                                (next_page_top - line_top_strip + PAGE_BOUNDARY_OVERSHOOT).max(0.0);
                            let delta =
                                to_page_top + grid_tail_delta(style, baseline + to_page_top);
                            if delta > 0.0 {
                                line_split_shifts
                                    .insert(*box_id, LineSplits::single(y_top_local, delta));
                                pending_split_bump = Some(delta);
                            }
                        }
                    }
                }
            }

            block_offsets.insert(*box_id, flow_offset_y);
            // Issue 294 — apply the deferred line-split bump now that this
            // block's own offset is recorded, so its head lines stay on
            // the current page and every later block continues on the next.
            //
            // GH #191: the moved lines make the box taller (`box_growth`;
            // its auto-height ancestors grow after the walk, below), so
            // backgrounds, borders and clips reach the moved lines, and
            // everything after it moves down as far. Two exceptions:
            //   * a box with a fixed height grows only as far as its own
            //     bottom edge moved, below;
            //   * a float grows, but does not move the flow: the in-flow
            //     block after it anchors to the float's top through
            //     `flow_offset_y` (Issue 57 / 298) and would be pushed
            //     down beside it. Clearance sees the float's grown bottom.
            if let Some(total) = pending_split_bump.take() {
                // A fixed or capped height grows only by the splits above
                // its bottom edge (the space its moved lines left at the
                // page break), so it still holds the lines it held. Lines
                // that overflow it move nothing after it.
                let grown = if grows_with_content(*box_id) {
                    total
                } else {
                    let inset = tree.used_padding(*box_id, style).top + style.border.top.width;
                    line_split_shifts
                        .get(box_id)
                        .map_or(0.0, |s| s.shift_at(rect.h - inset))
                };
                if grown > 0.0 {
                    *box_growth.entry(*box_id).or_default() += grown;
                    if !float_top_set.contains(box_id) {
                        flow_offset_y += grown;
                    }
                }
            }
            // Issue 298 — a float-narrowed inline block renders taller
            // than taffy's `rect.h`. Add the surplus AFTER recording this
            // block's own offset so the block keeps its position but every
            // later sibling drops below the narrowed paragraph's real tail
            // (fixes the drop-cap paragraph overlapping the next paragraph
            // and the page-6 text-over-text). Zero for non-narrowed blocks
            // and every float-free document (the cell is empty on pass 1
            // and stays empty without floats), so the WASM-parity baseline
            // is unaffected.
            if let Some(extra) = narrow_extra_cell.borrow().get(box_id).copied() {
                flow_offset_y += extra;
            }

            // Issue 195 part D — if this is a multi-column container
            // whose splitter resolved a height different from taffy's,
            // queue a pending shift to fire when we leave the subtree.
            // The shift only fires when the container has SPANNERS —
            // for spanner-free multi-column containers the existing
            // page-flow loop already handles the column-rebalance via
            // the per-line `LinePlacement` records, so a redundant
            // outgoing shift would double-count (and breaks Issue 110 /
            // 136 / 153 float-in-column tests which rely on the in-flow
            // sibling positions matching taffy's natural y).
            if let Some(&cl_idx) = column_layout_by_container.get(box_id) {
                let cl = &column_layouts[cl_idx];
                if !cl.spanners.is_empty() {
                    let delta = cl.resolved_height - rect.h;
                    if delta.abs() > 1e-3 {
                        pending_container_shift = Some((*box_id, delta));
                    }
                }
            }

            // Issue 318 — `break-after: recto | verso`. Book usage is
            // almost entirely `break-before`, but CSS Fragmentation 3 §3
            // defines both and the spec asks for both. Symmetric to the
            // `break-before` arm: the break is taken at the box's BOTTOM
            // and the following content must open on a page of the
            // requested side.
            if !is_root && matches!(style.break_after, BreakValue::Recto | BreakValue::Verso) {
                let side = if style.break_after == BreakValue::Recto {
                    PageSide::Recto
                } else {
                    PageSide::Verso
                };
                let after_y = rect.y + rect.h + flow_offset_y;
                let at_boundary = content_height > 0.0
                    && (after_y % content_height).abs() < FRESH_TOP_EPSILON
                    && after_y > 1e-3;
                if let Some(sb) = resolve_side_break(after_y, content_height, side, at_boundary) {
                    if let Some(blank) = sb.blank_page {
                        blank_pages.insert(blank as usize);
                    }
                    flow_offset_y = sb.target_y - (rect.y + rect.h);
                }
            } else if !is_root && style.break_after == BreakValue::Page {
                // Issue 268 — symmetric to the `break-before` gate above.
                // If the box's bottom edge already lands exactly on a
                // page boundary (the box filled its page), the forced
                // break after it is satisfied — advancing one more page
                // would emit an empty page.
                // Issue 419 — FRESH_TOP_EPSILON (not 1e-3): when a
                // bounce overshot this box past a boundary and the box
                // fills its page exactly, its bottom carries the same
                // PAGE_BOUNDARY_OVERSHOOT past the next boundary; the
                // old tight gate misread that as mid-page and advanced
                // a further (nearly blank) page.
                let after_y = rect.y + rect.h + flow_offset_y;
                let cursor_at_page_boundary = content_height > 0.0
                    && (after_y % content_height).abs() < FRESH_TOP_EPSILON
                    && after_y > 1e-3;
                if !cursor_at_page_boundary {
                    flow_offset_y =
                        advance_to_next_page(after_y, content_height) - (rect.y + rect.h);
                }
            }

            // Issue 57 — mark this float as the pending anchor so the next
            // non-descendant block snaps back to its taffy y. The float's
            // own descendants short-circuit at the top of the loop.
            //
            // Issue 334 — a successive float of the same sequence no
            // longer OVERWRITES the anchor: the FIRST float's top is
            // what following content anchors to (its placed top is the
            // highest of the band by §9.5.1 rule 5). Every float of the
            // sequence still contributes its placed bottom to the
            // sequence band tracker consumed by BFC-establishing
            // followers.
            if float_top_set.contains(box_id) {
                if pending_float_anchor.is_none() {
                    pending_float_anchor = Some((*box_id, rect.y + flow_offset_y));
                }
                if let Some(&bot) = float_placed_bot.get(box_id) {
                    // Grown by the float's own line splits (GH #191).
                    let bot = bot + box_growth.get(box_id).copied().unwrap_or(0.0);
                    if bot > pending_anchor_seq_bot {
                        pending_anchor_seq_bot = bot;
                    }
                }
            }
        }
        // Rows still open at the end of the document.
        while let Some((row, row_start, row_end)) = flex_rows_open.pop() {
            flow_offset_y = flow_offset_y.max(row_end);
            if let Some(start) = row_start.filter(|_| grows_with_content(row)) {
                let moved = flow_offset_y - start;
                if moved > 1e-3 {
                    *box_growth.entry(row).or_default() += moved;
                }
            }
        }
        // GH #191: an auto-height block ends below its last in-flow child,
        // wherever the page flow moved that child: by line splits, by
        // moving whole blocks to the next page, or by forced breaks. Its
        // laid-out `rect.h` knows none of that, so it grows by how much
        // further down the child's bottom ended up than its own top. What
        // moves the flow after the last child (its `break-after`, say)
        // does not grow it. Children before parents: reverse document
        // order.
        for &id in block_order.iter().rev() {
            if id == arena.root
                || !matches!(arena.get(id), Box::Block { .. })
                || !grows_with_content(id)
                || out_of_flow.root(id).is_some()
            {
                continue;
            }
            let (Some(&own), Box::Block { children, .. }) = (block_offsets.get(&id), arena.get(id))
            else {
                continue;
            };
            let last_in_flow = children.iter().rev().find_map(|&c| {
                let in_flow = !float_top_set.contains(&c)
                    && !matches!(
                        arena.get(c).style().position,
                        otisk_style::css::property::PositionValue::Absolute
                            | otisk_style::css::property::PositionValue::Fixed
                            | otisk_style::css::property::PositionValue::Running(_)
                    );
                let offset = block_offsets.get(&c).copied().filter(|_| in_flow)?;
                Some(offset + box_growth.get(&c).copied().unwrap_or(0.0))
            });
            if let Some(child_end) = last_in_flow {
                let moved = child_end - own;
                if moved > 1e-3 {
                    *box_growth.entry(id).or_default() += moved;
                }
            }
        }
        PaginationResult {
            block_offsets,
            line_split_shifts,
            box_growth,
            blank_pages,
        }
    };

    // Named pages — a page takes the start value of the first in-flow
    // block that starts on it (CSS Paged Media 3 §3.2: an `auto` wrapper
    // carries its first child's). A page no block starts on continues the
    // page before it (a named box running over several pages); a blank
    // page a `recto` / `verso` break inserted takes the name of the page
    // after it. Empty when no box sets `page`.
    let page_names_of = |block_offsets: &BTreeMap<BoxId, f32>,
                         inserted_blank_pages: &std::collections::BTreeSet<usize>|
     -> BTreeMap<usize, Option<String>> {
        let mut names: BTreeMap<usize, Option<String>> = BTreeMap::new();
        if !page_values.is_empty() {
            let mut last_page = 0usize;
            let mut zero_height_names: BTreeMap<usize, Option<String>> = BTreeMap::new();
            for box_id in &block_order {
                if *box_id == arena.root || out_of_flow.anchor(*box_id).is_some() {
                    continue;
                }
                let Some(rect) = tree.boxes.get(box_id).copied() else {
                    continue;
                };
                let top = rect.y + block_offsets.get(box_id).copied().unwrap_or(0.0);
                let page = page_index_for(top.max(0.0), content_height) as usize;
                let bottom = page_index_for((top + rect.h).max(0.0), content_height) as usize;
                last_page = last_page.max(page).max(bottom);
                // A zero-height block (an empty spacer `<div>`, a box whose
                // only children are absolutely positioned) names its page
                // only when no block with height starts there.
                if rect.h <= 0.0 {
                    zero_height_names
                        .entry(page)
                        .or_insert_with(|| page_values.get(box_id).and_then(|v| v.0.clone()));
                    continue;
                }
                names
                    .entry(page)
                    .or_insert_with(|| page_values.get(box_id).and_then(|v| v.0.clone()));
            }
            for (page, name) in zero_height_names {
                names.entry(page).or_insert(name);
            }
            // A box can report an absurd height (`height: 1e9pt`): never walk
            // past the page cap the rest of the flow honours.
            let last_page = last_page.min(max_pages.saturating_sub(1));
            for page in 0..=last_page {
                if names.contains_key(&page) {
                    continue;
                }
                let name = if inserted_blank_pages.contains(&page) {
                    names.range(page + 1..).next().and_then(|(_, n)| n.clone())
                } else {
                    page.checked_sub(1)
                        .and_then(|p| names.get(&p).cloned().flatten())
                };
                names.insert(page, name);
            }
        }
        names
    };

    // Every box in the order it paints; the walk of step 3 says why.
    let mut doc_order: Vec<BoxId> = Vec::with_capacity(tree.boxes.len());
    collect_all_in_doc_order(arena, arena.root, &mut doc_order);

    // Issue 314 — the document's baseline-grid step: the step of the
    // OUTERMOST box in document order that declares a positive one.
    //
    // `line-height-step` is an inherited element property, so strictly
    // speaking a document can carry several grids; the facing-page
    // register is a property of the *sheet* and needs exactly one
    // number. Taking the outermost declaration picks the grid the bulk
    // of the text inherits (`body { line-height-step: 12pt }` on a
    // book) and ignores any inner override, which is the only choice
    // that keeps the ladder a document-wide constant. A document that
    // declares two genuinely different steps has no single ladder to
    // register against — see `Document::baseline_grid_step_pt`.
    //
    // `0.0` for every document that never sets the property — the
    // by-default no-op the whole issue's byte-identity rests on.
    let baseline_grid_step_pt = doc_order
        .iter()
        .find_map(|&id| {
            let step = arena.get(id).style().line_height_step_pt();
            (step > 0.0).then_some(step)
        })
        .unwrap_or(0.0);

    // Decides the page of artwork; the names of the pages come with each
    // pagination.
    let no_page_names = BTreeMap::new();
    let unnamed_artwork = ArtworkPages {
        out_of_flow: &out_of_flow,
        flow: Paging::flow(content_height, margins),
        page_rules,
        page_names: &no_page_names,
        base: page_base,
        spread_grid: grid::BaselineGrid::for_spread(baseline_grid_step_pt),
    };

    // Issue 292 / 292.A — bounded fixed-point footnote-area reservation.
    //
    // Pass 1: paginate with the full `content_height` on every page (no
    // reservation). This yields the provisional body flow and thus the
    // page each footnote *call* lands on. For a footnote-free document
    // `measure_footnote_area_heights` returns an empty vector, the
    // reservation stays all-zero, the loop below is skipped, and we keep
    // the pass-1 result verbatim — byte-identical to the pre-Issue-292
    // flow (the WASM-parity baseline).
    //
    // Pass 2+: reserve **exactly** the band the current flow's footnotes
    // need on each page (the actual per-page measurement — NOT a
    // monotone max-envelope across passes), re-paginate, and re-measure.
    // When the reservation a flow needs equals the reservation it was
    // paginated against (within `RESERVE_EPS`), we have a fixed point:
    // the body fills down to just above the real footnote band with no
    // over-reservation gap. This is the common, stable case (e.g.
    // `examples/paper` page 1: footnote 3's call lives in section 3's
    // *second* paragraph, so pulling section 3's heading + first
    // paragraph onto page 1 adds no footnote to page 1 — the band stays
    // at footnotes 1+2 and the iteration settles there).
    //
    // The genuine oscillation risk is a footnote call sitting right at a
    // page boundary whose page flips with the reservation: reserve →
    // call moves to next page → band shrinks → call moves back → band
    // grows → … a 2-cycle. We detect it by remembering the previous
    // reservation and, when the new one matches it (i.e. we are about to
    // revisit a state we already paginated two steps ago), resolve the
    // cycle deterministically toward the NON-overlapping side: reserve
    // the element-wise max of the two cycle states and re-paginate once
    // against that. Over-reservation is then confined to the rare real
    // oscillation, never applied to a stable fixed point.
    let mut pagination = paginate(&[]);
    // Issue 298 — corrective pass for float-narrowing surplus height.
    // Pass 1 ran with no surplus; recompute it from pass 1's flowed
    // offsets (now the floats sit on their real pages) and re-paginate so
    // the surplus pushes every block below a narrowed paragraph's true
    // tail. No-op for float-free documents (the map stays empty), so the
    // WASM-parity baseline keeps pass 1 verbatim. The surplus moves a
    // float and the block it narrows together, so a single corrective
    // pass is stable (the relative geometry it is measured from doesn't
    // change). The footnote-reservation loop below then runs on top of
    // the corrected flow.
    if !exclusion_zones.is_empty() {
        let extras = compute_narrow_extras(&pagination.block_offsets);
        if !extras.is_empty() {
            *narrow_extra_cell.borrow_mut() = extras;
            pagination = paginate(&[]);
        }
    }
    if !footnotes.is_empty() {
        // Per-page band heights this flow's footnotes need. The footnote
        // → page assignment reads both the block offsets AND (Issue 294)
        // the line-split shifts, so a footnote whose call lands on a
        // split paragraph's *tail* is reserved on the page its call line
        // moved to.
        let measure = |result: &PaginationResult| -> Result<Vec<f32>, AssembleTimeout> {
            measure_footnote_area_heights(
                arena,
                footnotes,
                content_width,
                content_height,
                font_provider,
                &result.block_offsets,
                &result.line_split_shifts,
                &measurer,
                &tree,
                &ArtworkPages {
                    page_names: &page_names_of(&result.block_offsets, &result.blank_pages),
                    ..unnamed_artwork
                },
                &result.box_growth,
                max_pages,
                page_rules,
                deadline,
            )
        };
        // Issue 343 — the fixed-point iteration itself (pass cap,
        // 2-cycle detection, over-reserving fallback) lives in
        // `run_reservation_passes` so its `!settled` fallback is
        // unit-testable with synthetic reservation vectors. The
        // call sequence is identical to the pre-343 inline loop.
        let (settled_pagination, outcome) =
            run_reservation_passes(pagination, deadline, |r| paginate(r), measure)?;
        pagination = settled_pagination;
        // Did not settle within the cap (neither a fixed point nor a
        // clean 2-cycle — a longer cycle or drift); the driver already
        // fell back to the safe over-reserving element-wise max so the
        // emitted band can never paint over body content. Debug-only
        // note; compiled out of release / WASM so it can't perturb the
        // byte-identical output.
        #[cfg(debug_assertions)]
        if outcome == ReservationOutcome::Unsettled {
            eprintln!(
                "footnote-area reservation did not settle within {} passes; \
                 keeping the over-reserving body flow (Issue 292)",
                MAX_RESERVATION_PASSES
            );
        }
        let _ = outcome;
    }
    // Issue 294 — settle the final flow into the block offsets the emit
    // walk consumes, plus the per-block line-split records the inline
    // emit applies (lines at/after the split shift down one page). Both
    // are empty for a footnote-free document, so the emit path is
    // byte-identical to the pre-Issue-292 flow on the WASM-parity
    // baseline.
    let PaginationResult {
        block_offsets,
        line_split_shifts,
        box_growth,
        // Issue 318 — the SETTLED pass's blank-page set (the footnote
        // fixed point can re-paginate several times; only the flow the
        // emit walk consumes may name blanks).
        blank_pages: inserted_blank_pages,
    } = pagination;

    let page_names = page_names_of(&block_offsets, &inserted_blank_pages);

    // ---- 2b. Issue 298 — lift every float exclusion zone into the
    //          flowed multi-page strip y-space.
    //
    // `compute_float_placements` runs BEFORE pagination, so its zones
    // carry the float's taffy (content-strip) `y_top` / `y_bot` with no
    // flow offset. The inline-bearing blocks the emit walk narrows are
    // compared in the FLOWED strip (`rect.y + block_offsets[ancestor]`,
    // where page N starts at `N * content_height`). Comparing the two
    // frames directly let a float on page N narrow lines on page N+1
    // (symptom B: the chapter-1 `fig-right` figure narrowed a paragraph
    // two pages later, on a page with no image). We add each float's
    // own flow offset (`block_offsets[zone.box_id]`, the offset the
    // float box itself was paginated to) to its zone so the zone lands
    // on the page the float actually occupies; the overlap filter then
    // naturally clips intrusion to that page (a float in `[N·h, (N+1)·h)`
    // can't overlap a block in `[(N+1)·h, …)`). Empty `exclusion_zones`
    // (every float-free document, the WASM-parity baseline) yields an
    // empty flowed list and the narrowing pass short-circuits exactly as
    // before — byte-identical.
    let exclusion_zones_flowed: Vec<FloatPlacement> = exclusion_zones
        .iter()
        .map(|z| {
            let off = block_offsets.get(&z.box_id).copied().unwrap_or(0.0);
            let mut zf = z.clone();
            zf.y_top += off;
            zf.y_bot += off;
            zf
        })
        .collect();
    // GH #191 review: for `clear` only, a float whose lines moved to the
    // next page reaches that much lower, so a cleared block clears its
    // moved lines too. The lines beside the float keep the laid-out zones:
    // they were broken at the widths those give.
    let clearance_zones: Vec<FloatPlacement> = exclusion_zones_flowed
        .iter()
        .map(|z| {
            let mut zf = z.clone();
            zf.y_bot += box_growth.get(&z.box_id).copied().unwrap_or(0.0);
            zf
        })
        .collect();

    // ---- 3. Walk every laid-out box in BoxId order, attribute it to a
    //         block ancestor (so we know which offset to apply), and
    //         dispatch each emit (background, border, glyphs) per-page.
    // Issue 195 part D — `ancestor_map_early` (built before the
    // block_offsets loop for the pending-container-shift descendant
    // check) is reused here via a clone so the closure's borrow
    // doesn't conflict. The map is small (BoxId → BoxId) and the
    // clone is a one-shot.
    let ancestor_map = ancestor_map_early.clone();
    // Issue 77 — set of boxes that descend from (or themselves carry) a
    // non-white, non-transparent `background-color`. Feeds the
    // `-gs-overprint-fill: auto` heuristic at glyph-emit time: pure-
    // black text whose owning box is in this set flips to overprint =
    // true. Empty for documents whose authors never set
    // `background-color` to anything other than the default — the
    // WASM-parity baseline fixtures all hit this fast path and the
    // produced PDF bytes stay byte-identical to the pre-Issue-77 emit.
    let colored_bg_ancestor_set = build_colored_bg_ancestor_set(arena);
    // Issue 80 — for each box, the nearest ancestor (exclusive) that may
    // open a transparency group (blend mode, mask or opacity), or `None`.
    // The per-box loop walks it to find the group a box paints in. Empty
    // for documents without any of those — the WASM-parity baseline keys
    // off this fast path.
    let blend_parent_box: BTreeMap<BoxId, BoxId> = build_blend_parent_map(arena);

    // One bucket per page. We push fragments into `pages_fragments[i]`
    // and drop into the overflow bucket once the cap is hit. The vec
    // grows on demand. Buckets that end up with no fragments are NOT
    // collapsed — every bucket materialises as a [`Page`] in step 4,
    // so an empty bucket becomes a genuinely blank page. That is
    // deliberate: forced breaks and tall trailing flow content (an
    // end-of-document spacer block — see the Issue 359 slot-ensure
    // below) legitimately produce blank pages, matching Prince.
    // Phantom blank pages from over-tall UN-balanced multi-column
    // strips / clipped subtrees are prevented at slot-ensure time by
    // the Issue 359/363 extent-probe clamps, not by a collapse pass
    // (Issue 430 comment fix).
    let pages_fragments: std::cell::RefCell<Vec<Vec<Fragment>>> =
        std::cell::RefCell::new(Vec::new());
    // Issue 80 — parallel to `pages_fragments`. Each entry names the box
    // whose transparency group (blend mode, mask or opacity) is the
    // innermost one enclosing the fragment, or `None` for the page's own
    // stream. Groups are per page: the box is turned into that page's
    // `BlendGroupId` when the pages are materialised
    // (`materialise_page_groups`), so a box that runs over a page break
    // gets a group on every page it paints on. Wrapped in a `RefCell` so
    // both the `push` closure and the per-iteration code can mutate it.
    let pages_blend_owners: std::cell::RefCell<Vec<Vec<Option<BoxId>>>> =
        std::cell::RefCell::new(Vec::new());
    // What each group-opening box asks for, keyed by the box.
    let group_specs: std::cell::RefCell<BTreeMap<BoxId, GroupSpec>> =
        std::cell::RefCell::new(BTreeMap::new());
    // Issue 80 — set by each per-box loop iteration to the box whose
    // group the fragments pushed during that iteration belong to, or
    // `None` for the page's own stream. The `push` closure reads it.
    let current_blend_owner: std::cell::Cell<Option<BoxId>> = std::cell::Cell::new(None);
    let mut dropped: u32 = 0;
    // Issue 52 — DOM-node-id → page-index map for every box whose
    // computed style declares a non-empty `string-set`. Populated
    // inside the per-box loop below; the margin-box emitter folds
    // (BuildResult::string_set_captures, this map) into the per-page
    // rolling string map. Empty when no element declares `string-set`
    // — the WASM-parity baseline fixtures hit this branch.
    let mut string_set_node_pages: BTreeMap<otisk_dom::NodeId, usize> = BTreeMap::new();
    // Issue 53 — accumulator for the document-wide id-position map.
    // Populated when a box that carries an HTML `id` attribute is
    // placed (via `element_ids`); the PDF emit pass folds this into
    // `/Dest [page /XYZ x y null]` annotations for internal
    // `href="#id"` references. Empty for documents without any `id`-
    // bearing elements — the WASM-parity baseline keys off this
    // byte-identical fast path.
    let mut element_positions: BTreeMap<String, ElementPosition> = BTreeMap::new();
    // Issue 54 — DOM-node-id → resolved page position map for every
    // heading captured by the box-tree builder. We collect the set
    // of NodeIds we're interested in up-front so the doc-order walk
    // below can record positions in O(1) per box rather than
    // re-scanning the heading list. The map is keyed on `NodeId`
    // (not `BoxId`) because a heading element's `dom_node` is
    // stable across the box-tree → layout → emit pipeline. Empty
    // for documents without any heading element — the WASM-parity
    // baseline fixtures hit this branch and the `/Outlines` entry
    // is omitted from the catalog.
    let heading_nodes: std::collections::BTreeSet<otisk_dom::NodeId> =
        heading_outline.iter().map(|h| h.dom_node).collect();
    let mut heading_positions: BTreeMap<otisk_dom::NodeId, ElementPosition> = BTreeMap::new();

    let mut push = |page_idx: usize, fragment: Fragment, dropped: &mut u32| {
        if page_idx >= max_pages {
            *dropped = dropped.saturating_add(1);
            return;
        }
        let mut pf = pages_fragments.borrow_mut();
        let mut po = pages_blend_owners.borrow_mut();
        while pf.len() <= page_idx {
            pf.push(Vec::new());
            po.push(Vec::new());
        }
        // A group's `/BBox` is measured from its fragments when the page
        // is materialised (`group_bboxes`).
        pf[page_idx].push(fragment);
        po[page_idx].push(current_blend_owner.get());
    };

    // Walk the arena in **document order** (parent before children)
    // rather than `BTreeMap`'s BoxId order. The two diverge whenever a
    // container's own BoxId is allocated AFTER its children's — which
    // is what `box_tree::build` does for every container type (children
    // push themselves into the arena first, then the parent computes
    // its id from `arena.boxes.len()`). Painter's algorithm requires
    // parent-before-children so a container's background colour /
    // background-image lands *underneath* its children's content; a
    // BoxId-ordered walk for `<div style="bg:gray"><span style="bg:blue">…</span></div>`
    // would emit blue then gray and the gray would occlude the blue
    // (the audit caught exactly this case in the `flexbox_row`
    // fixture, 2026-05-14 — see Phase 2 audit task #50, FU5).
    // Determinism still holds: document order is a pure function of
    // the box tree and the box tree is deterministic. The order itself
    // (`doc_order`) is collected above the footnote reservation.

    // Issue 369 — does the document declare any explicit `z-index`? When
    // it does NOT, the table-cell splice below is skipped and cells append
    // in the legacy phase-3b order, keeping the fragment stream byte-
    // identical to HEAD for the entire all-auto corpus. When it DOES, the
    // table-cell paint phase honours the wrapper's stacking layer (probes
    // 2c/2e) by splicing each table's cells into the page fragment list at
    // the document-order slot the wrapper painted into, rather than
    // appending them after everything.
    let z_layering_active = document_has_explicit_z_index(arena);
    // Issue 369 — per table-wrapper splice point, captured during the main
    // doc-order walk: `wrapper_splice[wrapper] = (page_idx → frag index
    // immediately after the wrapper's own fragments)`. Only populated when
    // `z_layering_active`; phase 3b inserts each table's cell fragments
    // there so a positioned table moves as a unit in the z order.
    let mut wrapper_splice: BTreeMap<BoxId, BTreeMap<usize, usize>> = BTreeMap::new();

    // Issue 57 — accumulated extra-y offset from `clear` advances.
    // When a non-floated block declares `clear: left | right | both`
    // and at least one preceding float on the matching side is still
    // active at its content-strip y, we shove the block (and every
    // box that follows in document order) down by the clearance gap.
    // The accumulator survives across siblings so a single `clear`
    // directive deep in the tree propagates to every later sibling
    // without an additional pass — mirroring how `flow_offset_y`
    // handles `break-before: page`. Always `0.0` when `floats` is
    // empty (the WASM-parity baseline keys off this).
    let mut clearance_offset: f32 = 0.0;
    // Per-block-ancestor clearance memo so descendants pick up the
    // same clear-advance as their containing block. Empty when there
    // are no floats — short-circuits inside `clearance_advance`.
    let mut block_clearance: BTreeMap<BoxId, f32> = BTreeMap::new();
    // Per out-of-flow root, the page its subtree is kept whole on; per box
    // of a divided subtree, how it moves with the text lines in it; and
    // where each anchor painted (strip top, height), recorded as the walk
    // passes it so the root sees its anchor's real position (float
    // placement, clearance and spanner relocation included).
    let mut artwork_pages: BTreeMap<BoxId, usize> = BTreeMap::new();
    let mut artwork_moves: BTreeMap<BoxId, BoxMove> = BTreeMap::new();
    let mut anchor_extents: BTreeMap<BoxId, (f32, f32)> = BTreeMap::new();
    // How far clearance or a spanner's relocation moved each anchor from
    // where the flow put it.
    let mut anchor_moves: BTreeMap<BoxId, f32> = BTreeMap::new();
    let oof_anchors = out_of_flow.anchors();
    // Where the walk painted each table wrapper inside artwork (strip x,
    // strip top): its cells, emitted after the walk, go with it.
    let mut artwork_tables: BTreeMap<BoxId, (f32, f32)> = BTreeMap::new();
    let flow_paging = Paging::flow(content_height, margins);
    let artwork = ArtworkPages {
        page_names: &page_names,
        ..unnamed_artwork
    };
    // A box's position in the walk; a descendant always comes after its
    // ancestors. `close_envelopes` orders by it.
    let seq_of: BTreeMap<BoxId, usize> =
        doc_order.iter().enumerate().map(|(i, &b)| (b, i)).collect();

    for &box_id in &doc_order {
        let Some(mut rect) = tree.boxes.get(&box_id).copied() else {
            continue;
        };
        // GH #191: a box whose lines (or whose descendants' lines) moved
        // down to the next page is that much taller, so its background,
        // border, clips and report reach the moved lines.
        if let Some(&growth) = box_growth.get(&box_id) {
            rect.h += growth;
        }

        // Close the `overflow: hidden` clips, `clip-path`s, opacities and
        // transforms of every box the walk has left (the stacks' tops that
        // are not an ancestor of this box), innermost first. Each injects
        // its `*Begin` at its recorded snapshot (a clip also wraps pages
        // its subtree allocated, Issue 363) and its `*End` at the page
        // tail.
        close_envelopes(
            &mut pending_clips,
            &mut pending_clip_paths,
            &mut pending_transforms,
            &seq_of,
            &|b| !is_descendant_of(box_id, b),
            &mut pages_fragments.borrow_mut(),
            &mut pages_blend_owners.borrow_mut(),
            content_height,
            margins,
        );

        // Snapshot per-page fragment counts at the start of this box's
        // emit so a non-identity `transform` can retroactively open a
        // `Fragment::TransformBegin` envelope in front of the box's own
        // fragments (its `TransformEnd` follows the subtree; see
        // `PendingTransform`). The snapshot is a single borrow up front,
        // and nothing happens when the box's transform is identity.
        let has_transform = !arena.get(box_id).style().transform.is_identity();
        let transform_snapshot: BTreeMap<usize, usize> = if has_transform {
            let pf = pages_fragments.borrow();
            pf.iter()
                .enumerate()
                .map(|(i, page)| (i, page.len()))
                .collect()
        } else {
            BTreeMap::new()
        };
        // The group this box's parent paints into, resolved with the box's
        // own group below; the transform envelope belongs to it.
        let mut transform_owner: Option<BoxId> = None;
        // Issue 196 — `overflow: hidden` clip envelope. Like the
        // transform envelope, the clip must enclose every
        // fragment painted by this box AND every descendant. We emit `ClipBegin` at
        // the per-page snapshot points right now and record the
        // box-id as a `pending_clip_close` that fires when the loop
        // first encounters a non-descendant block. The descendant
        // membership check reuses `is_descendant_of` from Part D.
        let overflow_hidden = matches!(
            arena.get(box_id).style().overflow,
            otisk_style::css::property::OverflowValue::Hidden
        );
        // Issue 490 — an out-of-flow subtree takes its anchor's offset.
        // For blocks that is what the pagination pass already recorded;
        // it matters for an absolute `<img>` / `<svg>`, which has no
        // offset of its own and would otherwise borrow its direct parent
        // block's, not its containing block's.
        let offset = out_of_flow
            .anchor(box_id)
            .and_then(|a| block_offsets.get(&a))
            .or_else(|| ancestor_map.get(&box_id).and_then(|a| block_offsets.get(a)))
            .copied()
            .unwrap_or_else(|| block_offsets.get(&box_id).copied().unwrap_or(0.0));

        // Issue 57 — figure-float deltas. If this box is the float
        // (or a descendant of one), apply the recorded shift before
        // anything else consults `rect`. Empty `float_placements`
        // short-circuits the lookup — the WASM-parity baseline never
        // enters this branch.
        let float_delta = float_placements.get(&box_id);
        let rect = if let Some(fp) = float_delta {
            // Issue 349 — a `width: auto` float whose shrink-to-fit
            // width came from BLOCK / TABLE children paints its own
            // border-box at the shrunk width (taffy stretched it to
            // the containing block, so its background/border would
            // otherwise paint full-width over the text wrapping beside
            // it). Scoped to `float_block_shrink` members only — the
            // inline-only drop-cap floats keep the pre-349 paint rect
            // byte-for-byte.
            let w = if box_id == fp.box_id && float_block_shrink.contains(&box_id) {
                float_shrink_to_fit
                    .get(&box_id)
                    .map_or(rect.w, |stf| stf.min(rect.w))
            } else {
                rect.w
            };
            Rect {
                x: rect.x + fp.delta_x,
                y: rect.y + fp.delta_y,
                w,
                h: rect.h,
            }
        } else {
            rect
        };

        // Issue 57 — pick up the containing-block's accumulated
        // clearance advance, then apply this box's own clear (only
        // meaningful on a block). Non-floated blocks consult the
        // active-floats list; a hit pushes the block down.
        //
        // Important: blocks INSIDE a float don't accumulate their own
        // clearance (they're laid out relative to the float's local
        // origin, not the body flow), so we early-return the parent
        // memo for any float descendant.
        let style = arena.get(box_id).style();
        // Issue 205 — CSS Box 3 / CSS Display 3 §11. When this box's
        // OWN computed visibility resolves to `Hidden` (or `Collapse`,
        // which v1 maps to the same suppression path) we must not emit
        // any paint fragments for this box — background, border,
        // box-shadow, image, inline glyphs all get suppressed. Layout
        // still runs (the box keeps its reserved space) and the
        // cascade-inherited descendant default of `Hidden` is what
        // hides children unless they re-declare `visibility: visible`,
        // in which case THEIR iteration of this loop sees `Visible` on
        // their own style and paints normally.
        let visibility_hidden = matches!(
            style.visibility,
            otisk_style::css::property::VisibilityValue::Hidden
                | otisk_style::css::property::VisibilityValue::Collapse
        );
        let style_clear = style.clear;
        let is_float_box = float_delta.is_some();
        let mut box_clearance = if let Some(anchor) = out_of_flow.anchor(box_id) {
            // An out-of-flow subtree, floats in it included, moves with its
            // containing block.
            anchor_moves.get(&anchor).copied().unwrap_or(0.0)
        } else if is_float_box {
            0.0
        } else {
            // Inherit from nearest block ancestor (already populated
            // by a previous iteration thanks to document-order walk).
            ancestor_map
                .get(&box_id)
                .and_then(|a| block_clearance.get(a).copied())
                .unwrap_or(0.0)
        };
        if !is_float_box && !exclusion_zones_flowed.is_empty() {
            if let Box::Block { .. } = arena.get(box_id) {
                let cy = rect.y + offset + box_clearance;
                // Issue 298 — `cy` is in the flowed multi-page strip, so
                // the float bands must be too (see the
                // `exclusion_zones_flowed` derivation): a `clear: both`
                // sibling drops below a float on the SAME page, not below
                // a float two pages back whose content-strip y happened
                // to sit lower.
                let advance = clearance_advance(style_clear, cy, &clearance_zones);
                if advance > 0.0 {
                    box_clearance += advance;
                    if clearance_offset < box_clearance {
                        clearance_offset = box_clearance;
                    }
                }
            }
            block_clearance.insert(box_id, box_clearance);
        }
        // Issue 195 part B — `column-span: all` spanner relocation
        // is now active. When this box is a recorded spanner of a
        // multi-column container, replace its strip-y with the
        // container-relative band position the splitter computed,
        // and widen the paint rect to the container's content-box
        // width. Lines around the spanner consult
        // `LinePlacement::pre_spanner_offset` so their y-in-container
        // skips past the spanner band.
        let (mut shifted_y, mut rect) = if let Some(&(container_strip_y, y_in_container, outer_w)) =
            spanner_overrides.get(&box_id)
        {
            (
                container_strip_y + y_in_container,
                Rect {
                    x: rect.x,
                    y: rect.y,
                    w: outer_w,
                    h: rect.h,
                },
            )
        } else {
            (rect.y + offset + box_clearance, rect)
        };

        // The page an out-of-flow subtree paints on: that of its
        // containing block, not the one its own top happens to fall on
        // (full-bleed artwork at `top: -5mm` on page 2 has a strip y
        // inside page 1, and art at `bottom: -5mm` reaches into page 2).
        // Decided once at the subtree's root; every descendant follows it,
        // so children stay on their art. See `placement`.
        let artwork_root = out_of_flow.root(box_id);
        let artwork_page: Option<usize> = match artwork_root {
            None => None,
            Some(root) if root != box_id => artwork_pages.get(&root).copied(),
            Some(_) => {
                let container = out_of_flow.anchor(box_id).and_then(|anchor| {
                    anchor_extents.get(&anchor).copied().or_else(|| {
                        let r = tree.boxes.get(&anchor)?;
                        let off = block_offsets.get(&anchor).copied().unwrap_or(0.0);
                        Some((r.y + off, r.h))
                    })
                });
                let page = container.and_then(|c| {
                    artwork.page_of(
                        c,
                        StripBox {
                            x: rect.x + margins.left,
                            top: shifted_y,
                            w: rect.w,
                            h: rect.h,
                        },
                    )
                });
                if let Some(page) = page {
                    artwork_pages.insert(box_id, page);
                } else {
                    // Where this walk is about to paint each box of the
                    // subtree and its lines.
                    let root_clearance = out_of_flow
                        .anchor(box_id)
                        .and_then(|anchor| anchor_moves.get(&anchor).copied())
                        .unwrap_or(0.0);
                    let place = |b: BoxId| -> Option<LaidOut> {
                        let r = tree.boxes.get(&b)?;
                        let b_box = arena.get(b);
                        let b_style = b_box.style();
                        let top = if let Some(&(container_y, y, _)) = spanner_overrides.get(&b) {
                            container_y + y
                        } else if b == box_id {
                            shifted_y
                        } else if let Some(fp) = float_placements.get(&b) {
                            r.y + fp.delta_y + offset + root_clearance
                        } else {
                            let top = r.y + offset + root_clearance;
                            let clears = !exclusion_zones_flowed.is_empty()
                                && matches!(b_box, Box::Block { .. });
                            if clears {
                                top + clearance_advance(b_style.clear, top, &clearance_zones)
                                    .max(0.0)
                            } else {
                                top
                            }
                        };
                        Some(LaidOut {
                            top,
                            h: r.h,
                            content_bottom: top + r.h
                                - tree.used_padding(b, b_style).bottom
                                - b_style.border.bottom.width,
                        })
                    };
                    let lines = |b: BoxId| -> Vec<(f32, f32)> {
                        let b_style = arena.get(b).style();
                        if !has_inline_children(arena, b)
                            || b_style.writing_mode
                                != otisk_style::css::property::WritingModeValue::HorizontalTb
                        {
                            return Vec::new();
                        }
                        if let Some(cl) = container_for_block
                            .get(&b)
                            .and_then(|&i| column_layouts.get(i))
                        {
                            let (Some(cr), Some(co), Some(inline)) = (
                                tree.boxes.get(&cl.container),
                                block_offsets.get(&cl.container),
                                cl.inline_overrides.get(&b),
                            ) else {
                                return Vec::new();
                            };
                            return line_extents(inline)
                                .enumerate()
                                .filter_map(|(i, (_, h))| {
                                    let p = cl.placements.get(&(b, i))?;
                                    let y = cr.y
                                        + co
                                        + (p.batch_index as f32) * cl.column_height
                                        + p.pre_spanner_offset
                                        + p.y_in_column;
                                    Some((y, h))
                                })
                                .collect();
                        }
                        let (Some(laid), Some(inline)) = (place(b), measurer.cached_for_box(b))
                        else {
                            return Vec::new();
                        };
                        let content_top =
                            laid.top + tree.used_padding(b, b_style).top + b_style.border.top.width;
                        line_extents(inline)
                            .map(|(y, h)| (content_top + y, h))
                            .collect()
                    };
                    artwork_moves.append(&mut artwork.moves(
                        flow_paging,
                        box_id,
                        &ArtworkLayout {
                            arena,
                            place: &place,
                            lines: &lines,
                            has_columns: &|b| column_layouts.iter().any(|cl| cl.container == b),
                        },
                    ));
                }
                page
            }
        };
        let paging = flow_paging.whole_on(artwork_page);
        // In divided artwork a box goes down with the content above it and
        // grows when its own moved lines need the room.
        let own_move = artwork_root.and_then(|_| artwork_moves.get(&box_id));
        let box_move = own_move.map_or(0.0, |m| m.shift);
        if let Some(own_move) = own_move {
            rect.h += own_move.growth;
            shifted_y += box_move;
            box_clearance += box_move;
        }
        // The y of the box's top edge on a page, for the clips around its
        // content. Divided artwork goes on from page to page, so on the
        // pages after its first one the edge lies above the page. A box in
        // the flow has the y of its first page on every page.
        let divided = artwork_root.is_some() && artwork_page.is_none();
        let top_edge = shifted_y;
        let clip_y_on = |page_idx: usize| {
            if divided {
                top_edge - page_idx as f32 * content_height + margins.top
            } else {
                paging.locate(top_edge).1
            }
        };
        if oof_anchors.contains(&box_id) {
            anchor_extents.insert(box_id, (shifted_y, rect.h));
            anchor_moves.insert(box_id, shifted_y - (rect.y + offset));
        }
        if artwork_root.is_some() && table_layout_for_wrapper.contains_key(&box_id) {
            artwork_tables.insert(box_id, (rect.x, shifted_y));
        }

        // Issue 363 — innermost open `overflow: hidden` clip bottom
        // (content-strip y). The pop loop at the top of this iteration
        // already discarded every envelope whose subtree we've exited,
        // so the remaining `pending_clips` entries are all ancestors
        // of `box_id`. Content that starts at/below this edge can
        // never be visible (CSS Overflow 3 §2.1) — the cull gates
        // below drop it instead of painting it unclipped onto
        // later-allocated phantom pages (the Prince-parity Issue 363
        // leak). `None` whenever no clip envelope is open — every
        // document without `overflow: hidden` takes that branch and
        // stays byte-identical.
        //
        // The test compares untransformed positions, so it only holds when
        // nothing between the clip and this box moves it: a
        // `translateY(-80pt)` can bring a box laid out below the edge back
        // inside. When the box or any ancestor below the outermost open
        // clip has a `transform`, nothing is culled here and the clip
        // envelope (which the PDF and the preview apply after the
        // transform) decides what shows.
        let transformed_under_clip = pending_clips.first().is_some_and(|outer| {
            let mut cur = box_id;
            for _ in 0..1024 {
                if cur == outer.box_id {
                    return false;
                }
                if !arena.get(cur).style().transform.is_identity() {
                    return true;
                }
                match parent_map.get(&cur) {
                    Some(&p) => cur = p,
                    None => return false,
                }
            }
            false
        });
        let inherited_clip_bottom: Option<f32> = if transformed_under_clip {
            None
        } else {
            pending_clips
                .iter()
                .map(|c| c.bottom_strip)
                .reduce(f32::min)
        };
        // A box whose own top edge starts at/below the innermost clip
        // bottom is culled wholesale: reuse the `visibility: hidden`
        // suppression path so every paint site this iteration (bg,
        // border, shadow, outline, image, glyphs) skips its push.
        // Same `>= bottom - 1e-3` epsilon as the Issue 276 table-cell
        // drop against the same edge. Layout bookkeeping (clearance
        // memo, anchors, snapshots) still runs.
        let clip_culled = inherited_clip_bottom.is_some_and(|b| shifted_y >= b - 1e-3);
        let visibility_hidden = visibility_hidden || clip_culled;

        // GH #174: the layout report records the box where this
        // iteration places it: the same `rect`, `shifted_y`, owned page
        // and open clips every paint site below reads.
        if let Some(probe) = probe.as_deref_mut().filter(|p| p.watches(box_id)) {
            let pad = tree.used_padding(box_id, style);
            let ancestor_clip = pending_clips
                .iter()
                .map(|c| StripRect {
                    x0: c.clip_x,
                    x1: c.clip_x + c.clip_w,
                    top: c.top_strip,
                    bottom: c.bottom_strip,
                })
                .reduce(|a, b| StripRect {
                    x0: a.x0.max(b.x0),
                    x1: a.x1.min(b.x1),
                    top: a.top.max(b.top),
                    bottom: a.bottom.min(b.bottom),
                });
            probe.record_box(
                box_id,
                ProbedBox {
                    // `rect.h` includes the growth from lines the page
                    // flow moved down inside the box (GH #191).
                    border: StripRect {
                        x0: rect.x + margins.left,
                        x1: rect.x + margins.left + rect.w,
                        top: shifted_y,
                        bottom: shifted_y + rect.h,
                    },
                    insets: (
                        pad.top + style.border.top.width,
                        pad.right + style.border.right.width,
                        pad.bottom + style.border.bottom.width,
                        pad.left + style.border.left.width,
                    ),
                    owned_page: artwork_page,
                    transformed: has_transform,
                    in_multicol: mc_descendant_to_container.contains_key(&box_id),
                    vertical: style.writing_mode
                        != otisk_style::css::property::WritingModeValue::HorizontalTb,
                    ancestor_clip,
                    own_clip: None,
                    culled: clip_culled,
                },
            );
        }

        // Issue 80 — decide whether this box opens a transparency group
        // (a `mix-blend-mode`, a paintable CSS mask or an `opacity` below
        // 1) and stash the group its paint belongs to in
        // [`current_blend_owner`], so every `push(...)` this iteration
        // tags its fragment with it.
        //
        // The enclosing group is the nearest ancestor on the cached
        // `blend_parent_box` chain that registered a [`GroupSpec`]. Groups
        // are named by their box here and become per-page `BlendGroup`s
        // only when the pages are materialised, so a box whose paint runs
        // onto the next page is a group there too.
        {
            // Issue 359 — the slot-ensure below GROWS the pages vector
            // up to this box's flow page, which is what materialises
            // pages for tall trailing flow content (an end-of-document
            // spacer block legitimately emits empty pages). A
            // multi-column DESCENDANT's taffy rect, however, lives in
            // the UN-balanced single-column strip (N× the painted
            // extent) while everything it paints is re-routed into the
            // container's balanced band — so clamp its page-extent
            // probe to the band's bottom, otherwise the phantom strip
            // tail materialises fully blank pages between the
            // container's last painted column and the next sibling.
            let extent_probe_y = match mc_descendant_to_container.get(&box_id) {
                Some(container) => {
                    let band_bot = tree
                        .boxes
                        .get(container)
                        .map(|cr| {
                            let co = block_offsets.get(container).copied().unwrap_or(0.0);
                            cr.y + co + cr.h
                        })
                        .unwrap_or(shifted_y);
                    shifted_y.min(band_bot)
                }
                None => shifted_y,
            };
            // Issue 363 — clamp the probe to the innermost open
            // `overflow: hidden` clip bottom: the cull gates below
            // stop a clipped subtree's paint at that edge, so the
            // slot-ensure must not materialise pages past it either
            // (mirrors the multi-column band clamp above — same
            // phantom-page failure mode).
            let extent_probe_y = match inherited_clip_bottom {
                Some(bottom) => extent_probe_y.min(bottom),
                None => extent_probe_y,
            };
            let (target_page_idx, _) = paging.locate(extent_probe_y);
            // Ensure the per-page accumulator slot exists so we can
            // resolve the parent group's id on this page.
            if target_page_idx < max_pages {
                {
                    let mut po = pages_blend_owners.borrow_mut();
                    let mut pf = pages_fragments.borrow_mut();
                    while pf.len() <= target_page_idx {
                        pf.push(Vec::new());
                    }
                    while po.len() <= target_page_idx {
                        po.push(Vec::new());
                    }
                }
                // Walk up `blend_parent_box` until we find an ancestor
                // that registered a group.
                let parent_owner: Option<BoxId> = {
                    let specs = group_specs.borrow();
                    let mut cursor = blend_parent_box.get(&box_id).copied();
                    loop {
                        match cursor {
                            None => break None,
                            Some(b) if specs.contains_key(&b) => break Some(b),
                            Some(b) => cursor = blend_parent_box.get(&b).copied(),
                        }
                    }
                };
                transform_owner = parent_owner;
                // Issue 234 (M3) — resolve this box's CSS mask here, next
                // to the blend-mode decision, because a paintable mask
                // needs a content group for the same measured reason a
                // blend mode does: a soft mask in the graphics state
                // applies per *painting operation*, so the masked subtree
                // has to be a single `Do` of one transparency group
                // (masking plan §1.4). Resolving it before the decision is
                // what lets one `needs_group` test serve both features.
                //
                // Geometry is taken at the box's own flow page (the same
                // `locate(shifted_y, …)` every background layer uses), so
                // the mask's rects are in the frame its fragments are
                // pushed in.
                let mask_page = paging.locate(shifted_y).0;
                let mask_place = GroupMaskPlace {
                    padding: tree.used_padding(box_id, style),
                    margin: tree.used_margin(box_id, style),
                    x: rect.x + margins.left,
                    y_strip: shifted_y,
                    w: rect.w,
                    h: rect.h,
                };
                let soft_mask: Option<SoftMask> = if visibility_hidden || !style.mask.paints() {
                    None
                } else {
                    mask_place.resolve(style, arena, mask_page, content_height, margins, page_size)
                };
                // CSS Color 4 §3.2: `opacity` applies to the element as a
                // whole, as an isolated group, so it opens one too.
                let alpha = paint_order::group_alpha(style.opacity).unwrap_or(1.0);
                // `filter: blur()` applies to the composited content too,
                // so a blurred box opens a group, blurred before its
                // opacity, mask and blend mode apply (Filter Effects 1 §3).
                let blur_sigma = if visibility_hidden {
                    0.0
                } else {
                    filter_blur_sigma(&style.filter)
                };
                let our_owner = if style.mix_blend_mode != BlendMode::Normal
                    || soft_mask.is_some()
                    || alpha < 1.0
                    || blur_sigma > 0.0
                {
                    group_specs
                        .borrow_mut()
                        .entry(box_id)
                        .or_insert_with(|| GroupSpec {
                            mode: style.mix_blend_mode,
                            alpha,
                            parent: parent_owner,
                            mask: soft_mask.map(|first| GroupMask {
                                place: mask_place,
                                first_page: mask_page,
                                first,
                            }),
                            blur_sigma,
                        });
                    Some(box_id)
                } else {
                    parent_owner
                };
                current_blend_owner.set(our_owner);
            } else {
                current_blend_owner.set(None);
            }
        }

        // Issue 52 — record this box's page index when its style
        // declares a non-empty `string-set`. The map is keyed on the
        // originating DOM node so the box-tree builder's capture list
        // (which records the same NodeId) can find each capture's
        // page. The page index is computed against `shifted_y` (the
        // already-cascade-resolved flow offset), matching how the
        // rest of the loop assigns fragments to pages.
        if !style.string_set.is_empty() {
            if let Some(node) = arena.get(box_id).dom_node() {
                let (page_idx, _page_y) = paging.locate(shifted_y);
                // The cap is applied at fragment push time below; a
                // node whose box lands past `max_pages` won't have
                // any fragments — but we still record the assignment
                // so the margin-box resolver sees a deterministic
                // map. The fold in
                // `running::compute_per_page_strings` filters
                // `page_idx >= total_pages` itself.
                string_set_node_pages.insert(node, page_idx);
            }
        }

        // Issue 53 — record this box's page-flow position when its
        // originating element carries an HTML `id` attribute. Phase
        // 3 ships fragment-top coordinates: the recorded `(x, y)`
        // is the top-left of the box's first fragment (using
        // `shifted_y` so flow offsets are folded in). Pages past
        // `max_pages` cap are still recorded — internal links to
        // such a target would never have a clickable rect anyway,
        // but the deterministic record makes the round-trip
        // verifier happy.
        if let Some(id_str) = element_ids.get(&box_id) {
            let (page_idx, page_y) = paging.locate(shifted_y);
            // First-write-wins: the box-tree walk visits each box
            // exactly once, but if a future builder accidentally
            // re-emits the same id we want to pin the earliest
            // recorded position (HTML §3.2.5.7 says `id` must be
            // unique; this is defensive).
            element_positions
                .entry(id_str.clone())
                .or_insert(ElementPosition {
                    page_idx,
                    x: rect.x + margins.left,
                    y: page_y,
                });
        }

        // Issue 54 — record this box's resolved page-flow position
        // when its originating element is one of the headings the
        // box-tree builder captured for the PDF outline tree. We
        // only resolve a position for headings the builder
        // surfaced (the `heading_nodes` BTreeSet is the membership
        // filter); other elements pay nothing. A heading may
        // produce multiple boxes (e.g. an `<h1>` containing inline
        // children produces a `Box::Block` plus an anonymous-block
        // wrapper); the **first** box encountered in document
        // order wins via the `or_insert` semantics — that's the
        // top-left of the heading region, which is what the PDF
        // outline's `/Dest [page /XYZ x y null]` array wants.
        if let Some(dom_node) = arena.get(box_id).dom_node() {
            if heading_nodes.contains(&dom_node) {
                let (page_idx, page_y) = paging.locate(shifted_y);
                heading_positions
                    .entry(dom_node)
                    .or_insert(ElementPosition {
                        page_idx,
                        x: rect.x + margins.left,
                        y: page_y,
                    });
            }
        }

        // Skip the inline-glyph emit for table wrappers — their
        // descendants don't contribute lines through the standard
        // inline pipeline. Tables are emitted by the dedicated
        // table-cell walk further down.
        let is_table_wrapper = matches!(
            arena.get(box_id),
            Box::Table {
                kind: TableKind::Wrapper,
                ..
            }
        );

        // Issue 152 — when this box is a table wrapper whose layout
        // pass performed the writing-mode axis swap, the surrounding
        // `rect` (sourced from `tree.boxes`) carries the ROTATED
        // dimensions (= `(local_height, local_width)`) so the parent
        // flow reserves the correct rotated extent. The wrapper's
        // OWN background / border / box-shadow are part of the
        // subtree's painted content and live inside the per-subtree
        // rotation envelope (Issue 129); they have to be emitted in
        // the LOCAL horizontal-tb frame so the CTM rotation lands
        // them in the rotated bbox alongside the cells (which the
        // table-emit walk further down emits in the same local
        // frame).
        //
        // For non-table-wrapper boxes and wrappers without the swap
        // (`axis_swapped == false`), this evaluates to `rect`
        // unchanged — preserving the byte-identical baseline for
        // every WASM-parity fixture.
        let rect = if let Some(tl_idx) = table_layout_for_wrapper.get(&box_id).copied() {
            let tl = &table_layouts[tl_idx];
            if tl.axis_swapped {
                Rect {
                    x: rect.x,
                    y: rect.y,
                    w: tl.local_width,
                    h: tl.local_height,
                }
            } else {
                rect
            }
        } else {
            rect
        };

        // --- 0. box-shadow (Issue 41) — emitted *before* background so
        //         the painter's algorithm lands the shadow under the
        //         element. Phase 2 ships a single non-inset shadow per
        //         box; the assembler folds offset + spread into the
        //         fragment's (x, y, w, h), and the PDF emit pass takes
        //         it from there.
        //
        //         Issue 205 — `visibility: hidden` suppresses every
        //         paint fragment emitted for THIS box (CSS Box 3 §11).
        let mut inset_shadow: Option<(usize, Fragment)> = None;
        if let Some(sh) = style.box_shadow.as_ref().filter(|_| !visibility_hidden) {
            // Issue 98 — `BoxShadow.color` widened to typed `Color`
            // (closes DEVIATIONS 73.D). Reference-borrow the cascaded
            // value here so the heap-owning `Color::Named` / `Color::Spot`
            // variants don't have to round-trip through a `.clone()` on
            // the hot path.
            //
            // Box rect in (page-x, content-strip-y) space.
            let box_page_x = rect.x + margins.left;
            let outer_radii = clamp_radii_to_box(style.border_radii, rect.w, rect.h);
            // The box the shadow is cast from and cut against (CSS
            // Backgrounds 3 §7.1): the border box for an outer shadow,
            // the padding box for an inset one.
            let (cut_x, cut_y_strip, cut_w, cut_h, cut_radii) = if sh.inset {
                let bw = |s: &otisk_style::computed::style::BorderSide| match s.style {
                    BorderStyle::None | BorderStyle::Hidden => 0.0,
                    _ => s.width.max(0.0),
                };
                let (bt, br, bb, bl) = (
                    bw(&style.border.top),
                    bw(&style.border.right),
                    bw(&style.border.bottom),
                    bw(&style.border.left),
                );
                let inner = |c: CornerRadius, sx: f32, sy: f32| CornerRadius {
                    rx: (c.rx - sx).max(0.0),
                    ry: (c.ry - sy).max(0.0),
                    ..c
                };
                (
                    box_page_x + bl,
                    shifted_y + bt,
                    (rect.w - bl - br).max(0.0),
                    (rect.h - bt - bb).max(0.0),
                    BorderRadii {
                        top_left: inner(outer_radii.top_left, bl, bt),
                        top_right: inner(outer_radii.top_right, br, bt),
                        bottom_right: inner(outer_radii.bottom_right, br, bb),
                        bottom_left: inner(outer_radii.bottom_left, bl, bb),
                    },
                )
            } else {
                (box_page_x, shifted_y, rect.w, rect.h, outer_radii)
            };
            // Offset, then spread: grows an outer shadow's shape and
            // shrinks an inset shadow's hole (negative spread the other
            // way round).
            let spread = if sh.inset {
                -sh.spread_radius
            } else {
                sh.spread_radius
            };
            let shadow_x = cut_x + sh.offset_x - spread;
            let shadow_y_strip = cut_y_strip + sh.offset_y - spread;
            let shadow_w = (cut_w + 2.0 * spread).max(0.0);
            let shadow_h = (cut_h + 2.0 * spread).max(0.0);
            let shadow_radii = expand_radii_for_shadow(cut_radii, spread);
            // Skip degenerate shadows: an outer one with no area and no
            // blur, an inset one with an empty padding box.
            let paints = if sh.inset {
                cut_w > 0.0 && cut_h > 0.0
            } else {
                (shadow_w > 0.0 && shadow_h > 0.0) || sh.blur_radius > 0.0
            };
            if paints {
                // An inset shadow is drawn only inside its padding box, so
                // that box picks the page and the hole (moved by the
                // offset, maybe above the page top) keeps its place
                // relative to it. An outer shadow goes with its shape.
                let (page_idx, shadow_y, clip_y) = if sh.inset {
                    let (page_idx, cut_page_y) = paging.locate(cut_y_strip);
                    (
                        page_idx,
                        cut_page_y + (shadow_y_strip - cut_y_strip),
                        cut_page_y,
                    )
                } else {
                    let (page_idx, page_y) = paging.locate(shadow_y_strip);
                    (page_idx, page_y, page_y + (cut_y_strip - shadow_y_strip))
                };
                let frag = Fragment::Shadow(ShadowFragment {
                    x: shadow_x,
                    y: shadow_y,
                    w: shadow_w,
                    h: shadow_h,
                    blur_radius: sh.blur_radius,
                    radii: shadow_radii,
                    color: sh.color.clone(),
                    inset: sh.inset,
                    clip: Some(crate::fragment::ShadowClip {
                        x: cut_x,
                        y: clip_y,
                        w: cut_w,
                        h: cut_h,
                        radii: cut_radii,
                    }),
                });
                // An inset shadow paints above the background and below
                // the border (CSS Backgrounds 3 §7.1); an outer one under
                // the background, here.
                if sh.inset {
                    inset_shadow = Some((page_idx, frag));
                } else {
                    push(page_idx, frag, &mut dropped);
                }
            }
        }

        // --- 1. Background fill — single page (origin determines page).
        //
        // Issue 93 (57.3) — float page-split. When the owning box is a
        // figure float (`is_float_box`) whose vertical extent crosses
        // one or more page boundaries, emit a separate `RectFragment`
        // on every page the float touches: top slice on the origin
        // page, full-width slices on every full intervening page, and
        // a bottom slice on the page where `shifted_y + rect.h` lands.
        // Issue 332 generalised the same slicer to in-flow blocks
        // whose background rect crosses a page boundary
        // (`box-decoration-break: slice`, css-break-3 §3.4). Boxes
        // that stay on one page keep the Phase 1 single-page emit
        // path verbatim — the WASM-parity baseline never touches the
        // split arm.
        // Issue 97 — `ComputedStyle.background_color` is now typed
        // `Color`. The typed carrier flows straight into
        // `RectFragment.fill` so author-declared `cmyk(...)` /
        // `device-cmyk(...)` / `color(--name …)` survive end-to-end
        // down to the PDF emit pass without a sRGB round-trip.
        if let Some(bg) = style
            .background_color
            .as_ref()
            .filter(|_| !visibility_hidden)
        {
            // Issue 219 — `background-clip` controls the painting area
            // edge for the final (color) layer per CSS Backgrounds 4
            // §3.4. The layer-0 keyword maps onto a box-edge inset
            // applied to the border-box `rect`. `border-box` (initial)
            // keeps `rect` verbatim so the WASM-parity baseline stays
            // byte-identical for every fixture that doesn't declare
            // `background-clip`. `text` is parsed + cascaded but the
            // emit path treats it as `border-box` (glyph-shape clip
            // mask is a deferred follow-up).
            let clip_kind = style
                .background_clip
                .first()
                .copied()
                .unwrap_or(otisk_style::css::property::BackgroundClipValue::BorderBox);
            let (bg_rect_x, bg_rect_y_strip, bg_rect_w, bg_rect_h) = background_clip_rect(
                clip_kind,
                style,
                tree.used_padding(box_id, style),
                rect.x,
                shifted_y,
                rect.w,
                rect.h,
            );
            // Clamp `border-radius` to the box so the rounded-corner
            // background fill matches the box's silhouette (CSS
            // Backgrounds 3 §5.5). Zero-everywhere stays zero —
            // the PDF emitter then writes the plain `re f` rectangle
            // path so the WASM-parity SHA-256 baseline holds for every
            // fixture without a `border-radius`.
            let bg_radii = clamp_radii_to_box(style.border_radii, bg_rect_w, bg_rect_h);
            // Issue 332 — `box-decoration-break` at fragmentation
            // (css-break-3 §3.4). The Issue 93 float slicer is now the
            // general path for ANY box whose background rect crosses a
            // page boundary: in-flow blocks previously emitted one
            // full-height `RectFragment` on the origin page (painting
            // past the page edge) while continuation pages got nothing.
            // Non-crossing boxes keep the Phase 1 single-page emit
            // verbatim, so every single-page fixture stays byte-
            // identical (`Paging::cuts` is `false` for them by
            // construction). Artwork kept whole on one page is never cut.
            if ((is_float_box && !paging.is_whole()) || paging.cuts(bg_rect_y_strip, bg_rect_h))
                && bg_rect_h > 0.0
            {
                emit_paginated_rect(
                    bg_rect_x + margins.left,
                    bg_rect_y_strip,
                    bg_rect_w,
                    bg_rect_h,
                    Some(bg.clone()),
                    style.background_spot.clone(),
                    resolve_overprint_fill_non_text(style),
                    bg_radii,
                    style.box_decoration_break,
                    content_height,
                    margins,
                    &mut |page_idx, frag| push(page_idx, frag, &mut dropped),
                );
            } else {
                let (page_idx, page_y) = paging.locate(bg_rect_y_strip);
                push(
                    page_idx,
                    Fragment::Rect(RectFragment {
                        x: bg_rect_x + margins.left,
                        y: page_y,
                        w: bg_rect_w,
                        h: bg_rect_h,
                        fill: Some(bg.clone()),
                        spot: style.background_spot.clone(),
                        overprint_fill: resolve_overprint_fill_non_text(style),
                        radii: bg_radii,
                    }),
                    &mut dropped,
                );
            }
        }

        // --- 1a. Lower background layers (Issue 441). CSS Backgrounds 3
        //         §3.10 paints the layer list last-listed first, so the
        //         lower layers (`background.layers`, stored top-to-bottom)
        //         paint here — bottom-up — *between* the colour fill
        //         (section 1) and the top layer (sections 1b / 1c). The
        //         vec is empty for every single-layer background, so this
        //         loop is a no-op there and the pre-441 paint path (top
        //         layer only) is byte-identical.
        if !style.background.layers.is_empty() && !visibility_hidden {
            // Walk bottom-up: the last-listed layer (largest index) is
            // the bottom-most and paints first.
            for layer in style.background.layers.iter().rev() {
                // A per-layer `Background` view carrying only this layer's
                // size / position / repeat — exactly what
                // `resolve_background_geometry` consumes.
                let layer_bg = otisk_style::computed::style::Background {
                    size: layer.size,
                    position: layer.position,
                    repeat: layer.repeat,
                    ..Default::default()
                };
                if let Some(url) = layer.image.as_deref() {
                    if let Some(image_idx) = arena.image_index_by_url.get(url).copied() {
                        let decoded = &arena.images[image_idx.idx()].decoded;
                        let (intrinsic_w, intrinsic_h) = (
                            otisk_layout::px_to_pt(decoded.width() as f32),
                            otisk_layout::px_to_pt(decoded.height() as f32),
                        );
                        let (page_idx, page_y) = paging.locate(shifted_y);
                        let box_x = rect.x + margins.left;
                        let box_y = page_y;
                        let (origin_x, origin_y, origin_w, origin_h) = background_origin_rect(
                            layer.origin,
                            style,
                            tree.used_padding(box_id, style),
                            box_x,
                            box_y,
                            rect.w,
                            rect.h,
                        );
                        let (tile_x, tile_y, tile_w, tile_h, tile) = resolve_background_geometry(
                            origin_x,
                            origin_y,
                            origin_w,
                            origin_h,
                            intrinsic_w,
                            intrinsic_h,
                            &layer_bg,
                        );
                        let pos_x = tile_x - origin_x;
                        let pos_y = tile_y - origin_y;
                        let (clip_x, clip_y, clip_w, clip_h) = background_image_clip_rect(
                            layer.clip,
                            style,
                            tree.used_padding(box_id, style),
                            box_x,
                            box_y,
                            rect.w,
                            rect.h,
                        );
                        if tile_w > 0.0 && tile_h > 0.0 && clip_w > 0.0 && clip_h > 0.0 {
                            push(
                                page_idx,
                                Fragment::BackgroundImage(BackgroundImageFragment {
                                    tile_x,
                                    tile_y,
                                    tile_w,
                                    tile_h,
                                    clip_x,
                                    clip_y,
                                    clip_w,
                                    clip_h,
                                    tile,
                                    pos_x,
                                    pos_y,
                                    image_idx,
                                }),
                                &mut dropped,
                            );
                        }
                    }
                } else if let Some(gradient) = layer.gradient.as_ref() {
                    let (page_idx, page_y) = paging.locate(shifted_y);
                    let box_x = rect.x + margins.left;
                    let box_y = page_y;
                    let (clip_x, clip_y, clip_w, clip_h) = background_image_clip_rect(
                        layer.clip,
                        style,
                        tree.used_padding(box_id, style),
                        box_x,
                        box_y,
                        rect.w,
                        rect.h,
                    );
                    if clip_w > 0.0 && clip_h > 0.0 {
                        push(
                            page_idx,
                            Fragment::Gradient(otisk_layout::fragment::GradientFragment {
                                clip_x,
                                clip_y,
                                clip_w,
                                clip_h,
                                gradient: gradient.clone(),
                            }),
                            &mut dropped,
                        );
                    }
                }
            }
        }

        // --- 1b. Background-image (Issue 43). Paints on top of the
        //         background colour so a translucent PNG still shows
        //         the colour underneath (per CSS Backgrounds 3 paint
        //         order). Only fires for boxes whose computed style
        //         carries `background.image == Some(_)` AND whose URL
        //         the box-tree builder successfully registered in the
        //         arena's image registry; a failed fetch / decode
        //         silently degrades to the background colour.
        if let Some(url) = style
            .background
            .image
            .as_deref()
            .filter(|_| !visibility_hidden)
        {
            if let Some(image_idx) = arena.image_index_by_url.get(url).copied() {
                let decoded = &arena.images[image_idx.idx()].decoded;
                // Issue 254 (Phase 8) — `background-image: url(*.svg)`
                // surface integration. The Issue 252 guard that
                // short-circuited SVG carriers in this site is GONE:
                // SVG `background-image` flows through the same
                // `Fragment::BackgroundImage` pipeline raster bgs use.
                //
                // Why this "just works": the PDF emit pass writes the
                // SVG into the engine's pre-allocated
                // `embedded_images[idx].image` slot as a `/Subtype /Form`
                // XObject (Issue 253's
                // `crate::svg_emit::emit::emit_svg_form_xobject` splice).
                // svg2pdf sets the Form's internal `/Matrix` so the
                // external user-space size is `(1, 1)` — exactly the
                // unit-sized convention that
                // `crate::pdf::content::emit_background_image` and
                // `crate::pdf::emit::write_all_background_patterns`
                // already assume for the `/IM<n>` resource. PDF's
                // content-stream `Do` operator paints either an Image
                // XObject or a Form XObject identically — the dispatch
                // is purely a `/Subtype` thing on the XObject dict, NOT
                // a content-stream operator difference. So:
                //
                //   * **NoRepeat path**: `q clip W n cm /IM<n> Do Q` —
                //     `cm` is `[tile_w 0 0 tile_h tile_x tile_y]`, the
                //     unit-sized Form expands to the tile rect.
                //   * **Repeat path**: `cs /Pattern scn /BGP<n>` fills
                //     the clip with a tiling pattern whose own content
                //     stream is `q [tile_w 0 0 tile_h 0 0] cm /IM<n>
                //     Do Q`. XStep / YStep on the pattern dict handle
                //     the tile spacing. The pattern's resource dict
                //     carries `/IM<n>` so the inner `Do` resolves
                //     against the Form XObject ref (PDF 1.7 §8.7.3.3
                //     — pattern resources are not inherited from the
                //     page).
                //
                // `width()` / `height()` on a `DecodedImage::Svg`
                // returns the viewport pixel dimensions (from
                // `SvgDocument::pixel_{width,height}` — see
                // `otisk_image::mod`), which the engine then converts
                // to points via `px_to_pt` the same way it does for
                // raster carriers.
                //
                // Issue 225 — CSS Values 3 §5.2: `1 CSS px = 0.75 pt`.
                // The intrinsic pixel count becomes the auto-size tile
                // dimension downstream; scale here so background tiles
                // line up with the spec-correct `<img>` sizing.
                let (intrinsic_w, intrinsic_h) = (
                    otisk_layout::px_to_pt(decoded.width() as f32),
                    otisk_layout::px_to_pt(decoded.height() as f32),
                );
                let (page_idx, page_y) = paging.locate(shifted_y);
                let box_x = rect.x + margins.left;
                let box_y = page_y;
                // Issue 219 — `background-origin` shifts the position-
                // reference rect (CSS Backgrounds 4 §3.3); the tile-
                // geometry helper still receives the box dimensions
                // (origin is the same as the box for `border-box` /
                // `padding-box` when border is 0pt — the WASM-parity
                // baseline holds because every default-style fixture
                // hits this branch with origin == padding-box and a
                // zero border so the resulting tile coordinates are
                // unchanged). `background-clip` then clips the painted
                // area (often smaller than the origin box).
                let origin_kind = style
                    .background_origin
                    .first()
                    .copied()
                    .unwrap_or(otisk_style::css::property::BackgroundBoxValue::PaddingBox);
                let (origin_x, origin_y, origin_w, origin_h) = background_origin_rect(
                    origin_kind,
                    style,
                    tree.used_padding(box_id, style),
                    box_x,
                    box_y,
                    rect.w,
                    rect.h,
                );
                let (tile_x, tile_y, tile_w, tile_h, tile) = resolve_background_geometry(
                    origin_x,
                    origin_y,
                    origin_w,
                    origin_h,
                    intrinsic_w,
                    intrinsic_h,
                    &style.background,
                );
                // Issue 274 — derive the `background-position` phase
                // offset relative to the box origin. The pattern emit
                // pass writes a `/Matrix [1 0 0 1 pos_x -pos_y]` only
                // when this is non-zero so the pre-Issue-274 baseline
                // (every fixture using the initial `0% 0%` value)
                // stays byte-identical. A declared `<length>` offset
                // (e.g. `background: url(...) repeat-y 6in 0`) lands
                // here as `pos_x = 432pt`, pinning the tile to the
                // declared column on `.mine/prince-compare/catalogue`
                // page 2.
                let pos_x = tile_x - origin_x;
                let pos_y = tile_y - origin_y;
                let clip_kind = style
                    .background_clip
                    .first()
                    .copied()
                    .unwrap_or(otisk_style::css::property::BackgroundClipValue::BorderBox);
                let (clip_x, clip_y, clip_w, clip_h) = background_image_clip_rect(
                    clip_kind,
                    style,
                    tree.used_padding(box_id, style),
                    box_x,
                    box_y,
                    rect.w,
                    rect.h,
                );
                if tile_w > 0.0 && tile_h > 0.0 && clip_w > 0.0 && clip_h > 0.0 {
                    push(
                        page_idx,
                        Fragment::BackgroundImage(BackgroundImageFragment {
                            tile_x,
                            tile_y,
                            tile_w,
                            tile_h,
                            clip_x,
                            clip_y,
                            clip_w,
                            clip_h,
                            tile,
                            pos_x,
                            pos_y,
                            image_idx,
                        }),
                        &mut dropped,
                    );
                }
            }
        }

        // --- 1c. Background-image gradient (Issue 439). Paints in the
        //         same paint-order slot as a raster background-image
        //         (after the colour, before borders); the PDF emit pass
        //         installs a `/ShadingType 2` axial shading pattern
        //         clipped to the `background-clip`-resolved area. The
        //         clip rect uses the same `background_image_clip_rect`
        //         geometry the url() path uses so position / clip
        //         honour CSS Backgrounds 4 §3.4.
        if let Some(gradient) = style
            .background
            .gradient
            .as_ref()
            .filter(|_| !visibility_hidden)
        {
            let (page_idx, page_y) = paging.locate(shifted_y);
            let box_x = rect.x + margins.left;
            let box_y = page_y;
            let clip_kind = style
                .background_clip
                .first()
                .copied()
                .unwrap_or(otisk_style::css::property::BackgroundClipValue::BorderBox);
            let (clip_x, clip_y, clip_w, clip_h) = background_image_clip_rect(
                clip_kind,
                style,
                tree.used_padding(box_id, style),
                box_x,
                box_y,
                rect.w,
                rect.h,
            );
            if clip_w > 0.0 && clip_h > 0.0 {
                push(
                    page_idx,
                    Fragment::Gradient(otisk_layout::fragment::GradientFragment {
                        clip_x,
                        clip_y,
                        clip_w,
                        clip_h,
                        gradient: gradient.clone(),
                    }),
                    &mut dropped,
                );
            }
        }

        // --- 2. Border edges — same page as background.
        //
        // Issue 332 — when the border-box crosses one or more page
        // boundaries, slice the border per page (css-break-3 §3.4,
        // `box-decoration-break: slice`): the top edge paints only on
        // the first fragment, the bottom edge only on the last, and
        // the left/right rails paint on every fragment at that
        // fragment's height. `clone` repeats all four edges (and the
        // corner radii) on every fragment. Boxes that stay on one
        // page keep the single-fragment emit verbatim — every
        // single-page fixture stays byte-identical.
        if let Some((page_idx, frag)) = inset_shadow.take() {
            push(page_idx, frag, &mut dropped);
        }
        let edges = border_edges_from(&style.border);
        if edges.any_visible() && !visibility_hidden {
            if paging.cuts(shifted_y, rect.h) {
                emit_paginated_border(
                    rect.x + margins.left,
                    shifted_y,
                    rect.w,
                    rect.h,
                    edges,
                    clamp_radii_to_box(style.border_radii, rect.w, rect.h),
                    resolve_overprint_stroke(style),
                    style.box_decoration_break,
                    content_height,
                    margins,
                    &mut |page_idx, frag| push(page_idx, frag, &mut dropped),
                );
            } else {
                let (page_idx, page_y) = paging.locate(shifted_y);
                push(
                    page_idx,
                    Fragment::Border(BorderFragment {
                        x: rect.x + margins.left,
                        y: page_y,
                        w: rect.w,
                        h: rect.h,
                        edges,
                        radii: clamp_radii_to_box(style.border_radii, rect.w, rect.h),
                        overprint_stroke: resolve_overprint_stroke(style),
                    }),
                    &mut dropped,
                );
            }
        }

        // --- 2a. Issue 208 — outline (CSS UI 4 §3).
        //
        // The outline is one uniform stroke painted OUTSIDE the
        // border-box, separated by `outline-offset` (CSS UI 4 §3.4).
        // Spec §3 — outline does not affect layout (no space reserved
        // in the flow), so we don't widen the box's reserved rect;
        // we just push an extra `Fragment::Border` at the inflated
        // geometry on top of the regular border emit.
        //
        // The PDF stroke is centred on its path: a stroke of width `w`
        // on the rect (x, y, W, H) extends w/2 to each side of every
        // edge. To paint the outline's INNER edge exactly `offset`
        // away from the border-box AND its full width `w` outwards
        // from there, we inflate the border-box by `offset + w/2` on
        // every side and emit a Border-shaped fragment with that
        // width on all four edges. Mirrors how the CSS spec describes
        // the geometry: the outline lives in the strip `[offset,
        // offset + width]` outside the border edge.
        if outline_visible(style) && !visibility_hidden {
            let (page_idx, page_y) = paging.locate(shifted_y);
            let half = style.outline.width * 0.5;
            let inflate = style.outline.offset + half;
            let ox = rect.x + margins.left - inflate;
            let oy = page_y - inflate;
            let ow = rect.w + inflate * 2.0;
            let oh = rect.h + inflate * 2.0;
            // Degenerate rect (a negative inflate that exceeded the
            // box's half-width) — drop the fragment defensively.
            if ow > 0.0 && oh > 0.0 {
                let edge = BorderEdge {
                    width: style.outline.width,
                    style: style.outline.style,
                    color: style.outline.color.clone(),
                };
                let edges = BorderEdges {
                    top: edge.clone(),
                    right: edge.clone(),
                    bottom: edge.clone(),
                    left: edge,
                };
                push(
                    page_idx,
                    Fragment::Border(BorderFragment {
                        x: ox,
                        y: oy,
                        w: ow,
                        h: oh,
                        edges,
                        // CSS UI 4 §3 — outline is independent of
                        // `border-radius`; the outline rect is always
                        // axis-aligned with square corners.
                        radii: BorderRadii::default(),
                        overprint_stroke: resolve_overprint_stroke(style),
                    }),
                    &mut dropped,
                );
            }
        }

        // --- 2b. Issue 42 — embedded image (`<img>`).
        //
        //          Emit a `Fragment::Image` for every `Box::Image`. The
        //          destination rect comes from the box's content area
        //          (`rect.w` × `rect.h`, already populated by the taffy
        //          bridge from CSS width/height + intrinsic dims), then
        //          shrunk further by the resolved `object-fit` so the
        //          image fits inside according to author intent.
        if let Box::Image {
            image_idx,
            intrinsic_w,
            intrinsic_h,
            ..
        } = arena.get(box_id)
        {
            // Issue 253 (Phase 8) — SVG carriers now emit a
            // `Fragment::Image` like raster `<img>`s. The PDF emit
            // path (`pdf/emit.rs::write_all_embedded_images`)
            // dispatches each decoded variant: raster carriers
            // produce an Image XObject; SVG carriers produce a Form
            // XObject via `svg2pdf::to_chunk` (Issue 253). The
            // content-stream side is identical — both reference
            // `/Resources /XObject /IM<idx>` via a `cm`-scaled `Do`
            // — because svg2pdf sets the Form XObject's external
            // user-space size to `(1, 1)` (matching the unit-sized
            // Image XObject convention).
            //
            // Issue 205 — `visibility: hidden` on an `<img>` keeps the
            // box's reserved size but suppresses the paint.
            if !visibility_hidden {
                let (page_idx, page_y) = paging.locate(shifted_y);
                let box_x = rect.x + margins.left;
                let box_y = page_y;
                // Issue 225 — pass intrinsic dims as points
                // (`1 px = 0.75 pt`), matching the same scaling
                // `image_size_dimensions` already applies for the
                // `auto`-sized box. `resolve_object_fit` reads them
                // both for aspect ratio (unit-independent) and as the
                // destination size in `object-fit: none` mode, where
                // the unit DOES matter.
                let fit = resolve_object_fit(
                    box_x,
                    box_y,
                    rect.w,
                    rect.h,
                    otisk_layout::px_to_pt(*intrinsic_w as f32),
                    otisk_layout::px_to_pt(*intrinsic_h as f32),
                    style.object_fit,
                    style.object_position,
                );
                let orientation = resolve_image_orientation(
                    &arena.images[image_idx.idx()].decoded,
                    style.image_orientation,
                );
                let rounded = replaced_content_clip(
                    style,
                    tree.used_padding(box_id, style),
                    box_x,
                    box_y,
                    rect.w,
                    rect.h,
                );
                push_replaced_content(
                    rounded,
                    Fragment::Image(crate::fragment::ImageFragment {
                        x: fit.dst_x,
                        y: fit.dst_y,
                        w: fit.dst_w,
                        h: fit.dst_h,
                        clip_box: fit.clip,
                        image_idx: *image_idx,
                        orientation,
                    }),
                    &mut |frag: Fragment| push(page_idx, frag, &mut dropped),
                );
            }
        }

        // --- 2c. Issue 256 — inline `<svg>` element. Mirrors the
        //          `Box::Image` arm above: emit a `Fragment::Image`
        //          referencing the SVG's `image_idx`. The PDF emit path
        //          (`pdf/emit.rs::write_all_embedded_images`) already
        //          dispatches `DecodedImage::Svg` carriers to
        //          `svg_emit::emit::emit_svg_form_xobject`, so the
        //          content-stream side reuses the same `cm /IMn Do`
        //          sequence raster `<img>`s use.
        //
        //          Intrinsic dimensions come from the parsed
        //          `SvgDocument::pixel_{width,height}` — the box-tree
        //          builder's `SvgViewport` carries the attribute-driven
        //          declared size for the intrinsic-size resolver, but
        //          the assembler reaches the same dims via the decoded
        //          image's `width()` / `height()` (which usvg derives
        //          from the parsed root). `object-fit` is applied like
        //          a regular `<img>` so authors can pin the SVG into
        //          the layout rect explicitly.
        if let Box::Svg { image_idx, .. } = arena.get(box_id) {
            // Issue 256 + Issue 265 — the Form-XObject emit arm only
            // fires for `Box::Svg` boxes that received their own taffy
            // leaf (`display: inline-block | block` — the Issue 256
            // MVP path). An inline-flow `<svg>` (`display: inline`,
            // the CSS initial value) is collected by the inline
            // pipeline (Issue 265) and emits via the line-fragment's
            // `atomic_svg_placements`; its taffy `rect` is the zero
            // rect taffy assigns to non-laid-out nodes, and emitting
            // here would place a phantom SVG at `(margins.left, 0)`.
            //
            // The gate keys off the computed `display` — same predicate
            // taffy_bridge uses to decide whether to emit a leaf.
            let is_inline_flow =
                matches!(style.display, otisk_style::computed::style::Display::Inline);
            if !is_inline_flow && !visibility_hidden {
                let (page_idx, page_y) = paging.locate(shifted_y);
                let box_x = rect.x + margins.left;
                let box_y = page_y;
                let decoded = &arena.images[image_idx.idx()].decoded;
                let intrinsic_w = decoded.width();
                let intrinsic_h = decoded.height();
                // Under the initial `object-fit: fill` the
                // svg's own `viewBox` mapping decides where its content
                // goes inside the box.
                let viewport_fit = (style.object_fit
                    == otisk_style::css::property::ObjectFitValue::Fill)
                    .then(|| svg_viewport_fit(arena, box_id, box_x, box_y, rect.w, rect.h))
                    .flatten();
                let fit = viewport_fit.unwrap_or_else(|| {
                    resolve_object_fit(
                        box_x,
                        box_y,
                        rect.w,
                        rect.h,
                        otisk_layout::px_to_pt(intrinsic_w as f32),
                        otisk_layout::px_to_pt(intrinsic_h as f32),
                        style.object_fit,
                        style.object_position,
                    )
                });
                let rounded = replaced_content_clip(
                    style,
                    tree.used_padding(box_id, style),
                    box_x,
                    box_y,
                    rect.w,
                    rect.h,
                );
                push_replaced_content(
                    rounded,
                    Fragment::Image(crate::fragment::ImageFragment {
                        x: fit.dst_x,
                        y: fit.dst_y,
                        w: fit.dst_w,
                        h: fit.dst_h,
                        clip_box: fit.clip,
                        image_idx: *image_idx,
                        // SVG carriers have no EXIF; orientation identity.
                        orientation: crate::fragment::ImagePlacementOrientation::default(),
                    }),
                    &mut |frag: Fragment| push(page_idx, frag, &mut dropped),
                );
            }
        }

        // --- 3. Inline glyphs (only when the box is an inline-only
        //         block — pure-block parents emit nothing of their own,
        //         their children handle it). Split line by line: each
        //         `LineFragment` lands on the page its top y lives on.
        //
        //         Issue 37: if the box is a descendant of a multi-column
        //         container, look up each line's [`LinePlacement`] and
        //         re-route its `(x, y)` into the column-local space
        //         rooted at the container's content-box origin. The
        //         `(page_idx, page_line_top)` is then computed against
        //         the column-routed y, so overflow past the last
        //         column's bottom cascades to the next page via the
        //         same plumbing as the Phase 2 line-by-line break.
        // Issue 363 — when this box is itself `overflow: hidden` and
        // its OWN line content runs past its bottom edge, the clip
        // envelope must wrap the box's own lines too, not just
        // descendants: the line straddling the clip bottom needs the
        // `re W n` rect or its below-edge part paints outside the
        // box. Section 3 below fills this with a per-page snapshot
        // taken BEFORE the line loop pushes anything; the
        // `pending_clips` push at the end of this iteration prefers
        // it over the post-content snapshot. `None` (the
        // pre-Issue-363 byte-identical path) whenever the box's own
        // content fits vertically.
        let mut overflow_own_snapshots: Option<Vec<(usize, usize, f32)>> = None;
        // Rounded overflow follows the padding edge, including when the
        // border consumes the entire radius and leaves square inner corners.
        let rounded_overflow = if overflow_hidden {
            inset_rounded_clip(
                style,
                otisk_style::computed::style::Edges::default(),
                rect.x + margins.left,
                shifted_y,
                rect.w,
                rect.h,
            )
        } else {
            None
        };
        // Own inline paint needs clipping even when it fits vertically.
        // Close this envelope before the transform wrap so the graphics-state
        // pairs stay nested. Descendants get their own pending envelope below.
        let rounded_own_clip = rounded_overflow
            .filter(|_| has_inline_children(arena, box_id))
            .map(|(x, y, w, h, radii)| {
                let pf = pages_fragments.borrow();
                PendingClip {
                    box_id,
                    owner: current_blend_owner.get(),
                    clip_x: x,
                    clip_w: w,
                    clip_h: h,
                    top_strip: y,
                    bottom_strip: y + h,
                    snap_pages: pf.len(),
                    snapshots: pf
                        .iter()
                        .enumerate()
                        .map(|(idx, page)| {
                            (
                                idx,
                                page.len(),
                                y - idx as f32 * content_height + margins.top,
                            )
                        })
                        .collect(),
                    radii: Some(radii),
                }
            });
        if has_inline_children(arena, box_id) {
            let column_layout_idx = container_for_block.get(&box_id).copied();
            let column_layout = column_layout_idx.and_then(|i| column_layouts.get(i));
            // For multi-column descendants we read the column-width-
            // shaped layout out of the container's `inline_overrides`
            // map; non-multi-column blocks fall back to the
            // cached-at-measure-time inline layout.
            //
            // Issue 62 — look up the cached layout by `BoxId` alone via
            // [`EngineInlineMeasurer::cached_for_box`]. Before this issue
            // the assembler always looked up at `content_width` (the
            // page content width); that hits for `width: auto` (where
            // the block stretches to fill the page) but misses for any
            // explicit narrower width — taffy ran the inline measurer
            // at the resolved width (e.g. 200pt), the cache key is
            // therefore `(box_id, 200pt)`, and the lookup at
            // `content_width` returned `None`. The result was an empty
            // content stream — DEVIATION 45.6 from Issue 45's audit.
            // Computing the width here from the rect would also be
            // unreliable: taffy 0.10's rounding makes
            // `tree.layout(node).size.width` a different f32 than the
            // un-rounded value taffy passed into the measure callback
            // (e.g. 454.0 vs 453.5433 for a page-stretched block). The
            // `cached_for_box` accessor keys off the BoxId via a
            // sidetable of "last invocation width per box" recorded
            // inside the measurer itself, sidestepping both issues.
            let inline_layout_owned;
            let inline_opt: Option<&otisk_layout::inline::InlineLayout> =
                if let Some(cl) = column_layout {
                    inline_layout_owned = cl.inline_overrides.get(&box_id);
                    inline_layout_owned
                } else {
                    measurer.cached_for_box(box_id)
                };
            if let Some(inline) = inline_opt {
                let container_rect =
                    column_layout.and_then(|cl| tree.boxes.get(&cl.container).copied());
                let container_offset =
                    column_layout.and_then(|cl| block_offsets.get(&cl.container).copied());

                // Issue 57 — if this inline-bearing block's y-range
                // overlaps any active figure float, build a narrowed
                // alternate inline layout (re-shaped at the worst-case
                // intrusion width). Lines whose y-range still intersects
                // the float emit from the narrowed layout with an
                // x_offset shift; lines below the float resume from the
                // original (page-width) cached layout. Each "line
                // record" is `(line_ref, x_offset, y_extra_shift)` —
                // y_extra_shift moves the original layout's tail down
                // so it sits below the narrowed prefix.
                //
                // Empty `exclusion_zones` short-circuits the merge and
                // emits the original cached layout verbatim — the
                // WASM-parity baseline keys off this byte-identical
                // fast path.
                let block_top_strip = rect.y + offset + box_clearance;
                let block_bot_strip = block_top_strip + rect.h.max(inline.total_height_pt);
                // Issue 93 (57.2) — collect ALL exclusion zones that
                // overlap this block's y-range, not just the
                // single-most-recent one. Stacked floats (two `float:
                // left`, second below first) and simultaneous floats
                // (one `float: left` + one `float: right` at the same
                // y) both narrow the line, on whichever side(s) their
                // x-range intersects the block's. The Phase 3 single-
                // active-zone code picked `max_by(y_bot)` and ignored
                // every other zone — that lost the L+R intrusion case
                // entirely.
                // Issue 110 (closes 93.B) — multi-column lines also
                // narrow against floats whose x-range overlaps the
                // column strip. Pre-Issue-110 this branch short-
                // circuited to `Vec::new()` because the column re-
                // shaper laid out lines at the per-column width
                // assuming no exclusion zones — a float inside a
                // `column-count: N` container painted at its taffy
                // position but each column's lines ignored it. The
                // updated logic filters `exclusion_zones` against the
                // CONTAINER'S y-range (which the multi-column re-
                // shaper has already laid out at the page top) and
                // hands them through the same narrowing pipeline as
                // the non-multi-column path. The per-line scan inside
                // `line_records` will reject floats whose x-range
                // doesn't intersect the column the line falls into.
                //
                // Issue 151 — for multi-column descendants, the
                // y-overlap check uses the CONTAINER's y-range, not
                // the paragraph's taffy y-range. The column re-
                // routing pulls the paragraph's lines UP to start at
                // the container content top, where the float lives.
                // Pre-151 this worked accidentally because the float
                // anchored to the container's outer edge (column 1's
                // right) — narrowing column 1 was already correctly
                // suppressed by the per-line x-range filter inside
                // `line_records` when the line's column-strip didn't
                // overlap the float. With Issue 151 the float now
                // lives in column 0, and the paragraph's column-0
                // lines do start at container.y where the float sits;
                // without the container-y override, the paragraph's
                // taffy y (= container.y + float.h, since taffy puts
                // the paragraph BELOW the float in normal flow) lies
                // PAST the float's y_bot and the filter rejects it.
                let (eff_top_strip, eff_bot_strip) =
                    if let (Some(cr), Some(co)) = (container_rect, container_offset) {
                        let container_top = cr.y + co;
                        let container_bot = container_top + cr.h.max(inline.total_height_pt);
                        (
                            container_top.min(block_top_strip),
                            container_bot.max(block_bot_strip),
                        )
                    } else {
                        (block_top_strip, block_bot_strip)
                    };
                // Issue 298 — narrow against the FLOWED zones (each
                // float's content-strip band plus its own flow offset)
                // so `eff_top_strip` / `eff_bot_strip` (also flowed —
                // `rect.y + offset`) are compared in the same frame.
                // The pre-298 code filtered the content-strip
                // `exclusion_zones` against flowed block-y, which leaked
                // a float's intrusion onto the next page.
                let active_zones: Vec<FloatPlacement> = if exclusion_zones_flowed.is_empty() {
                    Vec::new()
                } else if float_placements.contains_key(&box_id) {
                    // Don't apply self-narrowing — a float never
                    // wraps its own content around itself.
                    Vec::new()
                } else {
                    exclusion_zones_flowed
                        .iter()
                        .filter(|z| {
                            eff_top_strip < z.y_bot
                                && eff_bot_strip > z.y_top
                                && z.left_x < rect.x + rect.w
                                && z.right_x > rect.x
                        })
                        .cloned()
                        .collect()
                };
                // Worst-case narrowed width across all overlapping
                // zones. `narrowed_line_width` already sums per-side
                // intrusions correctly for any zone slice — we feed
                // it ALL active zones; the result is the worst-case
                // (most-narrow) line width.
                let (worst_narrow_left, worst_narrowed_w) = if active_zones.is_empty() {
                    (0.0, rect.w)
                } else {
                    // Pick the y-span covering every zone's y-range so
                    // narrowed_line_width considers every zone whose
                    // x-range overlaps the line.
                    let y_top_union = active_zones
                        .iter()
                        .map(|z| z.y_top)
                        .fold(f32::INFINITY, f32::min);
                    let y_bot_union = active_zones
                        .iter()
                        .map(|z| z.y_bot)
                        .fold(f32::NEG_INFINITY, f32::max);
                    narrowed_line_width(rect.x, rect.w, y_top_union, y_bot_union, &active_zones)
                };
                // Issue 136 fix — when this block is a multi-column
                // descendant (`column_layout.is_some()`), the
                // **narrowed page-width** layout MUST NOT be used: its
                // lines are shaped at `rect.w - intrusion` (page-wide),
                // but the column-routing pass (`column_layout`)
                // assigns each line a per-column `(x_offset, y_in_column)`
                // placement assuming the line is column-width-bound.
                // Pre-fix, the two layouts collided: the wide-narrowed
                // line `g.x ∈ [0, ~415pt]` was emitted at col 0's
                // x_offset = 0 — physically spanning into column 1's
                // strip and overlapping column 1's glyphs in the
                // bottom half of the page. The column-width-shaped
                // `inline_overrides` layout already accounts for the
                // column width, and the per-line clip below
                // (`col_right_clip`) handles the in-column right-float
                // intrusion via Issue 110 / Issue 136's pragmatic
                // sub-narrowing path. So for the multi-column path we
                // route every line through the column-shaped `inline`
                // layout and skip the wide-narrowed re-shape.
                // Issue 298 — re-shape the whole inline block ONCE with
                // PER-LINE target widths (narrow inside the float's
                // y-band, full measure below it) via
                // `measure_inline_block_per_line`, instead of the
                // pre-298 "narrow-prefix layout + original-tail" splice.
                //
                // The old approach laid out a uniformly-narrow alternate
                // layout for the lines above the float bottom, then
                // RESUMED the ORIGINAL (full-width) layout from the same
                // line INDEX. Because the narrow layout packs less text
                // per line, its line N held different text than the
                // original's line N — so resuming by index either
                // duplicated or dropped a line's worth of prose. With a
                // short paragraph beside a tall float (chapter-4 "I"
                // drop cap) the duplicated tail painted on top of the
                // narrowed head: text-over-text. Re-shaping the block in
                // a single per-line pass produces one coherent line set —
                // the K-P breaker chooses break points at the narrow
                // width for band lines and the full width below, so the
                // text is continuous and the line y-positions are
                // monotone by construction.
                //
                // Per-line widths: estimate each output line's y-band
                // from the cached (full-width) layout's uniform line
                // pitch — line `i` spans `[i·pitch, (i+1)·pitch)` from the
                // block top. A line whose band overlaps a float wraps at
                // `rect.w − intrusion(line band)`; lines past the float
                // bottom fall back to the full `rect.w`. The estimate is
                // exact for the common uniform-`line-height` paragraph;
                // a fractional-line drift only shifts which line resumes
                // full width by at most one, well within the wrap
                // tolerance. The multi-column path keeps its own column-
                // shaped layout (handled below) and is excluded here.
                let per_line_layout: Option<otisk_layout::inline::InlineLayout> = if !active_zones
                    .is_empty()
                    && worst_narrowed_w > 0.0
                    && worst_narrowed_w < rect.w
                    && column_layout.is_none()
                {
                    let line_count = inline.line_fragments.len().max(1);
                    let pitch = if line_count > 1 {
                        inline.line_fragments[1].y_top - inline.line_fragments[0].y_top
                    } else {
                        inline.total_height_pt
                    }
                    .max(1.0);
                    let mut widths: Vec<f32> = Vec::with_capacity(line_count + 2);
                    // Cover a couple of lines past the cached count: the
                    // narrowed band may push the paragraph onto more
                    // lines than the full-width measure produced.
                    let probe_lines = line_count + 3;
                    for i in 0..probe_lines {
                        let band_top = block_top_strip + (i as f32) * pitch;
                        let band_bot = band_top + pitch;
                        let (_, w_line) =
                            narrowed_line_width(rect.x, rect.w, band_top, band_bot, &active_zones);
                        widths.push(w_line.max(1.0));
                    }
                    let line_widths = otisk_layout::knuth_plass::LineWidths::PerLine {
                        widths,
                        fallback: rect.w.max(1.0),
                    };
                    Some(measurer.layout_per_line(box_id, &line_widths))
                } else {
                    None
                };
                let _ = worst_narrow_left;
                // `line_records` holds `(line_idx, line_ref, x_offset,
                // y_shift)` for every line to emit. `y_shift` is now
                // always 0 (the per-line layout already carries each
                // line's final y); `x_offset` is the per-line left
                // intrusion. When no float overlaps the block, this is
                // every cached line with zero offset (byte-identical
                // pre-Issue-57 path).
                let line_records: Vec<(usize, &otisk_layout::inline::LineFragment, f32, f32)> =
                    if let Some(nl) = per_line_layout.as_ref() {
                        nl.line_fragments
                            .iter()
                            .enumerate()
                            .map(|(i, line)| {
                                // Per-line left intrusion at THIS line's
                                // own y-band (the layout's real y_top).
                                let line_y_top_strip = block_top_strip + line.y_top;
                                let line_y_bot_strip = block_top_strip
                                    + nl.line_fragments
                                        .get(i + 1)
                                        .map(|n| n.y_top)
                                        .unwrap_or(line.y_top + nl.total_height_pt - line.y_top);
                                let (nl_left, _) = narrowed_line_width(
                                    rect.x,
                                    rect.w,
                                    line_y_top_strip,
                                    line_y_bot_strip,
                                    &active_zones,
                                );
                                (i, line, nl_left, 0.0)
                            })
                            .collect()
                    } else {
                        inline
                            .line_fragments
                            .iter()
                            .enumerate()
                            .map(|(i, l)| (i, l, 0.0, 0.0))
                            .collect()
                    };
                // Issue 110 (closes 93.B) — track the column-right
                // boundary for per-line glyph clipping. Lines
                // narrowed by an in-column float would otherwise
                // extend past the column boundary (the cached
                // inline layout was shaped at the full column
                // width). Glyphs whose `g.x` lands past
                // `column_right - col_narrow_left` are dropped at
                // emit time so the wrap stays inside the column.
                let mut col_right_clip: Option<f32> = None;
                // Issue 294, GH #191: per-block line-split shifts. When the
                // pagination split this inline-bearing block at line
                // breaks, each line moves down by the shift of the last
                // split at or above it (`LineSplits::shift_at`). `None`
                // for every block that wasn't split: the additive term is
                // then `0.0` and the emit is byte-identical to the
                // pre-Issue-294 path.
                let line_split = line_split_shifts.get(&box_id);
                // Issue 363 — capture the pre-content snapshot when
                // this box's own lines overflow its `overflow:
                // hidden` bottom (see the `overflow_own_snapshots`
                // declaration above). Skipped when the box also
                // carries a `transform`: the transform wrap's
                // retro-insertion would interleave the two envelopes'
                // `q…Q` pairs — that combo keeps the post-content
                // snapshot (the culled lines still disappear; only
                // the straddling sliver stays unclipped there).
                if overflow_hidden && !has_transform && rounded_overflow.is_none() {
                    let content_top_inset =
                        tree.used_padding(box_id, style).top + style.border.top.width;
                    if shifted_y + content_top_inset + inline.total_height_pt
                        > shifted_y + rect.h + 0.5
                    {
                        let pf = pages_fragments.borrow();
                        overflow_own_snapshots = Some(
                            pf.iter()
                                .enumerate()
                                .map(|(idx, page)| (idx, page.len(), clip_y_on(idx)))
                                .collect(),
                        );
                    }
                }
                // Issue 363 — effective overflow-clip bottom for this
                // box's line content: the innermost open ancestor
                // envelope, plus this box's own clip edge when it is
                // itself `overflow: hidden` (its own PendingClip is
                // only pushed at the END of this iteration, after
                // these lines). Lines that start at/below the edge
                // can never be visible — cull them so they neither
                // paint nor allocate phantom pages. `None` for every
                // box outside a clip subtree (the pre-Issue-363
                // corpus takes this branch byte-identically).
                let line_cull_bottom: Option<f32> = {
                    let own = if overflow_hidden {
                        Some(shifted_y + rect.h)
                    } else {
                        None
                    };
                    match (inherited_clip_bottom, own) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }
                };
                // `-gs-inline-decoration-layer: block` paints every
                // inline-span decoration of this block before any of its
                // text, so a strip that reaches into the line above
                // stays under that line's glyphs. The decorations go out
                // as their lines come up; everything else the lines
                // paint waits in `held_line_content`, in order, and goes
                // out after the last line. Off (`line`, the CSS order)
                // or without a decorated span, nothing is held.
                let hold_line_content = style.inline_decoration_layer
                    == InlineDecorationLayerValue::Block
                    && line_records
                        .iter()
                        .any(|(_, l, _, _)| !l.inline_span_decorations.is_empty());
                let mut held_line_content: Vec<(usize, Fragment)> = Vec::new();
                for (i, line, x_extra, y_shift) in line_records {
                    let split_shift = line_split.map_or(0.0, |s| s.shift_at(line.y_top));
                    // The placement carries the `ColumnLayout` it was drawn
                    // from so the column-routed branch below reads
                    // `column_height` from that same `cl`. This makes the
                    // invariant "a line placement exists only inside a
                    // multi-column container" compiler-enforced — the branch
                    // previously re-derived it with `column_layout.unwrap()`,
                    // safe only via the non-local fact that `placement` is
                    // `Some` iff `column_layout` is `Some`.
                    let placement: Option<(LinePlacement, &ColumnLayout)> = column_layout
                        .and_then(|cl| cl.placements.get(&(box_id, i)).copied().map(|p| (p, cl)));
                    // FU3.2 — inline glyphs land inside the *content* box
                    // (CSS 2.1 §10.1). taffy's `rect.{x,y}` is the
                    // border-box origin (its `location` accumulates each
                    // ancestor's padding+border into the child's
                    // coordinate frame), so the line-start is
                    //   rect.x + margins.left + border-left + padding-left
                    //   rect.y + offset + border-top + padding-top + line.y_top
                    // Pre-FU3.2 the assembler dropped both
                    // `border + padding` terms, making text on padded /
                    // bordered blocks land flush against (and overlap)
                    // the top-left border. See
                    // `page::tests::inline_text_inside_padded_block_*`.
                    //
                    // The column-routed branch reads from
                    // `cl.placements`'s `(x_offset, y_in_column)`, which
                    // are already content-box-relative offsets emitted
                    // by the multi-column layout pass — no inset is
                    // added there.
                    // Issue 357 — percent padding reads through the
                    // used (taffy-resolved) values so glyphs land at
                    // the resolved content origin.
                    let used_pad = tree.used_padding(box_id, style);
                    let content_inset_x = used_pad.left + style.border.left.width;
                    let content_inset_y = used_pad.top + style.border.top.width;
                    let (line_top_shifted, page_x_origin) =
                        if let (Some((p, cl)), Some(cr), Some(co)) =
                            (placement, container_rect, container_offset)
                        {
                            // Column-routed line: position is anchored on
                            // the container's content-box, not the inline
                            // block's own rect. The y is
                            //   container.y + container_offset
                            //     + batch_index * column_height
                            //     + line.y_in_column
                            // and the x-origin is
                            //   container.x + margins.left + line.x_offset.
                            let y = cr.y
                                + co
                                + (p.batch_index as f32) * cl.column_height
                                + p.pre_spanner_offset
                                + p.y_in_column
                                + split_shift;
                            let mut x = cr.x + margins.left + p.x_offset;
                            // Issue 110 (closes 93.B) — per-column-strip
                            // float narrowing. A float inside a
                            // `column-count: N` container narrows the
                            // lines of the COLUMN(S) the float overlaps,
                            // not the page. The Phase 4 (Issue 93) path
                            // short-circuited active_zones to empty for
                            // multi-column containers; Issue 110 widens
                            // it to: for each active zone whose x-range
                            // overlaps THIS line's column-strip AND whose
                            // y-range overlaps the line's strip-y,
                            // advance the per-line `page_x_origin` past
                            // the float's right edge so glyphs paint
                            // beyond the float. Lines whose column
                            // doesn't intersect the float pay nothing.
                            if !active_zones.is_empty() {
                                // Column x-range in content-strip
                                // coordinates (matches the zones' frame
                                // — `FloatPlacement::{left_x, right_x}`
                                // both live in content-strip x-space).
                                let col_x_left_strip = cr.x + p.x_offset;
                                let col_x_right_strip = col_x_left_strip + p.column_width;
                                // Line's y-range in content-strip y-space.
                                // `y` is already page-x absolute; the
                                // zone's y_top / y_bot live in container-
                                // local content-strip y-space rooted at
                                // the page's content-strip top (the same
                                // frame `compute_float_placements` writes
                                // into). The container-local y is
                                // `y - cr.y - co`, BUT the float lives
                                // INSIDE the container and its taffy
                                // resolution at `box_id` is also relative
                                // to the container — so `z.y_top` /
                                // `z.y_bot` are in container-local y too.
                                // We compute the line's container-local
                                // y from the column placement directly:
                                //   line_y_container = batch * column_h
                                //                    + p.y_in_column
                                // (the container's content-box top is
                                // the y-origin).
                                let line_y_top_local = (p.batch_index as f32) * cl.column_height
                                    + p.pre_spanner_offset
                                    + p.y_in_column;
                                let line_y_bot_local = line_y_top_local
                                    + (inline
                                        .line_fragments
                                        .get(i + 1)
                                        .map(|n| n.y_top - line.y_top)
                                        .unwrap_or_else(|| {
                                            (inline.total_height_pt - line.y_top).max(0.0)
                                        }));
                                // Float's y-range in container-local y.
                                // Issue 298 — `z.y_top` / `z.y_bot` are now
                                // FLOWED (content-strip band + the float's
                                // own flow offset). For an in-column float
                                // the float's offset equals the container's
                                // offset `co`, so the container-local y is
                                // `z.y_top - co - cr.y`. Subtracting `co`
                                // (which is 0 for the single-page multi-
                                // column float fixtures, so they are
                                // unchanged) keeps this site in the same
                                // content-strip-local frame the pre-298
                                // `z.y_top - cr.y` produced. (For floats
                                // outside the container the result is
                                // negative and fails the overlap check
                                // below — the multi-column path is a no-op,
                                // as before.)
                                let mut col_narrow_left: f32 = 0.0;
                                let mut col_narrow_right: f32 = 0.0;
                                for z in &active_zones {
                                    // Float must overlap this column's
                                    // x-range to narrow it.
                                    if z.right_x <= col_x_left_strip
                                        || z.left_x >= col_x_right_strip
                                    {
                                        continue;
                                    }
                                    let z_y_top_local = z.y_top - co - cr.y;
                                    let z_y_bot_local = z.y_bot - co - cr.y;
                                    if line_y_top_local >= z_y_bot_local
                                        || line_y_bot_local <= z_y_top_local
                                    {
                                        continue;
                                    }
                                    // Left-float intrusion: line's x must
                                    // clear the float's right edge.
                                    if matches!(
                                        z.side,
                                        otisk_style::css::property::FloatValue::Left
                                    ) {
                                        let intrusion = (z.right_x - col_x_left_strip).max(0.0);
                                        if intrusion > col_narrow_left {
                                            col_narrow_left = intrusion;
                                        }
                                    }
                                    // Issue 136 (closes 110.A) — right-float
                                    // intrusion inside a column. The line's
                                    // right edge must clear the float's left
                                    // edge. We narrow the per-line glyph clip
                                    // to `column_right - col_narrow_right`
                                    // instead of the column's natural right
                                    // edge. Mirrors the left-float path's
                                    // shift-and-clip: the column-width-shaped
                                    // inline layout is reused; glyphs that
                                    // would land past the narrowed right edge
                                    // are dropped at emit time. This is the
                                    // simpler per-line `x_right` constraint
                                    // explicitly allowed by Issue 136's
                                    // pragmatic sub-narrowing clause (a full
                                    // K-P re-shape per affected line would
                                    // require regenerating per-line column
                                    // placements, which is out of scope).
                                    if matches!(
                                        z.side,
                                        otisk_style::css::property::FloatValue::Right
                                    ) {
                                        let intrusion = (col_x_right_strip - z.left_x).max(0.0);
                                        if intrusion > col_narrow_right {
                                            col_narrow_right = intrusion;
                                        }
                                    }
                                }
                                x += col_narrow_left;
                                // Glyph clip x — anything past the
                                // column's right edge would overflow
                                // into the gap or the next column. For
                                // Issue 136, when a right-float overlaps
                                // the column we tighten the clip further
                                // to `column_right - col_narrow_right` so
                                // glyphs stay clear of the float on the
                                // right side too. Without an in-column
                                // float intrusion the clip stays at the
                                // natural column right (or unset, the
                                // pre-Issue-110 path).
                                if col_narrow_left > 0.0 || col_narrow_right > 0.0 {
                                    let natural_col_right =
                                        cr.x + margins.left + p.x_offset + p.column_width;
                                    col_right_clip = Some(natural_col_right - col_narrow_right);
                                } else {
                                    col_right_clip = None;
                                }
                            }
                            (y, x)
                        } else {
                            // Non-multi-column path. Pre-FU3.2 this was
                            // byte-identical to the Phase 2 single-column
                            // emit; FU3.2 adds `content_inset_{x,y}` so
                            // glyphs sit inside the padding-box. The WASM-
                            // parity baseline (5 fixtures) declares no
                            // padding on inline-bearing blocks, so the term
                            // is `0.0` there and the byte-identical SHA-256
                            // gate still passes.
                            let y = rect.y
                                + line.y_top
                                + offset
                                + box_clearance
                                + y_shift
                                + content_inset_y
                                + split_shift;
                            let x = rect.x + margins.left + x_extra + content_inset_x;
                            (y, x)
                        };
                    // The line's own move in divided artwork; one outside
                    // columns has its box's move already.
                    let line_top_shifted = match own_move {
                        Some(m) if placement.is_some() => {
                            line_top_shifted + m.lines.at(line_top_shifted)
                        }
                        Some(m) => {
                            let unmoved = line_top_shifted - box_move;
                            unmoved + m.lines.at(unmoved)
                        }
                        None => line_top_shifted,
                    };
                    // Issue 363 — cull lines that start at/below the
                    // innermost overflow-clip bottom: they can never
                    // be visible (CSS Overflow 3 §2.1), so they must
                    // not paint or allocate pages. The straddling
                    // line (top above the edge) still emits — the
                    // clip envelope trims its below-edge part.
                    let culled =
                        line_cull_bottom.is_some_and(|bottom| line_top_shifted >= bottom - 1e-3);
                    let (page_idx, page_line_top) = paging.locate(line_top_shifted);
                    // GH #174: the layout report records the line where it
                    // is placed (a culled one too: it is content the clip
                    // hid).
                    if let Some(probe) = probe.as_deref_mut().filter(|p| p.watches(box_id)) {
                        let source = per_line_layout.as_ref().unwrap_or(inline);
                        let height = source
                            .line_fragments
                            .get(i + 1)
                            .map_or(source.total_height_pt - line.y_top, |n| {
                                n.y_top - line.y_top
                            })
                            .max(0.0);
                        // The same branch the line's position took above.
                        let right = match (placement, container_rect, container_offset) {
                            (Some((p, _)), Some(cr), Some(_)) => {
                                cr.x + margins.left + p.x_offset + p.column_width
                            }
                            _ => {
                                rect.x + margins.left + rect.w
                                    - used_pad.right
                                    - style.border.right.width
                            }
                        };
                        // Ink, not advance: a trailing space a line keeps
                        // at the measure is not content past it.
                        let ink_right = line
                            .glyphs
                            .iter()
                            .filter(|g| {
                                !g.codepoint
                                    .and_then(char::from_u32)
                                    .is_some_and(char::is_whitespace)
                            })
                            .map(|g| g.x + g.advance)
                            .chain(
                                line.atomic_block_placements
                                    .iter()
                                    .map(|a| a.x + a.outer_w_pt),
                            )
                            .chain(
                                line.atomic_svg_placements
                                    .iter()
                                    .map(|a| a.x + a.outer_w_pt),
                            )
                            .fold(0.0_f32, f32::max);
                        probe.record_line(
                            box_id,
                            ProbedLine {
                                page: page_idx,
                                page_top: page_line_top,
                                rect: StripRect {
                                    x0: page_x_origin,
                                    x1: right.max(page_x_origin),
                                    top: line_top_shifted,
                                    bottom: line_top_shifted + height,
                                },
                                baseline: line.baseline_offset_pt,
                                ink_right: page_x_origin + ink_right,
                                culled,
                                seq: 0,
                            },
                        );
                    }
                    if culled {
                        continue;
                    }

                    // Issue 53 — emit one `LinkFragment` per
                    // (inline-bearing) `<a href>` ancestor whose
                    // descendant glyphs appear on this line. Each
                    // glyph's `link_box` (set at shape time, threaded
                    // through [`InlineSegment::link_box`]) names the
                    // ancestor `<a>` BoxId; consecutive glyphs with
                    // the same `link_box` produce one rect, so a
                    // multi-anchor line (rare: `<a>foo</a> <a>bar</a>`)
                    // produces one rect per anchor span.
                    //
                    // Multi-line `<a>` elements naturally produce
                    // one `LinkFragment` per line — PDF 1.7 §12.5.6.5
                    // accepts that and every PDF reader handles it
                    // correctly.
                    if !link_targets.is_empty() {
                        emit_link_fragments_for_line(
                            line,
                            page_x_origin,
                            page_line_top,
                            link_targets,
                            &mut |frag: Fragment| {
                                push(page_idx, frag, &mut dropped);
                            },
                        );
                    }

                    // Backgrounds and borders of the line's inline-level
                    // boxes come before everything the boxes hold, the
                    // replaced elements below and the glyphs after them
                    // (CSS 2.1 Appendix E).
                    if !visibility_hidden {
                        // Issue 339 — inline-block background / border
                        // at the recorded outer-rect placement. No-op
                        // for every line without a decorated
                        // inline-block.
                        emit_inline_block_decorations(
                            arena,
                            line,
                            page_x_origin,
                            page_line_top,
                            &mut |frag: Fragment| {
                                if hold_line_content {
                                    held_line_content.push((page_idx, frag));
                                } else {
                                    push(page_idx, frag, &mut dropped);
                                }
                            },
                        );
                        // Issue 382 — styled inline-span backgrounds /
                        // borders, one box per line fragment the span
                        // crosses (CSS 2.1 §10.6.1). Never held, so
                        // under `block` they land before the whole
                        // block's text. No-op for every line without a
                        // decorated span.
                        emit_inline_span_decorations(
                            arena,
                            line,
                            page_x_origin,
                            page_line_top,
                            &mut |frag: Fragment| {
                                push(page_idx, frag, &mut dropped);
                            },
                        );
                    }

                    // Issue 265 — atomic inline `<svg>` placements
                    // recorded by the inline pipeline. Each placement
                    // pins a `Box::Svg` (with `display: inline`) at
                    // `(line.x + p.x, line.y_top + p.baseline_top_pt)`
                    // — the SVG's outer-top y so its bottom edge
                    // touches the line baseline (CSS Inline 3 §3.2 /
                    // SVG 2 §8.5 MVP). The emit emits one
                    // `Fragment::Image` per placement; the PDF emit
                    // path (`pdf/emit.rs::write_all_embedded_images`)
                    // dispatches `DecodedImage::Svg` carriers to
                    // `svg_emit::emit::emit_svg_form_xobject`, so the
                    // content-stream side reuses the same `cm /IMn Do`
                    // sequence raster `<img>`s use. `visibility:
                    // hidden` on the containing block suppresses the
                    // paint (the line's space is still reserved).
                    if !visibility_hidden {
                        for placement in &line.atomic_svg_placements {
                            let svg_x = page_x_origin + placement.x;
                            let svg_y = page_line_top + placement.baseline_top_pt;
                            let svg_style = arena.get(placement.box_id).style();
                            let rounded = replaced_content_clip(
                                svg_style,
                                tree.used_padding(placement.box_id, svg_style),
                                svg_x,
                                svg_y,
                                placement.outer_w_pt,
                                placement.outer_h_pt,
                            );
                            // Map the viewBox into the laid-out box
                            // instead of stretching the decoded svg.
                            let fit = svg_viewport_fit(
                                arena,
                                placement.box_id,
                                svg_x,
                                svg_y,
                                placement.outer_w_pt,
                                placement.outer_h_pt,
                            );
                            let (dst_x, dst_y, dst_w, dst_h, clip_box) = fit.map_or(
                                (
                                    svg_x,
                                    svg_y,
                                    placement.outer_w_pt,
                                    placement.outer_h_pt,
                                    None,
                                ),
                                |f| (f.dst_x, f.dst_y, f.dst_w, f.dst_h, f.clip),
                            );
                            push_replaced_content(
                                rounded,
                                Fragment::Image(crate::fragment::ImageFragment {
                                    x: dst_x,
                                    y: dst_y,
                                    w: dst_w,
                                    h: dst_h,
                                    clip_box,
                                    image_idx: placement.image_idx,
                                    // Inline SVG carrier — no EXIF; identity.
                                    orientation:
                                        crate::fragment::ImagePlacementOrientation::default(),
                                }),
                                &mut |frag: Fragment| {
                                    if hold_line_content {
                                        held_line_content.push((page_idx, frag));
                                    } else {
                                        push(page_idx, frag, &mut dropped);
                                    }
                                },
                            );
                        }
                    }

                    for g in &line.glyphs {
                        let page_x = page_x_origin + g.x;
                        // Issue 110 (closes 93.B) — drop glyphs past
                        // the column's right edge for multi-column
                        // lines narrowed by an in-column float. The
                        // cached inline layout was shaped at the
                        // FULL column width and just shifted right
                        // by the float's intrusion; that runs glyphs
                        // past the column boundary. Phase 5 drops
                        // the overflow rather than re-shaping the
                        // inline content per-line (deviation 110.A).
                        if let Some(clip_right) = col_right_clip {
                            if page_x > clip_right {
                                continue;
                            }
                        }
                        // Issue 205 — suppress glyph paint when THIS
                        // inline-bearing box's own `visibility`
                        // resolves to `Hidden`. Layout has already
                        // reserved space for the line; we just skip
                        // the push. CSS Box 3 §11.
                        if visibility_hidden {
                            continue;
                        }
                        // Issue 96 — `GlyphFragment` is `!Copy`; clone the
                        // glyph for the resolved fragment.
                        let overprint_fill = resolve_overprint_fill_text(
                            style,
                            &g.color,
                            box_id,
                            &colored_bg_ancestor_set,
                        );
                        // Issue 207 — `text-shadow` (CSS Text Decoration
                        // 4 §10). Per spec the FIRST shadow in the list
                        // paints on top, so we walk in reverse: each
                        // shadow's glyph is pushed BEFORE the main glyph
                        // (painter's algorithm — earlier-pushed paints
                        // underneath). v1 IGNORES `blur_radius`: emitting
                        // a real Gaussian-blurred glyph in PDF requires
                        // either a per-glyph SMask bitmap (expensive,
                        // not deterministic across pdfium/Adobe) or a
                        // shader-based ExtGState (PDF 2.0). Sharp glyph
                        // copies are the print-friendly Phase 1 form;
                        // authors who want the blur effect can simulate
                        // it with a stacked `text-shadow` list at small
                        // offsets.
                        let glyph_y = page_line_top + g.y_offset_pt;
                        for shadow in style.text_shadow.iter().rev() {
                            let sx = page_x + shadow.offset_x;
                            let sy = glyph_y + shadow.offset_y;
                            let shadow_inner = InlineGlyph {
                                x: sx,
                                color: shadow.color.clone(),
                                ..g.clone()
                            };
                            let frag = Fragment::Glyph(PlacedGlyph {
                                x: sx,
                                y: sy,
                                glyph: shadow_inner,
                                overprint_fill: None,
                            });
                            if hold_line_content {
                                held_line_content.push((page_idx, frag));
                            } else {
                                push(page_idx, frag, &mut dropped);
                            }
                        }
                        let inner = InlineGlyph {
                            x: page_x,
                            ..g.clone()
                        };
                        let frag = Fragment::Glyph(PlacedGlyph {
                            x: page_x,
                            // Issue 174 — `g.y_offset_pt` is the
                            // per-glyph CSS 2.1 §10.8.1 alignment
                            // shift the inline pass baked onto
                            // every glyph (max_ascent − own_ascent
                            // for mixed-font lines, `0.0` for
                            // uniform-font lines).
                            y: glyph_y,
                            glyph: inner,
                            overprint_fill,
                        });
                        if hold_line_content {
                            held_line_content.push((page_idx, frag));
                        } else {
                            push(page_idx, frag, &mut dropped);
                        }
                    }
                    // Issue 352 — absolutely positioned descendants of
                    // atomic inline-blocks on this line, emitted AFTER
                    // the in-flow glyphs (positioned content paints
                    // above the in-flow text, CSS 2.1 Appendix E). The
                    // fragment cache is keyed by BoxId and the
                    // inline-block sub-measure is independent of the
                    // paragraph width, so the page-width cached map is
                    // valid for re-shaped (per-line / column) line
                    // sets too. No-op for every line without an
                    // abs-bearing inline-block.
                    if !visibility_hidden {
                        emit_inline_block_abs_children(
                            arena,
                            line,
                            &inline.inline_block_fragments,
                            page_x_origin,
                            page_line_top,
                            &colored_bg_ancestor_set,
                            &mut |frag: Fragment| {
                                if hold_line_content {
                                    held_line_content.push((page_idx, frag));
                                } else {
                                    push(page_idx, frag, &mut dropped);
                                }
                            },
                        );
                    }
                }
                for (page_idx, frag) in held_line_content {
                    push(page_idx, frag, &mut dropped);
                }
            }
        }

        if let Some(clip) = rounded_own_clip {
            inject_pending_clip(
                &mut pages_fragments.borrow_mut(),
                &mut pages_blend_owners.borrow_mut(),
                clip,
                content_height,
                margins,
            );
        }

        // Issue 192 part B — open a `Fragment::TransformBegin` envelope
        // in front of the box's own paint when it has a non-identity
        // `transform`; `close_envelopes` adds the `TransformEnd` once the
        // subtree is done. Each touched page gets its own marker pair
        // (PDF graphics state resets per content stream).
        // The matrix is composed in engine coordinates and reflected
        // through a Y-flip so the `cm` operator's PDF y-up frame
        // produces the right visual result. `transform-origin`
        // defaults to the box centre (50% 50%) — the common case for
        // catalogue side-strips + dictionary running headers.
        if has_transform {
            let style = arena.get(box_id).style();
            // Issue 220 — `transform-origin` drives the origin point.
            // The spec default `50% 50%` lowers to the box centre,
            // keeping the pre-Issue-220 byte stream byte-identical for
            // fixtures that don't declare the property. Percentages
            // resolve against the border-box dimensions (CSS Transforms
            // 1 §3); absolute lengths land verbatim.
            let (origin_dx, origin_dy) =
                resolve_transform_origin(&style.transform_origin, rect.w, rect.h);
            let origin_x_engine = rect.x + margins.left + origin_dx;
            // `shifted_y` is the engine-strip y of the box top edge;
            // `origin_dy` is the offset from the top (0 = top edge,
            // rect.h = bottom edge). Issue 273 — convert the engine-y-
            // down strip y into PDF y-up on the appropriate page so
            // the rotation pivot lands at the box's CSS centre when the
            // matrix is concatenated to the PDF CTM. Pre-Issue-273 the
            // engine-y value was passed verbatim as if it were PDF y,
            // which flipped the pivot through the page midline and
            // mis-placed every rotated element (notably the
            // catalogue's `position: absolute; transform: rotate(N)`
            // side strips — the visible artifact that opened the bug).
            // Issue 431 — the border-box extents resolve translate
            // percentages against the element's own box (same reference
            // `resolve_transform_origin` uses). `matrix_on` places the
            // origin on each page and flips it into PDF y-up.
            let pending = PendingTransform {
                box_id,
                list: style.transform.clone(),
                origin_x: origin_x_engine,
                origin_y_strip: shifted_y + origin_dy,
                box_w: rect.w,
                box_h: rect.h,
                page_h: page_size.height(),
                content_height,
                margin_top: margins.top,
                owner: transform_owner,
                wrapped: Vec::new(),
                deferred: Vec::new(),
                page_count: 0,
            };
            // The page the box starts on gets the envelope even when the
            // box paints nothing itself (a bare frame around a photo):
            // its descendants still need it.
            let (own_page, _) = paging.locate(shifted_y);
            let mut pf = pages_fragments.borrow_mut();
            let mut po = pages_blend_owners.borrow_mut();
            let mut wrapped = Vec::new();
            let mut deferred = Vec::new();
            for (page_idx, page) in pf.iter_mut().enumerate() {
                let start = transform_snapshot.get(&page_idx).copied().unwrap_or(0);
                if start > page.len() {
                    continue;
                }
                if start == page.len() && page_idx != own_page {
                    // Nothing of the box here yet, but its subtree may
                    // still continue onto this page (one an ancestor
                    // already allocated); decided when it closes.
                    deferred.push((page_idx, start));
                    continue;
                }
                let aligned = po.get(page_idx).is_some_and(|o| o.len() == page.len());
                page.insert(
                    start,
                    Fragment::TransformBegin {
                        matrix: pending.matrix_on(page_idx),
                    },
                );
                if aligned {
                    po[page_idx].insert(start, transform_owner);
                }
                wrapped.push(page_idx);
            }
            pending_transforms.push(PendingTransform {
                wrapped,
                deferred,
                page_count: pf.len(),
                ..pending
            });
        }
        // Issue 196 — record per-page snapshot indices for this
        // container at THIS POINT in the loop (after its own
        // bg/border have been pushed). The clip envelope will be
        // retroactively injected when we leave the subtree.
        // Subsequent descendant boxes that allocate new pages will
        // bump the snapshot's `(page_idx, snap)` for THOSE pages
        // (handled when we visit them, since they're descendants).
        if overflow_hidden {
            let (clip_x, clip_top, clip_w, clip_h, radii) = rounded_overflow
                .map(|(x, y, w, h, radii)| (x, y, w, h, Some(radii)))
                .unwrap_or((rect.x + margins.left, shifted_y, rect.w, rect.h, None));
            // Issue 363 — prefer the pre-content snapshot captured in
            // section 3 when this box's OWN lines overflow its bottom
            // edge (the envelope must wrap the straddling line too).
            // Otherwise keep the post-content snapshot: descendants
            // only, the pre-Issue-363 byte-identical path.
            let snapshots: Vec<(usize, usize, f32)> =
                if let Some(early) = overflow_own_snapshots.take() {
                    early
                } else {
                    let pf = pages_fragments.borrow();
                    // Compute page-relative clip y for each touched
                    // page by re-running `locate` against the SAME
                    // shifted_y but the page-flow loop chooses the
                    // page. The page-relative y depends on the page;
                    // we recompute per-page via locate with the same
                    // shifted_y (yields page-y at the natural page
                    // index; for pages where the container doesn't
                    // start, the per-page clip y still uses the
                    // container's shifted_y mod content_height — the
                    // clip will mostly clip nothing on those pages,
                    // but we record it so the q/Q pairing stays
                    // balanced).
                    pf.iter()
                        .enumerate()
                        .map(|(page_idx, page)| {
                            let clip_y = if rounded_overflow.is_some() {
                                clip_top - page_idx as f32 * content_height + margins.top
                            } else {
                                clip_y_on(page_idx)
                            };
                            (page_idx, page.len(), clip_y)
                        })
                        .collect()
                };
            if let Some(probe) = probe.as_deref_mut() {
                probe.set_own_clip(
                    box_id,
                    StripRect {
                        x0: clip_x,
                        x1: clip_x + clip_w,
                        top: clip_top,
                        bottom: clip_top + clip_h,
                    },
                );
            }
            pending_clips.push(PendingClip {
                box_id,
                clip_x,
                clip_w,
                clip_h,
                top_strip: clip_top,
                bottom_strip: clip_top + clip_h,
                snap_pages: snapshots.len(),
                snapshots,
                radii,
                owner: current_blend_owner.get(),
            });
        }
        // Issue 229 — queue the `clip-path` shape envelope. Only the
        // `inset()` and `polygon()` variants are wired to the emit
        // path in v1; `circle()`, `ellipse()`, `path()`, `url(...)`,
        // and the bare `<geometry-box>` form pass through the cascade
        // but skip the page assembler. Coordinates resolve against
        // the box's border-box (rect.w, rect.h) — every geometry-box
        // keyword variant currently routes through the same reference
        // frame.
        use otisk_style::css::property::{BasicShape, ClipPathValue};
        let cp_shape: Option<&BasicShape> = match &style.clip_path {
            ClipPathValue::BasicShape(s) | ClipPathValue::BasicShapeWithBox(s, _) => Some(s),
            _ => None,
        };
        if let Some(shape) = cp_shape {
            let resolved = build_clip_path_pending_shape(shape, rect.w, rect.h);
            if let Some(built) = resolved {
                let pf = pages_fragments.borrow();
                let mut snapshots: Vec<(usize, usize, f32)> = Vec::new();
                for (page_idx, page) in pf.iter().enumerate() {
                    snapshots.push((page_idx, page.len(), clip_y_on(page_idx)));
                }
                let snap_pages = pf.len();
                drop(pf);
                let mut top_strip = divided.then_some(shifted_y + margins.top);
                let box_left = rect.x + margins.left;
                let pending_shape = match built {
                    PendingClipShapeBuilt::Inset {
                        local_x_offset,
                        local_y_offset,
                        w: iw,
                        h: ih,
                        radii,
                    } => {
                        // The inset shape's local rect is offset
                        // `(local_x_offset, local_y_offset)` from the
                        // box's top-left. The pop pass translates by
                        // `(0, clip_y)`, so bake the local Y offset
                        // into the per-snapshot `clip_y` by shifting
                        // the snapshots list, and bake the local X
                        // offset directly into the anchor x.
                        let shifted_snapshots: Vec<(usize, usize, f32)> = snapshots
                            .iter()
                            .map(|(p, s, cy)| (*p, *s, cy + local_y_offset))
                            .collect();
                        snapshots = shifted_snapshots;
                        top_strip = top_strip.map(|top| top + local_y_offset);
                        PendingClipShape::Inset {
                            x: box_left + local_x_offset,
                            w: iw,
                            h: ih,
                            radii,
                        }
                    }
                    PendingClipShapeBuilt::Polygon {
                        local_points,
                        fill_rule,
                    } => PendingClipShape::Polygon {
                        local_points,
                        fill_rule,
                        x: box_left,
                    },
                };
                pending_clip_paths.push(PendingClipPath {
                    box_id,
                    shape: pending_shape,
                    snapshots,
                    snap_pages,
                    top_strip,
                    owner: current_blend_owner.get(),
                });
            }
        }

        // Issue 369 — record this table wrapper's splice point: the index
        // just past its own (background / border / shadow) fragments on
        // every page it has touched so far. Phase 3b inserts the wrapper's
        // cell fragments here so the table moves as a unit in the z order
        // (probes 2c/2e). Captured only when the document declares an
        // explicit `z-index`; otherwise cells append in the legacy order
        // and the fragment stream stays byte-identical to HEAD.
        if z_layering_active && is_table_wrapper {
            let pf = pages_fragments.borrow();
            let mut per_page: BTreeMap<usize, usize> = BTreeMap::new();
            for (page_idx, frags) in pf.iter().enumerate() {
                per_page.insert(page_idx, frags.len());
            }
            wrapper_splice.insert(box_id, per_page);
        }
    }
    // Close every envelope still open (containers at the end of the
    // document with no following non-descendant block), innermost first,
    // exactly as the in-loop close does.
    close_envelopes(
        &mut pending_clips,
        &mut pending_clip_paths,
        &mut pending_transforms,
        &seq_of,
        &|_| true,
        &mut pages_fragments.borrow_mut(),
        &mut pages_blend_owners.borrow_mut(),
        content_height,
        margins,
    );

    // ---- 3b. Issue 39 — emit table-cell content.
    //
    // For each table wrapper resolved by the pre-pass, walk its
    // `cells` map and emit (background, border, inline glyphs) for
    // every cell. Cell coordinates are wrapper-relative; the wrapper
    // rect lives in `tree.boxes`, so we look it up to get its absolute
    // top-left, apply the flow offset that applies to the wrapper's
    // ancestor block, then add the cell's `(x, y)`.
    //
    // Multi-page row split: for each table, compute the row-break
    // offsets — when a row would straddle a page boundary, advance
    // the per-row Y by enough to push the row's top onto the next
    // page. Splitting *inside* a row is out of scope; if a row is
    // taller than the content area the row's content overflows and
    // is dropped by the `OverflowTruncated` plumbing.
    //
    // `cell_to_table` is used to attribute every cell to its owning
    // table layout. The `cells` map iterates in `BoxId` order (BTreeMap),
    // which matches the box-tree builder's depth-first traversal.
    // Issue 369 — when z-layering is active, record per page the fragment
    // index where each wrapper's cell block STARTS (before this iteration
    // appends) and ENDS (after), keyed by wrapper. The post-loop splice
    // pass then relocates each block to the wrapper's doc-order slot.
    let mut wrapper_cell_ranges: BTreeMap<BoxId, BTreeMap<usize, (usize, usize)>> = BTreeMap::new();
    for tl in &table_layouts {
        // The cells paint in the group of the element the table is in (or
        // of the table itself), not in whichever group the walk above
        // happened to end in.
        current_blend_owner.set({
            let specs = group_specs.borrow();
            let mut cursor = Some(tl.wrapper);
            loop {
                match cursor {
                    None => break None,
                    Some(b) if specs.contains_key(&b) => break Some(b),
                    Some(b) => cursor = blend_parent_box.get(&b).copied(),
                }
            }
        });
        // Issue 369 — per-page fragment-list lengths BEFORE this wrapper's
        // cells are appended; the difference after the iteration is the
        // cell block that gets spliced to the wrapper's z slot.
        let pre_lens: Vec<usize> = if z_layering_active {
            pages_fragments.borrow().iter().map(Vec::len).collect()
        } else {
            Vec::new()
        };
        // Issue 350 — wrappers ABSENT from the main taffy tree are
        // NOT skipped silently any more: a wrapper nested inside a
        // block-bearing cell is a leaf of that cell's sub-layout and
        // paints through `emit_cell_at` → `emit_cell_block_subtree`'s
        // Table arm → `emit_nested_table_at` (the host cell's
        // emission below reaches it). Only wrappers with no paint
        // path at all remain — tables inside inline-block interiors,
        // which surface the W0024 `NestedTableInInlineBlock` warning
        // instead of vanishing (see the warning scan near the end of
        // this function).
        let Some(mut wrapper_rect) = tree.boxes.get(&tl.wrapper).copied() else {
            continue;
        };
        let artwork_page = out_of_flow
            .root(tl.wrapper)
            .and_then(|root| artwork_pages.get(&root).copied());
        let paging = flow_paging.whole_on(artwork_page);
        // The wrapper's flow offset is the offset of its nearest
        // block ancestor — which for a top-level table IS the
        // wrapper itself (it has a taffy node now).
        let wrapper_offset = block_offsets.get(&tl.wrapper).copied().unwrap_or_else(|| {
            ancestor_map
                .get(&tl.wrapper)
                .and_then(|a| block_offsets.get(a))
                .copied()
                .unwrap_or(0.0)
        });
        // Issue 292 — a footnote-area reservation can push a table's
        // origin (`wrapper_rect.y + wrapper_offset`) to land *exactly*
        // on a page boundary (`flow_offset_y` is snapped to
        // `(page+1) * content_height`). Every page-placement decision in
        // the table emit below floors `strip_y / content_height`;
        // f32 rounding at an exact multiple can yield e.g.
        // `2*h / h == 1.9999998`, which floors the *origin* (and the
        // replayed header) to the *previous* page while the body cells
        // at `origin + cell.y` (`cell.y > 0`) round up to the next —
        // splitting the table and ghosting a replayed header / tfoot
        // strip onto the prior page, on top of the footnote band. Snap
        // an origin that sits a hair below a page boundary up onto it so
        // all the table-emit `locate`s agree on the same page. The
        // adjustment fires only for an origin within a sub-point window
        // of an exact boundary, so every non-boundary table origin
        // (i.e. every table in a footnote-free document) is byte-
        // identical to the pre-Issue-292 emit.
        let wrapper_offset = if content_height > 0.0 {
            let origin = wrapper_rect.y + wrapper_offset;
            let nearest_boundary = (origin / content_height).round() * content_height;
            if nearest_boundary > origin && nearest_boundary - origin < 0.05 {
                wrapper_offset + (nearest_boundary - origin)
            } else {
                wrapper_offset
            }
        } else {
            wrapper_offset
        };
        // In artwork the cells go where the walk painted the wrapper, its
        // float shift, clearance and line moves included.
        let wrapper_offset = match artwork_tables.get(&tl.wrapper) {
            Some(&(x, top)) => {
                wrapper_rect.x = x;
                top - wrapper_rect.y
            }
            None => wrapper_offset,
        };

        // Issue 276 — find the nearest ancestor of the table whose
        // computed `overflow` is `hidden` (or any non-visible value).
        // Such an ancestor establishes a clip rect against which the
        // table's row-break-relocated cells MUST be clamped: a row
        // pushed past the ancestor's bottom edge by the natural
        // page-fragmentation pass would otherwise bleed into whatever
        // sibling claims the next page (most notably another
        // `page-break-before: always` sibling such as the
        // `.mine/prince-compare/catalogue` `#backcover` page). CSS
        // Overflow 3 §2.1 mandates clipping for `overflow: hidden`;
        // the table-emit loop runs AFTER the block-level clip
        // envelopes have already been flushed (see the
        // `pending_clips.pop()` loop above), so we cannot rely on the
        // emitted `ClipBegin … ClipEnd` markers to catch table cells
        // — we drop overflowing cells here at emit time instead.
        //
        // Cells are dropped wholesale (rather than visually clipped
        // mid-row) so the page-break behaviour matches the
        // CSS-Fragmentation-3 §5.1 "table rows avoid breaks by
        // default" recommendation: rows that don't fit are excluded
        // cleanly rather than split mid-row at the clip boundary.
        let table_clip_bottom_strip: Option<f32> = {
            let mut cur = parent_map.get(&tl.wrapper).copied();
            let mut result: Option<f32> = None;
            // Bounded walk — the parent chain in the engine's box
            // tree is shallow (typical < 32 ancestors), and 1024 is
            // the same safety cap `is_descendant_of` uses for the
            // same chain.
            for _ in 0..1024 {
                let Some(anc) = cur else {
                    break;
                };
                let style = arena.get(anc).style();
                if matches!(
                    style.overflow,
                    otisk_style::css::property::OverflowValue::Hidden
                ) {
                    if let Some(anc_rect) = tree.boxes.get(&anc).copied() {
                        // The ancestor's own block_offsets entry; if
                        // it's missing (a non-block ancestor) fall
                        // back to its nearest-block-ancestor offset.
                        let anc_offset = block_offsets.get(&anc).copied().unwrap_or_else(|| {
                            ancestor_map
                                .get(&anc)
                                .and_then(|a| block_offsets.get(a))
                                .copied()
                                .unwrap_or(0.0)
                        });
                        result = Some(anc_rect.y + anc_offset + anc_rect.h);
                        break;
                    }
                }
                cur = parent_map.get(&anc).copied();
            }
            result
        };
        // Cells whose y lands strictly past the clip boundary are
        // dropped. The check is `>=` (rather than `>`) so a row
        // moved by the page-break pass to land exactly at the clip
        // bottom (height=0 slot on that page) doesn't emit. Use a
        // sub-pt epsilon so float rounding doesn't cross the gate
        // accidentally.
        let cell_is_past_clip = |cell_top_strip: f32| -> bool {
            match table_clip_bottom_strip {
                Some(bottom) => cell_top_strip >= bottom - 1e-3,
                None => false,
            }
        };

        // Artwork kept whole has no page boundary to break its rows at.
        let row_break_offsets = if paging.is_whole() {
            BTreeMap::new()
        } else {
            otisk_layout::table::compute_row_break_offsets(
                tl,
                wrapper_rect.y + wrapper_offset,
                content_height,
            )
        };

        // -- Caption.
        if let Some(cap) = tl.caption {
            // Issue 340 — a bottom caption follows the table's FINAL
            // row fragment: when the row-break pass pushed the last
            // row onto a later page, the caption takes the same
            // accumulated offset so it stays glued below the grid
            // (`compute_row_break_offsets`' band rule already moved
            // the last row early enough that row + caption land on
            // the destination page together where they fit). Top
            // captions are pinned at the table origin (offset 0.0 —
            // the pre-340 byte path).
            let cap_row_offset = if cap.at_bottom {
                tl.row_order
                    .last()
                    .and_then(|r| row_break_offsets.get(r).copied())
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            // Caption's top-y in the flat content strip:
            let cap_top_strip = wrapper_rect.y + wrapper_offset + cap.y + cap_row_offset;
            let (page_idx, page_y) = paging.locate(cap_top_strip);
            let cap_style = arena.get(cap.caption_id).style();
            // Issue 97 — typed `Color` carrier.
            if let Some(bg) = cap_style.background_color.as_ref() {
                push(
                    page_idx,
                    Fragment::Rect(RectFragment {
                        x: wrapper_rect.x + margins.left + cap.x,
                        y: page_y,
                        w: cap.w,
                        h: cap.h,
                        fill: Some(bg.clone()),
                        spot: cap_style.background_spot.clone(),
                        overprint_fill: resolve_overprint_fill_non_text(cap_style),
                        radii: clamp_radii_to_box(cap_style.border_radii, cap.w, cap.h),
                    }),
                    &mut dropped,
                );
            }
            // Emit caption inline content using the cached inline
            // layout at the table width.
            if let Some(inline) = measurer.cached(cap.caption_id, tl.width) {
                for line in &inline.line_fragments {
                    let line_top_strip = cap_top_strip + line.y_top;
                    let (page_idx, page_line_top) = paging.locate(line_top_strip);
                    let page_x_origin = wrapper_rect.x + margins.left + cap.x;
                    for g in &line.glyphs {
                        let page_x = page_x_origin + g.x;
                        let overprint_fill = resolve_overprint_fill_text(
                            cap_style,
                            &g.color,
                            cap.caption_id,
                            &colored_bg_ancestor_set,
                        );
                        let glyph_y = page_line_top + g.y_offset_pt;
                        // Issue 207 — `text-shadow` paints under each
                        // caption glyph the same way as ordinary block
                        // text. See the main glyph loop above for the
                        // reverse-iteration + blur-ignore rationale.
                        for shadow in cap_style.text_shadow.iter().rev() {
                            let sx = page_x + shadow.offset_x;
                            let sy = glyph_y + shadow.offset_y;
                            let shadow_inner = InlineGlyph {
                                x: sx,
                                color: shadow.color.clone(),
                                ..g.clone()
                            };
                            push(
                                page_idx,
                                Fragment::Glyph(PlacedGlyph {
                                    x: sx,
                                    y: sy,
                                    glyph: shadow_inner,
                                    overprint_fill: None,
                                }),
                                &mut dropped,
                            );
                        }
                        let inner = InlineGlyph {
                            x: page_x,
                            ..g.clone()
                        };
                        push(
                            page_idx,
                            Fragment::Glyph(PlacedGlyph {
                                x: page_x,
                                // Issue 174 — per-glyph baseline alignment.
                                y: glyph_y,
                                glyph: inner,
                                overprint_fill,
                            }),
                            &mut dropped,
                        );
                    }
                }
            }
        }

        // -- Each cell (first emission, plus Issue 60 header repetition).
        //
        // Issue 60: build the set of header-row `BoxId`s so we can
        // (a) emit them at their natural top-of-table position and
        // (b) replay them at the top of every page the table spans
        // (the body rows on those pages have already been shifted
        // down by `thead_height` via `compute_row_break_offsets`, so
        // there's a free strip at the page top).
        let header_rows_set: std::collections::BTreeSet<BoxId> =
            tl.thead_rows.iter().copied().collect();
        let thead_height = tl.thead_height;
        // Issue 88 — `<tfoot>` page-bottom repetition. Build the
        // footer-row id set and pre-compute the strip height so the
        // replay loop has them in scope.
        let footer_rows_set: std::collections::BTreeSet<BoxId> =
            tl.tfoot_rows.iter().copied().collect();
        let tfoot_height = tl.tfoot_height;
        // Page index where the table's *origin* lives — the header
        // rows' first emission is at this page; repeats are on
        // strictly later pages.
        let table_origin_top_strip = wrapper_rect.y + wrapper_offset;
        let origin_page_idx = paging.locate(table_origin_top_strip).0;

        // Iterate every cell. Each cell's natural position lives at
        // `(wrapper_offset + cell.y + row_offset)`; for header cells
        // this is the top-of-table emission. For body / footer cells
        // this is the (post-break) target location.
        for (cell_id, cell) in &tl.cells {
            let row_id = row_for_cell(tl, *cell_id);
            let is_header = row_id
                .as_ref()
                .map(|r| header_rows_set.contains(r))
                .unwrap_or(false);
            let row_offset = row_id
                .and_then(|r| row_break_offsets.get(&r).copied())
                .unwrap_or(0.0);

            let cell_top_strip = wrapper_rect.y + wrapper_offset + cell.y + row_offset;
            // Issue 276 — drop cells whose post-break top lands past
            // the table's nearest `overflow: hidden` ancestor.
            if cell_is_past_clip(cell_top_strip) {
                continue;
            }
            emit_cell_at(
                arena,
                &measurer,
                &mut push,
                &mut dropped,
                *cell_id,
                cell,
                wrapper_rect.x,
                cell_top_strip,
                paging,
                &artwork,
                tl.collapsed_edges.is_some(),
                &colored_bg_ancestor_set,
                &tl.cell_subtrees,
                &table_layouts,
                &table_layout_for_wrapper,
            );
            // No header repeat needed for body / footer cells.
            let _ = is_header;
        }

        // -- Issue 60: header repetition.
        //
        // For each page strictly *after* `origin_page_idx` that the
        // table touches, replay every header cell at the page's top
        // strip. We discover the set of pages by inspecting the body
        // cells' post-offset page indices.
        if !header_rows_set.is_empty() && thead_height > 0.0 {
            let mut repeat_pages: std::collections::BTreeSet<usize> =
                std::collections::BTreeSet::new();
            for (cell_id, cell) in &tl.cells {
                let row_id = row_for_cell(tl, *cell_id);
                if let Some(rid) = row_id {
                    if header_rows_set.contains(&rid) {
                        continue;
                    }
                }
                let row_offset = row_id
                    .and_then(|r| row_break_offsets.get(&r).copied())
                    .unwrap_or(0.0);
                let cell_top_strip = wrapper_rect.y + wrapper_offset + cell.y + row_offset;
                let pg = paging.locate(cell_top_strip).0;
                if pg > origin_page_idx {
                    repeat_pages.insert(pg);
                }
            }
            // Replay every header cell on every such page. The cell's
            // x stays at its natural column position; the y lands at
            // the page top + (the header's natural offset within
            // `thead_height` so multi-row theads stack correctly).
            //
            // The natural y of header row 0 is `row_y[0]` (in
            // wrapper-relative coords). When replayed, we want the
            // header strip to sit flush against the new page's top
            // margin, which means in the flat strip the header lands
            // at `page_idx * content_height + (header's offset from
            // the first header's y)`.
            let first_header_top_strip =
                wrapper_rect.y + wrapper_offset + tl.row_y_for(tl.thead_rows[0]).unwrap_or(0.0);
            for &page_idx in &repeat_pages {
                let page_origin_strip = page_idx as f32 * content_height;
                for (cell_id, cell) in &tl.cells {
                    let row_id = row_for_cell(tl, *cell_id);
                    let in_header = row_id
                        .as_ref()
                        .map(|r| header_rows_set.contains(r))
                        .unwrap_or(false);
                    if !in_header {
                        continue;
                    }
                    // Offset of this header cell within the header
                    // strip (relative to the first header row's top).
                    let local_y = wrapper_rect.y + wrapper_offset + cell.y - first_header_top_strip;
                    let replayed_top_strip = page_origin_strip + local_y;
                    // Issue 276 — thead replays past an `overflow:
                    // hidden` clip ancestor are dropped for the same
                    // reason body cells are: nothing of the table
                    // should bleed past the ancestor's bottom edge.
                    if cell_is_past_clip(replayed_top_strip) {
                        continue;
                    }
                    emit_cell_at(
                        arena,
                        &measurer,
                        &mut push,
                        &mut dropped,
                        *cell_id,
                        cell,
                        wrapper_rect.x,
                        replayed_top_strip,
                        paging,
                        &artwork,
                        tl.collapsed_edges.is_some(),
                        &colored_bg_ancestor_set,
                        &tl.cell_subtrees,
                        &table_layouts,
                        &table_layout_for_wrapper,
                    );
                }
            }
        }

        // -- Issue 88: tfoot page-bottom repetition.
        //
        // For each page strictly *before* the page where the tfoot rows
        // land in their natural post-break placement, replay every
        // footer cell anchored to that page's bottom strip (the
        // `tfoot_height` reservation `compute_row_break_offsets`
        // already carved out for body rows). On the final page the
        // tfoot rows render inline through the standard cell-emission
        // loop above — no repetition. Symmetric with the Issue 60
        // thead replay; the only differences are (a) the anchor is
        // page-bottom, not page-top, and (b) the page-set is "every
        // page the table spans EXCEPT the last".
        if !footer_rows_set.is_empty() && tfoot_height > 0.0 {
            // Discover the final page: the page index where the
            // first tfoot cell lands after `row_break_offsets`. Every
            // tfoot row shares the same accumulated offset (they sit
            // contiguously at the table's tail in `row_order`), so any
            // tfoot cell's page index identifies the final page.
            let final_page_idx: Option<usize> = tl
                .cells
                .iter()
                .filter_map(|(cell_id, cell)| {
                    let row_id = row_for_cell(tl, *cell_id)?;
                    if !footer_rows_set.contains(&row_id) {
                        return None;
                    }
                    let row_offset = row_break_offsets.get(&row_id).copied().unwrap_or(0.0);
                    let cell_top_strip = wrapper_rect.y + wrapper_offset + cell.y + row_offset;
                    Some(paging.locate(cell_top_strip).0)
                })
                .min();
            if let Some(final_pg) = final_page_idx {
                // Pages the table touches (origin + any body/footer
                // post-offset placements). Take all pages strictly
                // less than `final_pg` and ≥ `origin_page_idx`.
                let mut replay_pages: std::collections::BTreeSet<usize> =
                    std::collections::BTreeSet::new();
                if final_pg > origin_page_idx {
                    // Origin page always sees the replay (the table
                    // continues past it). Between origin and final,
                    // we sample body cells' post-offset pages to
                    // include every continuation page.
                    replay_pages.insert(origin_page_idx);
                    for (cell_id, cell) in &tl.cells {
                        let row_id = row_for_cell(tl, *cell_id);
                        // Exclude header cells from the page-discovery
                        // walk — they sit at their natural top-of-table
                        // y (first emission) and at every continuation
                        // page top (replay); neither contributes a new
                        // page to the body span.
                        if let Some(rid) = row_id {
                            if header_rows_set.contains(&rid) {
                                continue;
                            }
                            if footer_rows_set.contains(&rid) {
                                continue;
                            }
                        }
                        let row_offset = row_id
                            .and_then(|r| row_break_offsets.get(&r).copied())
                            .unwrap_or(0.0);
                        let cell_top_strip = wrapper_rect.y + wrapper_offset + cell.y + row_offset;
                        let pg = paging.locate(cell_top_strip).0;
                        if pg < final_pg {
                            replay_pages.insert(pg);
                        }
                    }
                }
                // Replay every footer cell on every continuation page.
                // The cell's x stays at its natural column position;
                // the y lands at the page's bottom strip — i.e. in the
                // flat content strip, `(page_idx + 1) * content_height
                // − tfoot_height + (cell's offset from the first
                // footer row's top)`.
                let first_footer_top_strip =
                    wrapper_rect.y + wrapper_offset + tl.row_y_for(tl.tfoot_rows[0]).unwrap_or(0.0);
                for &page_idx in &replay_pages {
                    let strip_bottom = (page_idx as f32 + 1.0) * content_height;
                    let footer_top_strip = strip_bottom - tfoot_height;
                    for (cell_id, cell) in &tl.cells {
                        let row_id = row_for_cell(tl, *cell_id);
                        let in_footer = row_id
                            .as_ref()
                            .map(|r| footer_rows_set.contains(r))
                            .unwrap_or(false);
                        if !in_footer {
                            continue;
                        }
                        // Offset of this footer cell within the footer
                        // strip (relative to the first footer row's
                        // top). Multi-row tfoots stack correctly.
                        let local_y =
                            wrapper_rect.y + wrapper_offset + cell.y - first_footer_top_strip;
                        let replayed_top_strip = footer_top_strip + local_y;
                        // Issue 276 — tfoot replays past an
                        // `overflow: hidden` clip ancestor are
                        // dropped for the same reason body cells are.
                        if cell_is_past_clip(replayed_top_strip) {
                            continue;
                        }
                        emit_cell_at(
                            arena,
                            &measurer,
                            &mut push,
                            &mut dropped,
                            *cell_id,
                            cell,
                            wrapper_rect.x,
                            replayed_top_strip,
                            paging,
                            &artwork,
                            tl.collapsed_edges.is_some(),
                            &colored_bg_ancestor_set,
                            &tl.cell_subtrees,
                            &table_layouts,
                            &table_layout_for_wrapper,
                        );
                    }
                }
            }
        }

        // -- Issue 61 (+ Issue 89 follow-ups): collapsed-border post-pass.
        //
        // When `border-collapse: collapse`, every shared edge in the
        // table grid was pre-resolved in `compute_table_layouts` via
        // the CSS 2.1 §17.6.2.1 conflict-resolution algorithm. The
        // per-cell border emission was suppressed above; here we walk
        // the edge grids and emit one stroked geometry per non-hidden
        // edge. Painter order: cells (incl. backgrounds + content)
        // first, then borders — matches the Phase 2 painter-order
        // invariant (background → content → borders so adjacent
        // backgrounds never mask a neighbouring border).
        //
        // Issue 89 (61.3 / 61.4) dispatch:
        //   * `Solid` edges → `Fragment::Rect` filled strip
        //     (byte-identical to Issue 61's emit so the visual
        //     baseline stays pinned).
        //   * `Dashed` / `Dotted` / `Double` / `Groove` / `Outset` etc.
        //     → `Fragment::Border` with one visible side; the PDF
        //     emitter's existing Issue-40 dash-pattern / line-cap /
        //     double-stroke path picks up the style.
        //   * Wrapper `border-radius` + all-solid uniform outer edges
        //     → suppress the four outer edge rows/columns, emit one
        //     rounded `Fragment::Border` over the outer rectangle
        //     (reuses Issue 40's `emit_rounded_border`).
        //
        // Pragmatic residuals documented in DEVIATIONS.md 89.3 (dash
        // phase per-segment, not corner-aware) and 89.4 (styled-and-
        // rounded falls back to square corners).
        if let Some(edges) = &tl.collapsed_edges {
            // Issue 89 (61.3) — rounded outer corners.
            //
            // When the wrapper carries a `border-radius` AND the table
            // uses `border-collapse: collapse`, the outer four edge
            // strips should follow the radius rather than meet at
            // square corners. We detect this and emit ONE rounded
            // `Fragment::Border` for the outer rectangle, then suppress
            // the four outer-edge slots in the per-edge loop below.
            //
            // Pragmatic scope (Issue 89): the rounded-outer-rect path
            // is only taken when the resolved outer style is `Solid`
            // (uniform width + colour across all four sides AND no
            // hidden contributor at any corner). For dashed/dotted/
            // double on a rounded outer rectangle we fall back to the
            // per-edge straight emit (the corners stay square in that
            // case — documented in DEVIATIONS.md). Tracing a stable
            // dashed-on-curve path with corner-aware phase alignment is
            // a Phase 6 follow-up.
            let wrapper_style = arena.get(tl.wrapper).style();
            let wrapper_radii = clamp_radii_to_box(wrapper_style.border_radii, tl.width, tl.height);
            let n_rows = edges.horizontals.len().saturating_sub(1);
            let n_cols = edges
                .verticals
                .first()
                .map(|r| r.len().saturating_sub(1))
                .unwrap_or(0);
            let rounded_outer =
                wrapper_radii.any_rounded() && outer_edges_uniform_solid(edges, n_rows, n_cols);
            let mut outer_top_y = f32::NAN;
            let mut outer_bot_y = f32::NAN;
            let mut outer_left_x = f32::NAN;
            let mut outer_right_x = f32::NAN;
            let mut outer_width = 0.0_f32;
            // Issue 122 — `CollapsedEdge.color` widened from `Rgb` to
            // typed [`otisk_style::css::value::Color`]; default the
            // outer-edge colour to a typed sRGB-black sentinel so the
            // legacy `Color::Rgb`-keyed emit branch stays byte-identical
            // when no outer slot contributes (the `rounded_outer` gate
            // forces uniformity, so the actual outer colour is always
            // overwritten before use — the default is a never-painted
            // safety net).
            let mut outer_color =
                otisk_style::css::value::Color::Rgb(otisk_style::css::Rgb::new(0, 0, 0));
            if rounded_outer {
                // Pick the outer rectangle geometry from the first
                // horizontal-top slot and the first vertical-left slot.
                // The collapsed-edge grid already centred the strokes
                // on the outer boundary; recover the rectangle's edge
                // by adding/subtracting half the merged width.
                if let Some(top_slot) = edges
                    .horizontals
                    .first()
                    .and_then(|r| r.first())
                    .and_then(|s| s.as_ref())
                {
                    outer_width = top_slot.width;
                    outer_color = top_slot.color.clone();
                    // The horizontal top edge's centre line sits at
                    // `top_slot.y + h/2`. The PDF emitter's
                    // `emit_rounded_border` strokes along the *centre
                    // line* of the border-box's outer rectangle, with
                    // `width/2` inward inset. We therefore anchor the
                    // outer rect at the centre line of the merged
                    // collapsed-edge strip on each side.
                    outer_top_y = top_slot.y + top_slot.h / 2.0;
                }
                if let Some(bot_slot) = edges
                    .horizontals
                    .last()
                    .and_then(|r| r.first())
                    .and_then(|s| s.as_ref())
                {
                    outer_bot_y = bot_slot.y + bot_slot.h / 2.0;
                }
                if let Some(left_slot) = edges
                    .verticals
                    .first()
                    .and_then(|r| r.first())
                    .and_then(|s| s.as_ref())
                {
                    outer_left_x = left_slot.x + left_slot.w / 2.0;
                }
                if let Some(right_slot) = edges
                    .verticals
                    .first()
                    .and_then(|r| r.last())
                    .and_then(|s| s.as_ref())
                {
                    outer_right_x = right_slot.x + right_slot.w / 2.0;
                }
            }
            for (row_idx, row) in edges.horizontals.iter().enumerate() {
                let is_outer_horizontal = row_idx == 0 || row_idx == n_rows;
                for slot in row {
                    let Some(edge) = slot else { continue };
                    if !edge.is_visible() {
                        continue;
                    }
                    if rounded_outer && is_outer_horizontal {
                        // Outer edge — folded into the rounded-rect
                        // border emit below; skip the per-slot stroke.
                        continue;
                    }
                    emit_collapsed_edge_slot(
                        edge,
                        true,
                        wrapper_rect.y + wrapper_offset,
                        wrapper_rect.x + margins.left,
                        paging,
                        &mut push,
                        &mut dropped,
                    );
                }
            }
            for (row_idx, row) in edges.verticals.iter().enumerate() {
                for (col_idx, slot) in row.iter().enumerate() {
                    let is_outer_vertical = col_idx == 0 || col_idx == n_cols;
                    let Some(edge) = slot else { continue };
                    if !edge.is_visible() {
                        continue;
                    }
                    if rounded_outer && is_outer_vertical {
                        continue;
                    }
                    let _ = row_idx;
                    emit_collapsed_edge_slot(
                        edge,
                        false,
                        wrapper_rect.y + wrapper_offset,
                        wrapper_rect.x + margins.left,
                        paging,
                        &mut push,
                        &mut dropped,
                    );
                }
            }
            if rounded_outer
                && outer_top_y.is_finite()
                && outer_bot_y.is_finite()
                && outer_left_x.is_finite()
                && outer_right_x.is_finite()
                && outer_width > 0.0
            {
                // Single rounded outer rectangle. Anchor at the top-
                // strip page that contains the rectangle's top edge;
                // the PDF emitter then traces the whole rounded path
                // through `emit_rounded_border` (Issue 40 reuse). On
                // multi-page tables this leaves a small visual gap on
                // continuation pages — documented Phase 6 follow-up.
                let outer_top_strip = wrapper_rect.y + wrapper_offset + outer_top_y;
                let (page_idx, page_y) = paging.locate(outer_top_strip);
                let x = wrapper_rect.x + margins.left + outer_left_x;
                let w = (outer_right_x - outer_left_x).max(0.0);
                let h = (outer_bot_y - outer_top_y).max(0.0);
                // Issue 122 — `CollapsedEdge.color` widened to typed
                // `Color`; carry the variant through verbatim (was
                // `Color::Rgb(byte_triple)`). `BorderEdge` is no
                // longer `Copy`, so we materialise each side via
                // `.clone()`. `set_stroke_for_intent_color` in the
                // PDF emit pass picks up `Color::Cmyk` / `Color::Named`
                // / `Color::Spot` and dispatches the typed stroke.
                let outer_color_c = outer_color;
                let one_side = BorderEdge {
                    width: outer_width,
                    style: BorderStyle::Solid,
                    color: outer_color_c.clone(),
                };
                let none_side = BorderEdge {
                    width: 0.0,
                    style: BorderStyle::None,
                    color: outer_color_c,
                };
                push(
                    page_idx,
                    Fragment::Border(BorderFragment {
                        x,
                        y: page_y,
                        w,
                        h,
                        edges: BorderEdges {
                            top: one_side.clone(),
                            right: one_side.clone(),
                            bottom: one_side.clone(),
                            left: one_side,
                        },
                        radii: wrapper_radii,
                        overprint_stroke: None,
                    }),
                    &mut dropped,
                );
                let _ = none_side;
            }
        }

        // Issue 369 — record the per-page range of cell fragments this
        // wrapper just appended, so the post-loop pass can splice them to
        // the wrapper's z slot. Skipped when z-layering is inactive (the
        // byte-identical legacy append path).
        if z_layering_active {
            let post_lens: Vec<usize> = pages_fragments.borrow().iter().map(Vec::len).collect();
            let mut per_page: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
            for (page_idx, &end) in post_lens.iter().enumerate() {
                let start = pre_lens.get(page_idx).copied().unwrap_or(end);
                if end > start {
                    per_page.insert(page_idx, (start, end));
                }
            }
            if !per_page.is_empty() {
                wrapper_cell_ranges.insert(tl.wrapper, per_page);
            }
        }
    }
    current_blend_owner.set(None);

    // Issue 369 — splice each table's cell-fragment block to the wrapper's
    // document-order slot so the table participates in the z order as a
    // single unit (probes 2c/2e). Cells are appended (phase 3b above) AFTER
    // every doc-order fragment; without this, a positioned table's cells
    // would always paint on top of later-painted overlays regardless of
    // z-index. Only runs when the document declares an explicit `z-index`;
    // otherwise the legacy append order is preserved byte-for-byte.
    //
    // Each splice removes the trailing cell block `[start, end)` on a page
    // and re-inserts it at the wrapper's recorded splice index. Because the
    // block always lives at the END of the page list (it was appended in
    // phase 3b) and the splice index points into the earlier doc-order
    // region, the only fragments whose indices shift are those between the
    // splice point and the block — and we move the WHOLE block, so the
    // relative order of every OTHER fragment is preserved. Processing one
    // page at a time keeps the parallel `pages_blend_owners` vector in
    // lock-step (its entries move with their fragments).
    if z_layering_active {
        let mut pf = pages_fragments.borrow_mut();
        let mut po = pages_blend_owners.borrow_mut();
        for (wrapper, ranges) in &wrapper_cell_ranges {
            let Some(splice_points) = wrapper_splice.get(wrapper) else {
                // No recorded splice point (e.g. a nested table wrapper that
                // never painted in the main doc-order walk) — leave its
                // cells appended in place.
                continue;
            };
            for (&page_idx, &(start, end)) in ranges {
                let Some(&insert_at) = splice_points.get(&page_idx) else {
                    continue;
                };
                // The cell block must still sit at the page tail (nothing
                // is appended after phase 3b) and the splice index must
                // land before it; otherwise skip defensively.
                if insert_at > start || end > pf[page_idx].len() || start >= end {
                    continue;
                }
                let block: Vec<Fragment> = pf[page_idx]
                    .splice(start..end, std::iter::empty())
                    .collect();
                let owners: Vec<Option<BoxId>> = po
                    .get_mut(page_idx)
                    .map(|v| v.splice(start..end, std::iter::empty()).collect())
                    .unwrap_or_default();
                // Re-insert at the wrapper's doc-order slot (indices in the
                // [insert_at, start) region are unaffected by the removal
                // because the block was at/after `start`).
                for (offset, frag) in block.into_iter().enumerate() {
                    pf[page_idx].insert(insert_at + offset, frag);
                }
                if let Some(v) = po.get_mut(page_idx) {
                    for (offset, owner) in owners.into_iter().enumerate() {
                        if insert_at + offset <= v.len() {
                            v.insert(insert_at + offset, owner);
                        }
                    }
                }
            }
        }
    }

    let _ = cell_to_table; // populated for future per-cell offset lookups

    // ---- 3c. Issue 56 — emit footnote-area fragments.
    //
    // For each `float: footnote` element captured by the box-tree
    // builder, the synthetic `::footnote-call` text box sits in the
    // inline flow at the source position. We've already painted the
    // call's glyph (it's a regular `Box::Text` carrying the counter
    // value) in the main loop above. What remains is the **footnote
    // body** — a separate `Box::Block` stashed in
    // `BuildResult::footnotes` that needs to be:
    //
    //   1. Mapped onto a page (the page where its call landed).
    //   2. Laid out at the bottom of that page (above the bottom
    //      margin), prefixed by a 0.5pt rule.
    //   3. Pushed into the page's `fragments` vec as inline glyphs
    //      + a single rectangle (the rule).
    //
    // Overflow rule: if a footnote's body height exceeds the
    // remaining bottom strip, defer it to the next page. The next
    // page's footnote area grows; if still too tall, defer once
    // more. Phase 3 ships best-effort — if a footnote can't fit
    // anywhere, the deferred bytes drop with an
    // `OverflowTruncated` warning. The full "continued" marker
    // path per CSS GCPM 3 §3 is Phase 4 (Issue 56.1 deviation).
    //
    // Short-circuit: empty `footnotes` slice means no further
    // work. The five WASM-parity baseline fixtures hit this branch
    // and the produced PDF bytes stay byte-identical to the
    // pre-Issue-56 baseline.
    // Issue 80 — `push` is no longer needed after the main loop;
    // unwrap the RefCells so the rest of the function can use plain
    // mutable references for the materialisation / footnote-emit
    // paths. `push` was the only borrow holder; dropping it lifts the
    // RefCell shares.
    let _ = push;
    let mut pages_fragments: Vec<Vec<Fragment>> = pages_fragments.into_inner();
    let mut pages_blend_owners: Vec<Vec<Option<BoxId>>> = pages_blend_owners.into_inner();
    let group_specs: BTreeMap<BoxId, GroupSpec> = group_specs.into_inner();

    if !footnotes.is_empty() {
        emit_footnotes(
            arena,
            footnotes,
            content_width,
            content_height,
            margins,
            page_size,
            font_provider,
            &block_offsets,
            &line_split_shifts,
            &measurer,
            &tree,
            &artwork,
            &box_growth,
            &mut pages_fragments,
            &mut dropped,
            max_pages,
            page_rules,
            deadline,
        )?;
    }

    // Issue 109 — document-end endnotes section. Laid out after all
    // body content + footnotes have settled. The section appends a new
    // page (or, when the last page has room, extends it) with the
    // endnote bodies stacked top-to-bottom; styling comes from the
    // top-level `@endnotes` at-rule, falling back to engine defaults.
    //
    // Issue 135 (closes Phase 6 deviations 109.B + 109.D) — the
    // assembler now consults the rule's `range` descriptor to partition
    // endnotes into per-`<section>` groups when requested, and applies
    // opportunistic packing onto the previous page when the cumulative
    // group height fits below the trailing body content.
    if !endnotes.is_empty() {
        let content_height_for_endnotes = page_size.height() - margins.top - margins.bottom;
        emit_endnotes_section(
            arena,
            endnotes,
            content_width,
            content_height_for_endnotes,
            margins,
            page_size,
            font_provider,
            &block_offsets,
            &tree,
            &mut pages_fragments,
            &mut dropped,
            max_pages,
            endnotes_at_rule,
            deadline,
        )?;
    }

    // ---- 4. Materialise the pages vector. An empty document still
    //         emits one page so the PDF emitter has something to write.
    if pages_fragments.is_empty() {
        pages_fragments.push(Vec::new());
    }
    let total = pages_fragments.len();
    // Issue 80 — reconcile the parallel owner vecs with
    // `pages_fragments`. The footnote-area emit + the synthetic-empty-page
    // push above bypass the `push` closure and append directly to
    // `pages_fragments[i]`, so we pad `pages_blend_owners[i]` with `None`
    // entries to restore length parity.
    while pages_blend_owners.len() < pages_fragments.len() {
        pages_blend_owners.push(Vec::new());
    }
    for (frags, owners) in pages_fragments.iter().zip(pages_blend_owners.iter_mut()) {
        while owners.len() < frags.len() {
            owners.push(None);
        }
    }
    // Each page's groups, from the boxes its fragments paint in.
    let mask_on = |b: BoxId, page_idx: usize| -> Option<SoftMask> {
        let m = group_specs.get(&b)?.mask.as_ref()?;
        m.place.resolve(
            arena.get(b).style(),
            arena,
            page_idx,
            content_height,
            margins,
            page_size,
        )
    };
    let mut pages_groups: Vec<PageGroups> = pages_blend_owners
        .iter()
        .enumerate()
        .map(|(page_idx, owners)| materialise_page_groups(page_idx, owners, &group_specs, &mask_on))
        .collect();
    let pages: Vec<Page> = pages_fragments
        .into_iter()
        .enumerate()
        .map(|(page_idx, fragments)| Page {
            size: page_size,
            // Issue 318 — a page a `recto` / `verso` break skipped is
            // flagged only if it really did come out empty. The
            // `is_empty()` conjunction is the safety net: a float, an
            // absolutely-positioned box or a footnote slice can in
            // principle still land on a skipped page, and a page with
            // paint on it is not a blank whatever the break asked for —
            // it keeps its running heads and folio.
            is_inserted_blank: inserted_blank_pages.contains(&page_idx) && fragments.is_empty(),
            name: page_names.get(&page_idx).cloned().flatten(),
            margins,
            fragments,
            fragment_blend_owners: std::mem::take(&mut pages_groups[page_idx].0),
            blend_groups: std::mem::take(&mut pages_groups[page_idx].1),
            soft_masks: std::mem::take(&mut pages_groups[page_idx].2),
            warnings: Vec::new(),
            // Issue 55 — bleed + marks are filled by the per-page
            // cascade in `at_page::apply_per_page_geometry`; layout
            // emits zero-bleed + no-marks placeholders so the WASM
            // baseline (no `@page { bleed | marks }`) stays
            // byte-identical to pre-Issue-55. Issue 90 (55.2) — the
            // page-level `background-color` (when declared on
            // `@page`) is filled by the same cascade pass.
            bleed: Bleed::ZERO,
            marks: MarksSpec::NONE,
            background_color: None,
            // Issue 100 / 126 — per-side `art-box-*` insets are filled
            // by the per-page cascade in
            // `at_page::apply_per_page_geometry`. Layout emits
            // [`Insets::ZERO`] (the initial value — ArtBox == TrimBox)
            // so the WASM-parity baseline (no `@page { art-box }`)
            // stays byte-identical at the per-page-rule resolver
            // boundary.
            art_inset: Insets::ZERO,
            // Issue 127 — per-side `crop-box-*` insets are filled by
            // the same cascade pass. Layout emits `None` (no
            // `/CropBox` dict entry) so the WASM-parity baseline (no
            // `@page { crop-box }` in any of the 52 fixtures) stays
            // byte-identical.
            crop_inset: None,
        })
        .map(|mut page| {
            group_bboxes(&mut page);
            page
        })
        .collect();

    let mut warnings: Vec<PageWarning> = Vec::new();
    if dropped > 0 {
        warnings.push(PageWarning::OverflowTruncated(dropped));
    }
    // Issue 350 — surface every `<table>` wrapper nested inside a
    // `display: inline-block` interior. The v1 inline-block sub-pass
    // (Issue 173) lays out inline content only: the wrapper gets no
    // main-tree taffy node, no cell-subtree rect, and no atomic
    // placement, so it contributes ZERO fragments. Tables in
    // block-bearing table cells now render (the Issue 350 fix); the
    // inline-block interior is the documented v1 residual — a real
    // BFC inside an inline-block is a deferred follow-up. Until it
    // lands the drop must not be silent (the Issue 350 acceptance
    // bullet): one counted warning per render. The scan is structural
    // (arena-only), so documents without inline-block-hosted tables
    // pay one tree walk and emit nothing.
    let nested_tables_in_inline_blocks: u32 = {
        fn count_wrappers(arena: &BoxArena, id: BoxId, inside_inline_block: bool, n: &mut u32) {
            if inside_inline_block
                && matches!(
                    arena.get(id),
                    Box::Table {
                        kind: TableKind::Wrapper,
                        ..
                    }
                )
            {
                *n += 1;
            }
            let (children, inside): (&[BoxId], bool) = match arena.get(id) {
                Box::InlineBlock { children, .. } => (children, true),
                Box::Block { children, .. }
                | Box::Inline { children, .. }
                | Box::Flex { children, .. }
                | Box::Table { children, .. } => (children, inside_inline_block),
                Box::Text { .. } | Box::Image { .. } | Box::Svg { .. } => {
                    (&[][..], inside_inline_block)
                }
            };
            for &c in children {
                count_wrappers(arena, c, inside, n);
            }
        }
        let mut n = 0;
        count_wrappers(arena, arena.root, false, &mut n);
        n
    };
    if nested_tables_in_inline_blocks > 0 {
        warnings.push(PageWarning::NestedTableInInlineBlock(
            nested_tables_in_inline_blocks,
        ));
    }
    // Issue 357 — percent margin/padding resolves against the
    // containing-block width for block-level content (taffy +
    // `LayoutTree::used_edges`), but three layout surfaces still read
    // the plain-pt computed edges and therefore see `0` for a percent
    // side: inline-level boxes (the inline shaping walk, CSS 2.1 §8.4
    // horizontal padding), `display: inline-block` atoms (the Issue
    // 173 atom sub-pass), and table-internal boxes (the custom table
    // pass — cells / rows / captions). The drop must not be silent:
    // one counted warning per render. The scan is structural
    // (arena-only) and counts nothing for percent-free documents.
    let percent_edges_in_unsupported_contexts: u32 = {
        let mut n: u32 = 0;
        for idx in 0..arena.len() {
            let b = arena.get(BoxId(idx as u32));
            let unsupported = match b {
                Box::Inline { .. } | Box::InlineBlock { .. } => true,
                Box::Table { kind, .. } => !matches!(kind, TableKind::Wrapper),
                _ => false,
            };
            if !unsupported {
                continue;
            }
            let style = b.style();
            if style.margin_percent.any() || style.padding_percent.any() {
                n += 1;
            }
        }
        n
    };
    if percent_edges_in_unsupported_contexts > 0 {
        warnings.push(PageWarning::PercentEdgeUnsupportedContext(
            percent_edges_in_unsupported_contexts,
        ));
    }
    // Issue 383 — surface multi-column containers whose authored
    // (definite) `height` was exceeded by their column content. The
    // splitter stacked the overflow in the last column past the
    // authored bottom (`overflow: visible` paints it; `overflow:
    // hidden` clips it via the Issue 196 envelope), but in either case
    // the author should learn the box was too short. Reuses the
    // `OverflowTruncated` surface (content past the box bottom); `n` is
    // the count of affected containers. Auto-height containers never set
    // `overflow_past_height`, so they emit nothing.
    let multicol_overflowed: u32 = column_layouts
        .iter()
        .filter(|cl| cl.overflow_past_height)
        .count() as u32;
    if multicol_overflowed > 0 {
        warnings.push(PageWarning::OverflowTruncated(multicol_overflowed));
    }
    // Issue 455 — surface every paragraph whose justified setting had to
    // leave the optimal Knuth–Plass path (no feasible break at the
    // advertised tolerance). The engine now rescues those paragraphs with
    // a bounded `\emergencystretch` retry instead of an unbounded greedy
    // re-break, and clamps their inter-word glue to the ⅔× … 2× band, so
    // an affected line stops SHORT of the measure. That is a visible
    // typographic compromise — pre-455 the whole thing was silent and the
    // author found out in print. One warning per affected paragraph, in
    // ascending `BoxId` order (deterministic; the diagnostic vector's
    // ordering is load-bearing for the WASM-parity harness). Empty for
    // every document whose paragraphs all set inside the band.
    //
    // Coverage note: the source is the inline measurer's cache, so this
    // sees every paragraph laid out through `EngineInlineMeasurer` at its
    // FINAL width. Paragraphs re-shaped through the uncached per-line
    // entry point (`layout_per_line` — a column line-band narrowed by an
    // in-column float, Issue 153) are clamped exactly the same way but do
    // not surface a warning; widening the report to those is a follow-up,
    // and reporting them would need the same "final width only" filter
    // the cache lookup gives for free here.
    for (_, fb) in measurer.justification_fallbacks() {
        warnings.push(PageWarning::JustificationFallback {
            excerpt: fb.excerpt,
            emergency_stretch_pt: fb.emergency_stretch_pt,
        });
    }
    let _ = total; // total counted via pages.len() downstream.

    // Issue 54 — fold the captured heading list with the resolved
    // per-heading positions into the document outline. Headings
    // whose originating box never landed on a page (the only way
    // this happens in practice is a builder bug or
    // `display: none` declared *after* the builder captured the
    // heading — Phase 4 may filter `display: none` earlier in the
    // pipeline) are skipped: the PDF emit pass would otherwise
    // emit an item with a dangling destination.
    let outline: Vec<crate::document::OutlineEntry> = heading_outline
        .iter()
        .filter_map(|h| {
            let pos = heading_positions.get(&h.dom_node)?;
            Some(crate::document::OutlineEntry {
                level: h.level,
                title: h.text.clone(),
                page_idx: pos.page_idx,
                x: pos.x,
                y: pos.y,
            })
        })
        .collect();

    // The passes above re-shape some paragraphs, so the deadline may have
    // cut one short after the first check.
    check_measurer_deadline(&measurer, deadline)?;

    Ok(Document {
        pages,
        page_size,
        warnings,
        string_set_node_pages,
        element_positions,
        outline,
        baseline_grid_step_pt,
    })
}

/// Render a [`Page`] to a stable, line-oriented string for the
/// determinism test and ad-hoc debugging.
///
/// Output is **sorted** by `(kind, x, y)` (kind ordering: `Rect <
/// Border < Glyph`) so two byte-equal inputs produce two byte-equal
/// strings regardless of the natural document order. Use this for
/// equality assertions in tests; for paint-order traversal read
/// [`Page::fragments`] directly.
#[must_use]
pub fn format_page(page: &Page) -> String {
    use std::fmt::Write as _;

    // Build a canonical (kind, x, y, body) view, then sort.
    let mut rows: Vec<(u8, FloatKey, FloatKey, String)> =
        Vec::with_capacity(page.fragments.len() + 1);
    for f in &page.fragments {
        let row = match f {
            Fragment::Rect(r) => (
                0,
                FloatKey(r.x),
                FloatKey(r.y),
                format!(
                    "Rect x={:.4} y={:.4} w={:.4} h={:.4} fill={}",
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    fmt_fill(r.fill.as_ref()),
                ),
            ),
            Fragment::Border(b) => (
                1,
                FloatKey(b.x),
                FloatKey(b.y),
                format!(
                    "Border x={:.4} y={:.4} w={:.4} h={:.4} top={} right={} bottom={} left={} radii={}",
                    b.x,
                    b.y,
                    b.w,
                    b.h,
                    fmt_edge(&b.edges.top),
                    fmt_edge(&b.edges.right),
                    fmt_edge(&b.edges.bottom),
                    fmt_edge(&b.edges.left),
                    fmt_radii(b.radii),
                ),
            ),
            Fragment::Glyph(g) => {
                // Issue 96 — `GlyphFragment.color: Color`. Determinism
                // snapshot uses the sRGB fallback (`to_rgb_fallback`)
                // so a `cmyk(...)` glyph still serialises to a stable
                // hex triple; the typed CMYK is byte-checked elsewhere.
                let rgb = g.glyph.color.to_rgb_fallback();
                (
                    2,
                    FloatKey(g.x),
                    FloatKey(g.y),
                    format!(
                        "Glyph x={:.4} y={:.4} id={} adv={:.4} font={} size={:.4} color=#{:02x}{:02x}{:02x}",
                        g.x,
                        g.y,
                        g.glyph.glyph_id,
                        g.glyph.advance,
                        g.glyph.font_handle.0,
                        g.glyph.font_size_pt,
                        rgb.r,
                        rgb.g,
                        rgb.b,
                    ),
                )
            }
            Fragment::Shadow(s) => (
                3,
                FloatKey(s.x),
                FloatKey(s.y),
                {
                    // Issue 98 — `ShadowFragment.color` widened to
                    // typed `Color`; collapse via the naïve fallback
                    // for the debug-format hex digest only. The PDF
                    // emit pass dispatches on the typed variant.
                    let rgb = s.color.to_rgb_fallback();
                    format!(
                        "Shadow x={:.4} y={:.4} w={:.4} h={:.4} blur={:.4} color=#{:02x}{:02x}{:02x} radii={}",
                        s.x,
                        s.y,
                        s.w,
                        s.h,
                        s.blur_radius,
                        rgb.r,
                        rgb.g,
                        rgb.b,
                        fmt_radii(s.radii),
                    )
                },
            ),
            // Issue 42 — embedded image fragment.
            Fragment::Image(im) => (
                4,
                FloatKey(im.x),
                FloatKey(im.y),
                format!(
                    "Image x={:.4} y={:.4} w={:.4} h={:.4} image_idx={} clip={}",
                    im.x,
                    im.y,
                    im.w,
                    im.h,
                    im.image_idx.0,
                    match im.clip_box {
                        Some((cx, cy, cw, ch)) => format!(
                            "({cx:.4},{cy:.4},{cw:.4},{ch:.4})",
                        ),
                        None => "none".to_owned(),
                    },
                ),
            ),
            // Issue 43 — background-image fragment.
            Fragment::BackgroundImage(bi) => (
                5,
                FloatKey(bi.tile_x),
                FloatKey(bi.tile_y),
                format!(
                    "BackgroundImage tile=({:.4},{:.4},{:.4},{:.4}) clip=({:.4},{:.4},{:.4},{:.4}) image_idx={} mode={:?}",
                    bi.tile_x,
                    bi.tile_y,
                    bi.tile_w,
                    bi.tile_h,
                    bi.clip_x,
                    bi.clip_y,
                    bi.clip_w,
                    bi.clip_h,
                    bi.image_idx.0,
                    bi.tile,
                ),
            ),
            // Issue 439 / 440 — gradient background fragment.
            Fragment::Gradient(g) => {
                use otisk_style::computed::style::Gradient;
                let detail = match &g.gradient {
                    Gradient::Linear {
                        angle,
                        stops,
                        repeating,
                    } => format!(
                        "linear angle={angle:.4} stops={} repeating={repeating}",
                        stops.len()
                    ),
                    Gradient::Radial {
                        shape,
                        stops,
                        repeating,
                        ..
                    } => format!(
                        "radial shape={shape:?} stops={} repeating={repeating}",
                        stops.len()
                    ),
                    // Issue 446 — conic-gradient background.
                    Gradient::Conic {
                        from_angle,
                        stops,
                        repeating,
                        ..
                    } => format!(
                        "conic from={from_angle:.4} stops={} repeating={repeating}",
                        stops.len()
                    ),
                };
                (
                    5,
                    FloatKey(g.clip_x),
                    FloatKey(g.clip_y),
                    format!(
                        "Gradient clip=({:.4},{:.4},{:.4},{:.4}) {detail}",
                        g.clip_x, g.clip_y, g.clip_w, g.clip_h,
                    ),
                )
            }
            // Issue 53 — hyperlink hit-rectangle fragment.
            Fragment::Link(lk) => (
                6,
                FloatKey(lk.x),
                FloatKey(lk.y),
                format!(
                    "Link x={:.4} y={:.4} w={:.4} h={:.4} target={}",
                    lk.x,
                    lk.y,
                    lk.w,
                    lk.h,
                    match &lk.target {
                        LinkTarget::External(uri) => format!("uri={uri}"),
                        LinkTarget::Internal(id) => format!("dest=#{id}"),
                    },
                ),
            ),
            // Issue 192 — transform markers carry only the matrix and
            // act as scope delimiters; format with a stable key so the
            // canonical text view round-trips.
            Fragment::TransformBegin { matrix } => (
                7,
                FloatKey(0.0),
                FloatKey(0.0),
                format!(
                    "TransformBegin m=[{:.4} {:.4} {:.4} {:.4} {:.4} {:.4}]",
                    matrix[0], matrix[1], matrix[2], matrix[3], matrix[4], matrix[5]
                ),
            ),
            Fragment::TransformEnd => (
                7,
                FloatKey(0.0),
                FloatKey(0.0),
                String::from("TransformEnd"),
            ),
            // Issue 196 — clip markers.
            Fragment::ClipBegin { x, y, w, h } => (
                8,
                FloatKey(*x),
                FloatKey(*y),
                format!(
                    "ClipBegin x={:.4} y={:.4} w={:.4} h={:.4}",
                    x, y, w, h
                ),
            ),
            // Issue 199 — opacity markers.
            Fragment::OpacityBegin { alpha } => (
                9,
                FloatKey(*alpha),
                FloatKey(0.0),
                format!("OpacityBegin a={:.4}", alpha),
            ),
            Fragment::OpacityEnd => (
                9,
                FloatKey(0.0),
                FloatKey(0.0),
                String::from("OpacityEnd"),
            ),
            Fragment::ClipEnd => (
                8,
                FloatKey(0.0),
                FloatKey(0.0),
                String::from("ClipEnd"),
            ),
            // Issue 229 — clip-path shape markers (debug-only; the
            // PDF emit path consumes the same enum directly).
            Fragment::ClipBeginInset { x, y, w, h, radii } => (
                8,
                FloatKey(*x),
                FloatKey(*y),
                format!(
                    "ClipBeginInset x={:.4} y={:.4} w={:.4} h={:.4} radii={:?}",
                    x, y, w, h, radii
                ),
            ),
            Fragment::ClipBeginPolygon { points, fill_rule } => (
                8,
                FloatKey(points.first().map(|p| p.0).unwrap_or(0.0)),
                FloatKey(points.first().map(|p| p.1).unwrap_or(0.0)),
                format!(
                    "ClipBeginPolygon n={} fill_rule={:?}",
                    points.len(),
                    fill_rule
                ),
            ),
            Fragment::ClipPathEnd => (
                8,
                FloatKey(0.0),
                FloatKey(0.0),
                String::from("ClipPathEnd"),
            ),
        };
        rows.push(row);
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Page size={:.4}x{:.4} fragments={} warnings={}",
        page.size.width(),
        page.size.height(),
        page.fragments.len(),
        page.warnings.len(),
    );
    for w in &page.warnings {
        let _ = writeln!(out, "Warning {w:?}");
    }
    for row in rows {
        out.push_str(&row.3);
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// Issue 122 — unit tests for the typed-`Color` collapsed-border widening.
// ---------------------------------------------------------------------------
//
// `outer_edges_uniform_solid` is a module-private helper; these tests live
// inside the module so the visibility stays unchanged. They exercise the
// two endpoints of the spec's "≥ 4 new tests" coverage list:
//
//   * `issue_122_collapsed_edge_widens_to_typed_color` — `CollapsedEdge.color`
//     accepts a `Color::Cmyk` directly (compile-time + runtime type check).
//   * `issue_122_outer_edges_uniform_solid_handles_typed_color` — the
//     uniformity gate distinguishes uniform-CMYK edges from non-uniform CMYK
//     edges via `Color`'s derived `PartialEq` (Issue 122's variant-aware
//     comparison replacement of the pre-122 `Rgb`-only `==`).
#[cfg(test)]
mod page_boundary_snap_tests {
    use super::*;

    /// Orphans/widows regression: a block bounced to a page boundary
    /// must land on the NEXT page, not be floored back onto the previous
    /// one (which stranded its first line — the one-line orphan the user
    /// reported "all over the book").
    ///
    /// The bounce targets the boundary exactly (`top + (boundary - top)`),
    /// which in `f32` can land one or more ULP *below* it — so a bare
    /// `locate`/`page_index_for` floor returns the previous page. The
    /// [`PAGE_BOUNDARY_OVERSHOOT`] added at the bounce site pushes the
    /// landing just past the boundary so the floor is robust.
    #[test]
    fn bounce_with_overshoot_lands_on_next_page() {
        let ch = 447.866_f32; // a non-round content height (real book trim)
        let m = Margins::default();
        for page in 1..40u32 {
            let boundary = page as f32 * ch;
            let top = boundary - 23.1; // a block straddling the boundary
                                       // Bare bounce — the bug: can floor back to the previous page.
            let bare = top + (boundary - top);
            // Overshot bounce — the fix.
            let landed = top + (boundary - top) + PAGE_BOUNDARY_OVERSHOOT;
            assert_eq!(
                page_index_for(landed, ch),
                page,
                "overshot bounce near boundary {page} (landed={landed}) must be page {page}",
            );
            assert_eq!(
                locate(landed, ch, m).0,
                page as usize,
                "locate of overshot bounce near boundary {page} must be page {page}",
            );
            // The overshoot is sub-typographic: the block sits <0.02pt
            // below the page-content top.
            assert!(locate(landed, ch, m).1 - m.top < 0.02);
            // Sanity: the bare landing is at/below the boundary (so the
            // overshoot is doing necessary work, not masking a different
            // bug).
            assert!(bare <= boundary + 1e-3);
        }
    }

    /// `locate` itself is unchanged (plain floor) — ordinary mid-page
    /// content is byte-identical; only the bounce sites overshoot.
    #[test]
    fn locate_is_plain_floor_for_mid_page_content() {
        let ch = 500.0_f32;
        let m = Margins::default();
        assert_eq!(page_index_for(0.0, ch), 0);
        assert_eq!(page_index_for(ch * 2.0 + 100.0, ch), 2);
        assert_eq!(locate(ch * 2.0 + 100.0, ch, m), (2, 100.0 + m.top));
    }

    /// A non-round content height (real book trim) shared by the Issue
    /// 419 per-site tests.
    const CH: f32 = 447.866;

    /// Assert that `landed` floors onto `page` and sits sub-typographically
    /// (< 2×overshoot) past that page's top.
    fn assert_lands_flush(landed: f32, page: u32, site: &str) {
        assert_eq!(
            page_index_for(landed, CH),
            page,
            "{site}: landed={landed} must floor onto page {page}",
        );
        let overshoot = landed - page as f32 * CH;
        assert!(
            (0.0..2.0 * PAGE_BOUNDARY_OVERSHOOT).contains(&overshoot),
            "{site}: landing must be flush within the overshoot budget, got {overshoot}",
        );
    }

    /// Issue 419 — the bare additive bounce genuinely strands at least
    /// one realistic case on the previous page, and the overshoot
    /// rescues every case: this is the failure mode all six sites share.
    ///
    /// The sites never see `top` directly: they accumulate
    /// `flow_offset_y += boundary - (rect.y + flow_offset_y)` and the
    /// emit re-derives `rect.y + flow_offset_y` — TWO extra roundings
    /// over the algebraic `boundary`, so the landing drifts ULPs to
    /// either side, and `page_index_for`'s `(y / ch).floor()` can floor
    /// a boundary-exact landing down as well.
    #[test]
    fn issue_419_bare_bounce_strands_overshoot_rescues() {
        let mut found_stranded = false;
        for page in 1..200u32 {
            let boundary = page as f32 * CH;
            let rect_y = 123.456_f32;
            for off in [0.6_f32, 7.3, 23.1, 119.7] {
                // The site's real arithmetic: an accumulated offset puts
                // the block `off` short of the boundary ...
                let old_flow = boundary - off - rect_y;
                let top = rect_y + old_flow;
                // ... the bare (pre-419) bounce targets the boundary ...
                let bare_flow = old_flow + (boundary - top);
                let bare_landed = rect_y + bare_flow;
                if page_index_for(bare_landed, CH) < page {
                    // The bug: stranded on the page it was escaping.
                    found_stranded = true;
                }
                // ... and the overshot bounce always escapes it.
                let flow = old_flow + (boundary - top + PAGE_BOUNDARY_OVERSHOOT);
                assert_lands_flush(rect_y + flow, page, "bare-vs-overshot");
            }
        }
        assert!(
            found_stranded,
            "expected at least one stranded bare landing in the sweep \
             (otherwise the overshoot tests prove nothing)",
        );
    }

    /// Issue 419 — `avoid_block_bounce_delta` (the `break-inside: avoid`
    /// call site): both the fits-but-straddles and taller-than-fragment
    /// returns overshoot, so the bounced block floors onto the next page.
    #[test]
    fn issue_419_avoid_bounce_delta_overshoots() {
        for page in 1..200u32 {
            let boundary = page as f32 * CH;
            let top = boundary - 23.1;
            // Fits a fragment but straddles the boundary.
            let delta = avoid_block_bounce_delta(top, 30.0, CH, true)
                .expect("straddling avoid block must bounce");
            assert_lands_flush(top + delta, page, "avoid fits-straddles");
            // Taller than a fragment, not at a fresh top.
            let delta = avoid_block_bounce_delta(top, CH + 50.0, CH, true)
                .expect("taller-than-page avoid block off a fresh top must bounce");
            assert_lands_flush(top + delta, page, "avoid taller-than-page");
        }
    }

    /// Issue 419 — the flex-wrap row site consumes the same
    /// `avoid_block_bounce_delta` for a row band (`band_top`,
    /// `band.height`); a straddling row's bounce overshoots too.
    #[test]
    fn issue_419_flex_row_bounce_overshoots() {
        for page in 1..200u32 {
            let boundary = page as f32 * CH;
            let band_top = boundary - 41.7;
            let band_height = 60.0; // straddles, fits a fresh page
            let delta = avoid_block_bounce_delta(band_top, band_height, CH, true)
                .expect("straddling flex row must bounce");
            assert_lands_flush(band_top + delta, page, "flex-row");
        }
    }

    /// Issue 419 — the keep-with-next heading bounce
    /// (`flow_offset_y += next_page_top - head_top + overshoot`).
    #[test]
    fn issue_419_keep_with_next_bounce_overshoots() {
        for page in 1..200u32 {
            let head_top = page as f32 * CH - 14.2;
            let head_page = page_index_for(head_top, CH);
            assert_eq!(head_page, page - 1);
            // The site's exact arithmetic.
            let next_page_top = (head_page as f32 + 1.0) * CH;
            let landed = head_top + (next_page_top - head_top + PAGE_BOUNDARY_OVERSHOOT);
            assert_lands_flush(landed, page, "keep-with-next");
        }
    }

    /// Issue 419 — the implicit block-level break
    /// (`flow_offset_y += next_page_top - top_after_offset + overshoot`).
    #[test]
    fn issue_419_implicit_block_break_bounce_overshoots() {
        for page in 1..200u32 {
            let top_after_offset = page as f32 * CH - 88.4;
            let current_page_idx = page_index_for(top_after_offset, CH);
            let next_page_top = (current_page_idx as f32 + 1.0) * CH;
            let landed =
                top_after_offset + (next_page_top - top_after_offset + PAGE_BOUNDARY_OVERSHOOT);
            assert_lands_flush(landed, page, "implicit block break");
        }
    }

    /// Issue 419 — the footnote-reservation site: the whole-block bounce
    /// and the line-split tail shift both overshoot.
    #[test]
    fn issue_419_footnote_reservation_bounce_overshoots() {
        for page in 1..200usize {
            let next_page_top = (page as f32 - 1.0 + 1.0) * CH;
            // Whole-block bounce.
            let top_after_offset = next_page_top - 33.9;
            let landed =
                top_after_offset + (next_page_top - top_after_offset + PAGE_BOUNDARY_OVERSHOOT);
            assert_lands_flush(landed, page as u32, "footnote whole-block bounce");
            // Line-split tail shift: line `k`'s strip y moves by `delta`.
            let split_strip_y = next_page_top - 11.3;
            let delta = next_page_top - split_strip_y + PAGE_BOUNDARY_OVERSHOOT;
            assert_lands_flush(split_strip_y + delta, page as u32, "footnote split tail");
        }
    }

    /// Issue 419 — the forced-break path (`break-before/after: page`)
    /// stores `advance_to_next_page(..) - rect.y` and the emit re-derives
    /// `rect.y + flow_offset_y`; that round-trip must also land past the
    /// boundary.
    #[test]
    fn issue_419_forced_break_round_trip_overshoots() {
        for page in 1..200u32 {
            let rect_y = page as f32 * CH - 200.0; // box top mid-previous-page
            let flow = advance_to_next_page(rect_y, CH) - rect_y;
            let landed = rect_y + flow;
            assert_lands_flush(landed, page, "forced break");
        }
    }

    /// Issue 419 idempotency — a block an earlier bounce placed
    /// `PAGE_BOUNDARY_OVERSHOOT` past the boundary reads as at-fresh-top
    /// by every guard, so no second bounce (and no spurious blank page)
    /// can fire. With the pre-419 `1e-3` gates each of these re-bounced.
    #[test]
    fn issue_419_overshot_block_is_fresh_top_no_second_bounce() {
        for page in 1..200u32 {
            let top = page as f32 * CH + PAGE_BOUNDARY_OVERSHOOT;
            // `avoid_block_bounce_delta`'s internal gate — both the
            // taller-than-fragment block (the old full-page re-bounce,
            // i.e. the blank page) and the fitting block.
            assert_eq!(
                avoid_block_bounce_delta(top, CH + 50.0, CH, true),
                None,
                "overshot taller-than-page block must not re-bounce (page {page})",
            );
            assert_eq!(avoid_block_bounce_delta(top, 30.0, CH, true), None);
            // The inline gates' exact expressions: page-top distance form
            // (keep-with-next, footnote reservation, orphans/widows) ...
            let page_idx = page_index_for(top, CH);
            assert!(
                (top - page_idx as f32 * CH).abs() < FRESH_TOP_EPSILON,
                "distance-form fresh-top gate must accept the overshoot (page {page})",
            );
            // ... the strictly-past-page-top form (implicit break: the
            // bounce fires only when `top > page_top + FRESH_TOP_EPSILON`,
            // so an overshot top must stay at or below that threshold) ...
            assert!(
                top <= page_idx as f32 * CH + FRESH_TOP_EPSILON,
                "implicit-break gate must read the overshoot as flush (page {page})",
            );
            // ... and the modulo form (forced break-before/after).
            assert!(
                (top % CH).abs() < FRESH_TOP_EPSILON,
                "modulo-form fresh-top gate must accept the overshoot (page {page})",
            );
        }
    }

    /// Issue 419 — true double-application check on the one extracted
    /// bounce function: bounce once, feed the landing back in, expect
    /// `None` (the fresh-top guard, not luck, suppresses the repeat).
    #[test]
    fn issue_419_avoid_bounce_is_idempotent() {
        for page in 1..200u32 {
            let top = page as f32 * CH - 23.1;
            for h in [30.0_f32, CH, CH + 50.0] {
                if let Some(delta) = avoid_block_bounce_delta(top, h, CH, true) {
                    let landed = top + delta;
                    assert_eq!(
                        avoid_block_bounce_delta(landed, h, CH, true),
                        None,
                        "second bounce must be suppressed (page {page}, h {h})",
                    );
                }
            }
        }
    }

    /// Issue 419 — the tolerance ordering the fix relies on:
    /// noise floor (≈2e-3) < `PAGE_BOUNDARY_OVERSHOOT` <
    /// `FRESH_TOP_EPSILON`, with the epsilon at least 2× the overshoot
    /// so an overshot landing plus a full noise floor still reads flush.
    #[test]
    fn issue_419_fresh_top_epsilon_brackets_overshoot_and_noise() {
        const NOISE_FLOOR: f32 = 2e-3;
        const { assert!(PAGE_BOUNDARY_OVERSHOOT > 2.0 * NOISE_FLOOR) };
        const { assert!(FRESH_TOP_EPSILON >= 2.0 * PAGE_BOUNDARY_OVERSHOOT) };
        // Still sub-typographic: far below any line height, so a
        // genuinely mid-page block can never be misread as flush.
        const { assert!(FRESH_TOP_EPSILON < 0.1) };
    }
}

#[cfg(test)]
mod issue_122_collapsed_color_tests {
    use super::*;
    use otisk_layout::table::{CollapsedEdge, CollapsedEdges};
    use otisk_style::computed::style::BorderStyle;
    use otisk_style::css::value::{CmykMode, Color};

    /// Build a horizontal `CollapsedEdge` with the supplied `color`.
    fn horiz_edge(color: Color) -> CollapsedEdge {
        CollapsedEdge {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 1.0,
            width: 1.0,
            style: BorderStyle::Solid,
            color,
        }
    }

    /// Build a vertical `CollapsedEdge` with the supplied `color`.
    fn vert_edge(color: Color) -> CollapsedEdge {
        CollapsedEdge {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 10.0,
            width: 1.0,
            style: BorderStyle::Solid,
            color,
        }
    }

    /// Issue 122 — `CollapsedEdge.color` accepts a `Color::Cmyk` directly
    /// (Phase 6 widening from `Rgb` to typed `Color`). Pre-Issue-122 the
    /// `resolve_edge` seam collapsed the typed shorthand via
    /// `.to_rgb_fallback()` so this construction would not compile; after
    /// Issue 122 the field is typed `Color`, the cmyk variant flows verbatim,
    /// and the variant-keyed emit dispatch routes it through the typed stroke
    /// helper.
    #[test]
    fn issue_122_collapsed_edge_widens_to_typed_color() {
        let cmyk = Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 1.0,
            mode: CmykMode::Managed,
        };
        let edge = horiz_edge(cmyk.clone());
        assert!(edge.is_visible());
        // `Color`'s derived `PartialEq` matches identical CMYK quadruples.
        assert_eq!(edge.color, cmyk);
        // Variant identity — the widening MUST preserve `Color::Cmyk`
        // (Issue 122's load-bearing invariant); a pre-122 widening that
        // accidentally collapsed back through `to_rgb_fallback` would
        // surface here as a `Color::Rgb` match.
        assert!(matches!(edge.color, Color::Cmyk { .. }));
    }

    /// Issue 122 — `outer_edges_uniform_solid` keys off `Color`'s derived
    /// `PartialEq` (Issue 122 replacement of the pre-122 `Rgb`-only `==`).
    /// Uniform CMYK outer edges return `true` (the rounded-outer-rectangle
    /// emit fast path is eligible); non-uniform CMYK outer edges return
    /// `false` (per-edge straight emit fallback).
    #[test]
    fn issue_122_outer_edges_uniform_solid_handles_typed_color() {
        let cmyk_k1 = Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 1.0,
            mode: CmykMode::Managed,
        };
        let cmyk_k05 = Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 0.5,
            mode: CmykMode::Managed,
        };

        // 1x1 collapsed grid (one cell, one row, one column). The four
        // outer slots are `horizontals[0][0]`, `horizontals[1][0]`,
        // `verticals[0][0]`, `verticals[0][1]`.
        //
        // Case A — every outer slot carries the same `Color::Cmyk` —
        // uniformity must return `true`.
        let mut edges_uniform = CollapsedEdges {
            horizontals: vec![
                vec![Some(horiz_edge(cmyk_k1.clone()))],
                vec![Some(horiz_edge(cmyk_k1.clone()))],
            ],
            verticals: vec![vec![
                Some(vert_edge(cmyk_k1.clone())),
                Some(vert_edge(cmyk_k1.clone())),
            ]],
        };
        assert!(
            outer_edges_uniform_solid(&edges_uniform, 1, 1),
            "uniform CMYK outer edges must report uniformity (the \
             rounded-outer-rectangle fast path is eligible)"
        );

        // Case B — one outer slot carries a different CMYK quadruple
        // (k = 0.5 vs k = 1.0). `Color`'s derived `PartialEq` must
        // detect the difference; uniformity must return `false`.
        edges_uniform.horizontals[0][0] = Some(horiz_edge(cmyk_k05));
        assert!(
            !outer_edges_uniform_solid(&edges_uniform, 1, 1),
            "non-uniform CMYK outer edges must report non-uniformity \
             (per-edge straight emit fallback); pre-Issue-122 the \
             `Rgb`-only comparison would have collapsed both CMYK \
             quadruples through `to_rgb_fallback` and reported \
             spurious uniformity if the sRGB collapse happened to \
             match."
        );
    }
}

/// Issue 158 — `border-image` × `border-collapse: collapse` interaction.
///
/// The MVP gate is `cell_drops_border_image_for_collapsed_table`. v1 has
/// no `border-image` emit pass — Issue 228 added the parser + computed-
/// style surface only — so the gate is decision-only today and pins the
/// Chrome-aligned disposition (drop the `border-image`, fall back to the
/// solid `border-color`) for future Phase 9+ border-image emit work.
/// These tests document the contract.
#[cfg(test)]
mod issue_158_border_image_collapse_tests {
    use super::cell_drops_border_image_for_collapsed_table;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::BorderImageSourceValue;

    /// The gate fires ONLY when both conditions hold: `suppress_borders`
    /// (the owning table has `border-collapse: collapse`) AND
    /// `border-image-source` resolves to `Url(...)`. Any other shape
    /// (separate-mode table, no border-image-source, both) leaves the
    /// existing border emit path untouched.
    #[test]
    fn issue_158_gate_fires_only_when_collapsed_and_has_border_image() {
        // Helper — initial-value computed style with optional
        // `border-image-source: Url(...)` override.
        fn style_with(src: BorderImageSourceValue) -> ComputedStyle {
            ComputedStyle {
                border_image_source: src,
                ..ComputedStyle::default()
            }
        }

        let none = style_with(BorderImageSourceValue::None_);
        let with_url = style_with(BorderImageSourceValue::Url("img.png".to_string()));

        // Separate-mode table (`suppress_borders == false`) — gate
        // never fires, even with `border-image-source: url(...)`.
        // Issue 61 + Issue 228 path is unaffected.
        assert!(
            !cell_drops_border_image_for_collapsed_table(&none, false),
            "separate mode + no border-image-source — gate MUST NOT fire"
        );
        assert!(
            !cell_drops_border_image_for_collapsed_table(&with_url, false),
            "separate mode + border-image-source: url(...) — gate MUST \
             NOT fire (border-image emit path is reachable for non-\
             collapsed cells; collapsing is the trigger, not the \
             image itself)"
        );

        // Collapsed-mode table (`suppress_borders == true`) but no
        // `border-image-source` — gate stays inert; the per-cell
        // border emit is already suppressed by the existing
        // `suppress_borders` branch in `emit_cell_at`.
        assert!(
            !cell_drops_border_image_for_collapsed_table(&none, true),
            "collapsed mode + no border-image-source — gate MUST NOT \
             fire (nothing to drop)"
        );

        // Collapsed-mode table + `border-image-source: url(...)` —
        // gate fires. The Chrome-aligned disposition is to drop the
        // border-image and fall through to the resolved solid
        // `border-color` painted by the collapsed-edge post-pass
        // (`emit_collapsed_edge_slot`).
        assert!(
            cell_drops_border_image_for_collapsed_table(&with_url, true),
            "collapsed mode + border-image-source: url(...) — gate \
             MUST fire (Chrome disposition: drop border-image, fall \
             back to solid border-color via collapsed-edge post-pass)"
        );
    }

    /// The gate keys off the variant of `BorderImageSourceValue`, not
    /// any url string property. A non-empty `Url(...)` triggers the
    /// gate; `None_` does not. This pins the variant-keyed shape so a
    /// future refactor that adds (say) `BorderImageSourceValue::
    /// Gradient(...)` is forced to revisit the gate by name.
    #[test]
    fn issue_158_gate_is_variant_keyed() {
        // Variant `None_` — gate inert under collapse.
        let style_none = ComputedStyle {
            border_image_source: BorderImageSourceValue::None_,
            ..ComputedStyle::default()
        };
        assert!(!cell_drops_border_image_for_collapsed_table(
            &style_none,
            true
        ));

        // Variant `Url(...)` — gate fires under collapse. The string
        // payload's content is irrelevant — only the variant matters.
        let style_empty_url = ComputedStyle {
            border_image_source: BorderImageSourceValue::Url(String::new()),
            ..ComputedStyle::default()
        };
        assert!(
            cell_drops_border_image_for_collapsed_table(&style_empty_url, true),
            "an empty Url(\"\") still fires the gate — the variant is \
             the load-bearing signal, not the url payload"
        );
        let style_with_url = ComputedStyle {
            border_image_source: BorderImageSourceValue::Url(
                "https://example.com/border.png".to_string(),
            ),
            ..ComputedStyle::default()
        };
        assert!(cell_drops_border_image_for_collapsed_table(
            &style_with_url,
            true
        ));
    }
}

#[cfg(test)]
mod issue_305_orphans_widows_split_tests {
    use super::orphans_widows_split_index;

    /// Default 2/2: a 6-line block whose geometry would split after
    /// line 5 (1 widow) is pulled to split after line 4 (≥2 widows),
    /// and a split after line 0 (would carry the whole block, 0 orphans
    /// kept) is rejected.
    #[test]
    fn widows_clamp_pulls_break_earlier() {
        // n=6, natural break at k=5 → 1 line carried (< widows=2).
        // Pulled to k = n - widows = 4 → 2 lines carry over, 4 stay.
        assert_eq!(orphans_widows_split_index(5, 6, 2, 2), Some(4));
    }

    #[test]
    fn orphans_violation_pushes_whole_block() {
        // natural break at k=1 with orphans=2 → only 1 line would stay;
        // no legal split (1 < orphans), push the whole block.
        assert_eq!(orphans_widows_split_index(1, 6, 2, 2), None);
    }

    #[test]
    fn well_behaved_split_is_untouched() {
        // n=10, natural k=5: 5 before (≥2), 5 after (≥2) — kept as-is.
        assert_eq!(orphans_widows_split_index(5, 10, 2, 2), Some(5));
    }

    #[test]
    fn block_shorter_than_orphans_plus_widows_never_splits() {
        // n=3 with 2/2: 3 < 2+2, can't satisfy both — whole block.
        assert_eq!(orphans_widows_split_index(2, 3, 2, 2), None);
        assert_eq!(orphans_widows_split_index(1, 3, 2, 2), None);
    }

    #[test]
    fn custom_orphans_widows_three() {
        // n=8, orphans=3/widows=3. natural k=7 → 1 widow → clamp to
        // k = 8-3 = 5: 5 before (≥3), 3 after (≥3).
        assert_eq!(orphans_widows_split_index(7, 8, 3, 3), Some(5));
        // natural k=2 → only 2 before (< orphans=3) → no legal split.
        assert_eq!(orphans_widows_split_index(2, 8, 3, 3), None);
        // n=5 < 3+3 → can never split.
        assert_eq!(orphans_widows_split_index(3, 5, 3, 3), None);
    }

    #[test]
    fn minimums_clamp_to_one() {
        // orphans/widows of 0 are treated as 1 (parser already clamps,
        // but the helper is defensive). n=2, k=1: 1 before, 1 after.
        assert_eq!(orphans_widows_split_index(1, 2, 0, 0), Some(1));
    }
}

#[cfg(test)]
mod issue_316_break_inside_avoid_tests {
    use super::avoid_block_bounce_delta;

    const FRAG: f32 = 100.0;

    /// A `break-inside: avoid` block that fits a fragment but straddles
    /// the boundary bounces WHOLE to the next fragment top. Block of
    /// height 30 starting at y=80 spans pages 0/1 (bottom at 110); it is
    /// moved to y=100 (delta = 20 plus the Issue 419 boundary overshoot
    /// that makes the additive landing floor robustly onto page 1).
    #[test]
    fn fitting_avoid_block_straddling_bounces_whole() {
        assert_eq!(
            avoid_block_bounce_delta(80.0, 30.0, FRAG, true),
            Some(20.0 + super::PAGE_BOUNDARY_OVERSHOOT),
            "fitting avoid block straddling page boundary moves whole to next page"
        );
    }

    /// A `break-inside: avoid` block that fits a fragment and does NOT
    /// straddle is left where it is. Block of height 30 at y=40 sits
    /// entirely on page 0 (bottom at 70) — no bounce.
    #[test]
    fn fitting_avoid_block_that_fits_is_left_alone() {
        assert_eq!(avoid_block_bounce_delta(40.0, 30.0, FRAG, true), None);
    }

    /// A block TALLER than a fragment that is NOT at a fresh fragment
    /// top is bounced ONCE to the next fragment top so the last-resort
    /// split starts top-aligned. Height 250 at y=40 → delta 60 plus the
    /// Issue 419 boundary overshoot (lands just past y=100).
    #[test]
    fn taller_than_fragment_bounces_to_fresh_top_for_split() {
        assert_eq!(
            avoid_block_bounce_delta(40.0, 250.0, FRAG, true),
            Some(60.0 + super::PAGE_BOUNDARY_OVERSHOOT),
            "taller-than-page avoid block starts its last-resort split at a fresh page top"
        );
    }

    /// Infinite-loop guard: a block (taller-than-fragment OR fitting)
    /// already flush with a fragment top is NEVER bounced — so applying
    /// the bounce a second time is a no-op and the taller-than-page
    /// case splits in place from the fresh top.
    #[test]
    fn block_at_fresh_fragment_top_is_never_bounced() {
        // Taller than a fragment, at page-1 top.
        assert_eq!(avoid_block_bounce_delta(100.0, 250.0, FRAG, true), None);
        // Fitting block at page-2 top.
        assert_eq!(avoid_block_bounce_delta(200.0, 30.0, FRAG, true), None);
        // At y=0 (page-0 top).
        assert_eq!(avoid_block_bounce_delta(0.0, 250.0, FRAG, true), None);
    }

    /// Control: a block WITHOUT `break-inside: avoid` is never touched,
    /// even when it straddles a boundary — it splits normally. This is
    /// the byte-identical fast path for documents with no avoid block.
    #[test]
    fn non_avoid_block_is_never_bounced() {
        // Fitting block straddling — would bounce if `avoid`, but the
        // flag is false, so the helper returns None (the normal
        // implicit-break / line-by-line path handles it elsewhere).
        assert_eq!(avoid_block_bounce_delta(80.0, 30.0, FRAG, false), None);
        // Taller-than-fragment straddling — splits normally.
        assert_eq!(avoid_block_bounce_delta(40.0, 250.0, FRAG, false), None);
    }

    /// Degenerate inputs return None: zero/negative height, zero
    /// fragment height.
    #[test]
    fn degenerate_inputs_return_none() {
        assert_eq!(avoid_block_bounce_delta(80.0, 0.0, FRAG, true), None);
        assert_eq!(avoid_block_bounce_delta(80.0, 30.0, 0.0, true), None);
    }
}

// ---------------------------------------------------------------------------
// Issue 332 — `box-decoration-break` slicing at fragmentation
// ---------------------------------------------------------------------------
//
// Unit coverage for the per-page decoration slicers. The probe-document
// pipeline test (1000pt bordered block on A4) lives in
// `crate::tests::issue_332_*`; these tests pin the slicer geometry in
// isolation: activation gate, per-slice edge suppression, corner-radius
// retention, and the `clone` keyword's all-edges-per-fragment mode.
#[cfg(test)]
mod issue_332_decoration_slice_tests {
    use super::*;
    use otisk_style::css::value::{Color, Rgb};

    fn black() -> Color {
        Color::Rgb(Rgb {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        })
    }

    fn solid_edges(width: f32) -> BorderEdges {
        let edge = BorderEdge {
            width,
            style: BorderStyle::Solid,
            color: black(),
        };
        BorderEdges {
            top: edge.clone(),
            right: edge.clone(),
            bottom: edge.clone(),
            left: edge,
        }
    }

    fn rounded(r: f32) -> BorderRadii {
        BorderRadii {
            top_left: CornerRadius::circular(r),
            top_right: CornerRadius::circular(r),
            bottom_right: CornerRadius::circular(r),
            bottom_left: CornerRadius::circular(r),
        }
    }

    fn collect_borders(
        h: f32,
        radii: BorderRadii,
        decoration_break: BoxDecorationBreakValue,
        content_height: f32,
    ) -> Vec<(usize, BorderFragment)> {
        let mut out: Vec<(usize, BorderFragment)> = Vec::new();
        emit_paginated_border(
            10.0,
            0.0,
            100.0,
            h,
            solid_edges(2.0),
            radii,
            None,
            decoration_break,
            content_height,
            Margins::default(),
            &mut |page_idx, frag| {
                if let Fragment::Border(b) = frag {
                    out.push((page_idx, b));
                }
            },
        );
        out
    }

    fn collect_rects(
        h: f32,
        radii: BorderRadii,
        decoration_break: BoxDecorationBreakValue,
        content_height: f32,
    ) -> Vec<(usize, RectFragment)> {
        let mut out: Vec<(usize, RectFragment)> = Vec::new();
        emit_paginated_rect(
            10.0,
            0.0,
            100.0,
            h,
            Some(black()),
            None,
            None,
            radii,
            decoration_break,
            content_height,
            Margins::default(),
            &mut |page_idx, frag| {
                if let Fragment::Rect(r) = frag {
                    out.push((page_idx, r));
                }
            },
        );
        out
    }

    /// Activation gate: only a vertical extent that actually crosses a
    /// page boundary reports `true`. A bottom landing exactly on the
    /// boundary stays same-page (mirrors `page_index_for_bottom`'s
    /// epsilon) so non-fragmenting boxes keep the single-fragment path.
    #[test]
    fn rect_spans_pages_gate() {
        // Mid-page box — no.
        assert!(!rect_spans_pages(10.0, 100.0, 700.0));
        // Bottom exactly on the boundary — no (fits page 0).
        assert!(!rect_spans_pages(0.0, 700.0, 700.0));
        // Crossing — yes.
        assert!(rect_spans_pages(0.0, 1000.0, 700.0));
        assert!(rect_spans_pages(650.0, 100.0, 700.0));
        // Spanning two boundaries — yes.
        assert!(rect_spans_pages(0.0, 1500.0, 700.0));
        // Degenerate inputs — no.
        assert!(!rect_spans_pages(0.0, 0.0, 700.0));
        assert!(!rect_spans_pages(0.0, 1000.0, 0.0));
    }

    /// Slice mode (the initial value): a 1000pt rect over 700pt pages
    /// splits into a 700pt top slice (top corners only) and a 300pt
    /// bottom slice (bottom corners only).
    #[test]
    fn paginated_rect_slices_with_corner_retention() {
        let slices = collect_rects(1000.0, rounded(8.0), BoxDecorationBreakValue::Slice, 700.0);
        assert_eq!(slices.len(), 2, "expected 2 slices, got {slices:?}");
        let (p0, ref top) = slices[0];
        let (p1, ref bot) = slices[1];
        assert_eq!((p0, p1), (0, 1));
        assert!((top.h - 700.0).abs() < 1e-3, "top slice h = {}", top.h);
        assert!((bot.h - 300.0).abs() < 1e-3, "bottom slice h = {}", bot.h);
        // Top slice: rounded top corners, square bottom corners.
        assert!(top.radii.top_left.is_rounded() && top.radii.top_right.is_rounded());
        assert!(!top.radii.bottom_left.is_rounded() && !top.radii.bottom_right.is_rounded());
        // Bottom slice: square top corners, rounded bottom corners.
        assert!(!bot.radii.top_left.is_rounded() && !bot.radii.top_right.is_rounded());
        assert!(bot.radii.bottom_left.is_rounded() && bot.radii.bottom_right.is_rounded());
        // Both slices start at the page-content top / box top
        // (page-local y includes the top margin).
        assert!((top.y - Margins::default().top).abs() < 1e-3);
        assert!((bot.y - Margins::default().top).abs() < 1e-3);
    }

    /// `box-decoration-break: clone` keeps all four rounded corners on
    /// every slice — each fragment paints as a complete box.
    #[test]
    fn paginated_rect_clone_keeps_all_corners() {
        let slices = collect_rects(1000.0, rounded(8.0), BoxDecorationBreakValue::Clone_, 700.0);
        assert_eq!(slices.len(), 2);
        for (_, r) in &slices {
            assert!(
                r.radii.top_left.is_rounded()
                    && r.radii.top_right.is_rounded()
                    && r.radii.bottom_left.is_rounded()
                    && r.radii.bottom_right.is_rounded(),
                "clone slice must keep all corners: {:?}",
                r.radii
            );
        }
    }

    /// Slice mode borders: top edge only on the first fragment, bottom
    /// edge only on the last, left/right rails on both; corner radii
    /// follow the same retention as the background slices.
    #[test]
    fn paginated_border_slice_suppresses_interior_edges() {
        let slices = collect_borders(1000.0, rounded(8.0), BoxDecorationBreakValue::Slice, 700.0);
        assert_eq!(slices.len(), 2, "expected 2 border slices, got {slices:?}");
        let (_, ref top) = slices[0];
        let (_, ref bot) = slices[1];
        // First fragment: top + rails visible, bottom suppressed.
        assert!(top.edges.top.is_visible());
        assert!(top.edges.left.is_visible() && top.edges.right.is_visible());
        assert!(
            !top.edges.bottom.is_visible(),
            "interior bottom edge must not paint"
        );
        // Last fragment: bottom + rails visible, top suppressed.
        assert!(bot.edges.bottom.is_visible());
        assert!(bot.edges.left.is_visible() && bot.edges.right.is_visible());
        assert!(
            !bot.edges.top.is_visible(),
            "interior top edge must not paint"
        );
        // Heights cover the box without painting past the page.
        assert!((top.h - 700.0).abs() < 1e-3);
        assert!((bot.h - 300.0).abs() < 1e-3);
        // Radii: rounded only at the surviving outer corners.
        assert!(top.radii.top_left.is_rounded() && !top.radii.bottom_left.is_rounded());
        assert!(bot.radii.bottom_right.is_rounded() && !bot.radii.top_right.is_rounded());
    }

    /// A 3-page span: the middle fragment is rails-only (no top, no
    /// bottom, square corners) at the full page height.
    #[test]
    fn paginated_border_three_page_middle_slice_is_rails_only() {
        let slices = collect_borders(1500.0, rounded(8.0), BoxDecorationBreakValue::Slice, 700.0);
        assert_eq!(slices.len(), 3, "expected 3 border slices, got {slices:?}");
        let (page_idx, ref mid) = slices[1];
        assert_eq!(page_idx, 1);
        assert!((mid.h - 700.0).abs() < 1e-3);
        assert!(!mid.edges.top.is_visible() && !mid.edges.bottom.is_visible());
        assert!(mid.edges.left.is_visible() && mid.edges.right.is_visible());
        assert!(
            !mid.radii.any_rounded(),
            "middle slice corners must be square: {:?}",
            mid.radii
        );
    }

    /// `clone` borders repeat all four edges (and all corners) on every
    /// fragment.
    #[test]
    fn paginated_border_clone_repeats_all_edges() {
        let slices = collect_borders(1500.0, rounded(8.0), BoxDecorationBreakValue::Clone_, 700.0);
        assert_eq!(slices.len(), 3);
        for (_, b) in &slices {
            assert!(
                b.edges.top.is_visible()
                    && b.edges.right.is_visible()
                    && b.edges.bottom.is_visible()
                    && b.edges.left.is_visible(),
                "clone slice must paint all four edges"
            );
            assert!(
                b.radii.top_left.is_rounded() && b.radii.bottom_right.is_rounded(),
                "clone slice must keep all corners"
            );
        }
    }

    /// `content_height <= 0` short-circuit: the degenerate single-page
    /// emit is preserved (one fragment, untouched geometry) — mirrors
    /// the float slicer's pre-332 guard.
    #[test]
    fn paginated_border_degenerate_content_height_single_fragment() {
        let slices = collect_borders(1000.0, rounded(8.0), BoxDecorationBreakValue::Slice, 0.0);
        assert_eq!(slices.len(), 1);
        let (page_idx, ref b) = slices[0];
        assert_eq!(page_idx, 0);
        assert!((b.h - 1000.0).abs() < 1e-3);
        assert!(b.edges.top.is_visible() && b.edges.bottom.is_visible());
    }
}

// Issue 412 — `paint_continuation_marker` must shape with the collection
// face the provider's handle resolved to, not a hardcoded index-0
// re-parse of the byte payload (wrong cmap/GSUB for `.ttc#N` faces).
#[cfg(test)]
mod issue_412_continuation_marker_tests {
    use super::*;
    use otisk_layout::inline::{BundledFontProvider, FontHandle, FontStyle};
    use otisk_style::atom::AtomString;

    /// Minimal provider serving one pre-parsed face for every handle.
    struct FixedFaceProvider {
        face: otisk_text::FontFace,
    }

    impl FontProvider for FixedFaceProvider {
        fn lookup(
            &self,
            _family: &[AtomString],
            _weight: u16,
            _style: FontStyle,
        ) -> Option<FontHandle> {
            Some(FontHandle::BUNDLED)
        }
        fn face(&self, _handle: FontHandle) -> &otisk_text::FontFace {
            &self.face
        }
    }

    /// Paint the marker through `provider` and project the comparable
    /// `(glyph_id, advance)` pairs off the emitted glyph fragments.
    fn marker_glyphs(provider: &dyn FontProvider) -> Vec<(u32, f32)> {
        let mut fragments: Vec<Fragment> = Vec::new();
        paint_continuation_marker("(continued)", 0.0, 0.0, provider, &mut fragments);
        fragments
            .iter()
            .map(|f| match f {
                Fragment::Glyph(p) => (p.glyph.glyph_id, p.glyph.advance),
                other => panic!("marker emits only glyph fragments, got {other:?}"),
            })
            .collect()
    }

    /// Issue 412 (test a) — face 1 of a two-face collection shapes the
    /// marker as standalone Bold, not as face 0 (Regular).
    #[test]
    fn issue_412_continuation_marker_uses_selected_ttc_face() {
        let ttc = otisk_text::test_ttc::build_ttc(&[
            otisk_text::DEFAULT_FONT_BYTES,
            otisk_text::cache::BOLD_FONT_BYTES,
        ]);
        let via_face1 = marker_glyphs(&FixedFaceProvider {
            face: otisk_text::FontFace::parse_indexed(ttc, 1).expect("face 1 parses"),
        });
        let bold = marker_glyphs(&FixedFaceProvider {
            face: otisk_text::FontFace::from_static(otisk_text::cache::BOLD_FONT_BYTES).unwrap(),
        });
        let regular = marker_glyphs(&FixedFaceProvider {
            face: otisk_text::FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES).unwrap(),
        });
        assert!(!via_face1.is_empty(), "marker must emit glyphs");
        assert_eq!(via_face1, bold, "face 1 must shape as standalone Bold");
        assert_ne!(
            via_face1, regular,
            "face 1 must differ from face 0 (the pre-412 hardcoded index)"
        );
    }

    /// Issue 412 (test c) — standalone-font regression pin: identical
    /// to the old index-0 re-parse for `face_index == 0`.
    #[test]
    fn issue_412_continuation_marker_face_zero_matches_pre_412_reshape() {
        let provider = BundledFontProvider::new();
        let shaped = marker_glyphs(&provider);

        // Pre-412 oracle: fresh index-0 re-parse of the same bytes.
        let handle = provider
            .lookup(
                &[AtomString::from(otisk_text::DEFAULT_FAMILY)],
                400,
                FontStyle::Normal,
            )
            .expect("bundled provider resolves the default family");
        let face_wrapper = provider.face(handle);
        let rb_face = rustybuzz::Face::from_slice(&face_wrapper.bytes, 0).unwrap();
        let scale = FOOTNOTE_CONTINUED_FONT_SIZE_PT / f32::from(face_wrapper.face.units_per_em());
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str("(continued)");
        buf.set_direction(rustybuzz::Direction::LeftToRight);
        buf.set_script(rustybuzz::script::LATIN);
        let glyph_buf = rustybuzz::shape(&rb_face, &[], buf);
        #[allow(clippy::cast_precision_loss)]
        let expected: Vec<(u32, f32)> = glyph_buf
            .glyph_infos()
            .iter()
            .zip(glyph_buf.glyph_positions())
            .map(|(info, pos)| (info.glyph_id, pos.x_advance as f32 * scale))
            .collect();
        assert_eq!(shaped, expected, "face_index 0 must stay byte-identical");
    }
}

// Issue 416 — `PlacedGlyph.y` is the LINE-BOX TOP by the engine-wide
// convention (both backends add the font ascent to derive the
// baseline). The pre-416 continuation-marker emit stored
// `y_top + ascender_pt` (a baseline), so the backends double-shifted
// and the marker painted one full ascent below its reserved band,
// overlapping the first footnote body line.
#[cfg(test)]
mod issue_416_continuation_marker_top_tests {
    use super::*;
    use otisk_layout::inline::BundledFontProvider;

    /// The marker's `PlacedGlyph.y` equals the band top passed to the
    /// painter — NOT top + ascent.
    #[test]
    fn issue_416_marker_glyph_y_is_band_top_not_baseline() {
        let provider = BundledFontProvider::new();
        let mut fragments: Vec<Fragment> = Vec::new();
        let y_top = 712.5_f32;
        paint_continuation_marker("(continued)", 10.0, y_top, &provider, &mut fragments);
        assert!(!fragments.is_empty(), "marker must emit glyphs");

        // The bundled face's ascent at the marker size — the value the
        // pre-416 emit wrongly baked into `y` on top of the band top.
        let handle = provider
            .lookup(
                &[otisk_style::atom::AtomString::from(
                    otisk_text::DEFAULT_FAMILY,
                )],
                400,
                otisk_layout::inline::FontStyle::Normal,
            )
            .expect("bundled provider resolves the default family");
        let face_wrapper = provider.face(handle);
        let ascender_pt = f32::from(face_wrapper.face.ascender()) * FOOTNOTE_CONTINUED_FONT_SIZE_PT
            / f32::from(face_wrapper.face.units_per_em());
        assert!(ascender_pt > 0.0, "bundled face has a positive ascent");

        for f in &fragments {
            let Fragment::Glyph(p) = f else {
                panic!("marker emits only glyph fragments, got {f:?}");
            };
            assert!(
                (p.y - y_top).abs() < 1e-6,
                "marker glyph stores the line-box top: expected {y_top}, got {}",
                p.y
            );
            assert!(
                (p.y - (y_top + ascender_pt)).abs() > 1e-3,
                "marker glyph must NOT store the baseline (top + ascent = {})",
                y_top + ascender_pt
            );
        }
    }
}

// Issue 420 — footnote document order across page splits. Once a slice
// fails to fit on page `p` (line-split or wholesale deferral), every
// later pending slice for `p` must move to `p + 1` with it; the carry
// is spliced at the FRONT of `p + 1`'s pending list so continuations
// precede footnotes called natively on that page.
#[cfg(test)]
mod issue_420_footnote_order_tests {
    use super::*;

    /// Synthetic body layout: `lines` uniform lines of `line_h` points.
    /// Only `line_fragments.len()` and `total_height_pt` feed
    /// `slice_height` / `greatest_line_split`, so empty glyph vectors
    /// suffice.
    fn layout_with(lines: usize, line_h: f32) -> otisk_layout::inline::InlineLayout {
        #[allow(clippy::cast_precision_loss)]
        otisk_layout::inline::InlineLayout {
            line_fragments: (0..lines)
                .map(|i| otisk_layout::inline::LineFragment {
                    y_top: i as f32 * line_h,
                    glyphs: Vec::new(),
                    atomic_svg_placements: Vec::new(),
                    atomic_block_placements: Vec::new(),
                    inline_span_decorations: Vec::new(),
                    baseline_offset_pt: 0.0,
                    natural_width_pt: 0.0,
                })
                .collect(),
            total_height_pt: lines as f32 * line_h,
            inline_block_fragments: std::collections::BTreeMap::new(),
            out_of_flow_abs: Vec::new(),
            // Issue 455 — synthetic layout; the footnote splitter reads
            // only line count + height.
            justification_fallback: None,
        }
    }

    /// A whole-body pending slice for footnote `idx`.
    fn full_slice(idx: usize, layouts: &[otisk_layout::inline::InlineLayout]) -> FootnoteSlice {
        FootnoteSlice {
            footnote_idx: idx,
            line_start: 0,
            line_end: layouts[idx].line_fragments.len(),
            continued_from_previous: false,
        }
    }

    /// `(footnote_idx, line_start, line_end, continued_from_previous)`
    /// projection of one assigned slice.
    type SliceKey = (usize, usize, usize, bool);

    /// Run the packing walk and project the per-page assignment to
    /// comparable [`SliceKey`] tuples.
    fn pack(
        layouts: &[otisk_layout::inline::InlineLayout],
        mut per_page: Vec<Vec<FootnoteSlice>>,
        max_pages: usize,
        max_area: f32,
    ) -> (Vec<Vec<SliceKey>>, u32) {
        assert_eq!(per_page.len(), max_pages + 1, "pending vec sizing");
        let mut fin: Vec<Vec<FootnoteSlice>> = vec![Vec::new(); max_pages];
        let dropped =
            pack_footnote_slices(layouts, &mut per_page, &mut fin, max_pages, max_area, None)
                .expect("no deadline configured");
        let projected = fin
            .iter()
            .map(|page| {
                page.iter()
                    .map(|s| {
                        (
                            s.footnote_idx,
                            s.line_start,
                            s.line_end,
                            s.continued_from_previous,
                        )
                    })
                    .collect()
            })
            .collect();
        (projected, dropped)
    }

    /// (a) Footnote 0 (20 × 10pt lines) splits at the 150pt area cap;
    /// the short footnote 1 (2 lines) must NOT slot in after the head
    /// on page 0 — it follows the tail to page 1, in document order.
    #[test]
    fn issue_420_split_drains_later_footnotes_to_next_page_in_order() {
        let layouts = vec![layout_with(20, 10.0), layout_with(2, 10.0)];
        let pending = vec![
            vec![full_slice(0, &layouts), full_slice(1, &layouts)],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ];
        let (fin, dropped) = pack(&layouts, pending, 3, 150.0);
        // Head budget: 150 - marker_reserve (8pt × 1.4 + 2 = 13.2)
        // = 136.8pt → 13 of 20 lines.
        assert_eq!(
            fin[0],
            vec![(0, 0, 13, false)],
            "page 0 carries ONLY footnote 0's head — the short footnote \
             must not slot in after the split",
        );
        assert_eq!(
            fin[1],
            vec![(0, 13, 20, true), (1, 0, 2, false)],
            "page 1 reads footnote 0's tail first, then footnote 1 — \
             strict document order",
        );
        assert!(fin[2].is_empty(), "nothing spills to page 2");
        assert_eq!(dropped, 0, "nothing drops below max_pages");
    }

    /// (c) Wholesale-deferral variant: footnote 1 has no room for even
    /// one line after footnote 0 fills the area, so it defers whole —
    /// and footnote 2 (which WOULD fit, projected 150 ≤ 150) must
    /// follow it instead of jumping the queue.
    #[test]
    fn issue_420_wholesale_deferral_drains_later_footnotes_too() {
        let layouts = vec![
            layout_with(14, 10.0), // 140pt — fits
            layout_with(3, 10.0),  // no line budget left → defers whole
            layout_with(1, 10.0),  // would fit (140 + 10 ≤ 150) — must not
        ];
        let pending = vec![
            vec![
                full_slice(0, &layouts),
                full_slice(1, &layouts),
                full_slice(2, &layouts),
            ],
            Vec::new(),
            Vec::new(),
        ];
        let (fin, dropped) = pack(&layouts, pending, 2, 150.0);
        assert_eq!(fin[0], vec![(0, 0, 14, false)], "page 0: footnote 0 only");
        assert_eq!(
            fin[1],
            vec![(1, 0, 3, false), (2, 0, 1, false)],
            "page 1: deferred footnote 1 first, then footnote 2 — no \
             continued flag on either (nothing split)",
        );
        assert_eq!(dropped, 0);
    }

    /// (d) Last-page overflow: the split tail AND the drained remainder
    /// both count into `dropped` when there is no page p + 1.
    #[test]
    fn issue_420_last_page_overflow_counts_drained_remainder_as_dropped() {
        let layouts = vec![layout_with(20, 10.0), layout_with(1, 10.0)];
        let pending = vec![
            vec![full_slice(0, &layouts), full_slice(1, &layouts)],
            Vec::new(),
        ];
        let (fin, dropped) = pack(&layouts, pending, 1, 150.0);
        assert_eq!(
            fin[0],
            vec![(0, 0, 13, false)],
            "last page keeps footnote 0's head only",
        );
        assert_eq!(
            dropped, 2,
            "footnote 0's tail + the drained footnote 1 both drop",
        );
    }

    /// The carry splices in FRONT of slices natively pending on the
    /// next page: footnote 0's tail (and anything drained with it)
    /// precedes footnote 1, whose call lands on page 1 itself.
    #[test]
    fn issue_420_carry_precedes_natively_pending_slices_on_next_page() {
        let layouts = vec![layout_with(20, 10.0), layout_with(2, 10.0)];
        let pending = vec![
            vec![full_slice(0, &layouts)],
            vec![full_slice(1, &layouts)],
            Vec::new(),
            Vec::new(),
        ];
        let (fin, dropped) = pack(&layouts, pending, 3, 150.0);
        assert_eq!(fin[0], vec![(0, 0, 13, false)]);
        assert_eq!(
            fin[1],
            vec![(0, 13, 20, true), (1, 0, 2, false)],
            "the tail must precede page 1's own footnote (its call \
             comes earlier in the document) so `has_from_prev` still \
             sees the continuation first",
        );
        assert_eq!(dropped, 0);
    }

    /// (e) No-split fixtures are untouched: everything fits, the
    /// assignment mirrors the pending lists exactly, nothing drops.
    #[test]
    fn issue_420_all_fitting_slices_keep_their_pages_unchanged() {
        let layouts = vec![layout_with(2, 10.0), layout_with(3, 10.0)];
        let pending = vec![
            vec![full_slice(0, &layouts)],
            vec![full_slice(1, &layouts)],
            Vec::new(),
        ];
        let (fin, dropped) = pack(&layouts, pending, 2, 150.0);
        assert_eq!(fin[0], vec![(0, 0, 2, false)]);
        assert_eq!(fin[1], vec![(1, 0, 3, false)]);
        assert_eq!(dropped, 0);
    }
}
