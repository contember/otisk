//! Issue 50 — apply `@page :first` / `:left` / `:right` overrides.
//!
//! [`otisk_style::css::parse_stylesheet`] collects every `@page` rule
//! (with its [`otisk_style::css::PageSelector`]) into
//! [`otisk_style::css::Stylesheet::page_rules`] in source order. The
//! page-flow loop in [`super::layout_document`] still runs with a
//! single base geometry (the bare `@page` resolved through the
//! `RenderOptions::effective_*` accessors), so the content strip is
//! laid out once and inline measurements stay deterministic.
//! This module is the post-layout pass that walks the resulting
//! [`Document`] and, for each page, applies the per-page cascade —
//! per CSS Paged Media 3 §3.4:
//!
//!   1. Bare `@page` (lowest specificity — already folded into the
//!      base geometry passed to [`super::layout_document`]).
//!   2. `:left` / `:right` (parity).
//!   3. `:first` (highest specificity on page 1).
//!
//! Then the builder explicit setting wins over the cascade
//! (Issue 34's precedence).
//!
//! The pass mutates [`super::Page::size`] / [`super::Page::margins`]
//! per page and shifts every fragment by the per-page margin delta
//! `(per.left - base.left, per.top - base.top)`. The shift keeps
//! fragments anchored to the page's content area when an `@page :first`
//! has a larger top margin than the bare `@page`.
//!
//! ## Content-width caveat (Phase 3 simplification)
//!
//! The base geometry's content width drives inline layout — text is
//! K-P-broken at that width. When a per-page rule pins a *narrower*
//! margin set (i.e. a wider content area), the page's text simply
//! occupies less of the available width — visually fine. When it pins
//! a *wider* margin set (narrower content area), the text laid out at
//! the base width may overshoot the per-page right margin. Issue 50's
//! acceptance criteria treat this as acceptable (the cascade still
//! resolves correctly and the per-page MediaBox / margins are stored
//! verbatim); Phase 4 may revisit by re-running inline layout per
//! page subset.
//!
//! ## Named pages (GH #188)
//!
//! `@page <name>` rules (CSS Paged Media 3 §3.3) join the same cascade
//! for the pages whose `page` property resolved to that name, ranked
//! above every unnamed rule (§3.4). The page flow
//! ([`super::assemble`]) breaks the page where the used page name
//! changes and names each page after the first named box on it; this
//! pass then gives every page its own size, margins, bleed and marks.
//! The strip is laid out once, as large as the largest named page the
//! document uses ([`named_page_strip_size`]), so a named page's content
//! is never split at a smaller page's bottom. The caveat is the same as
//! the content-width one above, in both axes: flowing content on a page
//! smaller than the strip breaks at the strip's height, not its own, so
//! a named page is expected to hold content that fits it (a sized block
//! per page, as a business card or a cover does). Content that does not
//! fit is not cut silently: `W0041 NamedPageContentOverflow` names the
//! page. Laying out each run of same-named pages with its own geometry
//! would lift the caveat; the page flow's single `content_height` makes
//! that a separate change.
//!
//! ## WASM parity invariant
//!
//! Documents whose stylesheet contains **no** `@page :first` / `:left`
//! / `:right` rule short-circuit on the first `page_rules` walk: the
//! resolver returns the base geometry unchanged for every page, and
//! the per-page shift is the all-zero vector. Every fragment's
//! position and every page's size / margins survive byte-identical.
//! The 5 WASM-parity baseline fixtures all hit this short-circuit.
//!
//! ## Issue 314 — facing-page (recto/verso) baseline register
//!
//! The per-page margin delta above is the **only** thing in the engine
//! that can take one page of a spread off the shared baseline ladder.
//! Issue 313's grid origin is each page's own content-box top, and
//! `assemble::breaks::locate` maps content-strip y onto page y with the
//! *base* top margin on every page — so as the assembler emits them,
//! every page's baselines already sit at `base_margin_top + k · step`
//! from the page's top edge. Register across a spread is a corollary of
//! that, not a separate mechanism. Then this pass translates a page
//! whose `@page` cascade resolved different margins by `(per.left −
//! base.left, per.top − base.top)`, and the vertical half of that
//! translation is an arbitrary length that slides the page off the
//! ladder.
//!
//! The fix is one line of arithmetic: quantise the vertical translation
//! to a whole number of grid steps
//! ([`super::assemble::grid::BaselineGrid::register_shift`]), rounding
//! **up** so the content can only sink further below the declared top
//! margin, never climb into it. The horizontal translation is left
//! alone — mirrored inner/outer margins on `:left` / `:right` are the
//! reason facing-page rules exist and cannot affect a vertical rhythm.
//!
//! Because the page moves *rigidly*, everything on it keeps its exact
//! internal relationships: a chapter opener's sunk head, an image, a
//! table, a footnote area all travel with the text rather than being
//! re-phased individually.
//!
//! ### The opt-in decision: automatic, with `line-height-step` as the switch
//!
//! There is **no new property**. The register turns on exactly when
//! [`Document::baseline_grid_step_pt`] is non-zero, i.e. when the
//! document declares `line-height-step` — and off otherwise, which is
//! every document that shipped before Issue 313.
//!
//! The reasoning, in the terms the issue sets out:
//!
//! * A second knob would be a knob nobody sets. `line-height-step` has
//!   one purpose — to put text on a shared vertical rhythm — and a
//!   rhythm that stops at the gutter is not one. An author who set the
//!   step and did *not* want facing pages to register cannot be
//!   described.
//! * It is not a silent *global* change. The behaviour differs from
//!   pre-314 only where a document both declares a grid **and** carries
//!   an `@page` rule with a different top margin; without a grid the
//!   quantiser is bypassed entirely and the byte stream is unchanged.
//! * Where it does fire it is not silent either: a requested shift that
//!   is not a whole number of steps raises `W0034`
//!   ([`PageWarning::BaselineGridPageShift`]) naming the page, what was
//!   asked for and what was applied. The escape hatch is in the
//!   author's own stylesheet and needs no engine surface — declare the
//!   differing top margin as a whole multiple of the step and the
//!   quantiser becomes an identity.
//!
//! ## Determinism
//!
//! Page indices are 1-based; the cascade is a pure function of
//! `(page_index, page_rules)`. No floating-point comparisons (only
//! subtractions of already-resolved point values, and the Issue 314
//! quantiser, which is a `rem_euclid` on two already-resolved point
//! values) and no hashing. Identical input → identical output.

use super::assemble::grid::BaselineGrid;
use super::geometry::{Bleed, Insets, Margins, MarksSpec, Orientation, PageSize};
use super::warning::PageWarning;
use super::Document;
use otisk_style::css::property::BleedValue;
use otisk_style::css::PageSelector;
use otisk_style::css::ParsedPageRule;

/// CSS Paged Media 3 §3.2 — when `bleed: auto` resolves against
/// `marks: ≠ none`, the spec mandates `6 mm` of bleed on all sides.
/// The conversion `6 × 72 / 25.4 ≈ 17.0079` lands at this exact f32
/// bit pattern; pinning it as a constant keeps the value byte-stable.
const BLEED_AUTO_MM: f32 = 6.0;
const BLEED_AUTO_PT: f32 = BLEED_AUTO_MM * 72.0 / 25.4;

/// Issue 314 — "is this shift the one the stylesheet asked for?", in
/// points.
///
/// Not a float-comparison fudge factor: when the requested shift is
/// already grid-sized, `BaselineGrid::register_shift` returns it
/// *bit-identically* (its `phase_delta` returns a literal `0.0`), and
/// when it is not, the correction is at least the grid module's own
/// `GRID_EPSILON_PT` (2 × 10⁻² pt). A thousandth of a point therefore
/// sits comfortably between the two, with the same value doing duty for
/// the "have I already reported this shift?" dedup so two versos
/// carrying the same rule cannot report twice.
const REGISTER_REPORT_EPSILON_PT: f32 = 1e-3;

/// Specificity bucket rank for a [`PageSelector`] — CSS Paged Media 3
/// §3.4: bare `@page` (0) < `:left` / `:right` parity (1) < `:first`
/// (2).
fn selector_bucket(selector: PageSelector) -> u8 {
    match selector {
        PageSelector::Default => 0,
        PageSelector::Left | PageSelector::Right => 1,
        PageSelector::First => 2,
    }
}

/// Issue 415 — iterate every `@page` rule that matches
/// `page_index_1_based`, in **cascade order**: all matching
/// Default-bucket rules in source order, then all matching parity
/// (`:left` / `:right`) rules, then all matching `:first` rules.
///
/// CSS Cascade operates per *declaration*, not per rule: two rules in
/// the same specificity bucket must union their descriptors with
/// later-wins per descriptor (`@page { size: A5 } @page { margin:
/// 10mm }` produces A5 **and** 10 mm margins). Every `@page`
/// descriptor resolver folds its descriptors over this iterator so the
/// "keep only the last rule per bucket" bug pattern can't drift back
/// in. The walk is deterministic: a pure function of `(page_index,
/// page_rules)` with no hashing.
pub(crate) fn matching_rules_in_cascade_order(
    page_index_1_based: u32,
    page_rules: &[ParsedPageRule],
) -> impl Iterator<Item = &ParsedPageRule> {
    matching_named_rules_in_cascade_order(page_index_1_based, None, page_rules)
}

/// Named pages (CSS Paged Media 3 §3.3) — [`matching_rules_in_cascade_order`]
/// for a page whose `page` property resolved to `page_name` (`None`: an
/// unnamed page). An unnamed rule matches every page; a named rule only
/// the pages of that name, and it outranks every unnamed rule (§3.4: the
/// page type selector counts before the pseudo-classes), so the order is
/// unnamed Default < parity < `:first` < named Default < named parity <
/// named `:first`. Without a page name this is exactly the unnamed walk.
pub(crate) fn matching_named_rules_in_cascade_order<'a>(
    page_index_1_based: u32,
    page_name: Option<&'a str>,
    page_rules: &'a [ParsedPageRule],
) -> impl Iterator<Item = &'a ParsedPageRule> {
    (0u8..=5).flat_map(move |bucket| {
        page_rules.iter().filter(move |rule| {
            let named = rule.name.is_some();
            selector_bucket(rule.selector) + if named { 3 } else { 0 } == bucket
                && rule.selector.matches(page_index_1_based)
                && (!named || rule.name.as_deref() == page_name)
        })
    })
}

/// Resolve the per-page `(size, orientation, margins)` triple for the
/// 1-based `page_index_1_based` against `page_rules`.
///
/// The cascade follows CSS Paged Media 3 §3.4 (later wins among rules
/// of equal specificity — source order; higher specificity wins
/// regardless of source order):
///
///   1. Bare `@page` (`PageSelector::Default`) — lowest specificity.
///   2. `:left` / `:right` — middle specificity.
///   3. `:first` — highest specificity on page 1.
///
/// Issue 415 — the implementation folds each declared descriptor
/// (`size`, `orientation`, each margin side) over
/// [`matching_rules_in_cascade_order`]: every matching rule
/// contributes its declared descriptors, later declarations (within a
/// bucket: source order; across buckets: specificity) win per
/// descriptor. Two rules in one bucket union. Anything no matching
/// rule declares inherits from the `base_*` arguments; in particular
/// an undeclared margin side inherits from a lower-specificity rule
/// (UA default only as the final base), so `@page { margin: 10mm }
/// @page :first { margin-top: 50mm }` yields 50/10/10/10 on page 1.
#[must_use]
pub fn resolve_page_geometry(
    page_index_1_based: u32,
    page_rules: &[ParsedPageRule],
    base_size: PageSize,
    base_orientation: Orientation,
    base_margins: Margins,
) -> (PageSize, Orientation, Margins) {
    resolve_named_page_geometry(
        page_index_1_based,
        None,
        page_rules,
        base_size,
        base_orientation,
        base_margins,
    )
}

/// [`resolve_page_geometry`] for a page named `page_name` (CSS Paged Media
/// 3 §3.3): its `@page <name>` rules join the cascade above the unnamed
/// ones.
#[must_use]
pub fn resolve_named_page_geometry(
    page_index_1_based: u32,
    page_name: Option<&str>,
    page_rules: &[ParsedPageRule],
    base_size: PageSize,
    base_orientation: Orientation,
    base_margins: Margins,
) -> (PageSize, Orientation, Margins) {
    let mut size = base_size;
    let mut orientation = base_orientation;
    let mut margins = base_margins;
    for rule in matching_named_rules_in_cascade_order(page_index_1_based, page_name, page_rules) {
        if let Some(s) = rule.size {
            size = s;
        }
        if let Some(o) = rule.orientation {
            orientation = o;
        }
        if let Some(v) = rule.margin_top {
            margins.top = v;
        }
        if let Some(v) = rule.margin_right {
            margins.right = v;
        }
        if let Some(v) = rule.margin_bottom {
            margins.bottom = v;
        }
        if let Some(v) = rule.margin_left {
            margins.left = v;
        }
    }
    (size, orientation, margins)
}

/// The geometry every page starts from before the `@page` cascade gives it
/// its own, and which of its values the builder pinned (a pinned value wins
/// over the cascade).
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PageBase {
    /// Page size before `orientation` is applied.
    pub size: PageSize,
    /// Page orientation.
    pub orientation: Orientation,
    /// The margins the content strip was laid out with.
    pub margins: Margins,
    /// The builder set `size`.
    pub size_pinned: bool,
    /// The builder set `orientation`.
    pub orientation_pinned: bool,
    /// The builder set `margins`.
    pub margins_pinned: bool,
}

impl PageBase {
    /// A base the cascade may override in every respect; `size` already has
    /// its orientation applied.
    #[must_use]
    pub fn unpinned(size: PageSize, margins: Margins) -> Self {
        Self {
            size,
            orientation: Orientation::Portrait,
            margins,
            size_pinned: false,
            orientation_pinned: false,
            margins_pinned: false,
        }
    }

    /// The size (orientation applied) and margins of page
    /// `page_index_1_based`, named `page_name`.
    pub(crate) fn resolve(
        &self,
        page_index_1_based: u32,
        page_name: Option<&str>,
        page_rules: &[ParsedPageRule],
    ) -> (PageSize, Margins) {
        let (size, orientation, margins) = resolve_named_page_geometry(
            page_index_1_based,
            page_name,
            page_rules,
            self.size,
            self.orientation,
            self.margins,
        );
        let size = if self.size_pinned { self.size } else { size };
        let orientation = if self.orientation_pinned {
            self.orientation
        } else {
            orientation
        };
        let margins = if self.margins_pinned {
            self.margins
        } else {
            margins
        };
        let oriented = match orientation {
            Orientation::Portrait => size,
            Orientation::Landscape => {
                let (w, h) = size.dimensions_for_orientation(orientation);
                PageSize::custom(w, h)
            }
        };
        (oriented, margins)
    }

    /// How far a page with `margins` moves its content from where the strip
    /// put it: `(dx, dy)`, `dy` kept on the baseline grid when there is one.
    pub(crate) fn content_shift(
        &self,
        margins: Margins,
        spread_grid: Option<BaselineGrid>,
    ) -> (f32, f32) {
        let dy = margins.top - self.margins.top;
        (
            margins.left - self.margins.left,
            spread_grid.map_or(dy, |g| g.register_shift(dy)),
        )
    }
}

/// Issue 55 — resolve the per-page `(marks, bleed)` pair against the
/// `@page` cascade. Uses the same Default < parity < First bucket order
/// [`resolve_page_geometry`] does; a bucket whose rule does not declare
/// the descriptor inherits from the bucket below.
///
/// `bleed: auto` resolution follows CSS Paged Media 3 §3.2: it expands
/// to `BLEED_AUTO_PT` (≈ `6 mm`) when the effective `marks` is
/// non-`none`, and to zero otherwise. The arm runs *after* the marks
/// cascade is resolved, so a `@page :first { marks: crop } @page {
/// bleed: auto }` combination produces a non-zero bleed only on page 1
/// (matching the spec's per-page resolution semantics).
///
/// Returns [`MarksSpec::NONE`] + [`Bleed::ZERO`] when no rule declares
/// either descriptor — the WASM-parity short-circuit. The pipeline's
/// `apply_per_page_geometry` reads this back as the bit-pinned
/// pre-Issue-55 default.
#[must_use]
pub fn resolve_page_marks_bleed(
    page_index_1_based: u32,
    page_rules: &[ParsedPageRule],
) -> (MarksSpec, Bleed) {
    resolve_named_page_marks_bleed(page_index_1_based, None, page_rules)
}

/// [`resolve_page_marks_bleed`] for a page named `page_name`.
#[must_use]
pub fn resolve_named_page_marks_bleed(
    page_index_1_based: u32,
    page_name: Option<&str>,
    page_rules: &[ParsedPageRule],
) -> (MarksSpec, Bleed) {
    let mut marks: MarksSpec = MarksSpec::NONE;
    // Issue 90 — walk per-side `bleed-*` slots in the same cascade
    // order. Each side independently carries `auto` / `<length>` /
    // `None`; the resolver below collapses `auto` once the effective
    // marks value is known. Issue 415 — folds over every matching
    // rule per descriptor (two Default-bucket rules declaring `marks`
    // vs `bleed` both apply).
    let mut bleed_top_decl: Option<BleedValue> = None;
    let mut bleed_right_decl: Option<BleedValue> = None;
    let mut bleed_bottom_decl: Option<BleedValue> = None;
    let mut bleed_left_decl: Option<BleedValue> = None;
    for b in matching_named_rules_in_cascade_order(page_index_1_based, page_name, page_rules) {
        if let Some(m) = b.marks {
            marks = m;
        }
        if let Some(bv) = b.bleed_top {
            bleed_top_decl = Some(bv);
        }
        if let Some(bv) = b.bleed_right {
            bleed_right_decl = Some(bv);
        }
        if let Some(bv) = b.bleed_bottom {
            bleed_bottom_decl = Some(bv);
        }
        if let Some(bv) = b.bleed_left {
            bleed_left_decl = Some(bv);
        }
    }

    let resolve_side = |decl: Option<BleedValue>, marks: &MarksSpec| -> f32 {
        match decl {
            None => 0.0,
            Some(BleedValue::Auto) => {
                if marks.any() {
                    BLEED_AUTO_PT
                } else {
                    0.0
                }
            }
            Some(BleedValue::Length(pt)) => pt,
        }
    };
    let bleed = Bleed {
        top: resolve_side(bleed_top_decl, &marks),
        right: resolve_side(bleed_right_decl, &marks),
        bottom: resolve_side(bleed_bottom_decl, &marks),
        left: resolve_side(bleed_left_decl, &marks),
    };
    (marks, bleed)
}

/// Named pages — the page size the page flow lays the content strip out
/// with when the stylesheet names pages (CSS Paged Media 3 §3.3).
///
/// The flow partitions one strip into pages of one content box (the
/// base geometry); `apply_per_page_geometry` then gives every page its
/// own size and margins. A named page larger than the base would have its
/// content split at the base height, so the strip grows to hold the
/// largest content box any named page (on a first, left or right page)
/// resolves to, keeping the base margins. Pages smaller than the strip
/// do not break flowing content at their own bottom: content of a named
/// page is expected to fit it (the same content-box caveat the module
/// header names for `:first` margins). `None` when no rule is named, so
/// every other document keeps its geometry bit for bit.
///
/// `used_names` are the page names the document's boxes set (`page:
/// <name>`); a rule whose name no box uses changes nothing.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn named_page_strip_size(
    page_rules: &[ParsedPageRule],
    used_names: &std::collections::BTreeSet<String>,
    base_size: PageSize,
    base_orientation: Orientation,
    base_margins: Margins,
    builder_orientation_pinned: bool,
    builder_margins_pinned: bool,
) -> Option<PageSize> {
    let mut names: Vec<&str> = page_rules
        .iter()
        .filter_map(|r| r.name.as_deref())
        .filter(|name| used_names.contains(*name))
        .collect();
    if names.is_empty() {
        return None;
    }
    names.sort_unstable();
    names.dedup();
    let content = |size: PageSize, orientation: Orientation, margins: Margins| -> (f32, f32) {
        let (w, h) = size.dimensions_for_orientation(orientation);
        (
            (w - margins.left - margins.right).max(0.0),
            (h - margins.top - margins.bottom).max(0.0),
        )
    };
    let (mut max_w, mut max_h) = content(base_size, base_orientation, base_margins);
    for name in names {
        // Page 1 (`:first`, `:right`) and page 2 (`:left`) cover every
        // pseudo-class variant a named rule can carry.
        for page_index_1_based in [1u32, 2] {
            let (size, orientation, margins) = resolve_named_page_geometry(
                page_index_1_based,
                Some(name),
                page_rules,
                base_size,
                base_orientation,
                base_margins,
            );
            // The builder's pins win over the cascade here exactly as in
            // `apply_per_page_geometry`, so the strip measures the content
            // box each page really gets.
            let orientation = if builder_orientation_pinned {
                base_orientation
            } else {
                orientation
            };
            let margins = if builder_margins_pinned {
                base_margins
            } else {
                margins
            };
            let (w, h) = content(size, orientation, margins);
            max_w = max_w.max(w);
            max_h = max_h.max(h);
        }
    }
    Some(PageSize::custom(
        max_w + base_margins.left + base_margins.right,
        max_h + base_margins.top + base_margins.bottom,
    ))
}

/// Walk [`Document::pages`] and apply the per-page cascade. Mutates
/// each [`super::Page`] in place: `size` is replaced with the
/// orientation-adjusted per-page size; `margins` is replaced with the
/// per-page margins; every fragment is shifted by the per-page margin
/// delta so the content sits inside the per-page content area.
///
/// `base_size`, `base_orientation`, and `base_margins` are the
/// geometry the layout pass ran with (the bare `@page` resolved
/// through the builder precedence stack). When no rule matches a
/// page the function leaves it untouched — bit-stable.
///
/// `builder_size_pinned` / `builder_orientation_pinned` /
/// `builder_margins_pinned` mirror the precedence stack's "builder
/// explicit wins" arm: when the builder pinned a value, the
/// stylesheet cascade cannot override it, so the corresponding `@page`
/// override is suppressed. Pass `false` when the builder didn't pin
/// the corresponding knob — the typical pipeline call site reads this
/// out of `crate::options::RenderOptions`.
#[allow(clippy::too_many_arguments)]
pub fn apply_per_page_geometry(
    document: &mut Document,
    page_rules: &[ParsedPageRule],
    base_size: PageSize,
    base_orientation: Orientation,
    base_margins: Margins,
    builder_size_pinned: bool,
    builder_orientation_pinned: bool,
    builder_margins_pinned: bool,
) {
    // Short-circuit: if the stylesheet has no `@page` pseudo-class
    // rule (only `Default` or none at all) AND no rule declares
    // `marks` or `bleed`, there's no per-page variation; we still
    // need to stamp `Page::margins` from the base set (the page-flow
    // loop already does that, but a future caller might construct a
    // `Document` differently). The fast exit keeps the WASM-parity
    // baseline byte-identical: no pseudo-class rule + no marks/bleed
    // → no rewrite → fragments untouched.
    //
    // Issue 55 added the `marks` / `bleed` check: a bare `@page { bleed:
    // 3mm; marks: crop }` rule must still stamp every page even though
    // there's no pseudo-class involved. The 5 WASM-parity baseline
    // fixtures declare neither, so this branch keeps them
    // byte-identical.
    // Named pages (CSS Paged Media 3 §3.3) vary per page like a
    // pseudo-class rule does.
    let has_pseudo_rule = page_rules
        .iter()
        .any(|r| !matches!(r.selector, PageSelector::Default) || r.name.is_some());
    let has_marks_or_bleed = page_rules.iter().any(|r| {
        r.marks.is_some()
            || r.bleed_top.is_some()
            || r.bleed_right.is_some()
            || r.bleed_bottom.is_some()
            || r.bleed_left.is_some()
            || r.background_color.is_some()
            // Issue 100 / 126 — an `@page { art-box: ... }` rule (or
            // any of the four `art-box-*` longhands) must also trip
            // the per-page rewrite even if it's the only descriptor
            // declared (no marks / bleed / background).
            || r.art_inset_top.is_some()
            || r.art_inset_right.is_some()
            || r.art_inset_bottom.is_some()
            || r.art_inset_left.is_some()
            // Issue 127 — an `@page { crop-box: ... }` rule (or any
            // of the four `crop-box-*` longhands) must also trip the
            // per-page rewrite so the resolver can stamp the
            // resulting `Option<Insets>` onto every `Page`.
            || r.crop_inset_top.is_some()
            || r.crop_inset_right.is_some()
            || r.crop_inset_bottom.is_some()
            || r.crop_inset_left.is_some()
    });
    if !has_pseudo_rule && !has_marks_or_bleed {
        return;
    }

    // Issue 314 — the shared spread ladder. `None` for every document
    // that does not set `line-height-step` (the initial value), which
    // makes the whole register a strict no-op: the per-page shift below
    // stays the raw margin delta it has been since Issue 50.
    let spread_grid = BaselineGrid::for_spread(document.baseline_grid_step_pt);
    let base = PageBase {
        size: base_size,
        orientation: base_orientation,
        margins: base_margins,
        size_pinned: builder_size_pinned,
        orientation_pinned: builder_orientation_pinned,
        margins_pinned: builder_margins_pinned,
    };
    // Collected inside the loop (which borrows `document.pages`
    // mutably) and drained onto `document.warnings` afterwards. One
    // entry per DISTINCT requested shift, not per page: a 300-page book
    // with one `@page :left { margin-top: … }` rule must report the
    // conflict once, not 150 times.
    let mut register_conflicts: Vec<(u32, f32, f32)> = Vec::new();
    // GH #188 — pages whose content runs past their own page box, in a
    // document that uses named pages (the strip is then larger than some
    // pages). Never checked otherwise: no new diagnostic anywhere else.
    let uses_named_pages = document.pages.iter().any(|page| page.name.is_some());
    let mut overflowing_pages: Vec<(u32, Option<String>)> = Vec::new();

    for (i, page) in document.pages.iter_mut().enumerate() {
        // `i` is 0-based; CSS pages are 1-based.
        let page_index_1_based = (i as u32).saturating_add(1);
        let page_name = page.name.clone();
        let page_name = page_name.as_deref();
        // Builder pins win over the cascade, and the size has its
        // orientation applied, as the pipeline does for the bare rule.
        let (oriented, final_margins) = base.resolve(page_index_1_based, page_name, page_rules);

        // Per-page margin delta. The page-flow loop placed every
        // fragment in coordinates that assumed `base_margins`. To
        // honour `final_margins`, we shift x by the left-margin
        // delta and y by the top-margin delta.
        let dy_declared = final_margins.top - base_margins.top;

        // Issue 314 — facing-page (recto/verso) baseline register.
        //
        // Every page's baselines leave the assembler on one shared
        // ladder (`base_margins.top + k · step` from the page's top
        // edge — Issue 313's per-page grid origin plus `breaks::locate`
        // adding the SAME base top margin on every page). This shift is
        // the one thing that can take a page off it, so it is the one
        // thing the register has to quantise.
        //
        // `dx` is deliberately untouched: mirrored inner/outer margins
        // — the ordinary book case, and the reason `@page :left` /
        // `:right` exist at all — are a purely horizontal
        // transformation and cannot disturb a vertical rhythm.
        //
        // A `dy` that is already a whole number of steps (including the
        // overwhelmingly common `dy == 0`) passes through unchanged, so
        // this is bit-identical to the pre-314 behaviour for every
        // document without a baseline grid AND for every gridded
        // document whose per-page top margins are grid-sized.
        let (dx, dy) = base.content_shift(final_margins, spread_grid);
        if (dy - dy_declared).abs() > REGISTER_REPORT_EPSILON_PT
            && !register_conflicts.iter().any(|&(_, declared, _)| {
                (declared - dy_declared).abs() <= REGISTER_REPORT_EPSILON_PT
            })
        {
            register_conflicts.push((page_index_1_based, dy_declared, dy));
        }

        // The content boxes of the strip the flow laid this page out in
        // (the page still has the strip geometry here) and of the page.
        let strip_box = (
            page.size.width() - base_margins.left - base_margins.right,
            page.size.height() - base_margins.top - base_margins.bottom,
        );
        let final_size_box = (
            oriented.width() - final_margins.left - final_margins.right,
            oriented.height() - final_margins.top - final_margins.bottom,
        );
        page.size = oriented;
        page.margins = final_margins;
        if dx.abs() > 0.0 || dy.abs() > 0.0 {
            shift_page_fragments(page, dx, dy);
        }

        // Issue 55 — stamp the resolved (marks, bleed) per page. Layout
        // produced `Page::default()` values (no marks, zero bleed); the
        // resolver returns the same defaults when no rule declares
        // either descriptor, so this assignment is a no-op for the
        // WASM-parity baseline (zero-bleed + no-marks pass straight
        // through to PDF emit unchanged).
        let (marks, bleed) =
            resolve_named_page_marks_bleed(page_index_1_based, page_name, page_rules);
        page.marks = marks;
        page.bleed = bleed;
        // Issue 90 (55.2) — page-level background colour. Resolved
        // through the same Default < parity < First bucket order as
        // every other `@page` descriptor; the PDF emit pass paints
        // this colour over the MediaBox (TrimBox + bleed) so the
        // background extends through the bleed area. `None` keeps
        // the pre-Issue-90 byte-identical path.
        page.background_color =
            resolve_named_page_background_color(page_index_1_based, page_name, page_rules);
        // Issue 100 / 126 — per-side `art-box-*` insets. Resolved
        // through the same Default < parity < First bucket order as
        // every other `@page` descriptor; the resolver returns
        // [`Insets::ZERO`] when no rule declares the descriptor —
        // the WASM-parity baseline fixtures all hit this branch and
        // the resulting PDF byte stream stays byte-identical
        // (ArtBox == TrimBox in that case, with the new explicit
        // ArtBox dict entry).
        page.art_inset = resolve_named_page_art_inset(page_index_1_based, page_name, page_rules);
        // Issue 127 — per-side `crop-box-*` insets. Resolved through
        // the same Default < parity < First bucket order; returns
        // `None` when no rule declares the descriptor so the PDF
        // emit pass omits the `/CropBox` dict entry, preserving the
        // WASM-parity baseline (no fixture declares `crop-box`).
        page.crop_inset = resolve_named_page_crop_inset(page_index_1_based, page_name, page_rules);
        // Only a page whose content box is smaller than the strip's can
        // have content laid out past it by the strip (GH #188).
        if uses_named_pages
            && (final_size_box.0 + 0.5 < strip_box.0 || final_size_box.1 + 0.5 < strip_box.1)
            && page_content_overflows(page)
        {
            overflowing_pages.push((page_index_1_based, page.name.clone()));
        }
    }
    for (page_index_1_based, page_name) in overflowing_pages {
        document
            .warnings
            .push(PageWarning::NamedPageContentOverflow {
                page_index_1_based,
                page_name,
            });
    }

    // Issue 314 — the register is automatic (see the module header),
    // but it is never *silent*: a per-page top margin that is not a
    // whole number of grid steps sinks that page's content further than
    // the author wrote, and `W0034` says so, once per distinct
    // requested shift.
    let step_pt = document.baseline_grid_step_pt;
    for (page_index_1_based, declared_shift_pt, applied_shift_pt) in register_conflicts {
        document.warnings.push(PageWarning::BaselineGridPageShift {
            page_index_1_based,
            declared_shift_pt,
            applied_shift_pt,
            step_pt,
        });
    }
}

/// GH #188 — whether text on `page` was set past the page box including
/// its bleed (half a point of tolerance, by the glyph's pen position).
///
/// Glyphs inside a clip or a transform are left out: their raw positions
/// say nothing reliable about what paints (a clipped card, rotated text).
/// So text inside a transform is not checked, and a line is judged by its
/// glyphs' pen positions (a glyph starting inside the edge passes).
fn page_content_overflows(page: &super::Page) -> bool {
    const TOLERANCE_PT: f32 = 0.5;
    let (w, h) = (page.size.width(), page.size.height());
    let right = w + page.bleed.right + TOLERANCE_PT;
    let bottom = h + page.bleed.bottom + TOLERANCE_PT;
    let mut nested = 0usize;
    page.fragments.iter().any(|fragment| {
        use super::Fragment as F;
        match fragment {
            F::ClipBegin { .. }
            | F::ClipBeginInset { .. }
            | F::ClipBeginPolygon { .. }
            | F::TransformBegin { .. } => {
                nested += 1;
                false
            }
            F::ClipEnd | F::ClipPathEnd | F::TransformEnd => {
                nested = nested.saturating_sub(1);
                false
            }
            _ if nested > 0 => false,
            // Text is what the strip wraps and breaks wrongly; art,
            // backgrounds and shadows past the edge are often meant to
            // be clipped by the page (full-bleed art), so only a glyph
            // set past the page box counts.
            F::Glyph(g) => g.x > right || g.y > bottom,
            _ => false,
        }
    })
}

/// Issue 90 (55.2) — resolve the `background-color` declared on
/// `@page` against the same Default < parity < First cascade order
/// used by [`resolve_page_marks_bleed`]. Returns `None` when no rule
/// declares the descriptor — the WASM-parity baseline fixtures all
/// hit this branch and the resulting PDF byte stream is unchanged.
///
/// Issue 124 — return type widened from `Option<Rgb>` to
/// `Option<Color>` so the typed CMYK / named-profile / spot colour
/// survives the cascade. `Color` is not `Copy` (the `Named` and
/// `Spot` variants own `String` fields), so the resolver clones the
/// winning bucket's slot.
#[must_use]
pub fn resolve_page_background_color(
    page_index_1_based: u32,
    page_rules: &[ParsedPageRule],
) -> Option<otisk_style::css::value::Color> {
    resolve_named_page_background_color(page_index_1_based, None, page_rules)
}

/// [`resolve_page_background_color`] for a page named `page_name`.
#[must_use]
pub fn resolve_named_page_background_color(
    page_index_1_based: u32,
    page_name: Option<&str>,
    page_rules: &[ParsedPageRule],
) -> Option<otisk_style::css::value::Color> {
    let mut bg: Option<otisk_style::css::value::Color> = None;
    for b in matching_named_rules_in_cascade_order(page_index_1_based, page_name, page_rules) {
        if let Some(c) = b.background_color.as_ref() {
            bg = Some(c.clone());
        }
    }
    bg
}

/// Issue 100 / 126 — resolve the per-side `art-box-*` insets declared
/// on `@page` against the same Default < parity < First cascade order
/// used by [`resolve_page_marks_bleed`]. Returns [`Insets::ZERO`] when
/// no rule declares the descriptor — the WASM-parity baseline fixtures
/// all hit this branch (`ArtBox == TrimBox`, which is what PDF readers
/// infer when only `/TrimBox` is present anyway).
///
/// Each side cascades independently: a bare `@page { art-box: 5mm }`
/// shorthand is pre-expanded at parse time to four equal per-side
/// slots, and a `:first { art-box-right: 10mm }` longhand overrides
/// only the right side on page 1 (the other three sides inherit from
/// the bare rule). This mirrors the per-side `bleed-*` cascade pinned
/// in [`resolve_page_marks_bleed`] under Issue 90.
#[must_use]
pub fn resolve_page_art_inset(page_index_1_based: u32, page_rules: &[ParsedPageRule]) -> Insets {
    resolve_named_page_art_inset(page_index_1_based, None, page_rules)
}

/// [`resolve_page_art_inset`] for a page named `page_name`.
#[must_use]
pub fn resolve_named_page_art_inset(
    page_index_1_based: u32,
    page_name: Option<&str>,
    page_rules: &[ParsedPageRule],
) -> Insets {
    let mut top: f32 = 0.0;
    let mut right: f32 = 0.0;
    let mut bottom: f32 = 0.0;
    let mut left: f32 = 0.0;
    for b in matching_named_rules_in_cascade_order(page_index_1_based, page_name, page_rules) {
        if let Some(v) = b.art_inset_top {
            top = v;
        }
        if let Some(v) = b.art_inset_right {
            right = v;
        }
        if let Some(v) = b.art_inset_bottom {
            bottom = v;
        }
        if let Some(v) = b.art_inset_left {
            left = v;
        }
    }
    Insets {
        top,
        right,
        bottom,
        left,
    }
}

/// Issue 127 — resolve the per-side `crop-box-*` insets declared on
/// `@page` against the same Default < parity < First cascade order
/// used by [`resolve_page_marks_bleed`]. Returns `None` when no rule
/// declares the descriptor — the WASM-parity baseline fixtures all
/// hit this branch and the PDF emit pass skips the `/CropBox` write
/// entirely (PDF readers default `/CropBox` to MediaBox per PDF 1.7
/// §14.11.2, which is what every existing fixture relies on).
///
/// When at least one of the four per-side slots is populated on at
/// least one matching rule, this returns `Some(insets)` carrying the
/// resolved values: each side cascades independently, exactly
/// mirroring [`resolve_page_art_inset`]. Slots that no matching rule
/// populated fall back to zero (the initial value — CropBox edge
/// coincides with the MediaBox edge on that side).
#[must_use]
pub fn resolve_page_crop_inset(
    page_index_1_based: u32,
    page_rules: &[ParsedPageRule],
) -> Option<Insets> {
    resolve_named_page_crop_inset(page_index_1_based, None, page_rules)
}

/// [`resolve_page_crop_inset`] for a page named `page_name`.
#[must_use]
pub fn resolve_named_page_crop_inset(
    page_index_1_based: u32,
    page_name: Option<&str>,
    page_rules: &[ParsedPageRule],
) -> Option<Insets> {
    let mut top: f32 = 0.0;
    let mut right: f32 = 0.0;
    let mut bottom: f32 = 0.0;
    let mut left: f32 = 0.0;
    let mut declared = false;
    for b in matching_named_rules_in_cascade_order(page_index_1_based, page_name, page_rules) {
        if let Some(v) = b.crop_inset_top {
            top = v;
            declared = true;
        }
        if let Some(v) = b.crop_inset_right {
            right = v;
            declared = true;
        }
        if let Some(v) = b.crop_inset_bottom {
            bottom = v;
            declared = true;
        }
        if let Some(v) = b.crop_inset_left {
            left = v;
            declared = true;
        }
    }
    if declared {
        Some(Insets {
            top,
            right,
            bottom,
            left,
        })
    } else {
        None
    }
}

/// Apply an `(dx, dy)` shift to every fragment on `page`. Pure
/// arithmetic on already-resolved point values; no floating-point
/// branching beyond the `(dx, dy) == (0, 0)` fast-exit the caller
/// already handles.
fn shift_page_fragments(page: &mut super::Page, dx: f32, dy: f32) {
    use crate::fragment::Fragment;
    for fragment in &mut page.fragments {
        match fragment {
            Fragment::Glyph(g) => {
                g.x += dx;
                g.y += dy;
                // Keep the inner `GlyphFragment::x` in sync with the
                // outer wrapper — the page assembler enforces this
                // invariant and downstream emit code asserts on it.
                g.glyph.x += dx;
            }
            Fragment::Rect(r) => {
                r.x += dx;
                r.y += dy;
            }
            Fragment::Border(b) => {
                b.x += dx;
                b.y += dy;
            }
            Fragment::Shadow(s) => {
                s.x += dx;
                s.y += dy;
                // The cut box is page-absolute too.
                if let Some(c) = s.clip.as_mut() {
                    c.x += dx;
                    c.y += dy;
                }
            }
            Fragment::Image(im) => {
                im.x += dx;
                im.y += dy;
                if let Some((cx, cy, cw, ch)) = im.clip_box {
                    im.clip_box = Some((cx + dx, cy + dy, cw, ch));
                }
            }
            Fragment::BackgroundImage(bg) => {
                bg.tile_x += dx;
                bg.tile_y += dy;
                bg.clip_x += dx;
                bg.clip_y += dy;
            }
            // Issue 439 — shift the gradient clip rect with the page so
            // the axial shading lands on the same box after a margin
            // override.
            Fragment::Gradient(g) => {
                g.clip_x += dx;
                g.clip_y += dy;
            }
            // Issue 53 — link hit-rectangles shift with the rest of
            // the page so the annotation lands on the same glyphs
            // after a `@page :first` / `:left` / `:right` margin
            // override.
            Fragment::Link(lk) => {
                lk.x += dx;
                lk.y += dy;
            }
            // Issue 192 — transform markers carry the matrix in a
            // self-contained `cm` (PDF coordinates); the per-page
            // shift updates the translation columns so the transformed
            // box moves with the rest of the page on a margin
            // override.
            Fragment::TransformBegin { matrix } => {
                // matrix is [a b c d tx ty]; tx is index 4, ty index 5
                // (in PDF y-up; the engine's shift `dy` is also y-up
                // here because shift_page_fragments already applies
                // to PDF-space coordinates for the per-page shift).
                matrix[4] += dx;
                matrix[5] += dy;
            }
            Fragment::TransformEnd => {}
            // Issue 196 — clip markers shift with the rest of the
            // page so the clip rect tracks the content it clips
            // when an `@page :first` / `:left` / `:right` margin
            // override moves the page.
            Fragment::ClipBegin { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Fragment::ClipEnd => {}
            // Issue 229 — clip-path inset / polygon shape clips
            // shift with the rest of the page (same rationale as
            // the Issue 196 rectangular clip above).
            Fragment::ClipBeginInset { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Fragment::ClipBeginPolygon { points, .. } => {
                for (px, py) in points.iter_mut() {
                    *px += dx;
                    *py += dy;
                }
            }
            Fragment::ClipPathEnd => {}
            // Issue 199 — opacity markers carry no spatial coords.
            Fragment::OpacityBegin { .. } | Fragment::OpacityEnd => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Margins, Orientation, PageSize};

    /// A rule whose `margin` shorthand sets all four sides to
    /// `uniform_mm` millimetres (mirrors the parser's shorthand
    /// expansion into the four per-side `Option<f32>` slots).
    fn rule_uniform_margin(selector: PageSelector, uniform_mm: f32) -> ParsedPageRule {
        let pt = Margins::uniform_mm(uniform_mm).top;
        ParsedPageRule {
            selector,
            margin_top: Some(pt),
            margin_right: Some(pt),
            margin_bottom: Some(pt),
            margin_left: Some(pt),
            ..ParsedPageRule::default()
        }
    }

    fn named_rule(
        name: &str,
        selector: PageSelector,
        size: PageSize,
        uniform_mm: f32,
    ) -> ParsedPageRule {
        ParsedPageRule {
            name: Some(name.to_string()),
            size: Some(size),
            ..rule_uniform_margin(selector, uniform_mm)
        }
    }

    #[test]
    fn named_rules_apply_only_to_pages_of_their_name_and_outrank_unnamed_ones() {
        let base = Margins::uniform_mm(20.0);
        let rules = vec![
            named_rule("cover", PageSelector::Default, PageSize::A5, 5.0),
            rule_first_margin(40.0),
            rule_default_margin(10.0),
        ];
        // Page 1, unnamed: `:first` beats the bare rule; the named rule does not apply.
        let (size, _, m) =
            resolve_named_page_geometry(1, None, &rules, PageSize::A4, Orientation::Portrait, base);
        assert_eq!(size, PageSize::A4);
        assert!((m.top - Margins::uniform_mm(40.0).top).abs() < 1e-3);
        // Page 1 named `cover`: the named rule outranks even `:first`.
        let (size, _, m) = resolve_named_page_geometry(
            1,
            Some("cover"),
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            base,
        );
        assert_eq!(size, PageSize::A5);
        assert!((m.top - Margins::uniform_mm(5.0).top).abs() < 1e-3);
        // A page of another name falls back to the unnamed cascade.
        let (size, _, m) = resolve_named_page_geometry(
            2,
            Some("back"),
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            base,
        );
        assert_eq!(size, PageSize::A4);
        assert!((m.top - Margins::uniform_mm(10.0).top).abs() < 1e-3);
        // The unnamed resolver never sees named rules.
        assert_eq!(
            resolve_page_geometry(1, &rules, PageSize::A4, Orientation::Portrait, base),
            resolve_named_page_geometry(1, None, &rules, PageSize::A4, Orientation::Portrait, base)
        );
    }

    #[test]
    fn named_first_beats_named_default_and_names_are_case_sensitive() {
        let base = Margins::uniform_mm(0.0);
        let rules = vec![
            named_rule("cover", PageSelector::First, PageSize::Letter, 0.0),
            named_rule("cover", PageSelector::Default, PageSize::A5, 0.0),
        ];
        let (size, _, _) = resolve_named_page_geometry(
            1,
            Some("cover"),
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            base,
        );
        assert_eq!(size, PageSize::Letter);
        let (size, _, _) = resolve_named_page_geometry(
            2,
            Some("cover"),
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            base,
        );
        assert_eq!(size, PageSize::A5);
        let (size, _, _) = resolve_named_page_geometry(
            2,
            Some("Cover"),
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            base,
        );
        assert_eq!(size, PageSize::A4);
    }

    #[test]
    fn named_page_strip_holds_the_largest_named_content_box() {
        let base = Margins::uniform_mm(10.0);
        // No named rule: no strip override, every other document unchanged.
        let used = |names: &[&str]| {
            names
                .iter()
                .map(|n| (*n).to_string())
                .collect::<std::collections::BTreeSet<String>>()
        };
        assert_eq!(
            named_page_strip_size(
                &[rule_first_margin(40.0)],
                &used(&[]),
                PageSize::A4,
                Orientation::Portrait,
                base,
                false,
                false
            ),
            None
        );
        // An A3 page among A4 pages: the strip grows to the A3 content box
        // and keeps the base margins.
        let rules = vec![named_rule(
            "poster",
            PageSelector::Default,
            PageSize::A3,
            10.0,
        )];
        // A named rule no box uses changes nothing.
        assert_eq!(
            named_page_strip_size(
                &rules,
                &used(&[]),
                PageSize::A4,
                Orientation::Portrait,
                base,
                false,
                false
            ),
            None
        );
        let strip = named_page_strip_size(
            &rules,
            &used(&["poster"]),
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
        )
        .expect("named rule");
        let (a3w, a3h) = PageSize::A3.dimensions_for_orientation(Orientation::Portrait);
        assert!((strip.width() - a3w).abs() < 1e-2 && (strip.height() - a3h).abs() < 1e-2);
        // A smaller named page leaves the base strip as it is.
        let rules = vec![named_rule(
            "card",
            PageSelector::Default,
            PageSize::custom(240.9, 155.9),
            0.0,
        )];
        let strip = named_page_strip_size(
            &rules,
            &used(&["card"]),
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
        )
        .expect("named rule");
        let (a4w, a4h) = PageSize::A4.dimensions_for_orientation(Orientation::Portrait);
        assert!((strip.width() - a4w).abs() < 1e-2 && (strip.height() - a4h).abs() < 1e-2);
    }

    fn rule_default_margin(top_mm: f32) -> ParsedPageRule {
        rule_uniform_margin(PageSelector::Default, top_mm)
    }

    fn rule_first_margin(top_mm: f32) -> ParsedPageRule {
        rule_uniform_margin(PageSelector::First, top_mm)
    }

    fn rule_left_margin(top_mm: f32) -> ParsedPageRule {
        rule_uniform_margin(PageSelector::Left, top_mm)
    }

    fn rule_right_margin(top_mm: f32) -> ParsedPageRule {
        rule_uniform_margin(PageSelector::Right, top_mm)
    }

    /// `@page { margin: 25mm } @page :first { margin: 50mm }` produces
    /// margins 50/25/25 mm on a 3-page document — issue acceptance.
    #[test]
    fn first_overrides_bare_only_on_page_1() {
        let rules = vec![rule_default_margin(25.0), rule_first_margin(50.0)];
        let base = Margins::uniform_mm(25.0);
        let (_, _, m1) =
            resolve_page_geometry(1, &rules, PageSize::A4, Orientation::Portrait, base);
        let (_, _, m2) =
            resolve_page_geometry(2, &rules, PageSize::A4, Orientation::Portrait, base);
        let (_, _, m3) =
            resolve_page_geometry(3, &rules, PageSize::A4, Orientation::Portrait, base);
        let expected_50 = Margins::uniform_mm(50.0);
        let expected_25 = Margins::uniform_mm(25.0);
        assert!(
            (m1.top - expected_50.top).abs() < 1e-3,
            "page 1 margin should be 50 mm"
        );
        assert!(
            (m2.top - expected_25.top).abs() < 1e-3,
            "page 2 margin should be 25 mm"
        );
        assert!(
            (m3.top - expected_25.top).abs() < 1e-3,
            "page 3 margin should be 25 mm"
        );
    }

    /// `:left` and `:right` alternate by parity.
    #[test]
    fn left_right_alternate_by_parity() {
        let rules = vec![rule_left_margin(30.0), rule_right_margin(10.0)];
        let base = Margins::uniform_mm(20.0);
        for page in 1..=6u32 {
            let (_, _, m) =
                resolve_page_geometry(page, &rules, PageSize::A4, Orientation::Portrait, base);
            let expected_mm = if page % 2 == 1 { 10.0 } else { 30.0 };
            let expected = Margins::uniform_mm(expected_mm);
            assert!(
                (m.top - expected.top).abs() < 1e-3,
                "page {page} margin should be {expected_mm} mm"
            );
        }
    }

    /// On page 1 `:first` wins against `:right` (both match page 1;
    /// `:first` is higher specificity per §3.4).
    #[test]
    fn first_wins_against_right_on_page_1() {
        let rules = vec![rule_right_margin(15.0), rule_first_margin(40.0)];
        let base = Margins::uniform_mm(25.0);
        let (_, _, m) = resolve_page_geometry(1, &rules, PageSize::A4, Orientation::Portrait, base);
        let expected = Margins::uniform_mm(40.0);
        assert!(
            (m.top - expected.top).abs() < 1e-3,
            ":first wins against :right on page 1"
        );
    }

    /// Source-order tie-break within a bucket: later wins.
    #[test]
    fn later_default_wins_within_bucket() {
        // Two bare `@page` rules; the later one wins everywhere.
        let rules = vec![rule_default_margin(10.0), rule_default_margin(30.0)];
        let base = Margins::uniform_mm(0.0);
        let (_, _, m) = resolve_page_geometry(1, &rules, PageSize::A4, Orientation::Portrait, base);
        let expected = Margins::uniform_mm(30.0);
        assert!((m.top - expected.top).abs() < 1e-3);
    }

    // -------------------------------------------------------------------
    // Issue 415 — per-declaration cascade
    // -------------------------------------------------------------------

    /// (a) `@page { size: A5 } @page { margin: 10mm }` — two rules in
    /// the Default bucket union their descriptors: the resolved
    /// geometry carries A5 **and** the 10 mm margins (the old
    /// per-rule bucket slot dropped the A5).
    #[test]
    fn issue_415_two_default_rules_union_size_and_margin() {
        let size_rule = ParsedPageRule {
            selector: PageSelector::Default,
            size: Some(PageSize::A5),
            ..ParsedPageRule::default()
        };
        let margin_rule = rule_default_margin(10.0);
        let rules = vec![size_rule, margin_rule];
        let (size, _, m) = resolve_page_geometry(
            1,
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            Margins::DEFAULT,
        );
        assert_eq!(size, PageSize::A5, "size: A5 must survive the union");
        let expected = Margins::uniform_mm(10.0);
        for (got, want) in [
            (m.top, expected.top),
            (m.right, expected.right),
            (m.bottom, expected.bottom),
            (m.left, expected.left),
        ] {
            assert!((got - want).abs() < 1e-3, "margin must be 10 mm");
        }
    }

    /// (b) `@page { margin: 10mm } @page :first { margin-top: 50mm }`
    /// — the undeclared sides on the `:first` rule inherit from the
    /// Default-bucket rule, not the UA default: page 1 resolves
    /// 50/10/10/10 mm, later pages 10/10/10/10 mm.
    #[test]
    fn issue_415_partial_first_margin_inherits_undeclared_sides() {
        let bare = rule_default_margin(10.0);
        let first = ParsedPageRule {
            selector: PageSelector::First,
            margin_top: Some(Margins::uniform_mm(50.0).top),
            ..ParsedPageRule::default()
        };
        let rules = vec![bare, first];
        let mm10 = Margins::uniform_mm(10.0).top;
        let mm50 = Margins::uniform_mm(50.0).top;
        let (_, _, m1) = resolve_page_geometry(
            1,
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            Margins::DEFAULT,
        );
        assert!((m1.top - mm50).abs() < 1e-3, "page 1 top must be 50 mm");
        for (side, got) in [
            ("right", m1.right),
            ("bottom", m1.bottom),
            ("left", m1.left),
        ] {
            assert!(
                (got - mm10).abs() < 1e-3,
                "page 1 {side} must inherit 10 mm from the bare rule, got {got} pt"
            );
        }
        let (_, _, m2) = resolve_page_geometry(
            2,
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            Margins::DEFAULT,
        );
        for got in [m2.top, m2.right, m2.bottom, m2.left] {
            assert!((got - mm10).abs() < 1e-3, "page 2 must be 10 mm uniform");
        }
    }

    /// (c) a longhand-only rule (`@page { margin-left: 20mm }`) leaves
    /// the other three sides at the base value.
    #[test]
    fn issue_415_longhand_only_rule_leaves_other_sides_at_base() {
        let rule = ParsedPageRule {
            selector: PageSelector::Default,
            margin_left: Some(Margins::uniform_mm(20.0).left),
            ..ParsedPageRule::default()
        };
        let base = Margins::uniform_mm(25.0);
        let (_, _, m) =
            resolve_page_geometry(1, &[rule], PageSize::A4, Orientation::Portrait, base);
        assert!((m.left - Margins::uniform_mm(20.0).left).abs() < 1e-3);
        assert_eq!(m.top.to_bits(), base.top.to_bits());
        assert_eq!(m.right.to_bits(), base.right.to_bits());
        assert_eq!(m.bottom.to_bits(), base.bottom.to_bits());
    }

    /// (e) two Default-bucket rules, one declaring `marks: crop`, the
    /// other `bleed: 3mm` — both descriptors apply (the old bucket
    /// slot kept only the later rule, dropping the marks).
    #[test]
    fn issue_415_two_default_rules_marks_and_bleed_both_apply() {
        let marks_rule = ParsedPageRule {
            selector: PageSelector::Default,
            marks: Some(MarksSpec {
                crop: true,
                cross: false,
                registration: false,
            }),
            ..ParsedPageRule::default()
        };
        let bleed_pt = 3.0_f32 * 72.0 / 25.4;
        let bleed_rule = ParsedPageRule {
            selector: PageSelector::Default,
            bleed_top: Some(BleedValue::Length(bleed_pt)),
            bleed_right: Some(BleedValue::Length(bleed_pt)),
            bleed_bottom: Some(BleedValue::Length(bleed_pt)),
            bleed_left: Some(BleedValue::Length(bleed_pt)),
            ..ParsedPageRule::default()
        };
        let (m, b) = resolve_page_marks_bleed(1, &[marks_rule, bleed_rule]);
        assert!(m.crop, "marks: crop from the first rule must survive");
        assert!(
            (b.top - bleed_pt).abs() < 1e-3,
            "bleed: 3mm from the second rule must apply, got {} pt",
            b.top
        );
    }

    // -------------------------------------------------------------------
    // Issue 55 — marks + bleed resolver
    // -------------------------------------------------------------------

    fn rule_default_marks_bleed(
        marks: Option<MarksSpec>,
        bleed: Option<BleedValue>,
    ) -> ParsedPageRule {
        // Pre-Issue-90 callers passed a single shorthand value; expand
        // it to four equal sides so the per-side resolver sees the
        // same uniform bleed.
        ParsedPageRule {
            selector: PageSelector::Default,
            marks,
            bleed_top: bleed,
            bleed_right: bleed,
            bleed_bottom: bleed,
            bleed_left: bleed,
            ..ParsedPageRule::default()
        }
    }

    fn rule_first_marks_bleed(
        marks: Option<MarksSpec>,
        bleed: Option<BleedValue>,
    ) -> ParsedPageRule {
        ParsedPageRule {
            selector: PageSelector::First,
            marks,
            bleed_top: bleed,
            bleed_right: bleed,
            bleed_bottom: bleed,
            bleed_left: bleed,
            ..ParsedPageRule::default()
        }
    }

    /// Empty rule list → both `None` collapse to defaults
    /// (`MarksSpec::NONE`, `Bleed::ZERO`).
    #[test]
    fn marks_bleed_empty_rules_resolves_to_defaults() {
        let (m, b) = resolve_page_marks_bleed(1, &[]);
        assert_eq!(m, MarksSpec::NONE);
        assert_eq!(b, Bleed::ZERO);
    }

    /// `@page { bleed: 3mm; marks: crop }` resolves on page 1 to
    /// `MarksSpec { crop: true }` + `Bleed::uniform_mm(3)`.
    #[test]
    fn marks_bleed_uniform_length_resolves_per_side() {
        let rules = vec![rule_default_marks_bleed(
            Some(MarksSpec {
                crop: true,
                cross: false,
                registration: false,
            }),
            Some(BleedValue::Length(3.0 * 72.0 / 25.4)),
        )];
        let (m, b) = resolve_page_marks_bleed(1, &rules);
        assert!(m.crop && !m.cross);
        let expected = Bleed::uniform_mm(3.0);
        assert!((b.top - expected.top).abs() < 1e-3);
        assert!((b.right - expected.right).abs() < 1e-3);
        assert!((b.bottom - expected.bottom).abs() < 1e-3);
        assert!((b.left - expected.left).abs() < 1e-3);
    }

    /// `bleed: auto` resolves to ~6 mm when `marks` is non-`none`.
    #[test]
    fn bleed_auto_with_marks_resolves_to_6mm() {
        let rules = vec![rule_default_marks_bleed(
            Some(MarksSpec {
                crop: true,
                cross: false,
                registration: false,
            }),
            Some(BleedValue::Auto),
        )];
        let (_, b) = resolve_page_marks_bleed(1, &rules);
        let expected = 6.0_f32 * 72.0 / 25.4;
        assert!(
            (b.top - expected).abs() < 1e-3,
            "bleed: auto with marks → 6mm, got {} pt",
            b.top
        );
    }

    /// `bleed: auto` resolves to zero when `marks` is none (the implicit
    /// default).
    #[test]
    fn bleed_auto_without_marks_resolves_to_zero() {
        let rules = vec![rule_default_marks_bleed(None, Some(BleedValue::Auto))];
        let (_, b) = resolve_page_marks_bleed(1, &rules);
        assert_eq!(b, Bleed::ZERO);
    }

    /// `@page :first { marks: cross }` overrides the bare rule on page
    /// 1 only — page 2 inherits the bare rule's `marks: crop`.
    #[test]
    fn marks_first_overrides_default_on_page_1() {
        let rules = vec![
            rule_default_marks_bleed(
                Some(MarksSpec {
                    crop: true,
                    cross: false,
                    registration: false,
                }),
                None,
            ),
            rule_first_marks_bleed(
                Some(MarksSpec {
                    crop: false,
                    cross: true,
                    registration: false,
                }),
                None,
            ),
        ];
        let (m1, _) = resolve_page_marks_bleed(1, &rules);
        let (m2, _) = resolve_page_marks_bleed(2, &rules);
        assert_eq!(
            m1,
            MarksSpec {
                crop: false,
                cross: true,
                registration: false,
            }
        );
        assert_eq!(
            m2,
            MarksSpec {
                crop: true,
                cross: false,
                registration: false,
            }
        );
    }

    /// `apply_per_page_geometry` stamps the resolved (marks, bleed) onto
    /// every page when a bare `@page { bleed: 3mm; marks: crop }` is
    /// declared — even without any pseudo-class rule.
    #[test]
    fn apply_per_page_writes_marks_and_bleed_on_bare_rule() {
        use crate::geometry::Margins as M;
        use crate::Page;
        let rules = vec![rule_default_marks_bleed(
            Some(MarksSpec {
                crop: true,
                cross: true,
                registration: false,
            }),
            Some(BleedValue::Length(3.0 * 72.0 / 25.4)),
        )];
        let mut doc = Document {
            pages: vec![Page::default(), Page::default()],
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        apply_per_page_geometry(
            &mut doc,
            &rules,
            PageSize::A4,
            Orientation::Portrait,
            M::DEFAULT,
            false,
            false,
            false,
        );
        for page in &doc.pages {
            assert_eq!(
                page.marks,
                MarksSpec {
                    crop: true,
                    cross: true,
                    registration: false,
                }
            );
            let expected = Bleed::uniform_mm(3.0);
            assert!((page.bleed.top - expected.top).abs() < 1e-3);
        }
    }

    /// **WASM parity invariant** — when neither a pseudo-class rule
    /// nor a marks/bleed declaration is present, the function returns
    /// early and the page is left untouched. The 5 baseline fixtures
    /// rely on this short-circuit.
    #[test]
    fn no_marks_no_pseudo_short_circuits() {
        use crate::Page;
        let mut doc = Document {
            pages: vec![Page::default()],
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        // Only a bare `@page` with margins — no pseudo-class, no marks,
        // no bleed. The function must short-circuit and the page must
        // stay byte-identical to its default-constructed self.
        apply_per_page_geometry(
            &mut doc,
            &[rule_default_margin(25.0)],
            PageSize::A4,
            Orientation::Portrait,
            Margins::DEFAULT,
            false,
            false,
            false,
        );
        assert_eq!(doc.pages[0].marks, MarksSpec::NONE);
        assert_eq!(doc.pages[0].bleed, Bleed::ZERO);
    }

    /// A stylesheet with **no** pseudo-class rules leaves the
    /// document untouched — the WASM-parity invariant.
    #[test]
    fn no_pseudo_rules_is_byte_identical() {
        use crate::geometry::Margins as M;
        use crate::Page;
        let mut doc = Document {
            pages: vec![Page {
                size: PageSize::A4,
                margins: M::DEFAULT,
                fragments: Vec::new(),
                fragment_blend_owners: Vec::new(),
                blend_groups: Vec::new(),
                soft_masks: Vec::new(),
                warnings: Vec::new(),
                bleed: crate::Bleed::ZERO,
                marks: crate::MarksSpec::NONE,
                background_color: None,
                art_inset: crate::Insets::ZERO,
                crop_inset: None,
                is_inserted_blank: false,
                name: None,
            }],
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        let snapshot_size = doc.pages[0].size;
        let snapshot_margins = doc.pages[0].margins;
        apply_per_page_geometry(
            &mut doc,
            &[rule_default_margin(25.0)],
            PageSize::A4,
            Orientation::Portrait,
            M::DEFAULT,
            false,
            false,
            false,
        );
        assert_eq!(doc.pages[0].size, snapshot_size);
        assert_eq!(doc.pages[0].margins, snapshot_margins);
    }

    // -------------------------------------------------------------------
    // Issue 100 — `art-box` resolver + per-page stamp
    // -------------------------------------------------------------------

    /// Empty rule list → resolver returns [`Insets::ZERO`] (ArtBox ==
    /// TrimBox, the default behaviour the WASM-parity baseline pins
    /// to).
    #[test]
    fn issue100_art_inset_empty_rules_resolves_to_zero() {
        let inset = resolve_page_art_inset(1, &[]);
        assert_eq!(inset, Insets::ZERO);
    }

    /// `@page { art-box: 5mm }` resolves to ≈ 14.17 pt on every side
    /// of every page; the resolver is a pure function of
    /// `(page_index, page_rules)` so a 5-page document sees the same
    /// value on every page. Issue 126 — the shorthand pre-expands to
    /// four equal per-side slots at parse time so every side comes
    /// back with the same `f32`; this test pins that uniformity.
    #[test]
    fn issue100_art_inset_uniform_length_resolves_per_page() {
        let pt = 5.0_f32 * 72.0 / 25.4;
        let mut rule = ParsedPageRule {
            selector: PageSelector::Default,
            ..ParsedPageRule::default()
        };
        rule.art_inset_top = Some(pt);
        rule.art_inset_right = Some(pt);
        rule.art_inset_bottom = Some(pt);
        rule.art_inset_left = Some(pt);
        let rules = vec![rule];
        for page in 1..=5u32 {
            let inset = resolve_page_art_inset(page, &rules);
            for side in [inset.top, inset.right, inset.bottom, inset.left] {
                assert!(
                    (side - pt).abs() < 1e-6,
                    "page {page} art-inset side should be {pt}, got {side}"
                );
            }
        }
    }

    /// `:first` overrides the bare `@page` `art-box` value on page 1
    /// only — the same Default < parity < First specificity cascade
    /// every other `@page` descriptor uses.
    #[test]
    fn issue100_art_inset_first_overrides_default_on_page_1() {
        let bare_pt = 5.0_f32 * 72.0 / 25.4;
        let first_pt = 10.0_f32 * 72.0 / 25.4;
        let mut bare = ParsedPageRule {
            selector: PageSelector::Default,
            ..ParsedPageRule::default()
        };
        bare.art_inset_top = Some(bare_pt);
        bare.art_inset_right = Some(bare_pt);
        bare.art_inset_bottom = Some(bare_pt);
        bare.art_inset_left = Some(bare_pt);
        let mut first = ParsedPageRule {
            selector: PageSelector::First,
            ..ParsedPageRule::default()
        };
        first.art_inset_top = Some(first_pt);
        first.art_inset_right = Some(first_pt);
        first.art_inset_bottom = Some(first_pt);
        first.art_inset_left = Some(first_pt);
        let rules = vec![bare, first];
        let inset_1 = resolve_page_art_inset(1, &rules);
        let inset_2 = resolve_page_art_inset(2, &rules);
        assert!(
            (inset_1.top - first_pt).abs() < 1e-6,
            ":first must win on page 1 — expected {first_pt}, got {}",
            inset_1.top
        );
        assert!(
            (inset_2.top - bare_pt).abs() < 1e-6,
            "bare @page applies on page 2 — expected {bare_pt}, got {}",
            inset_2.top
        );
    }

    /// `apply_per_page_geometry` stamps the resolved art-inset onto
    /// every `Page` in the document when a bare `@page { art-box }`
    /// is declared, even without any pseudo-class rule. Pinned so a
    /// regression in the "has_marks_or_bleed" short-circuit predicate
    /// doesn't silently drop the art-box stamp.
    #[test]
    fn issue100_apply_per_page_stamps_art_inset_on_bare_rule() {
        use crate::geometry::Margins as M;
        use crate::Page;
        let pt = 5.0_f32 * 72.0 / 25.4;
        let mut rule = ParsedPageRule {
            selector: PageSelector::Default,
            ..ParsedPageRule::default()
        };
        rule.art_inset_top = Some(pt);
        rule.art_inset_right = Some(pt);
        rule.art_inset_bottom = Some(pt);
        rule.art_inset_left = Some(pt);
        let mut doc = Document {
            pages: vec![Page::default(), Page::default()],
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        apply_per_page_geometry(
            &mut doc,
            &[rule],
            PageSize::A4,
            Orientation::Portrait,
            M::DEFAULT,
            false,
            false,
            false,
        );
        let expected = 5.0_f32 * 72.0 / 25.4;
        for page in &doc.pages {
            for side in [
                page.art_inset.top,
                page.art_inset.right,
                page.art_inset.bottom,
                page.art_inset.left,
            ] {
                assert!(
                    (side - expected).abs() < 1e-6,
                    "every page side must carry the resolved art_inset"
                );
            }
        }
    }

    // -------------------------------------------------------------------
    // Issue 126 — per-side `art-box-*` longhands resolver
    // -------------------------------------------------------------------

    /// `@page { art-box-top: 5mm; art-box-right: 10mm; art-box-bottom:
    /// 5mm; art-box-left: 10mm }` resolves to an asymmetric
    /// [`Insets`] on every page. The per-side longhands write
    /// independently into the four slots; the resolver returns each
    /// side verbatim.
    #[test]
    fn issue_126_resolve_per_side_longhands_yields_asymmetric_insets() {
        let mm_to_pt = 72.0_f32 / 25.4;
        let mut rule = ParsedPageRule {
            selector: PageSelector::Default,
            ..ParsedPageRule::default()
        };
        rule.art_inset_top = Some(5.0 * mm_to_pt);
        rule.art_inset_right = Some(10.0 * mm_to_pt);
        rule.art_inset_bottom = Some(5.0 * mm_to_pt);
        rule.art_inset_left = Some(10.0 * mm_to_pt);
        let rules = vec![rule];
        let inset = resolve_page_art_inset(1, &rules);
        assert!((inset.top - 5.0 * mm_to_pt).abs() < 1e-3);
        assert!((inset.right - 10.0 * mm_to_pt).abs() < 1e-3);
        assert!((inset.bottom - 5.0 * mm_to_pt).abs() < 1e-3);
        assert!((inset.left - 10.0 * mm_to_pt).abs() < 1e-3);
    }

    // -------------------------------------------------------------------
    // Issue 314 — facing-page baseline register
    // -------------------------------------------------------------------

    /// A one-page document carrying a single `Rect` fragment at a known
    /// position, so the per-page shift can be read straight off it.
    fn doc_with_probe_rect(step_pt: f32, pages: usize) -> Document {
        use crate::Page;
        use otisk_layout::fragment::{Fragment, RectFragment};
        let probe = || {
            let mut page = Page::default();
            page.fragments.push(Fragment::Rect(RectFragment {
                x: 0.0,
                y: 100.0,
                w: 10.0,
                h: 10.0,
                fill: None,
                spot: None,
                overprint_fill: None,
                radii: Default::default(),
            }));
            page
        };
        Document {
            pages: (0..pages).map(|_| probe()).collect(),
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: step_pt,
        }
    }

    fn probe_y(doc: &Document, page: usize) -> f32 {
        use otisk_layout::fragment::Fragment;
        match &doc.pages[page].fragments[0] {
            Fragment::Rect(r) => r.y,
            other => panic!("probe fragment was replaced: {other:?}"),
        }
    }

    /// `@page :first { margin-top: base + 7pt }` on a 12 pt grid: the
    /// page is sunk by a whole step, not by the 7 pt the stylesheet
    /// asked for, so it stays on the ladder every other page sits on.
    #[test]
    fn issue_314_per_page_top_margin_snaps_to_the_grid() {
        let base = Margins::uniform_mm(20.0);
        let mut first = ParsedPageRule {
            selector: PageSelector::First,
            ..ParsedPageRule::default()
        };
        first.margin_top = Some(base.top + 7.0);
        let mut doc = doc_with_probe_rect(12.0, 2);
        apply_per_page_geometry(
            &mut doc,
            &[first],
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
            false,
        );
        assert!(
            (probe_y(&doc, 0) - 112.0).abs() < 1e-3,
            "the 7pt delta must round up to one 12pt step; probe at {}",
            probe_y(&doc, 0)
        );
        assert!(
            (probe_y(&doc, 1) - 100.0).abs() < 1e-3,
            "page 2 has no per-page rule and must not move"
        );
        assert_eq!(
            doc.warnings.len(),
            1,
            "the adjustment must be reported exactly once"
        );
        match &doc.warnings[0] {
            PageWarning::BaselineGridPageShift {
                page_index_1_based,
                declared_shift_pt,
                applied_shift_pt,
                step_pt,
            } => {
                assert_eq!(*page_index_1_based, 1);
                assert!((declared_shift_pt - 7.0).abs() < 1e-3);
                assert!((applied_shift_pt - 12.0).abs() < 1e-3);
                assert!((step_pt - 12.0).abs() < 1e-3);
            }
            other => panic!("wrong warning: {other:?}"),
        }
    }

    /// **The no-op gate, at the unit level.** Without a grid step the
    /// declared delta is applied verbatim and nothing is reported —
    /// this is the pre-Issue-314 behaviour every visual golden and
    /// every `wasm_parity` fixture is pinned to.
    #[test]
    fn issue_314_without_a_grid_the_declared_shift_is_verbatim() {
        let base = Margins::uniform_mm(20.0);
        let mut first = ParsedPageRule {
            selector: PageSelector::First,
            ..ParsedPageRule::default()
        };
        first.margin_top = Some(base.top + 7.0);
        let mut doc = doc_with_probe_rect(0.0, 2);
        apply_per_page_geometry(
            &mut doc,
            &[first],
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
            false,
        );
        assert!((probe_y(&doc, 0) - 107.0).abs() < 1e-3);
        assert!(doc.warnings.is_empty());
    }

    /// Mirrored inner/outer margins — the ordinary book case. The
    /// horizontal shift is applied in full and the vertical one is
    /// exactly zero, on a gridded document.
    #[test]
    fn issue_314_mirrored_horizontal_margins_leave_the_grid_alone() {
        use otisk_layout::fragment::Fragment;
        let base = Margins::uniform_mm(20.0);
        let mut left = ParsedPageRule {
            selector: PageSelector::Left,
            ..ParsedPageRule::default()
        };
        left.margin_left = Some(base.left + 20.0);
        left.margin_right = Some(base.right - 20.0);
        let mut doc = doc_with_probe_rect(12.0, 2);
        apply_per_page_geometry(
            &mut doc,
            &[left],
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
            false,
        );
        // Page 2 is the `:left` page (even 1-based index).
        assert!(
            (probe_y(&doc, 1) - 100.0).abs() < 1e-3,
            "a purely horizontal mirror must not move anything vertically"
        );
        let Fragment::Rect(r) = &doc.pages[1].fragments[0] else {
            panic!("probe fragment was replaced");
        };
        assert!(
            (r.x - 20.0).abs() < 1e-3,
            "…while the horizontal mirror IS applied in full; x = {}",
            r.x
        );
        assert!(
            doc.warnings.is_empty(),
            "a horizontal-only mirror is not a grid conflict"
        );
    }

    /// A per-page top margin that already is a whole number of steps is
    /// applied verbatim and does not warn — the escape hatch an author
    /// reaches for after seeing `W0034`.
    #[test]
    fn issue_314_grid_sized_top_margin_is_silent() {
        let base = Margins::uniform_mm(20.0);
        let mut first = ParsedPageRule {
            selector: PageSelector::First,
            ..ParsedPageRule::default()
        };
        first.margin_top = Some(base.top + 24.0);
        let mut doc = doc_with_probe_rect(12.0, 2);
        apply_per_page_geometry(
            &mut doc,
            &[first],
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
            false,
        );
        assert!((probe_y(&doc, 0) - 124.0).abs() < 1e-3);
        assert!(doc.warnings.is_empty());
    }

    /// One warning per *distinct* requested shift, not one per page: a
    /// long book with a single `@page :left` rule must not emit a
    /// warning for every verso.
    #[test]
    fn issue_314_conflict_is_reported_once_not_once_per_page() {
        let base = Margins::uniform_mm(20.0);
        let mut left = ParsedPageRule {
            selector: PageSelector::Left,
            ..ParsedPageRule::default()
        };
        left.margin_top = Some(base.top + 7.0);
        let mut doc = doc_with_probe_rect(12.0, 9);
        apply_per_page_geometry(
            &mut doc,
            &[left],
            PageSize::A4,
            Orientation::Portrait,
            base,
            false,
            false,
            false,
        );
        assert_eq!(doc.warnings.len(), 1, "one warning for four versos");
        for verso in [1, 3, 5, 7] {
            assert!(
                (probe_y(&doc, verso) - 112.0).abs() < 1e-3,
                "every verso must sink by the same whole step"
            );
        }
        for recto in [0, 2, 4, 6, 8] {
            assert!((probe_y(&doc, recto) - 100.0).abs() < 1e-3);
        }
    }
}
