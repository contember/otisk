//! Issue 22: end-to-end rendering pipeline.
//!
//! This module is the connective tissue that links every Phase 1 stage —
//! [`crate::dom`], [`crate::style`], [`crate::box_tree`], [`crate::layout`],
//! [`crate::text`], [`crate::page`], and [`crate::pdf`] — into a single
//! `(html, css) → Vec<u8>` call. Each stage's public entry point is
//! invoked exactly once; any cross-stage adapters (e.g. carrying the
//! ordered `fonts_used` list through both the content-stream encoder and
//! the PDF emit driver) live here rather than in any individual stage.
//!
//! Maps directly to `SPECIFICATION.md` §5.2 — the 12-step pipeline. Phase
//! 1 collapses several spec steps that don't yet have implementations
//! (asset preload beyond fonts, paint, colour resolution, compliance
//! pass) into the no-op equivalents; the surviving nine steps are
//! numbered in the source comments below.
//!
//! ## Resource limits (§3.8)
//!
//! Three of the four configured limits are wired:
//!
//! * `max_render_seconds` — checked at each stage boundary against a
//!   single [`Instant`] captured before stage 1. Breach maps to
//!   [`RenderError::ResourceLimit`]. Issue 343 additionally threads an
//!   [`crate::page::assemble::AssembleDeadline`] (same epoch, same
//!   wasm32 no-op semantics) into stage 7 so the limit can interrupt
//!   the page assembler's bounded loops (footnote reservation passes,
//!   per-page footnote assignment, endnotes continuation) from
//!   *inside* the stage; an in-stage breach surfaces the same
//!   `ResourceLimit` diagnostic.
//! * `max_pages` — Phase 1 always produces one page, so we sanity-check
//!   `1 <= max_pages` once before stage 7 (page assembly). A breach
//!   (e.g. `max_pages = 0`) trips `RenderError::ResourceLimit` without
//!   ever calling [`crate::page::layout_page`].
//! * `max_data_url_bytes` — every `data:` URL is decoded under it, by
//!   wrapping the caller's resolver in a `DataUrlLimit` on entry. An
//!   over-cap payload fails to load like any other asset; the render
//!   goes on.
//!
//! `max_memory_bytes` is deprecated and has no effect. Rust has no cheap
//! process-wide allocator hook, so the engine does not measure its own
//! memory use; the host bounds it (container or cgroup limit).
//!
//! ## Diagnostics (Issue 26)
//!
//! The pipeline builds a [`LocaleBundle`] from `options.locale` on entry
//! and threads it through every emit site. Live signal sources:
//!
//! * Stage 3 (font loading) — each [`crate::text::FontLoadError`] becomes
//!   a [`DiagCode::FontNotFound`] (or `FontFsTypeRestricted` for
//!   `OS/2.fsType=2`).
//! * Cascade output — every `Property::Unknown` emits a
//!   [`DiagCode::UnknownProperty`], capped at
//!   [`crate::diag::PER_CODE_DIAGNOSTIC_CAP`] per render so a hostile
//!   stylesheet can't balloon the result.
//! * Stage 7 (page assembly) — `PageWarning::OverflowTruncated(n)`
//!   pumps into [`DiagCode::OverflowTruncated`] with `severity = Info`.

use std::collections::BTreeMap;

// `std::time::Instant::now()` panics on `wasm32-unknown-unknown` — that
// target ships no real clock and the std impl is a wrapper around
// `__wbindgen_*` host imports that we deliberately strip for the Issue
// 31 parity build (see `crates/otisk-wasm`). Our wall-clock-based
// resource-limit guard (`check_time` further down) is therefore inert on
// that target: `Stopwatch::start` becomes a no-op and `Stopwatch::elapsed_secs`
// always returns 0, so the `max_render_seconds` check trivially passes.
//
// This is a deliberate spec deviation for Phase 2: §3.8's resource
// limits are enforceable on every other target, but on the WASM
// surface the host (browser, parity harness, …) is expected to enforce
// its own deadline. Spec §3.8 already says `max_memory_bytes` is host-
// enforced; bringing `max_render_seconds` into the same camp on this
// one target is consistent with that contract. Documented in
// `.plans/pdfx4-engine/DEVIATIONS.md`.
//
// Issue 343 — the page assembler's intra-stage deadline
// (`crate::page::assemble::AssembleDeadline`) mirrors this exact no-op
// contract on wasm32 (its `expired()` is hardwired `false` there), so
// the in-loop guards are inert on the parity build too and the
// WASM-parity SHA-256 baseline is untouched by construction.

/// Cross-target start-time handle. On wasm32-unknown-unknown the inner
/// state is a unit `()`; everywhere else it wraps [`std::time::Instant`].
#[derive(Clone, Copy)]
struct Stopwatch {
    #[cfg(not(target_arch = "wasm32"))]
    started: std::time::Instant,
}

impl Stopwatch {
    fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            started: std::time::Instant::now(),
        }
    }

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
}

use crate::asset::{decode_data_url, is_data_url, AssetResolver, FetchError};
use crate::box_tree;
use crate::diag::{
    emit_capped, DiagCode, Diagnostic, LocaleBundle, Severity, PER_CODE_DIAGNOSTIC_CAP,
};
use crate::dom::parse_html;
use crate::error::RenderError;
use crate::options::RenderOptions;
use crate::page::{Margins, Orientation, PageSize, PageWarning};
use crate::pdf::{
    collect_used_glyphs, subset_all_fonts_with_axes, EmitOptions, EncodedShadowImage,
};
use crate::style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
use crate::style::css::property::Property;
use crate::text::{FontCache, FontCacheProvider, FontError, FontLoadError};
use crate::RenderResult;

// Phase 1 hard-coded `PAGE_SIZE: PageSize = PageSize::A4` and computed
// margins inline from `options.margins_mm`. Issue 33 lifted both into
// [`RenderOptions`] (`page_size`, `page_orientation`, `margins`); Issue
// 34 turned those into `Option<...>` so the pipeline can apply the
// precedence stack: **builder explicit > `@page` > default**. The
// pipeline now reads the first `@page` rule (if any) from the parsed
// stylesheet and threads it through `RenderOptions::effective_*` to
// produce the final geometry tuple used downstream.

/// Issue 297 — the layout-stage products both the PDF emit path
/// ([`render_into`]) and the raster-preview path
/// ([`build_raster_artifacts`]) consume. Extracting them into one struct
/// makes the "preview geometry matches print geometry" contract
/// structural: both callers run the *same* [`build_layout_artifacts`]
/// front-end, so the assembled [`crate::page::Document`], the box-tree
/// arena, and the colour registries are identical by construction rather
/// than by two hand-maintained copies staying in sync.
///
/// `document` is post page-/target-counter substitution but *pre* the
/// font-face prune + handle remap — that tail differs between the two
/// callers (the PDF path folds in SVG-side glyph requests before pruning;
/// the raster path does not), so it is deliberately left out of the shared
/// half. `spot_registry`, `style_map`, `body_node_id`, `effective_margins`
/// and `oriented_page_size` are consumed only by the PDF emit tail; the
/// raster caller ignores them via `..`.
struct LayoutArtifacts {
    document: crate::page::Document,
    arena: crate::box_tree::tree::BoxArena,
    icc_registry: crate::color::IccProfileRegistry,
    spot_registry: crate::color::SpotColorRegistry,
    style_map: crate::style::computed::tree::StyleMap,
    body_node_id: Option<crate::dom::NodeId>,
    effective_margins: Margins,
    oriented_page_size: PageSize,
    /// GH #174: what the layout report needs from the front-end; `None`
    /// unless the caller asked for a report.
    report: Option<ReportCapture>,
    /// How deep the document's elements nest, for painting it later.
    #[cfg(feature = "raster-preview")]
    dom_depth: usize,
}

/// GH #174. The layout report's share of the front-end is the probe the
/// page flow filled, and how each requested id resolved against the DOM
/// and the box tree.
pub(crate) struct ReportCapture {
    pub(crate) probe: crate::page::layout_probe::LayoutProbe,
    /// Requested id → its element's box (the first in document order when
    /// an id repeats).
    pub(crate) boxes: BTreeMap<String, crate::box_tree::BoxId>,
    /// Requested ids whose element is in the document but is not measured
    /// (no box, or moved out of the body flow), and why.
    pub(crate) unboxed: BTreeMap<String, Unboxed>,
}

/// Why a requested element that is in the document got no box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unboxed {
    /// `display: none` on it or an ancestor.
    DisplayNone,
    /// It or an ancestor is moved out of the body flow (a footnote, a
    /// running element, an endnote).
    MovedOutOfFlow,
    /// Anything else (`display: contents`, an image that failed to load).
    NoBox,
}

/// GH #174: resolve the requested ids against the DOM and the box tree
/// and set up the probe for the boxes found.
///
/// An id resolves to the first element carrying it in document order,
/// whether or not that element got a box, and then to that element's box:
/// the one the builder recorded its id on, or else its first box (images
/// and SVGs are not in `element_ids`).
fn capture_report_targets(
    ids: &[String],
    dom: &crate::dom::Document,
    style_map: &crate::style::computed::tree::StyleMap,
    arena: &crate::box_tree::tree::BoxArena,
    element_ids: &BTreeMap<crate::box_tree::BoxId, String>,
) -> ReportCapture {
    use crate::dom::{NodeId, NodeKind};
    let wanted: std::collections::BTreeSet<&str> = ids.iter().map(String::as_str).collect();

    // The first element per requested id, by a pre-order walk of the DOM
    // (document order; node indices are only creation order).
    let mut first: BTreeMap<&str, NodeId> = BTreeMap::new();
    let mut stack = vec![dom.root];
    while let Some(n) = stack.pop() {
        let node = dom.node(n);
        if let NodeKind::Element { id: Some(id), .. } = &node.kind {
            let id: &str = id;
            if wanted.contains(id) {
                first.entry(id).or_insert(n);
            }
        }
        let mut children = Vec::new();
        let mut child = node.first_child;
        while let Some(c) = child {
            children.push(c);
            child = dom.node(c).next_sibling;
        }
        stack.extend(children.into_iter().rev());
    }

    // Each wanted element's box: where the builder recorded the id, else
    // the element's first box.
    let wanted_nodes: std::collections::BTreeSet<NodeId> = first.values().copied().collect();
    let mut box_of: BTreeMap<NodeId, crate::box_tree::BoxId> = BTreeMap::new();
    for &box_id in element_ids.keys() {
        if let Some(node) = arena
            .get(box_id)
            .dom_node()
            .filter(|n| wanted_nodes.contains(n))
        {
            box_of.entry(node).or_insert(box_id);
        }
    }
    for i in 0..arena.len() {
        let box_id = crate::box_tree::BoxId(i as u32);
        if let Some(node) = arena
            .get(box_id)
            .dom_node()
            .filter(|n| wanted_nodes.contains(n))
        {
            box_of.entry(node).or_insert(box_id);
        }
    }

    let mut boxes: BTreeMap<String, crate::box_tree::BoxId> = BTreeMap::new();
    let mut unboxed: BTreeMap<String, Unboxed> = BTreeMap::new();
    for (id, node) in first {
        // What the element and its ancestors compute decides first: an
        // element moved out of the body flow (a footnote, a running
        // element, an endnote) is painted elsewhere than its layout box, so
        // it is not measured even when it has one.
        let mut why = None;
        let mut cursor = Some(node);
        while let Some(n) = cursor {
            if let Some(style) = style_map.get(&n) {
                if style.display == crate::style::computed::style::Display::None {
                    why = Some(Unboxed::DisplayNone);
                    break;
                }
                if style.float == crate::style::css::property::FloatValue::Footnote
                    || matches!(
                        style.position,
                        crate::style::css::property::PositionValue::Running(_)
                    )
                    || style.running != crate::style::css::property::RunningValue::None_
                    || style.flow_into != crate::style::css::property::FlowIntoValue::None_
                {
                    why = Some(Unboxed::MovedOutOfFlow);
                    break;
                }
            }
            cursor = dom.node(n).parent;
        }
        match (why, box_of.get(&node)) {
            (None, Some(&box_id)) => {
                boxes.insert(id.to_owned(), box_id);
            }
            (why, _) => {
                unboxed.insert(id.to_owned(), why.unwrap_or(Unboxed::NoBox));
            }
        }
    }
    let probe = crate::page::layout_probe::LayoutProbe::new(arena, boxes.values().copied());
    ReportCapture {
        probe,
        boxes,
        unboxed,
    }
}

/// Issue 297 — the shared pipeline front-end: stages 4–7 (cascade →
/// computed styles → counters → box tree → page assembly → per-page
/// geometry → margin boxes → page/target-counter substitution), plus all
/// the structured diagnostics those stages emit.
///
/// Both [`render_into`] and [`build_raster_artifacts`] call this
/// after their own stage 1–3 prologue (parse → stylesheet → font cache);
/// the `document` DOM, `stylesheet`, `font_cache` and `font_provider` are
/// built in the caller because [`FontCacheProvider`] borrows the
/// [`FontCache`] and both callers need the *live* provider (with its
/// intern table) in their post-return tail — so the borrow pair has to
/// outlive this call in the caller's scope.
///
/// The DOM is moved in: it is read by the cascade / compute / counter /
/// box-tree stages, then shadowed by the layout [`crate::page::Document`]
/// at stage 7 (matching the original inline code's `document` shadow).
///
/// ## Diagnostics contract
///
/// Every diagnostic the front-end can raise (font/colour-profile load
/// failures, unknown properties, malformed `@page` declarations,
/// image/SVG errors, page-overflow warnings, dangling `target-counter`
/// ids) is appended to `diagnostics` here — i.e. this reproduces the PDF
/// path's collection exactly. The raster caller passes a throwaway vec and
/// drops it unread: that preserves the pre-refactor raster behaviour (it
/// surfaced *no* diagnostics — see the Issue 414 `_color_profile_failures`
/// / `_font_errors` discards) because the collectors are pure reads over
/// the document/stylesheet and never touch the returned artefacts.
///
/// ## Resource-limit note
///
/// The interleaved `check_time` stage-boundary guards are reproduced from
/// the PDF path. The raster path previously checked `max_render_seconds`
/// only once on entry (it already threaded the assembler's *intra*-stage
/// [`crate::page::assemble::AssembleDeadline`], but not the between-stage
/// checks); sharing this helper makes it honour the same boundaries. This
/// only ever turns an over-budget render into an earlier
/// [`RenderError::ResourceLimit`] — it cannot change the artefacts of any
/// render that completes within budget, so the raster preview output is
/// byte-identical for every in-budget input.
// `document` is taken by value because the front-end logically *consumes*
// the parsed DOM: it is read by the cascade / compute / counter / box-tree
// stages and then shadowed by the layout `Document` at stage 7 (dropping
// the DOM's arena before the heavier assembly runs, exactly as the
// original inline code did). Clippy sees only the read-then-shadow and
// suggests a borrow; keeping ownership preserves the early drop.
#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn build_layout_artifacts(
    document: crate::dom::Document,
    stylesheet: &crate::style::css::Stylesheet,
    font_cache: &FontCache,
    font_provider: &FontCacheProvider,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    started: &Stopwatch,
    assemble_deadline: &crate::page::assemble::AssembleDeadline,
    bundle: &LocaleBundle,
    diagnostics: &mut Vec<Diagnostic>,
    report_ids: Option<&[String]>,
) -> Result<LayoutArtifacts, RenderError> {
    #[cfg(feature = "raster-preview")]
    let dom_depth = document.max_depth();

    // --- Step 4. Cascade (UA defaults + author rules) → MatchedRules.
    //              Issue 47 — also collect per-pseudo-element
    //              (`::before` / `::after`) declarations so the box-
    //              tree builder can emit synthetic text boxes for
    //              generated content. The pseudo bucket is empty for
    //              documents that match no `::before` / `::after`
    //              rules; in that case the rest of the pipeline runs
    //              the byte-identical pre-Issue-47 path (the WASM
    //              parity baseline keys off this).
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&document, stylesheet);
    check_time(started, options)?;

    // --- Step 4b. Collect unknown-property diagnostics. We walk the
    //              author stylesheet (UA defaults are by definition
    //              whitelisted) and emit one `E0003` per `Property::Unknown`
    //              seen, capped per [`PER_CODE_DIAGNOSTIC_CAP`].
    collect_unknown_property_diagnostics(stylesheet, diagnostics, bundle);

    // --- Step 4b.1. Issue 34: one `E0002 ParseCss` per malformed `@page`
    //                body declaration (`size: foobar;`, `margin: 5;`, …).
    //                The `@page` block as a whole still applies — only
    //                the bad declarations are dropped.
    collect_at_page_parse_diagnostics(stylesheet, diagnostics, bundle);

    // --- Step 4c. Apply the @page precedence stack. Issue 34
    //              folded the *first* `@page` rule's geometry into
    //              the base; Issue 50 widens that to "the bare
    //              `@page` rule (the latest `PageSelector::Default`
    //              in source order)" — the pseudo-class buckets
    //              `:first` / `:left` / `:right` only override on
    //              specific pages and are applied later by
    //              [`crate::page::apply_per_page_geometry`].
    //
    //              The builder's explicit setters win over the
    //              cascade, which in turn wins over the hard-coded
    //              Phase 1 defaults. Anything the stylesheet didn't
    //              write stays `None` so the `effective_*` accessors
    //              fall through to the default.
    //
    //              Issue 415 — the bare bucket folds per *declaration*
    //              across every `PageSelector::Default` rule in source
    //              order (CSS Cascade): `@page { size: A5 } @page {
    //              margin: 10mm }` yields A5 + 10 mm margins instead
    //              of dropping the A5 with the last rule.
    let (css_size, css_orientation, css_margins) =
        crate::style::css::fold_bare_page_geometry(&stylesheet.page_rules);
    let effective_page_size: PageSize = options.effective_page_size(css_size);
    let effective_page_orientation: Orientation =
        options.effective_page_orientation(css_orientation);
    let effective_margins: Margins = options.effective_margins(css_margins);

    // --- Step 5. Computed styles.
    //
    // `compute_tree` also resolves a
    // [`crate::style::computed::tree::PseudoStyleMap`] keyed on
    // `(NodeId, PseudoKind)`. The pseudo map is empty when
    // no `::before` / `::after` rules matched; the box-tree builder
    // short-circuits the synthetic-text emission in that case.
    //
    // Issue 73 — build the per-document ICC profile registry from
    // [`crate::style::css::Stylesheet::color_profile_rules`] plus the
    // bundled sRGB / FOGRA39 / SWOP v2 defaults, and thread it through
    // the compute pass so every `cmyk(...)` / `color(--name ...)`
    // declaration on `ComputedStyle.color` lands via an ICC transform
    // (rather than the Issue-70 naïve `(1-c)(1-k)` collapse). The
    // registry is borrowed for the rest of the render — page-assembler
    // / PDF-emit paths that need RGB at fragment build time go through
    // [`crate::color::collapse_to_rgb`] using this same registry.
    //
    // Issue 414 — per-rule `@color-profile` load failures (resolver
    // `Err`, ICC parse fails) surface as structured `W0030
    // ColorProfileLoadFailed` diagnostics instead of the pre-414
    // `eprintln!` (invisible in WASM / any embedding that doesn't
    // capture stderr). The failing rule is skipped — the render
    // continues and every `color(--name …)` referencing it uses its
    // fallback colour, mirroring the ImageLoadFailed disposition.
    let (icc_profiles, color_profile_failures) =
        crate::color_bridge::build_color_profile_registry(stylesheet, resolver);
    for failure in color_profile_failures {
        let mut args = BTreeMap::new();
        args.insert("name".to_owned(), failure.name);
        // Issue 372 — truncate the src BEFORE it lands in `args`: an
        // inline `data:` ICC profile can be multi-MB and the formatted
        // message interpolates `{$src}` from this arg.
        args.insert(
            "src".to_owned(),
            otisk_asset::truncate_url_for_diagnostic(&failure.src),
        );
        args.insert("reason".to_owned(), failure.reason);
        diagnostics.push(Diagnostic::from_code(
            DiagCode::ColorProfileLoadFailed,
            DiagCode::ColorProfileLoadFailed.default_severity(),
            None,
            args,
            bundle,
        ));
    }
    let icc_registry = crate::color::IccProfileRegistry::new(icc_profiles);
    // Issue 76 — build the spot-colour registry from
    // [`Stylesheet::spot_color_rules`]. The registry is empty for
    // documents without `@spot-color` rules, and the cascade pass
    // short-circuits the `background_spot` population in that case so
    // the WASM-parity baseline output is byte-identical to the
    // pre-Issue-76 path.
    let spot_registry = crate::color_bridge::build_spot_color_registry(stylesheet, &icc_registry);
    let (style_map, mut pseudo_style_map) = compute_tree(
        &document,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            icc_registry: Some(&icc_registry),
            spot_registry: Some(&spot_registry),
        },
    );

    // --- Step 5b. Issue 234 — one `W0037 MaskDeclarationIgnored` per
    //              element whose CSS Masking 1 declarations computed to a
    //              mask that would change the painted result. The whole
    //              family parses and computes; nothing downstream paints
    //              it, so without this the element renders unmasked at
    //              `exit=0`. Collected here, in the front-end both render
    //              paths share, so the raster preview reports it too
    //              (Issue 297's drift).
    collect_mask_ignored_diagnostics(&document, &matched, &style_map, diagnostics, bundle);

    // Issue 123 + Issue 378 — capture the cascaded `<body>` inherited
    // font/colour values here, while `document` still refers to the
    // parsed DOM (the layout `Document` shadows the binding further down
    // in step 7). These are the document-root defaults fed into the
    // margin-box emit (step 7b'), so page numbers / headers / footers
    // inherit `body { color / font-family / font-size / font-weight /
    // font-style / letter-spacing }` when the margin box declares no own
    // value. Documents with no `<body>` element (fragment-only inputs) or
    // whose `<body>` carries no explicit font cascade fall back to the
    // UA defaults — keeps the WASM-parity baseline byte-identical (none of
    // the baseline fixtures use a non-default body face/size/colour).
    let body_defaults = body_font_defaults_from(&document, &style_map);
    // Issue 129 — capture the `<body>` element's [`crate::dom::NodeId`]
    // here, while `document` still refers to the parsed DOM (the
    // layout `Document` shadows the binding further down in step 7).
    // The body-NodeId is the seam Issue 128's document-level
    // writing-mode resolver and Issue 129's per-subtree resolver
    // both key off: the document-level writing-mode is the body's
    // own computed `writing-mode` (NOT the first non-default value
    // found anywhere in the style map — that contract broke when
    // Issue 129 added a fixture where a NESTED element declares
    // `vertical-rl` while the body stays horizontal-tb). Documents
    // with no `<body>` element (fragment-only inputs) leave this
    // `None` and the resolver below falls back to the original
    // "first non-default" rule, keeping the pre-Issue-129 behaviour
    // for fragment-only tests.
    let body_node_id: Option<crate::dom::NodeId> =
        document
            .nodes()
            .iter()
            .enumerate()
            .find_map(|(i, n)| match &n.kind {
                crate::dom::NodeKind::Element { local_name, .. } if &**local_name == "body" => {
                    Some(crate::dom::NodeId(i as u32))
                }
                _ => None,
            });

    // Issue 48 — resolve `counter-reset` / `counter-increment` /
    // `counter()` in document order and bake the formatted values
    // into the pseudo-element `content` lists. The resolver is a no-op
    // when no element declares a counter property and no
    // `ContentItem::Counter` appears in the pseudo map, so the WASM
    // parity baseline (no counters anywhere) keeps the byte-identical
    // post-Issue-47 path.
    crate::style::computed::counters::resolve_counters(
        &document,
        &style_map,
        &mut pseudo_style_map,
    );
    check_time(started, options)?;

    // --- Step 6. Box tree.
    //
    // Issue 42 — `<img>` elements fetch their `src` via the resolver
    // and decode the bytes into the arena's image registry. Per-image
    // fetch / decode failures are surfaced as `E0008 ImageLoadFailed`
    // diagnostics; the `<img>` element is dropped from the tree but
    // the render continues.
    // Issue 47 — pass the resolved pseudo-element styles through so
    // matching `::before` / `::after` rules emit synthetic inline-text
    // boxes at the start / end of the originating element's children.
    // Issue 252 (Phase 8) — pass the document's `FontCache` through
    // so the box-tree builder can project it into a `fontdb::Database`
    // for SVG `<text>` resolution. The cache is the same one HTML
    // text uses, so SVG `<text>` and HTML text now resolve to the
    // same `font-family` chain.
    // Issue 344 — thread the `max_pages` resource limit so the
    // `target-counter()` folio placeholder reserves one '0' digit per
    // decimal digit of the widest folio the document can produce
    // (default 100-page cap → "000").
    // The output intent's colour family, so `<img src="logo.pdf">` can
    // refuse a source page whose unmanaged device colour the intent does
    // not back (ISO 15930-7 §6.2.4).
    let intent_space = if output_intent_for(options.color_profile).is_cmyk() {
        crate::image::IntentSpace::Cmyk
    } else {
        crate::image::IntentSpace::Rgb
    };
    let build_result = box_tree::build_with_resolver_pseudos_and_fonts(
        &document,
        &style_map,
        &pseudo_style_map,
        resolver,
        font_cache,
        options.resource_limits.max_pages,
        Some(intent_space),
    );
    let arena = build_result.arena;
    // --- Step 6b. Issue 234 (M4) — one `W0038 MaskSourceUniformlyOpaque`
    //              per element whose *painted* mask reads a source
    //              channel that is opaque on every pixel, so the mask
    //              artwork cuts nothing. Runs here and not beside the
    //              `W0037` collector of step 5b because the trigger is a
    //              property of the decoded asset, which does not exist
    //              until the box-tree builder has fetched it.
    collect_mask_no_effect_diagnostics(&document, &style_map, &arena, diagnostics, bundle);
    // Issue 52 — running-element + string-set captures recorded by
    // the box-tree builder. The captures vec is in document order;
    // the running-elements map is keyed by author-chosen name.
    let string_set_captures = build_result.string_set_captures;
    let running_elements = build_result.running_elements;
    // Issue 53 — `<a href>` link targets + HTML `id`-bearing box
    // maps. Empty for the WASM-parity baseline fixtures (none of
    // which contain `<a href>` or use `id` for link targeting),
    // which short-circuits the link-emission path downstream so the
    // produced PDF bytes are byte-identical to the pre-Issue-53
    // baseline.
    let link_targets = build_result.link_targets;
    let element_ids = build_result.element_ids;
    // GH #174: the DOM is still in scope here (step 7 shadows it), so
    // resolve the report's ids against it now.
    let mut report = report_ids
        .map(|ids| capture_report_targets(ids, &document, &style_map, &arena, &element_ids));
    // Issue 54 — captured `<h1>`–`<h6>` headings in document
    // order. Empty for documents without any heading element —
    // the WASM-parity baseline fixtures hit this branch and the
    // PDF emit pass omits the `/Outlines` catalog entry, leaving
    // the produced bytes byte-identical to the pre-Issue-54
    // baseline.
    let heading_outline = build_result.heading_outline;
    // Issue 56 — footnote bodies in document order. Empty for
    // documents without any `float: footnote` element — the WASM-
    // parity baseline fixtures hit this branch and the page-flow
    // loop short-circuits the bottom-of-page reservation so the
    // produced PDF bytes stay byte-identical to the pre-Issue-56
    // baseline.
    let footnotes = build_result.footnotes;
    // Issue 109 — endnote bodies (`flow-into: endnotes`) in document
    // order. Empty for documents without any endnote — the WASM-parity
    // baseline fixtures hit this branch and the document-end endnotes
    // pass short-circuits, leaving the produced PDF bytes byte-
    // identical to the pre-Issue-109 baseline.
    let endnotes = build_result.endnotes;
    // Issue 57 — figure floats (`float: left | right`) in document
    // order. Empty for documents without any classic float — the
    // WASM-parity baseline fixtures hit this branch and the page-flow
    // loop short-circuits the active-floats list, the inline pipeline
    // takes its pre-Issue-57 line-width path, and the produced PDF
    // bytes stay byte-identical to the pre-Issue-57 baseline.
    let floats = build_result.floats;
    for err in &build_result.image_errors {
        let mut args = BTreeMap::new();
        // Issue 372 — truncate the URL to a short prefix + length note
        // BEFORE it lands in `args`. A multi-MB inline `data:` image
        // would otherwise be stored twice in the `Diagnostic`: once in
        // `args["url"]` and once embedded in the formatted `message`
        // (the FTL template interpolates `{$url}`). Truncating the arg
        // truncates both — the message is formatted FROM these args.
        args.insert(
            "url".to_owned(),
            otisk_asset::truncate_url_for_diagnostic(&err.url),
        );
        args.insert("reason".to_owned(), err.reason.clone());
        // Issue 252 (Phase 8) — SVG parse failures go through the new
        // `E0020 SvgParseError` code; raster failures keep the
        // pre-Issue-252 `E0011 ImageLoadFailed` behaviour. The split
        // mirrors `ImageErrorKind` set by `fetch_and_register_image`.
        // Issue 358 — gray-iCCP profiles whose tone curve could not
        // be applied surface as `W0026 ImageGrayProfileDropped`
        // (warning-only; the image still rendered).
        let code = match err.kind {
            crate::box_tree::ImageErrorKind::Raster => DiagCode::ImageLoadFailed,
            crate::box_tree::ImageErrorKind::SvgParse => DiagCode::SvgParseError,
            crate::box_tree::ImageErrorKind::GrayProfileDropped => {
                DiagCode::ImageGrayProfileDropped
            }
            // GH #79 — a PDF source the engine read but would not place.
            // Its own code, not `W0011`, because "the engine does not
            // support this format" is exactly what did NOT happen.
            crate::box_tree::ImageErrorKind::PdfSource => DiagCode::PdfImageRejected,
        };
        diagnostics.push(Diagnostic::from_code(
            code,
            code.default_severity(),
            None,
            args,
            bundle,
        ));
    }
    // Issue 262 (Phase 9) — emit `W0022 SvgCmykColorDropped` ONLY for
    // SVG declarations the parallel-XML recovery pass could not
    // honour. SVGs with no non-sRGB colours (the common case) AND
    // SVGs whose non-sRGB declarations were successfully recovered by
    // the content-stream rewrite (Issues 262/263) are silent — the
    // pre-Issue-262 placeholder warning ("Issue 253 placeholder")
    // disappears entirely.
    //
    // The empty-vec case (no SVG `<img>`) is the WASM-parity baseline
    // and the diagnostic loop is a no-op — bytes are unchanged.
    for site in &build_result.svg_placeholder_urls {
        if site.unsupported_count == 0 {
            continue;
        }
        // One W0022 per dropped declaration so authors can count the
        // damage. Today the unrecovered_element_paths carrier holds
        // a single aggregated entry; Phase 9.1 widens it to one per
        // failure.
        let path_summary = site
            .unrecovered_element_paths
            .first()
            .cloned()
            .unwrap_or_else(|| {
                format!(
                    "{} unrecovered non-sRGB declarations in {}",
                    site.unsupported_count, site.url
                )
            });
        let mut args = BTreeMap::new();
        // Issue 372 — truncate the URL (a `data:` SVG can be multi-MB)
        // so the diagnostic does not echo the whole inline payload.
        args.insert(
            "url".to_owned(),
            otisk_asset::truncate_url_for_diagnostic(&site.url),
        );
        args.insert(
            "reason".to_owned(),
            format!("unrecoverable non-sRGB SVG colour declaration ({path_summary})"),
        );
        diagnostics.push(Diagnostic::from_code(
            DiagCode::SvgCmykColorDropped,
            DiagCode::SvgCmykColorDropped.default_severity(),
            None,
            args,
            bundle,
        ));
    }
    check_time(started, options)?;

    // --- Phase 1 page-count enforcement. Phase 1 always produces
    //      exactly one page; if the caller configured `max_pages = 0`
    //      we surface that as a resource-limit breach before doing the
    //      work. Multi-page break logic in Phase 2 turns this into a
    //      running counter inside the page-assembly loop.
    if options.resource_limits.max_pages < 1 {
        return Err(RenderError::ResourceLimit(format!(
            "page count {} exceeds configured max_pages {}",
            1, options.resource_limits.max_pages,
        )));
    }

    // --- Step 7. Page assembly (block + inline layout + page-flow
    //              loop). `layout_document` drives the inline measurer
    //              through `font_provider`, populating its intern table
    //              — that is how `fonts_used` below ends up in the same
    //              order the content stream will reference.
    //
    //              Page size + orientation + margins come from the
    //              precedence stack (builder > @page > default) computed
    //              in step 4c above. `PageSize::Custom` carries the
    //              post-orientation dimensions verbatim so downstream
    //              stages never need to re-read the orientation.
    //
    //              Issue 35: the assembler emits a `Document` (one or
    //              more pages). `options.resource_limits.max_pages`
    //              caps the page count; anything past the cap becomes
    //              a single document-level `OverflowTruncated`
    //              diagnostic. The Phase 1 contract (`max_pages = 1`
    //              ⇒ truncate to one page) survives as a special case
    //              of the cap.
    let (page_width_pt, page_height_pt) =
        effective_page_size.dimensions_for_orientation(effective_page_orientation);
    let oriented_page_size = match effective_page_orientation {
        Orientation::Portrait => effective_page_size,
        Orientation::Landscape => PageSize::custom(page_width_pt, page_height_pt),
    };
    // Named pages (CSS Paged Media 3 §3.3) — lay the strip out large
    // enough for the largest named page; `apply_per_page_geometry` below
    // gives each page its own size. Unchanged without a named `@page`
    // rule, and when the builder pins the page size (the cascade cannot
    // change it then).
    let layout_page_size = if options.page_size.is_some()
        || stylesheet.page_rules.iter().all(|rule| rule.name.is_none())
    {
        oriented_page_size
    } else {
        let used_page_names: std::collections::BTreeSet<String> = (0..arena.len())
            .filter_map(
                |i| match &arena.get(crate::box_tree::BoxId(i as u32)).style().page {
                    crate::style::css::property::PageValue::Named(name) => Some(name.clone()),
                    crate::style::css::property::PageValue::Auto => None,
                },
            )
            .collect();
        crate::page::named_page_strip_size(
            &stylesheet.page_rules,
            &used_page_names,
            effective_page_size,
            effective_page_orientation,
            effective_margins,
            options.page_orientation.is_some(),
            options.margins.is_some(),
        )
        .unwrap_or(oriented_page_size)
    };
    let mut document = crate::page::assemble::layout_document_probed(
        &arena,
        layout_page_size,
        effective_margins,
        // The same start `apply_per_page_geometry` gets below.
        crate::page::at_page::PageBase {
            size: effective_page_size,
            orientation: effective_page_orientation,
            margins: effective_margins,
            size_pinned: options.page_size.is_some(),
            orientation_pinned: options.page_orientation.is_some(),
            margins_pinned: options.margins.is_some(),
        },
        font_provider,
        options.resource_limits.max_pages,
        &link_targets,
        &element_ids,
        &heading_outline,
        &footnotes,
        &endnotes,
        &floats,
        &stylesheet.page_rules,
        stylesheet.endnotes_at_rule.as_ref(),
        // Issue 351 — opt-in ČSN smart quotes (default off).
        options.smart_quotes,
        // Issue 352 — opt-in ČSN smart dashes + ellipsis (default off).
        options.smart_dashes,
        // Issue 354 — opt-in ČSN thin-space thousands (default off).
        options.smart_numbers,
        // Issue 343 — intra-stage `max_render_seconds` deadline; the
        // assembler's `AssembleTimeout` Display mirrors `check_time`'s
        // message so both guards surface one canonical diagnostic.
        Some(assemble_deadline),
        report.as_mut().map(|r| &mut r.probe),
    )
    .map_err(|timeout| RenderError::ResourceLimit(timeout.to_string()))?;
    check_time(started, options)?;

    // --- Step 7.5. Issue 50 — apply `@page :first` / `:left` /
    //              `:right` per-page overrides.
    //
    // The layout strip is already partitioned into pages using the
    // bare-@page geometry resolved above. This pass walks each
    // [`crate::page::Page`] and applies the per-page cascade per CSS
    // Paged Media 3 §3.4: bare `@page` < `:left` / `:right` <
    // `:first`. Builder explicit pins still win — see the doc-block
    // on [`crate::page::apply_per_page_geometry`]. Fragments shift
    // by the per-page margin delta so they sit inside the per-page
    // content area.
    //
    // Documents whose stylesheet contains no pseudo-class `@page`
    // rule (the 5 WASM-parity baseline fixtures, all post-Phase-2
    // fixtures except the new `at_page_pseudo` one) short-circuit
    // on the first scan — fragments untouched, pages untouched.
    crate::page::apply_per_page_geometry(
        &mut document,
        &stylesheet.page_rules,
        effective_page_size,
        effective_page_orientation,
        effective_margins,
        options.page_size.is_some(),
        options.page_orientation.is_some(),
        options.margins.is_some(),
    );
    check_time(started, options)?;

    // --- Step 7b'. Issue 51 — emit margin-box fragments.
    //
    // For each page, resolve the `@page` cascade's margin-box list
    // (`@top-left`, `@top-center`, …, `@bottom-right`) per CSS Paged
    // Media 3 §5, shape the resolved content through the same font
    // provider used at inline-layout time, and append the resulting
    // glyph fragments to the page's `fragments` vec. Page-counter
    // placeholder glyphs (from `counter(page)` / `counter(pages)` in
    // a margin box's `content`) carry the same tag the box-tree builder
    // emits for in-flow content; the Issue 49 substitution pass below
    // rewrites them after we run.
    //
    // The pass short-circuits when no `@page` rule declares any
    // margin box (the 5 WASM-parity baseline fixtures all hit this
    // short-circuit; the pre-Issue-51 path is byte-identical for
    // them). See [`crate::page::margin_box::emit_margin_boxes`] for
    // the determinism contract.
    // Issue 98 — typed `Color` flows into the margin-box emit so author-
    // declared margin-box `color:` declarations (CMYK / `color(--name …)`
    // / `device-cmyk(...)`) reach the PDF emit path without an sRGB
    // round-trip.
    //
    // Issue 123 + Issue 378 — `body_defaults` carries the cascaded
    // `<body>` inherited font/colour values (computed once upstream,
    // before the DOM variable was shadowed by the layout `Document`),
    // threaded into the margin-box emit so author-declared `body { ... }`
    // font/colour reaches the PDF emit path for page numbers / headers /
    // footers. Documents with no `<body>` or no explicit font cascade
    // fall back to the UA defaults (kept inline at the `body_defaults`
    // definition site via `BodyFontDefaults::default`).
    // Issue 52 — fold (string_set_captures, document.string_set_node_pages)
    // into a per-page rolling string map. The fold is a left walk that
    // carries the previous page's resolved map forward and overwrites
    // any names captured on the current page in document order (the
    // "latest-seen at-or-before" rule from CSS GCPM 3 §6.2). The map
    // is empty for documents that declare no `string-set` properties —
    // the WASM-parity baseline fixtures hit this branch.
    let per_page_strings = crate::style::running::compute_per_page_strings(
        &string_set_captures,
        &document.string_set_node_pages,
        document.pages.len(),
    );
    crate::page::emit_margin_boxes(
        &mut document,
        &stylesheet.page_rules,
        &body_defaults,
        &per_page_strings,
        &running_elements,
        &arena,
        font_provider,
    );
    check_time(started, options)?;

    // --- Step 7a. Issue 49 — page-counter substitution.
    //
    // The page-flow loop has now placed every fragment, so we know
    // (a) which page each placeholder glyph lives on and (b) the
    // document's total page count. Walk the fragments once and
    // substitute every `counter(page)` / `counter(pages)` placeholder
    // glyph with the re-shaped resolved value.
    //
    // The pass is a pure re-resolve at fragment level — page geometry
    // and box positions are unchanged, only glyph identity is mutated.
    // Documents that emit no page-counter content (the 5 baseline
    // fixtures the WASM-parity SHA-256 gate keys off) short-circuit
    // the per-page walk on a single-pass scan and pay no rewrite cost.
    crate::page::substitute_page_counters(&mut document, font_provider);
    check_time(started, options)?;

    // --- Step 7a.2. Issue 329 — target-counter substitution (auto TOC
    // folios).
    //
    // The page-flow loop has populated `document.element_positions`
    // (id → landing page), so every `target-counter(<target>, page)`
    // placeholder glyph can now be resolved to the folio of the page
    // its cross-reference target landed on. Independent of the page-
    // counter pass above — a glyph carries at most one of the two tags.
    // Documents with no `target-counter` content (every existing
    // fixture / the WASM-parity baselines) short-circuit per page.
    //
    // Issue 344 — the pass returns the dangling target ids (referenced
    // but never landed on a page); each becomes one
    // `W0023 TargetCounterTargetNotFound` warning below so the GCPM
    // "missing target counter is 0" fallback is never silent.
    let dangling_target_ids = crate::page::substitute_target_counters(&mut document, font_provider);
    check_time(started, options)?;

    // --- Step 7b. Pump `PageWarning`s into structured diagnostics.
    //              Document-level warnings (cross-page overflow tally)
    //              come first; per-page warnings (currently unused — the
    //              Phase 2 loop aggregates everything at the document
    //              level) follow.
    for warning in &document.warnings {
        push_page_warning(diagnostics, warning.clone(), bundle);
    }
    for page in &document.pages {
        for warning in &page.warnings {
            push_page_warning(diagnostics, warning.clone(), bundle);
        }
    }
    // Issue 344 — one `W0023` warning per dangling `target-counter()`
    // id (deduplicated + sorted by the substitution pass, so the
    // diagnostic order is deterministic).
    for id in &dangling_target_ids {
        let mut args = std::collections::BTreeMap::new();
        args.insert("id".to_owned(), id.clone());
        diagnostics.push(crate::diag::Diagnostic::from_code(
            crate::diag::DiagCode::TargetCounterTargetNotFound,
            crate::diag::DiagCode::TargetCounterTargetNotFound.default_severity(),
            None,
            args,
            bundle,
        ));
    }

    Ok(LayoutArtifacts {
        document,
        arena,
        icc_registry,
        spot_registry,
        style_map,
        body_node_id,
        effective_margins,
        oriented_page_size,
        report,
        #[cfg(feature = "raster-preview")]
        dom_depth,
    })
}

/// The pipeline behind the deprecated [`crate::Engine::render_with_preflight`]:
/// [`render_into`] with the preflight report kept and the diagnostics
/// dropped on failure.
pub(crate) fn render_with_preflight(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
) -> Result<(RenderResult, crate::pdf::PreflightReport), RenderError> {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let (bytes, report) = render_into(html, css, options, resolver, &mut diagnostics)?;
    Ok((RenderResult { bytes, diagnostics }, report))
}

/// The pipeline behind [`crate::Engine::render_with_failure_diagnostics`].
///
/// [`render_into`] writes the diagnostics into a vec this function owns, so
/// the `?` sites inside it cannot take the accumulator down with them: the
/// vec is one frame *above* every frame that can fail, and survives into
/// [`crate::FailedRender`].
pub(crate) fn render_capturing_diagnostics(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
) -> Result<RenderResult, crate::FailedRender> {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    match render_into(html, css, options, resolver, &mut diagnostics) {
        Ok((bytes, _report)) => Ok(RenderResult { bytes, diagnostics }),
        Err(error) => Err(crate::FailedRender { error, diagnostics }),
    }
}

/// The `(html, css) → PDF` render itself, writing its diagnostics into a
/// **caller-owned** accumulator so the error arm can still read them.
///
/// Any stage whose error type is structured is translated to the matching
/// [`RenderError`] variant; stages whose public API only carries `panic!()`
/// paths (e.g. `parse_html`) are trusted to produce a well-formed value.
///
/// Returns the emitted bytes and the self-preflight report rather than a
/// `RenderResult`, so each caller pairs them with the accumulator itself.
fn render_into(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(Vec<u8>, crate::pdf::PreflightReport), RenderError> {
    let started = Stopwatch::start();
    let resolver = &DataUrlLimit::new(resolver, options);
    // Issue 343 — intra-stage deadline for the page assembler. Shares
    // the render-start epoch with `started` (constructed on the next
    // line, microseconds apart — both clocks count whole seconds so the
    // difference can never be observed) and the same wasm32 no-op
    // semantics as `Stopwatch` (see the `AssembleDeadline` docs). The
    // assembler checks it at the head of its three bounded loops so a
    // breach of `max_render_seconds` can abort from *inside* stage 7
    // instead of waiting for the next stage boundary.
    let assemble_deadline = crate::page::assemble::AssembleDeadline::new(u64::from(
        options.resource_limits.max_render_seconds,
    ));

    // Surfaces stage names in error messages; keeps the
    // pipeline-failed-at-X breadcrumb honest without a typed
    // diagnostic backed by `Issue 26` yet.
    check_time(&started, options)?;

    // --- Step 1. HTML → Document. (SPEC §5.2, step "parse")
    let document = parse_html(html);
    // Reject a pathologically deep DOM before the recursive cascade /
    // box-tree / layout passes descend it and overflow the call stack.
    let depth = check_dom_limits(&document)?;
    on_stack_for(depth, move || {
        render_document(
            document,
            css,
            options,
            resolver,
            started,
            assemble_deadline,
            diagnostics,
        )
    })
}

/// [`render_into`] from the parsed document on: everything that recurses
/// over the document's nesting.
#[allow(clippy::too_many_arguments)]
fn render_document(
    mut document: crate::dom::Document,
    css: &str,
    options: &RenderOptions,
    resolver: &DataUrlLimit<'_>,
    started: Stopwatch,
    assemble_deadline: crate::page::assemble::AssembleDeadline,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(Vec<u8>, crate::pdf::PreflightReport), RenderError> {
    let bundle = LocaleBundle::for_locale(options.locale);

    // --- Step 1.5. Issue 329 — auto-generate `otisk-toc` table of
    // contents entries into the DOM before the cascade runs (so the
    // generated `.otisk-toc-*` elements pick up author + UA styles). A
    // no-op — and byte-identical to the pre-Issue-329 DOM — for any
    // document without an `otisk-toc-list` container.
    crate::dom::generate_toc(&mut document);
    check_time(&started, options)?;

    // --- Step 2. CSS → Stylesheet. The asset resolver is threaded
    //              into the parser so `@import` rules can fetch +
    //              inline referenced stylesheets (CSS Cascade 5 §6).
    //              Fetch failures on individual `@import` URLs are
    //              swallowed by the parser — they never abort the
    //              overall parse — so the offline-default behaviour
    //              (no resolver registered) is unchanged.
    // The document's `<style>` elements come first, then `css`.
    let stylesheet = crate::style_elements::parse_render_stylesheet(
        &document,
        css,
        resolver,
        diagnostics,
        &bundle,
    )?;
    check_time(&started, options)?;

    // --- Step 3. Asset preload: resolve every @font-face source and
    //              fold the result into a FontCache pre-seeded with the
    //              bundled fallback. Per-rule `FontLoadError`s become
    //              typed diagnostics; a failing rule never aborts the
    //              render.
    let (mut font_cache, font_errors) = FontCache::build_from_stylesheet(&stylesheet, resolver);
    for err in font_errors {
        diagnostics.push(font_load_error_to_diagnostic(&err, &bundle));
    }
    // Issue 464 — fold in the caller-registered faces (`EngineBuilder::
    // with_font` / `with_font_dir`). Registered AFTER the `@font-face`
    // pass so the document wins: `FontCache::lookup` breaks an exact
    // (family, weight, style) tie in favour of the earliest registration,
    // making registration provisioning rather than an override. A failing
    // face — malformed, or `fsType=2` restricted-embedding — becomes the
    // same diagnostic an `@font-face` failure would, and never aborts the
    // render.
    for font in &options.fonts {
        if let Err(error) = font_cache.register_bytes(
            otisk_style::atom::AtomString::from(font.family.as_str()),
            (*font.bytes).clone(),
        ) {
            diagnostics.push(font_load_error_to_diagnostic(
                &otisk_text::FontLoadError {
                    family: otisk_style::atom::AtomString::from(font.family.as_str()),
                    source: "<registered font>".to_owned(),
                    error,
                },
                &bundle,
            ));
        }
    }
    // GH #63 — and report every file `EngineBuilder::with_font_dir`
    // walked past. Same bargain as the registered-font loop above: the
    // builder had nowhere to put a per-file report, so the report is
    // deferred to here.
    push_skipped_font_diagnostics(options, &bundle, diagnostics);
    let font_cache = font_cache;
    let font_provider = FontCacheProvider::new(&font_cache);
    check_time(&started, options)?;

    let LayoutArtifacts {
        mut document,
        arena,
        icc_registry,
        spot_registry,
        style_map,
        body_node_id,
        effective_margins,
        oriented_page_size,
        ..
    } = build_layout_artifacts(
        document,
        &stylesheet,
        &font_cache,
        &font_provider,
        options,
        resolver,
        &started,
        &assemble_deadline,
        &bundle,
        diagnostics,
        None,
    )?;

    // Only a PDF embeds profiles: the images' (a bundled FOGRA39 whose file
    // is missing is in the pool without bytes) and the output intent's, which
    // the emitter compresses once per process and so must never see empty.
    let intent_is_missing = options.color_profile == crate::options::ColorProfile::Fogra39
        && crate::color::IccProfile::fogra39()
            .bytes_or_empty()
            .is_empty();
    if intent_is_missing
        || arena
            .icc_pool
            .iter()
            .any(|profile| profile.bytes.is_empty())
    {
        otisk_asset::data::record_missing(otisk_asset::data::DataItem::Fogra39);
    }
    check_data()?;

    // --- The handle ↔ face map. Both stages 8 and 9 must see the same
    //      ordered slice (handles index into it); reading it off the
    //      provider after page assembly is the canonical way.
    //
    // Issue 59 — the multi-face fallback chain causes the
    // [`crate::text::FontCacheProvider`] to intern *every* face along
    // the chain on the first lookup (so it can hand back stable
    // `FontHandle`s up-front). For Latin-only paragraphs the Hebrew /
    // Arabic fallback faces are interned but never assigned to a
    // shaped glyph, so they would appear in `fonts_used` despite
    // contributing zero glyphs. We filter them out below — keeping
    // only faces whose `combined_used` carries at least one non-
    // `.notdef` GID — and renumber every `font_handle` on every page
    // fragment so the post-filter indices match. This is the path
    // that preserves the WASM-parity SHA-256 baseline for the 5 seed
    // fixtures.
    let raw_fonts_used = font_provider.fonts_used();
    // Issue 155 — per-handle resolved OT variation axes, aligned with
    // `raw_fonts_used`. Empty maps for handles interned through the
    // legacy non-variation path; populated maps drive
    // [`crate::pdf::subset::subset_with_axes`] at the subset stage so
    // each (face, axes) pair gets its own PDF font dict + subset.
    let raw_axes_used = font_provider.axes_used();

    // Issue 371 — scan the final painted glyph stream for `.notdef`
    // tofu surviving a fully-exhausted fallback chain and raise one
    // `FontFallbackExhausted` (W0028) per distinct (codepoint, font).
    // Runs on the raw (pre-prune) handle→face slice so `font_handle.0`
    // still indexes `raw_fonts_used` (the prune/remap below renumbers
    // both faces and fragment handles). Reporting-only: it reads the
    // fragments, never mutates them, so zero rendering bytes move.
    collect_fallback_exhausted_diagnostics(&document.pages, &raw_fonts_used, diagnostics, &bundle);

    // --- Step 8. Collect → subset → emit content streams (one per
    //              page).
    //
    // The three sub-steps must run in this exact order: each page's
    // content stream's `Tj` operators reference **post-subset** GIDs,
    // so the subset (and its [`GlyphRemapper`]) has to exist before
    // the emitter writes those bytes. Issue 32 closed an earlier
    // regression here — the asset cache shares font subsets across
    // pages, so we collect glyphs from *every* page before subsetting.
    let mut raw_combined_used: Vec<std::collections::BTreeSet<u16>> = (0..raw_fonts_used.len())
        .map(|_| {
            let mut s = std::collections::BTreeSet::new();
            s.insert(0u16);
            s
        })
        .collect();
    let mut raw_combined_codepoints: Vec<BTreeMap<u16, Vec<u32>>> =
        (0..raw_fonts_used.len()).map(|_| BTreeMap::new()).collect();
    for page in &document.pages {
        let coll = collect_used_glyphs(page, &raw_fonts_used);
        for (i, set) in coll.used.iter().enumerate() {
            if let Some(out) = raw_combined_used.get_mut(i) {
                out.extend(set.iter().copied());
            }
        }
        for (i, map) in coll.codepoints.iter().enumerate() {
            if let Some(out) = raw_combined_codepoints.get_mut(i) {
                for (gid, cp) in map {
                    // Issue 281 — value is now the full source codepoint
                    // sequence (Vec<u32>), so the first cluster's sequence
                    // wins via `or_insert_with` (avoids the per-iter clone
                    // when the GID is already present).
                    out.entry(*gid).or_insert_with(|| cp.clone());
                }
            }
        }
    }

    // Issue 264 (Phase 9) — second glyph-request producer: walk every
    // [`DecodedImage::Svg`] in the document's image registry and use
    // `svg2pdf::collect_glyph_usage` (vendored.2) to harvest
    // every (face, glyph) tuple the SVG `embed_text:true` emit would
    // observe. The harvested GIDs merge into `raw_combined_used` so
    // the engine's subset (run below) is the UNION of HTML-side +
    // SVG-side glyph requests for any face shared between the two
    // pipelines.
    //
    // Documents without any SVG carrier short-circuit on the
    // `is_empty()` branch and produce byte-identical bytes to the
    // pre-Issue-264 emit — the wasm_parity baseline for the
    // non-SVG-text fixtures keys off this invariant.
    //
    // The `font_cache.to_fontdb()` projection here matches what the
    // box-tree builder already cached (in `BuildContext::cached_fontdb`)
    // at SVG decode time. We rebuild it locally because the box-tree
    // context is consumed by the time this pass runs; the cost is a
    // handful of `Vec<u8>::clone`s (one per registered face), which is
    // dwarfed by the existing per-render allocations.
    let svg_glyph_requests = if arena
        .images
        .iter()
        .any(|img| matches!(img.decoded, crate::image::DecodedImage::Svg(_)))
    {
        let fontdb = font_cache.to_fontdb();
        crate::svg_emit::font_dedup::collect_svg_glyph_requests(
            &arena.images,
            &fontdb,
            &raw_fonts_used,
        )
    } else {
        crate::svg_emit::font_dedup::SvgGlyphRequests::default()
    };
    if !svg_glyph_requests.is_empty() {
        for (i, set) in svg_glyph_requests.usage_by_face.iter().enumerate() {
            if let Some(out) = raw_combined_used.get_mut(i) {
                out.extend(set.iter().copied());
            }
        }
        for (i, map) in svg_glyph_requests.codepoints_by_face.iter().enumerate() {
            if let Some(out) = raw_combined_codepoints.get_mut(i) {
                for (gid, cp) in map {
                    // Issue 281 — value widened to Vec<u32> (full
                    // ligature codepoint sequence).
                    out.entry(*gid).or_insert_with(|| cp.clone());
                }
            }
        }
    }

    // Issue 59 — prune unused faces. A face is "used" iff its
    // combined GID set carries at least one non-`.notdef` GID
    // (the seed `{0}` is the unused sentinel). The kept indices are
    // remapped into a dense `0..K` range and every page fragment's
    // `font_handle` is rewritten so it points at the new slot.
    //
    // The mapping is the identity on documents where every interned
    // face is also referenced by at least one glyph — i.e. the
    // pre-Issue-59 invariant. ASCII / Latin-only fixtures hit this
    // fast path: their `font_provider.fonts_used()` returns 3 faces
    // (the bundled Latin + the Hebrew/Arabic fallbacks), only the
    // first is referenced by a glyph, and the remap collapses the
    // vector down to 1 entry — matching the pre-Issue-59 numbering.
    let (fonts_used, combined_used, combined_codepoints, axes_used, handle_remap) =
        prune_unused_faces(
            raw_fonts_used,
            raw_combined_used,
            raw_combined_codepoints,
            raw_axes_used,
        );
    apply_handle_remap(&mut document, &handle_remap);
    let subsets = subset_all_fonts_with_axes(&fonts_used, &combined_used, &axes_used);
    let remappers: Vec<&subsetter::GlyphRemapper> = subsets.iter().map(|s| &s.remapper).collect();
    let output_intent = output_intent_for(options.color_profile);
    // `filter: blur()`: rasterise every blurred group before the content
    // streams are built, since they place its image (or, where that is
    // not possible, its sharp form).
    let filter_images_per_page = rasterise_filter_groups(
        &mut document,
        &fonts_used,
        &arena,
        &icc_registry,
        output_intent,
        diagnostics,
        &bundle,
        &started,
        options,
    )?;
    // Issue 75 — resolve the document-wide `-gs-print-color-black-policy`
    // by scanning the computed-style map for the first non-default
    // declaration. The property defaults to
    // [`BlackPolicyValue::True`]; any element that explicitly declares
    // `rich` opts the whole document out of the pure-black bypass on
    // non-text fragments. Text fragments always take the bypass
    // regardless (the per-fragment override is honoured inside
    // [`crate::pdf::build_content_stream`]).
    let black_policy = resolve_document_black_policy(&style_map);
    // Issue 77 — resolve the document-wide `-gs-overprint-mode` value
    // (PDF `/OPM`). The property is inherited per otisk
    // convention, so any element opting into `1` (Adobe-compliant
    // nonzero overprint; PDF/X-4 recommended) flips the whole
    // document into the non-default mode. Defaults to `0` when no
    // element declares a non-default value — the WASM-parity baseline
    // fixtures hit this path.
    let overprint_mode = resolve_document_overprint_mode(&style_map);
    // Issue 128 — resolve the document-level writing-mode for the PDF
    // emit pass. The property is inherited and the document-level
    // value is the first non-`HorizontalTb` declaration encountered
    // in the cascaded style map (e.g. `body { writing-mode: vertical-rl }`).
    // Defaults to [`WritingModeValue::HorizontalTb`] when no element
    // declares a non-default value — every WASM-parity fixture except
    // `writing_mode_vertical_rl` hits this branch and the produced
    // PDF bytes stay byte-identical to the pre-Issue-128 emit.
    let document_writing_mode = resolve_document_writing_mode(&style_map, body_node_id);
    // Issue 129 — resolve per-page writing-mode subtrees (elements
    // whose computed `writing-mode` differs from their parent's
    // effective writing-mode). The returned per-page vec is empty
    // for every WASM-parity fixture and for any document without a
    // per-element `writing-mode` declaration — when empty, the
    // content-stream builder below short-circuits to the
    // blend-group-aware variant and emits byte-identical bytes to
    // the pre-Issue-129 baseline (the 52-fixture SHA-256 baseline
    // keys off this invariant). When non-empty, the partition-
    // aware builder splits each page's fragments into "main" +
    // per-subtree buckets and wraps each subtree's content in a
    // local `q <CTM> cm ... Q` rotation envelope.
    let writing_mode_subtrees_per_page = resolve_writing_mode_subtrees(
        &style_map,
        &arena,
        &document,
        effective_margins.left,
        effective_margins.top,
        oriented_page_size.width() - effective_margins.left - effective_margins.right,
        body_node_id,
        &font_provider,
    );
    let mut content_streams: Vec<Vec<u8>> = Vec::with_capacity(document.pages.len());
    let mut overprint_pools_per_page: Vec<Vec<crate::pdf::content::OverprintGState>> =
        Vec::with_capacity(document.pages.len());
    let mut blend_groups_per_page: Vec<Vec<crate::pdf::content::BlendGroupStream>> =
        Vec::with_capacity(document.pages.len());
    for (idx, p) in document.pages.iter().enumerate() {
        // The ICC registry lets typed `cmyk(...)` / `device-cmyk(...)` /
        // `color(--name ...)` fills reach the stream without an sRGB
        // round-trip. A page with writing-mode subtrees has each one
        // emitted in its own rotation envelope.
        let subtrees = writing_mode_subtrees_per_page
            .get(idx)
            .map_or(&[][..], Vec::as_slice);
        let page_stream = crate::pdf::content::build_content_stream(
            p,
            &fonts_used,
            &remappers,
            &crate::pdf::content::ContentStreamOptions {
                output_intent,
                black_policy,
                overprint_mode,
                icc_registry: Some(&icc_registry),
                writing_mode_subtrees: subtrees,
                page_writing_mode: document_writing_mode,
            },
        );
        content_streams.push(page_stream.bytes);
        overprint_pools_per_page.push(page_stream.overprint_pool);
        blend_groups_per_page.push(page_stream.blend_groups);
    }
    // Issue 41 — rasterise every blurred box-shadow per page. Sharp
    // shadows (blur=0) emit as filled paths in the content stream
    // above; only the blurred ones become image XObjects.
    //
    // Issue 120 — the rasteriser now dispatches on the document's
    // output intent: a blurred CMYK shadow under a CMYK intent emits
    // a 4-channel `/DeviceCMYK` image XObject instead of the
    // pre-Issue-120 `/DeviceRGB` collapse. The legacy
    // `build_shadow_images` is preserved as a `Srgb` + `None`
    // forwarder for the WASM-parity baseline; here we use the
    // intent-aware variant so the seam closes end-to-end.
    let mut shadow_images_per_page: Vec<Vec<EncodedShadowImage>> = document
        .pages
        .iter()
        .map(|p| {
            crate::pdf::shadow::build_shadow_images_with_intent(
                p,
                output_intent,
                Some(&icc_registry),
            )
        })
        .collect();
    // The blurred groups' `/FX<id>` images ride with the shadows' (an
    // image with a soft mask, registered by name), after them, so the
    // `/SXn` order is untouched.
    for (images, filters) in shadow_images_per_page
        .iter_mut()
        .zip(filter_images_per_page)
    {
        images.extend(filters);
    }
    // Issue 424 — every blurred shadow the rasteriser refused (padded
    // bitmap over `SHADOW_MAX_DIM`) is missing from the output; the
    // content stream skips its `/SXn Do` via the same shared
    // predicate, so the drop is structural, not a desync. Surface it
    // as a `W0031 ShadowRasterLimitExceeded` diagnostic so the loss is
    // never silent (mirrors the Issue 414 per-asset failure pattern).
    collect_shadow_raster_limit_diagnostics(&document.pages, diagnostics, &bundle);
    check_time(&started, options)?;

    // --- Step 9. PDF emit.
    //
    // Issue 42 threads the box-tree's deduplicated image registry
    // into the emitter so every unique `<img src>` produces exactly
    // one image XObject. The registry is empty for documents without
    // `<img>` elements, in which case the produced bytes are
    // byte-identical to the pre-Issue-42 emitter (the WASM-parity
    // SHA-256 baseline keys off this invariant).
    // Issue 447 — carry the conformance target straight through. Unlike
    // the colour profile above there is no mapping step: the emitter
    // re-exports the very same `ConformanceTarget` the options crate
    // defines, so `RenderOptions` and `EmitOptions` cannot drift. The
    // emitter reads the field as of Issue 448 (XMP identification
    // schema + `/OutputIntents` `/S` subtype), but only the non-default
    // `PdfA2b` arm changes any byte, so the WASM-parity SHA-256 baseline
    // — which renders every fixture on the default `PdfX4` — holds.
    let emit_options = EmitOptions {
        output_intent,
        conformance: options.conformance,
        writing_mode: document_writing_mode,
        ..EmitOptions::default()
    };
    // The external-font handoff table. It keys `fontdb::ID` to the
    // engine's pre-allocated `/Type0` Ref + GID-remap for each face
    // shared between the engine's HTML side and svg2pdf's SVG `<text>`
    // side. Empty tables (no SVG carrier, or SVG
    // with no shared face) take the plain `to_chunk` path inside the SVG
    // emit, so non-SVG-text documents are unaffected by it.
    let external_fonts_table: std::collections::BTreeMap<
        fontdb::ID,
        crate::svg_emit::emit::ExternalFontEntry,
    > = {
        let has_svg = arena
            .images
            .iter()
            .any(|img| matches!(img.decoded, crate::image::DecodedImage::Svg(_)));
        if has_svg {
            let fontdb = font_cache.to_fontdb();
            let font_refs_so_far: Vec<crate::pdf::refs::FontRefs> = {
                // We don't have a `PageRefs` here yet; emit pass
                // allocates one. But Issue 264's handoff only needs
                // the `type0` ref for each face — which is
                // deterministic from the same allocator the emit
                // pass uses internally. We replicate the allocation
                // order here to compute the same Refs the emit pass
                // will use; this mirrors the `PageRefs::allocate_*`
                // re-walk pattern in `pdf::refs`.
                let page_count = document.pages.len().max(1);
                let font_count = fonts_used.len();
                let mut next: i32 = 1;
                next += 1; // catalog
                next += 1; // page_tree
                next += 2 * page_count as i32; // (page, contents)
                next += 1; // info
                next += 1; // metadata
                next += 1; // icc_stream
                let mut refs: Vec<crate::pdf::refs::FontRefs> = Vec::with_capacity(font_count);
                for _ in 0..font_count {
                    refs.push(crate::pdf::refs::FontRefs {
                        type0: pdf_writer::Ref::new(next),
                        cid: pdf_writer::Ref::new(next + 1),
                        descriptor: pdf_writer::Ref::new(next + 2),
                        font_file: pdf_writer::Ref::new(next + 3),
                        cid_to_gid: pdf_writer::Ref::new(next + 4),
                        to_unicode: pdf_writer::Ref::new(next + 5),
                        cid_set: pdf_writer::Ref::new(next + 6),
                    });
                    next += 7;
                }
                // Issue 430 — the replication above must stay in
                // lockstep with `PageRefs::allocate`'s numbering
                // (same preamble object count, same per-font stride +
                // field order). A reorder in either site would desync
                // the SVG handoff's `type0` refs from the refs the
                // emit pass actually writes; verify against the real
                // allocator in debug builds. The emit pass also
                // allocates shadow/image/... tiers, but those all land
                // AFTER the font block, so the zero-extras call
                // reproduces the font numbering exactly.
                #[cfg(debug_assertions)]
                {
                    let canonical =
                        crate::pdf::refs::PageRefs::allocate(&crate::pdf::refs::RefCounts {
                            pages: page_count,
                            fonts: font_count,
                            ..Default::default()
                        });
                    debug_assert_eq!(
                        refs, canonical.fonts,
                        "pipeline FontRefs replication desynced from PageRefs::allocate"
                    );
                }
                refs
            };
            crate::svg_emit::font_dedup::build_external_fonts_for_svg(
                &fontdb,
                &fonts_used,
                &font_refs_so_far,
                &subsets,
            )
        } else {
            std::collections::BTreeMap::new()
        }
    };
    let bytes = crate::pdf::emit::emit(
        &document,
        &fonts_used,
        &content_streams,
        &subsets,
        &combined_codepoints,
        &crate::pdf::emit::EmitResources {
            shadow_images: &shadow_images_per_page,
            images: &arena.images,
            overprint_pools: &overprint_pools_per_page,
            icc_pool: &arena.icc_pool,
            blend_groups: &blend_groups_per_page,
            // The SVG splice resolves `fill="spot-color(...)"` inside SVG
            // payloads against the document's `@spot-color` inks.
            spot_registry: Some(&spot_registry),
            svg_external_fonts: Some(&external_fonts_table),
        },
        &emit_options,
    )?;

    // Issue 118 — optional `/ObjStm` post-process pass. The pass only
    // runs when both the `compressed-objstm` Cargo feature is on AND
    // the caller opted in via `RenderOptions::compress_objstm`. The
    // double gate is load-bearing:
    //
    //   * Feature off (default for `cargo test`, `cargo build`,
    //     and the WASM build) → the entire branch is removed at
    //     compile time, so lopdf is not in the dep graph at all.
    //   * Feature on but `compress_objstm = false` (the default
    //     even when the feature is compiled in) → the produced
    //     bytes are byte-identical to the pre-Issue-118 emit path,
    //     preserving the WASM-parity SHA-256 baseline.
    //
    // The pass is identity-on-failure: see
    // [`crate::pdf::rebuild_with_objstm`] for the contract.
    #[cfg(feature = "compressed-objstm")]
    let bytes = if options.compress_objstm {
        crate::pdf::rebuild_with_objstm(bytes)
    } else {
        bytes
    };

    check_time(&started, options)?;

    // Issue 104 — engine-side self-preflight pass; Issue 449 made its
    // rule table conformance-aware. At `PreflightLevel::None` (the
    // default) the entire branch is short-circuited so the produced
    // bytes stay byte-identical to the pre-Issue-104 emit path — the
    // WASM-parity baseline keys off this invariant. The pass is pure
    // observation under every level: it reads `bytes`, never rewrites
    // them.
    let report: crate::pdf::PreflightReport = match options.preflight {
        crate::pdf::PreflightLevel::None => crate::pdf::PreflightReport::default(),
        crate::pdf::PreflightLevel::Warn | crate::pdf::PreflightLevel::Fail => {
            let geometry: Vec<crate::pdf::PreflightPageGeometry> = document
                .pages
                .iter()
                .map(crate::pdf::emit::page_geometry)
                .collect();
            // Issue 449 — the rule table is conformance-keyed. The
            // target passed here MUST be the one the emit pass above
            // actually wrote (`options.conformance`), or the pass
            // validates the bytes against the other standard's
            // mutually-exclusive `/OutputIntents` subtype and XMP
            // identification schema and reports failures on a correct
            // file.
            let r = crate::pdf::run_preflight_with_conformance(
                &bytes,
                &geometry,
                output_intent,
                options.conformance,
            );
            if matches!(options.preflight, crate::pdf::PreflightLevel::Warn)
                && !r.failed_rules.is_empty()
            {
                diagnostics.push(preflight_findings_diagnostic(
                    &r,
                    options.conformance,
                    &bundle,
                ));
            }
            if matches!(options.preflight, crate::pdf::PreflightLevel::Fail)
                && !r.failed_rules.is_empty()
            {
                return Err(RenderError::Preflight(r.to_json()));
            }
            r
        }
    };

    Ok((bytes, report))
}

/// The PDF OutputIntent a [`crate::options::ColorProfile`] selects.
fn output_intent_for(profile: crate::options::ColorProfile) -> crate::pdf::emit::OutputIntent {
    match profile {
        crate::options::ColorProfile::SrgbOnly => crate::pdf::emit::OutputIntent::Srgb,
        crate::options::ColorProfile::Fogra39 => crate::pdf::emit::OutputIntent::Fogra39,
        crate::options::ColorProfile::SwopV2 => crate::pdf::emit::OutputIntent::SwopV2,
    }
}

/// Issue 123 + Issue 378 — capture the document-root (`<body>`) cascaded
/// inherited font/colour values for the margin-box emit fallback.
///
/// Per css-page-3 §7.2 a margin box inherits inherited properties from
/// the ROOT element. Issue 123 threaded `color`; Issue 378 widens this
/// to the full inherited font set (`font-family`, `font-size`,
/// `font-weight`, `font-style`, `letter-spacing`) so folios / running
/// heads render in the book face at the book size by default. A margin
/// box's own `color` / `font-size` / `font-family` declaration still
/// wins downstream in [`crate::page::margin_box::resolve_one`].
///
/// Documents with no `<body>` element (fragment-only inputs) or whose
/// `<body>` carries no explicit font declarations fall back to
/// [`BodyFontDefaults::default`] — the UA defaults (bundled face, 12pt,
/// weight 400, normal, no tracking, sRGB black). That keeps the
/// WASM-parity baseline + every default-body golden byte-identical:
/// a `<body>` with no font cascade resolves to exactly those values.
fn body_font_defaults_from(
    document: &crate::dom::Document,
    style_map: &crate::style::computed::tree::StyleMap,
) -> crate::page::margin_box::BodyFontDefaults {
    document
        .nodes()
        .iter()
        .enumerate()
        .find_map(|(i, n)| match &n.kind {
            crate::dom::NodeKind::Element { local_name, .. } if &**local_name == "body" => {
                style_map.get(&crate::dom::NodeId(i as u32))
            }
            _ => None,
        })
        .map_or_else(crate::page::margin_box::BodyFontDefaults::default, |s| {
            crate::page::margin_box::BodyFontDefaults {
                color: s.color.clone(),
                font_size_pt: s.font_size,
                font_family: (*s.font_family).clone(),
                font_weight: s.font_weight,
                font_style: s.font_style,
                letter_spacing: s.letter_spacing,
            }
        })
}

/// Issue 104 / Issue 454 — translate a non-empty `PreflightLevel::Warn`
/// report into the `W0032 PreflightFindings` diagnostic.
///
/// Pre-454 this was a one-shot `eprintln!` behind an `AtomicBool`: it
/// fired at most once per *process*, was invisible to WASM and server
/// embeddings (which never see the engine's stderr), bypassed the
/// caller's `--locale`, and — because it was not a `Diagnostic` — could
/// not fail a `otisk --strict` build. Same rationale that moved
/// `@color-profile` load failures onto the diagnostic channel in Issue
/// 414. The diagnostic carries the compact rule-id summary a human
/// needs; at `PreflightLevel::Fail` the full report travels as JSON in
/// [`RenderError::Preflight`].
pub(crate) fn preflight_findings_diagnostic(
    report: &crate::pdf::PreflightReport,
    conformance: crate::options::ConformanceTarget,
    bundle: &LocaleBundle,
) -> Diagnostic {
    // Issue 449 — name the profile the rule table ran under; the same
    // failed-rule count means different things under the two targets.
    let profile = match conformance {
        crate::options::ConformanceTarget::PdfX4 => "PDF/X-4",
        crate::options::ConformanceTarget::PdfA2b => "PDF/A-2b",
    };
    let rules = report
        .failed_rules
        .iter()
        .map(|r| format!("{} ({})", r.id, r.detail))
        .collect::<Vec<_>>()
        .join("; ");
    let mut args = BTreeMap::new();
    args.insert("profile".to_owned(), profile.to_owned());
    args.insert("count".to_owned(), report.failed_rules.len().to_string());
    args.insert("rules".to_owned(), rules);
    Diagnostic::from_code(
        DiagCode::PreflightFindings,
        DiagCode::PreflightFindings.default_severity(),
        None,
        args,
        bundle,
    )
}

/// Issue 59 — output bundle from [`prune_unused_faces`]: the pruned
/// per-font slices in `(fonts_used, combined_used,
/// combined_codepoints)` plus the `old_index → new_index` remap the
/// glyph-rewrite pass consumes. Issue 155 widened the tuple to
/// include the per-handle resolved OT variation axes so the PDF emit
/// pass can route through [`crate::pdf::subset::subset_with_axes`]
/// per-(face, axes) pair.
type PrunedFonts = (
    Vec<std::sync::Arc<crate::text::FontFace>>,
    Vec<std::collections::BTreeSet<u16>>,
    Vec<BTreeMap<u16, Vec<u32>>>,
    Vec<std::collections::BTreeMap<[u8; 4], f32>>,
    Vec<Option<u32>>,
);

/// Issue 59 — prune any `fonts_used[i]` whose `combined_used[i]`
/// carries only the seed `.notdef` GID (i.e. no real glyph references
/// it). Returns the dense `(fonts_used, combined_used,
/// combined_codepoints, remap)` where `remap[i] = Some(j)` means the
/// original face at index `i` maps to the post-prune index `j`;
/// `remap[i] = None` means the face was dropped (no glyph referenced
/// it). The remap is always the identity for documents where every
/// interned face is actually used (the pre-Issue-59 invariant).
///
/// **Determinism.** Indices are scanned in source order; the remap is a
/// pure function of `combined_used` cardinality, which is itself a
/// deterministic byproduct of the prior pipeline stages.
///
/// Issue 75 — scan the document-wide computed-style map and return the
/// resolved [`crate::pdf::BlackPolicy`] for the whole render.
///
/// `-gs-print-color-black-policy` is a non-inherited otisk extension
/// declared on the root element (or `@page`) to take effect document-
/// wide. The spec text frames it as a document-level knob; we honour
/// that pragmatically by treating *any* element that declares `rich`
/// as opting the entire document into the rich-black path. This is
/// robust to the property being declared on `:root`, `html`, `body`,
/// or `@page` (all of which produce the same computed value on at
/// least one node of the style map) without requiring the caller to
/// know the exact target.
///
/// Defaults to [`crate::pdf::BlackPolicy::True`] when no element
/// declares a non-default value — the WASM-parity baseline fixtures
/// hit this path and the produced PDF bytes stay byte-identical to
/// the pre-Issue-75 baseline.
fn resolve_document_black_policy(
    style_map: &crate::style::computed::tree::StyleMap,
) -> crate::pdf::BlackPolicy {
    use crate::style::css::property::BlackPolicyValue;
    for style in style_map.values() {
        if matches!(style.print_color_black_policy, BlackPolicyValue::Rich) {
            return crate::pdf::BlackPolicy::Rich;
        }
    }
    crate::pdf::BlackPolicy::True
}

/// Issue 77 — scan the document-wide computed-style map and return the
/// resolved [`crate::style::css::property::OverprintModeValue`] for the
/// whole render.
///
/// `-gs-overprint-mode` is inherited per otisk convention; the
/// property propagates from the root onward. We honour any
/// declaration of `1` (Adobe-compliant nonzero overprint; PDF/X-4
/// recommended) as the document-wide opt-in regardless of which
/// element carries it — this matches the `Page` / `OutputIntent`
/// scope the PDF/X-4 spec describes for `/OPM` (PDF 1.7 §8.6.7).
///
/// Defaults to [`crate::style::css::property::OverprintModeValue::Zero`]
/// when no element declares a non-default value — the WASM-parity
/// baseline fixtures hit this path and the produced PDF bytes stay
/// byte-identical to the pre-Issue-77 baseline.
fn resolve_document_overprint_mode(
    style_map: &crate::style::computed::tree::StyleMap,
) -> crate::style::css::property::OverprintModeValue {
    use crate::style::css::property::OverprintModeValue;
    for style in style_map.values() {
        if matches!(style.overprint_mode, OverprintModeValue::One) {
            return OverprintModeValue::One;
        }
    }
    OverprintModeValue::Zero
}

/// Issue 128 — scan the document-wide computed-style map and return
/// the resolved [`crate::style::css::property::WritingModeValue`] for
/// the whole render. Closes DEVIATIONS 111.A.
///
/// `writing-mode` is inherited per CSS Writing Modes 3 §3.1; the
/// property propagates from the root onward. Phase 6 (Issue 128) only
/// rotates the **page-level** content stream, so we look for any non-
/// default declaration — `body { writing-mode: vertical-rl }` is the
/// canonical authoring pattern. Per-element rotation (the inline /
/// orthogonal-flow case) is deferred to Issue 129 (DEVIATIONS 111.B).
///
/// Resolution rule: the first non-[`WritingModeValue::HorizontalTb`]
/// value encountered while iterating the style map wins. The
/// [`crate::style::computed::tree::StyleMap`] is a `BTreeMap` keyed by
/// `NodeId` (document order), so iteration is deterministic; identical
/// inputs produce identical resolutions.
///
/// Defaults to [`WritingModeValue::HorizontalTb`] when no element
/// declares a non-default value — every WASM-parity fixture except
/// `writing_mode_vertical_rl` hits this branch and the produced PDF
/// bytes stay byte-identical to the pre-Issue-128 emit.
fn resolve_document_writing_mode(
    style_map: &crate::style::computed::tree::StyleMap,
    body_node_id: Option<crate::dom::NodeId>,
) -> crate::style::css::property::WritingModeValue {
    use crate::style::css::property::WritingModeValue;
    // Issue 129 — when the `<body>` element is identifiable, use its
    // computed `writing-mode` as the document-level value. This
    // narrows Issue 128's original "first non-default value found in
    // the style map" rule so that a DESCENDANT element declaring
    // `vertical-rl` (e.g. `<table style="writing-mode: vertical-rl">`
    // inside a `horizontal-tb` body) does NOT flip the entire
    // document into vertical-rl. The descendant case is the load-
    // bearing path for Issue 129's per-subtree rotation; without
    // this narrowing the `writing_mode_nested_vertical_table`
    // fixture would page-rotate the whole document and the surrounding
    // paragraphs would also rotate.
    //
    // Documents with no `<body>` element (fragment-only inputs the
    // engine's HTML parser still happily accepts) fall back to the
    // pre-Issue-129 "first non-default" rule — preserves the
    // existing behaviour for fragment-only callers.
    if let Some(body_id) = body_node_id {
        if let Some(body_style) = style_map.get(&body_id) {
            return body_style.writing_mode;
        }
    }
    for style in style_map.values() {
        if style.writing_mode != WritingModeValue::HorizontalTb {
            return style.writing_mode;
        }
    }
    WritingModeValue::HorizontalTb
}

/// Issue 129 / Issue 413 — build the child→parent map over the box
/// arena rooted at `id`.
///
/// The map drives two consumers inside
/// [`resolve_writing_mode_subtrees`]: the descendant-bbox union into
/// each writing-mode subtree-root bbox, and the shallowest-ancestor-
/// wins candidate filter (a candidate whose ancestor chain contains
/// another candidate is dropped so nested declarations don't double-
/// rotate).
///
/// Issue 413 — the walk descends through **every** child-bearing
/// variant via [`crate::box_tree::tree::Box::children`] (`Block`,
/// `Inline`, `InlineBlock`, `Flex`, `Table`). A previous hand-written
/// match omitted `InlineBlock`, so descendants of any inline-block
/// were absent from the map: their bboxes never joined the subtree
/// union and the ancestor filter could not see ancestry through an
/// inline-block (double rotation). `Box::InlineBlock` is opaque to
/// the *inline collector* (own formatting context) but an ancestry
/// map must traverse it like any container.
pub(crate) fn walk_parent_map(
    arena: &crate::box_tree::tree::BoxArena,
    id: crate::box_tree::tree::BoxId,
    parent: Option<crate::box_tree::tree::BoxId>,
    out: &mut std::collections::BTreeMap<
        crate::box_tree::tree::BoxId,
        crate::box_tree::tree::BoxId,
    >,
) {
    if let Some(p) = parent {
        out.insert(id, p);
    }
    for &c in arena.get(id).children() {
        walk_parent_map(arena, c, Some(id), out);
    }
}

/// Issue 129 — resolve per-page writing-mode subtrees (closes 111.B).
///
/// A "writing-mode subtree" is an element whose computed `writing-mode`
/// differs from its parent element's effective writing-mode. The PDF
/// content-stream builder uses the resulting bbox + mode tuples to
/// wrap each subtree's painted content in a local
/// `q <local CTM> cm ... Q` rotation envelope (see
/// [`crate::pdf::content::build_content_stream`]
/// for the per-mode CTM math).
///
/// Returns a `Vec<Vec<WritingModeSubtree>>` of length
/// `document.pages.len()`. Each per-page vec is empty when no subtree
/// root lands on that page, which is the case for every WASM-parity
/// fixture: the resulting content-stream emit forwards to the
/// blend-group-aware builder and produces byte-identical bytes to the
/// pre-Issue-129 baseline (the 52-fixture SHA-256 baseline keys off
/// this invariant).
///
/// ## Resolution algorithm
///
/// 1. Walk `style_map` in `NodeId` order (document order). For each
///    element node, look up its parent's computed style. When the
///    element's computed `writing_mode` differs from its parent's,
///    AND is one of the vertical variants, AND the element is the
///    SHALLOWEST such ancestor (i.e. no nearer ancestor has already
///    been claimed as a subtree root), record `(node_id, mode)`.
///    The shallowest-ancestor rule prevents nested subtrees from
///    double-rotating their content; Issue 129's scope only covers
///    the outermost-subtree-wins case (matches CSS-cascade
///    expectation, see partition-aware builder's docstring).
/// 2. Map each captured `NodeId` to its originating `BoxId` by
///    scanning `arena.boxes` for the first box whose `dom_node()`
///    returns the captured id. Boxes that never made it into the
///    arena (e.g. `display: none` resolved after capture) are
///    skipped silently — the subtree paints nothing and the
///    rotation envelope is omitted.
/// 3. Run a one-shot layout pass over `arena` at the configured
///    content width to obtain each subtree root's engine-space
///    bbox. This re-uses the same `layout` entry point the page
///    assembler calls internally; the cost is one taffy pass per
///    render, paid only when `style_map` actually carries a
///    per-element writing-mode declaration.
/// 4. Translate each box's content-area-relative bbox into
///    page-relative coords by adding the page's left/top margins,
///    then assign it to the page whose flow range covers the
///    bbox's vertical span. For single-page documents (the
///    Issue 129 fixture path) every subtree lands on page 0; for
///    multi-page documents the bbox is clamped to the first page
///    it intersects (Issue 129 narrowly defers cross-page
///    writing-mode rotation; a subtree that spans a page break
///    rotates only its first-page slice and the remainder paints
///    horizontally — recorded as a deviation).
///
/// **Determinism.** The walk is `NodeId`-keyed (document order)
/// and every input is itself deterministic; the produced
/// `Vec<Vec<WritingModeSubtree>>` is byte-stable across runs.
#[allow(clippy::too_many_arguments)]
fn resolve_writing_mode_subtrees(
    style_map: &crate::style::computed::tree::StyleMap,
    arena: &crate::box_tree::tree::BoxArena,
    document: &crate::page::Document,
    margin_left_pt: f32,
    margin_top_pt: f32,
    content_width_pt: f32,
    body_node_id: Option<crate::dom::NodeId>,
    font_provider: &dyn crate::layout::inline::FontProvider,
) -> Vec<Vec<crate::pdf::content::WritingModeSubtree>> {
    use crate::dom::NodeId;
    use crate::style::css::property::WritingModeValue;

    let mut per_page: Vec<Vec<crate::pdf::content::WritingModeSubtree>> =
        (0..document.pages.len()).map(|_| Vec::new()).collect();

    // Fast path: no element in the style map declares a non-default
    // writing-mode. Every WASM-parity fixture except
    // `writing_mode_vertical_rl` hits this branch; the produced
    // `per_page` vec stays empty and the content-stream emit path
    // is byte-identical to the pre-Issue-129 baseline.
    let any_vertical = style_map
        .values()
        .any(|s| s.writing_mode != WritingModeValue::HorizontalTb);
    if !any_vertical {
        return per_page;
    }

    // ---- Step 1. Walk style_map for "subtree root" candidates —
    //              nodes whose parent's writing-mode differs.
    //
    // The DOM tree relation isn't in `style_map`; we re-derive it
    // by reading each node's parent from the `style_map` keys (the
    // map only holds elements that the cascade matched, but for
    // determining "differs from parent" we need the DOM parent).
    // The `style_map` is built by the cascade for every element in
    // the DOM, so we can iterate `style_map` keys and find each
    // node's parent by scanning the original DOM via the same
    // facilities — but the DOM isn't threaded here. Pragmatic
    // narrowing: detect "subtree root" by comparing the node's
    // own writing-mode against the document-level writing-mode
    // (which Issue 128 already resolves above). This catches the
    // load-bearing case `body { writing-mode: horizontal-tb } /
    // table { writing-mode: vertical-rl }` — the table's
    // writing-mode differs from the document's, so it is captured
    // as a subtree root. The corner case of nested
    // writing-mode declarations on different sub-elements within
    // a `vertical-rl` document is recorded as a deviation
    // (Issue 129 narrow scope).
    let document_mode = resolve_document_writing_mode(style_map, body_node_id);
    let mut candidate_nodes: Vec<(NodeId, WritingModeValue)> = Vec::new();
    for (node_id, style) in style_map {
        let m = style.writing_mode;
        if m != document_mode && m.is_vertical() {
            candidate_nodes.push((*node_id, m));
        }
    }
    if candidate_nodes.is_empty() {
        return per_page;
    }

    // ---- Step 2. Map captured `NodeId`s to their originating
    //              `BoxId`s. The arena is iterated in box-id order
    //              (= document order); the FIRST box whose
    //              `dom_node()` matches a captured `NodeId` is the
    //              subtree root. Subsequent boxes carrying the same
    //              `dom_node` (e.g. continuation boxes) are
    //              ignored — the first one carries the bbox.
    let mut node_to_box: std::collections::BTreeMap<NodeId, crate::box_tree::tree::BoxId> =
        std::collections::BTreeMap::new();
    for (i, b) in arena.boxes.iter().enumerate() {
        if let Some(nid) = b.dom_node() {
            node_to_box
                .entry(nid)
                .or_insert(crate::box_tree::tree::BoxId(i as u32));
        }
    }

    // Filter the candidate set down to those whose boxes actually
    // exist in the arena AND whose ancestor isn't ALSO a captured
    // root (shallowest-ancestor wins — see fn docstring).
    let captured_set: std::collections::BTreeSet<NodeId> =
        candidate_nodes.iter().map(|(n, _)| *n).collect();
    let _ = captured_set; // ancestor de-dup deferred to Issue 129's
                          // narrow scope: the test fixture has a
                          // single subtree root so the dedup is a
                          // no-op there. See fn docstring.

    let mut all_candidate_bids: Vec<(crate::box_tree::tree::BoxId, WritingModeValue)> = Vec::new();
    for (nid, mode) in &candidate_nodes {
        if let Some(bid) = node_to_box.get(nid) {
            all_candidate_bids.push((*bid, *mode));
        }
    }
    if all_candidate_bids.is_empty() {
        return per_page;
    }
    let candidate_bid_set: std::collections::BTreeSet<crate::box_tree::tree::BoxId> =
        all_candidate_bids.iter().map(|(b, _)| *b).collect();

    // ---- Step 3. Run a one-shot layout (with the table pre-pass)
    //              to harvest engine-space bboxes for every subtree
    //              root. Tables route through
    //              [`crate::layout::table::compute_table_layouts`]
    //              and the resulting `table_sizes` map is threaded
    //              into [`crate::layout::block::layout_with_table_sizes`]
    //              so the wrapper box gets a real (non-zero) bbox.
    //              Without the pre-pass, the wrapper's rect would
    //              collapse to `(w=0, h=0)` and the spatial partition
    //              would route NO fragments into the subtree bucket.
    let mut measurer = crate::layout::inline::EngineInlineMeasurer::new(arena, font_provider);
    let table_layouts: Vec<crate::layout::table::TableLayout> =
        crate::layout::table::compute_table_layouts(arena, content_width_pt, &mut measurer);
    let mut table_sizes: std::collections::BTreeMap<crate::box_tree::tree::BoxId, (f32, f32)> =
        std::collections::BTreeMap::new();
    for tl in &table_layouts {
        table_sizes.insert(tl.wrapper, (tl.width, tl.height));
    }
    let layout_tree = crate::layout::block::layout_with_table_sizes(
        arena,
        content_width_pt,
        &table_sizes,
        &mut measurer,
    );

    // ---- Step 4. Translate each bbox into page-relative coords
    //              and assign to a page. Multi-page handling is
    //              narrow: clamp to the first page the bbox
    //              vertically intersects. Single-page docs (the
    //              Issue 129 fixture path) collapse to page 0.
    let page_h = document
        .pages
        .first()
        .map(|p| p.size.height())
        .unwrap_or(0.0);
    let content_h_per_page = page_h
        - document
            .pages
            .first()
            .map(|p| p.margins.top + p.margins.bottom)
            .unwrap_or(0.0);
    // Build a child→parent map over the arena so descendant
    // bboxes can be unioned into the subtree-root bbox below
    // AND so descendant candidates can be filtered out (the
    // shallowest-ancestor-wins rule documented in the fn header).
    let mut parent_of: std::collections::BTreeMap<
        crate::box_tree::tree::BoxId,
        crate::box_tree::tree::BoxId,
    > = std::collections::BTreeMap::new();
    walk_parent_map(arena, arena.root, None, &mut parent_of);

    // Filter: keep only candidate BoxIds whose ancestor chain does
    // NOT contain another candidate. This implements the
    // shallowest-ancestor-wins rule — the table is captured, the
    // inheriting cells / rows are not.
    let subtree_roots: Vec<(crate::box_tree::tree::BoxId, WritingModeValue)> = all_candidate_bids
        .iter()
        .copied()
        .filter(|(bid, _)| {
            let mut cursor = *bid;
            while let Some(p) = parent_of.get(&cursor).copied() {
                if candidate_bid_set.contains(&p) {
                    return false; // an ancestor is also a candidate
                }
                cursor = p;
            }
            true
        })
        .collect();
    if subtree_roots.is_empty() {
        return per_page;
    }

    // Issue 152 — wrapper-id → TableLayout index, so the subtree
    // loop can recover each table wrapper's un-rotated horizontal-tb
    // extent (= `local_width` × `local_height`). The CTM math uses
    // the ROTATED extent (= `width` × `height` after the
    // `axis_swapped` swap inside `try_layout_table`); the partition
    // test uses the un-rotated extent. See `WritingModeSubtree::unrot_w`
    // for the field contract.
    let wrapper_to_layout_idx: std::collections::BTreeMap<crate::box_tree::tree::BoxId, usize> =
        table_layouts
            .iter()
            .enumerate()
            .map(|(i, tl)| (tl.wrapper, i))
            .collect();

    for (bid, mode) in subtree_roots {
        // Find the subtree root's bbox + union with every
        // descendant box's bbox so the visual bounding box covers
        // all painted fragments (the layout-tree's table-wrapper
        // height under-counts in some cases because the wrapper's
        // own size doesn't include cell-content height — the
        // cell rects are tracked separately by the table pre-pass).
        let mut union_rect = match layout_tree.boxes.get(&bid).copied() {
            Some(r) => r,
            None => continue,
        };
        // Walk every laid-out box and merge if it is a descendant
        // of `bid` (via the parent_of map walk). The layout_tree
        // rects are content-area relative and y-down, so unioning
        // is straightforward bbox arithmetic.
        for (other_id, other_rect) in &layout_tree.boxes {
            if *other_id == bid {
                continue;
            }
            // Walk up `other_id`'s ancestor chain looking for bid.
            let mut cursor = *other_id;
            let mut is_descendant = false;
            while let Some(p) = parent_of.get(&cursor).copied() {
                if p == bid {
                    is_descendant = true;
                    break;
                }
                cursor = p;
            }
            if is_descendant {
                let x0 = union_rect.x.min(other_rect.x);
                let y0 = union_rect.y.min(other_rect.y);
                let x1 = (union_rect.x + union_rect.w).max(other_rect.x + other_rect.w);
                let y1 = (union_rect.y + union_rect.h).max(other_rect.y + other_rect.h);
                union_rect = crate::layout::block::Rect {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                };
            }
        }
        let rect = union_rect;
        // Engine y-down, content-area-relative → page-relative:
        // add the left/top margins.
        let page_x = rect.x + margin_left_pt;
        let page_y = rect.y + margin_top_pt;
        // Page index — clamp to first intersecting page.
        let page_idx = if content_h_per_page > 0.0 {
            ((rect.y / content_h_per_page).floor() as usize)
                .min(document.pages.len().saturating_sub(1))
        } else {
            0
        };
        // Issue 152 — recover the un-rotated horizontal-tb extent
        // for the partition test. When this subtree root is a table
        // wrapper whose layout-side axis swap fired (= `axis_swapped`
        // is true), the cell fragments emit at engine positions in
        // the LOCAL frame (`local_width` × `local_height`), which
        // can exceed the rotated extent (`width` × `height`)
        // horizontally OR vertically. Pass the local extent to
        // `WritingModeSubtree` so the fragment partition (in
        // `partition_fragments_by_subtree`) claims every cell rather
        // than only the cells that fit inside the rotated bbox.
        //
        // Subtrees whose root is NOT a table wrapper (or that didn't
        // swap axes) leave `unrot_*` at `0.0`, which signals the
        // partition to fall back to `(w, h)` byte-identically with
        // the pre-Issue-152 path.
        let (unrot_w, unrot_h) = if let Some(idx) = wrapper_to_layout_idx.get(&bid).copied() {
            let tl = &table_layouts[idx];
            if tl.axis_swapped {
                (tl.local_width, tl.local_height)
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        if let Some(slot) = per_page.get_mut(page_idx) {
            slot.push(crate::pdf::content::WritingModeSubtree {
                x: page_x,
                y: page_y,
                w: rect.w,
                h: rect.h,
                mode,
                unrot_w,
                unrot_h,
            });
        }
    }

    per_page
}

/// The three input vectors are moved into the function so the prune
/// builds out fresh vectors of the same shape — callers always pass
/// by value (the source bindings are dropped) so the heap allocation
/// the parameters carry is reused inside.
#[allow(clippy::needless_pass_by_value)] // The parameters are consumed via element-clone; pass-by-value pins the move at the call site.
fn prune_unused_faces(
    raw_fonts_used: Vec<std::sync::Arc<crate::text::FontFace>>,
    raw_combined_used: Vec<std::collections::BTreeSet<u16>>,
    raw_combined_codepoints: Vec<BTreeMap<u16, Vec<u32>>>,
    raw_axes_used: Vec<std::collections::BTreeMap<[u8; 4], f32>>,
) -> PrunedFonts {
    let n = raw_fonts_used.len();
    let mut remap: Vec<Option<u32>> = Vec::with_capacity(n);
    let mut fonts_used: Vec<std::sync::Arc<crate::text::FontFace>> = Vec::with_capacity(n);
    let mut combined_used: Vec<std::collections::BTreeSet<u16>> = Vec::with_capacity(n);
    let mut combined_codepoints: Vec<BTreeMap<u16, Vec<u32>>> = Vec::with_capacity(n);
    let mut axes_used: Vec<std::collections::BTreeMap<[u8; 4], f32>> = Vec::with_capacity(n);
    let empty_axes: std::collections::BTreeMap<[u8; 4], f32> = std::collections::BTreeMap::new();
    for (idx, (face, used_set)) in raw_fonts_used
        .iter()
        .zip(raw_combined_used.iter())
        .enumerate()
    {
        // Used iff the set has at least one GID other than 0 (the
        // `.notdef` seed every empty set carries).
        let has_real_glyph = used_set.iter().any(|&g| g != 0);
        if has_real_glyph {
            let new_idx = fonts_used.len() as u32;
            remap.push(Some(new_idx));
            fonts_used.push(face.clone());
            combined_used.push(used_set.clone());
            combined_codepoints.push(raw_combined_codepoints[idx].clone());
            axes_used.push(
                raw_axes_used
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| empty_axes.clone()),
            );
        } else {
            remap.push(None);
        }
    }
    // Defensive — every PDF emits at least one font dict, otherwise
    // the page resource dictionary is empty and downstream readers
    // misbehave. If pruning collapsed the list to zero faces (a
    // glyph-free document), preserve the first raw face so the
    // emitter still has a `/F0` resource. This case isn't reachable
    // for the seed corpus (every page renders at least the default
    // face's `.notdef` for empty paragraphs), but the safety net
    // costs us nothing and aligns the post-prune shape with the
    // pre-Issue-59 invariant.
    if fonts_used.is_empty() && !raw_fonts_used.is_empty() {
        fonts_used.push(raw_fonts_used[0].clone());
        combined_used.push(raw_combined_used[0].clone());
        combined_codepoints.push(raw_combined_codepoints[0].clone());
        axes_used.push(raw_axes_used.first().cloned().unwrap_or(empty_axes));
        // The remap should now point every dropped index at slot 0
        // since the only-face survivor *is* slot 0 — but a glyph-free
        // document has no glyphs to remap anyway.
        remap.fill(Some(0));
    }
    (
        fonts_used,
        combined_used,
        combined_codepoints,
        axes_used,
        remap,
    )
}

/// Issue 59 — rewrite every page fragment's `font_handle` via `remap`.
///
/// The remap is the inverse of [`prune_unused_faces`]'s output:
/// `remap[old_idx] = Some(new_idx)` means a glyph with
/// `font_handle.0 == old_idx` becomes `FontHandle(new_idx)`. Indices
/// with `None` should never appear on a glyph (we only filter faces
/// with no glyph references), but the defensive arm collapses them to
/// `0` (the always-present default-fallback slot).
fn apply_handle_remap(document: &mut crate::page::Document, remap: &[Option<u32>]) {
    use crate::layout::inline::FontHandle;
    use crate::page::fragment::Fragment;
    let is_identity = remap
        .iter()
        .enumerate()
        .all(|(i, slot)| *slot == Some(i as u32));
    if is_identity {
        // Hot path — no glyph rewrite needed. ASCII paragraphs with
        // a single face hit this branch (after pruning collapsed the
        // multi-face interning down to the one used face).
        return;
    }
    for page in &mut document.pages {
        for fragment in &mut page.fragments {
            if let Fragment::Glyph(g) = fragment {
                let old = g.glyph.font_handle.0 as usize;
                let new = remap.get(old).copied().flatten().unwrap_or(0);
                g.glyph.font_handle = FontHandle(new);
            }
        }
    }
}

/// Issue 297 — layout artefacts the raster preview backend
/// (`crate::page::raster`) needs to paint a page: the assembled
/// [`crate::page::Document`] (post page-counter substitution + font-
/// handle remap so glyph `font_handle`s index into `fonts_used`), the
/// pruned `fonts_used` slice, the box-tree image registry, and the ICC
/// profile registry used to collapse CMYK/spot to the sRGB preview
/// colour.
///
/// The diagnostics this build raised do **not** live here: Issue 480
/// hoisted them into the `diagnostics: &mut Vec<Diagnostic>` accumulator
/// [`build_raster_artifacts_into`] writes through, for the same reason
/// Issue 477 hoisted the PDF path's — a field on the success type is
/// unreadable from the error arm. The list is unchanged: the **same**
/// front-end diagnostics the PDF render path
/// ([`render_into`]) surfaces: the stage-3 font-load errors
/// plus every code [`build_layout_artifacts`] appends (unknown
/// properties, malformed `@page` declarations, Issue-414
/// `@color-profile` load failures, image/SVG errors, page-overflow
/// warnings, dangling `target-counter` ids). The extract refactor that
/// introduced the shared front-end deliberately preserved a drift here —
/// the raster path passed a throwaway vec to `build_layout_artifacts`
/// and dropped it unread, plus discarded the stage-3 `font_errors` — so
/// font-load and colour-profile failures the print path reported were
/// silently swallowed by the preview path. Issue 297 closed that drift:
/// a given document yields the same diagnostic codes from both paths.
/// The diagnostics are pure reads over the document/stylesheet, so
/// collecting them cannot perturb the returned geometry — every in-budget
/// preview remains byte-identical to the pre-fix output.
///
/// Gated behind the `raster-preview` Cargo feature so the default build
/// (and the `wasm_parity` SHA-256 baselines) never compile it.
#[cfg(feature = "raster-preview")]
pub(crate) struct RasterArtifacts {
    pub document: crate::page::Document,
    pub fonts_used: Vec<std::sync::Arc<crate::text::FontFace>>,
    pub arena: crate::box_tree::tree::BoxArena,
    pub icc_registry: crate::color::IccProfileRegistry,
    /// How deep the document's elements nest. Painting recurses once per
    /// nested transparency group, and only an element opens one.
    pub dom_depth: usize,
}

/// Issue 297 — run the layout half of the pipeline and return the
/// [`RasterArtifacts`] the raster preview backend paints, **without**
/// the PDF emit pass. Mirrors the prefix of [`render_into`]
/// up to (and including) the font-handle remap so the artefacts are
/// identical to what the PDF emitter would consume — guaranteeing the
/// preview matches print geometry.
///
/// Issue 480 — the diagnostics go into the **caller-owned** `diagnostics`
/// accumulator rather than into the returned struct, which is the whole
/// change: the `?` sites below (the wall-clock check, the DOM-limit guard,
/// the shared layout front-end) used to take a local vec down with them, so
/// a raster render that failed reported nothing it had already seen. The vec
/// now lives one frame *above* every frame that can fail, exactly as Issue
/// 477 arranged for the PDF path. No `?` site changed; none had to.
///
/// # Errors
///
/// Returns [`RenderError`] for the same fatal failures as
/// [`render`] (parse / layout / font / resource-limit). Because the
/// shared [`build_layout_artifacts`] front-end (and the DOM-limit /
/// stage-boundary guards around it) is the *same* one the PDF path runs,
/// every fatal condition trips identically on both paths — the raster
/// caller inherits print's `RenderError` variants for free.
///
/// `diagnostics` receives the same non-fatal front-end diagnostics the PDF
/// render path reports (see the [`RasterArtifacts`] docs), on the success
/// arm **and** on the error arm; the raster preview no longer swallows
/// font-load / colour-profile failures, nor loses them when it fails.
#[cfg(feature = "raster-preview")]
pub(crate) fn build_raster_artifacts_into(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<RasterArtifacts, RenderError> {
    run_front_end(
        html,
        css,
        options,
        resolver,
        diagnostics,
        None,
        |artifacts, font_provider, _bundle, _diagnostics| {
            let LayoutArtifacts {
                mut document,
                arena,
                icc_registry,
                dom_depth,
                ..
            } = artifacts;

            // Prune unused faces + remap font handles so glyph `font_handle`s
            // index into the returned `fonts_used` slice — the same invariant
            // the PDF emit path relies on.
            let raw_fonts_used = font_provider.fonts_used();
            let raw_axes_used = font_provider.axes_used();
            let mut raw_combined_used: Vec<std::collections::BTreeSet<u16>> = (0..raw_fonts_used
                .len())
                .map(|_| {
                    let mut s = std::collections::BTreeSet::new();
                    s.insert(0u16);
                    s
                })
                .collect();
            let mut raw_combined_codepoints: Vec<BTreeMap<u16, Vec<u32>>> =
                (0..raw_fonts_used.len()).map(|_| BTreeMap::new()).collect();
            for page in &document.pages {
                let coll = collect_used_glyphs(page, &raw_fonts_used);
                for (i, set) in coll.used.iter().enumerate() {
                    if let Some(out) = raw_combined_used.get_mut(i) {
                        out.extend(set.iter().copied());
                    }
                }
                for (i, map) in coll.codepoints.iter().enumerate() {
                    if let Some(out) = raw_combined_codepoints.get_mut(i) {
                        for (gid, cp) in map {
                            out.entry(*gid).or_insert_with(|| cp.clone());
                        }
                    }
                }
            }
            let (fonts_used, _combined_used, _combined_codepoints, _axes_used, handle_remap) =
                prune_unused_faces(
                    raw_fonts_used,
                    raw_combined_used,
                    raw_combined_codepoints,
                    raw_axes_used,
                );
            apply_handle_remap(&mut document, &handle_remap);

            Ok(RasterArtifacts {
                document,
                fonts_used,
                arena,
                icc_registry,
                dom_depth,
            })
        },
    )
}

/// GH #174. The layout report runs the shared front-end with a probe on the
/// requested ids, then resolves the probe against the finished pages. No
/// PDF is written.
///
/// # Errors
///
/// [`RenderError::ResourceLimit`] for a query over
/// [`crate::LayoutQuery::MAX_IDS`], and otherwise the fatal failures of a
/// PDF render up to layout (parse, fonts, resource limits).
pub(crate) fn build_layout_report(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    query: &crate::LayoutQuery,
) -> Result<crate::LayoutReport, crate::FailedRender> {
    // The diagnostics live one frame above every frame that can fail, so a
    // refused report keeps what it had raised (as the PDF path does).
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    match build_layout_report_into(html, css, options, resolver, query, &mut diagnostics) {
        Ok(mut report) => {
            report.diagnostics = diagnostics;
            Ok(report)
        }
        Err(error) => Err(crate::FailedRender { error, diagnostics }),
    }
}

/// [`build_layout_report`] writing its diagnostics into a caller-owned
/// accumulator; the returned report's `diagnostics` is left empty.
fn build_layout_report_into(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    query: &crate::LayoutQuery,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<crate::LayoutReport, RenderError> {
    use crate::layout_report::{ElementLayout, ElementStatus, LayoutReport, ReportPage};
    use crate::page::layout_probe::LayoutReason;
    if query.ids.len() > crate::LayoutQuery::MAX_IDS {
        return Err(RenderError::LayoutReportTooLarge(format!(
            "layout query names {} ids, more than the {} allowed",
            query.ids.len(),
            crate::LayoutQuery::MAX_IDS
        )));
    }
    let (pages, elements) = run_front_end(
        html,
        css,
        options,
        resolver,
        diagnostics,
        Some(&query.ids),
        |artifacts, font_provider, bundle, diagnostics| {
            // The PDF path reports exhausted font fallback after layout;
            // so does the report, so both carry the same codes.
            collect_fallback_exhausted_diagnostics(
                &artifacts.document.pages,
                &font_provider.fonts_used(),
                diagnostics,
                bundle,
            );
            let document = &artifacts.document;
            let arena = &artifacts.arena;
            let Some(capture) = artifacts.report.as_ref() else {
                return Ok((Vec::new(), Vec::new()));
            };
            let Some(measured) =
                capture
                    .probe
                    .resolve(arena, document, crate::LayoutQuery::MAX_REPORTED_LINES)
            else {
                return Err(RenderError::LayoutReportTooLarge(format!(
                    "layout report would list more than {} lines; ask for fewer nested ids",
                    crate::LayoutQuery::MAX_REPORTED_LINES
                )));
            };
            let id_of: BTreeMap<crate::box_tree::BoxId, &str> = capture
                .boxes
                .iter()
                .map(|(id, &b)| (b, id.as_str()))
                .collect();
            let pages = document
                .pages
                .iter()
                .map(|p| ReportPage {
                    width: p.size.width(),
                    height: p.size.height(),
                })
                .collect();
            let elements = query
                .ids
                .iter()
                .map(|id| {
                    let Some(&box_id) = capture.boxes.get(id) else {
                        return match capture.unboxed.get(id) {
                            Some(Unboxed::DisplayNone) => ElementLayout::unmeasured(
                                id.clone(),
                                ElementStatus::NotRendered,
                                Vec::new(),
                            ),
                            Some(Unboxed::MovedOutOfFlow) => ElementLayout::unmeasured(
                                id.clone(),
                                ElementStatus::Unsupported,
                                vec![LayoutReason::MovedOutOfFlow],
                            ),
                            Some(Unboxed::NoBox) => ElementLayout::unmeasured(
                                id.clone(),
                                ElementStatus::Unsupported,
                                vec![LayoutReason::NoBox],
                            ),
                            None => ElementLayout::unmeasured(
                                id.clone(),
                                ElementStatus::NotFound,
                                Vec::new(),
                            ),
                        };
                    };
                    let Some(m) = measured.get(&box_id) else {
                        return ElementLayout::unmeasured(
                            id.clone(),
                            ElementStatus::Unsupported,
                            vec![capture.probe.unplaced_reason(arena, box_id)],
                        );
                    };
                    ElementLayout {
                        id: id.clone(),
                        status: if m.reasons.is_empty() {
                            ElementStatus::Complete
                        } else {
                            ElementStatus::Partial
                        },
                        reasons: m.reasons.clone(),
                        parent: m
                            .parent
                            .and_then(|p| id_of.get(&p))
                            .map(|p| (*p).to_owned()),
                        fragments: m.fragments.clone(),
                        lines: m.lines.clone(),
                        overflow: m.overflow,
                        clipped: m.clipped,
                        truncated: m.truncated,
                    }
                })
                .collect();
            Ok((pages, elements))
        },
    )?;
    Ok(LayoutReport {
        pages,
        elements,
        diagnostics: Vec::new(),
        input_sha256: None,
    })
}

/// The pipeline prologue the raster preview and the layout report share
/// (parse → stylesheet → font cache, every diagnostic those raise), then the
/// shared layout front-end, then `tail` on its artefacts while the font
/// provider is still alive. [`render_into`] keeps its own copy because its
/// tail borrows the provider across the whole PDF emit.
#[allow(clippy::too_many_arguments)]
fn run_front_end<T: Send>(
    html: &str,
    css: &str,
    options: &RenderOptions,
    resolver: &dyn AssetResolver,
    diagnostics: &mut Vec<Diagnostic>,
    report_ids: Option<&[String]>,
    tail: impl FnOnce(
            LayoutArtifacts,
            &FontCacheProvider<'_>,
            &LocaleBundle,
            &mut Vec<Diagnostic>,
        ) -> Result<T, RenderError>
        + Send,
) -> Result<T, RenderError> {
    let started = Stopwatch::start();
    let resolver = &DataUrlLimit::new(resolver, options);
    // Issue 343 — same intra-stage assembler deadline as
    // `render_into` (see the comment there).
    let assemble_deadline = crate::page::assemble::AssembleDeadline::new(u64::from(
        options.resource_limits.max_render_seconds,
    ));
    check_time(&started, options)?;

    let document_dom = parse_html(html);
    let depth = check_dom_limits(&document_dom)?;
    on_stack_for(depth, move || {
        lay_out_document(
            document_dom,
            css,
            options,
            resolver,
            started,
            assemble_deadline,
            diagnostics,
            report_ids,
            tail,
        )
    })
}

/// [`run_front_end`] from the parsed document on: everything that recurses
/// over the document's nesting.
#[allow(clippy::too_many_arguments)]
fn lay_out_document<T>(
    mut document_dom: crate::dom::Document,
    css: &str,
    options: &RenderOptions,
    resolver: &DataUrlLimit<'_>,
    started: Stopwatch,
    assemble_deadline: crate::page::assemble::AssembleDeadline,
    diagnostics: &mut Vec<Diagnostic>,
    report_ids: Option<&[String]>,
    tail: impl FnOnce(
        LayoutArtifacts,
        &FontCacheProvider<'_>,
        &LocaleBundle,
        &mut Vec<Diagnostic>,
    ) -> Result<T, RenderError>,
) -> Result<T, RenderError> {
    let bundle = LocaleBundle::for_locale(options.locale);

    // Issue 329 — auto-generate `otisk-toc` entries (see Step 1.5 above).
    crate::dom::generate_toc(&mut document_dom);
    // The same stage-boundary checks `render_into` makes, so a slow parse
    // or stylesheet is cut off here as it is on the PDF path.
    check_time(&started, options)?;
    // The document's `<style>` elements come first, then `css`.
    let stylesheet = crate::style_elements::parse_render_stylesheet(
        &document_dom,
        css,
        resolver,
        diagnostics,
        &bundle,
    )?;
    check_time(&started, options)?;
    // Issue 297 (diagnostics-drift fix) — surface the stage-3 `@font-face`
    // load failures exactly as `render_into` does. Pre-fix this
    // was `_font_errors`, silently dropped, so an unresolvable web-font
    // produced an `E0004 FontNotFound` on the print path but *no*
    // diagnostic on the preview path. A failing rule still never aborts
    // the render — the bundled fallback face takes over — so the returned
    // geometry is unchanged.
    let (mut font_cache, font_errors) = FontCache::build_from_stylesheet(&stylesheet, resolver);
    for err in font_errors {
        diagnostics.push(font_load_error_to_diagnostic(&err, &bundle));
    }
    // Issue 464 — fold in the caller-registered faces (`EngineBuilder::
    // with_font` / `with_font_dir`). Registered AFTER the `@font-face`
    // pass so the document wins: `FontCache::lookup` breaks an exact
    // (family, weight, style) tie in favour of the earliest registration,
    // making registration provisioning rather than an override. A failing
    // face — malformed, or `fsType=2` restricted-embedding — becomes the
    // same diagnostic an `@font-face` failure would, and never aborts the
    // render.
    for font in &options.fonts {
        if let Err(error) = font_cache.register_bytes(
            otisk_style::atom::AtomString::from(font.family.as_str()),
            (*font.bytes).clone(),
        ) {
            diagnostics.push(font_load_error_to_diagnostic(
                &otisk_text::FontLoadError {
                    family: otisk_style::atom::AtomString::from(font.family.as_str()),
                    source: "<registered font>".to_owned(),
                    error,
                },
                &bundle,
            ));
        }
    }
    // GH #63 — the preview must tell the same story as the PDF: a font
    // directory the engine could not read whole is reported on both
    // paths, or a design team sees the right diagnostic in one surface
    // and the wrong typeface in the other (Issue 297's drift, again).
    push_skipped_font_diagnostics(options, &bundle, diagnostics);
    let font_cache = font_cache;
    let font_provider = FontCacheProvider::new(&font_cache);
    check_time(&started, options)?;

    // Issue 297 — run the shared layout front-end (stages cascade → margin
    // boxes) exactly as `render_into` does, so preview geometry
    // matches print geometry by construction. The DOM is moved in; the PDF
    // emit tail's inputs (`style_map`, `spot_registry`, `body_node_id`,
    // per-page geometry) are ignored here via `..`. `diagnostics` is now
    // read on return (was a throwaway vec pre-fix) — the helper appends the
    // same colour-profile / unknown-property / image / overflow codes the
    // PDF path collects.
    let artifacts = build_layout_artifacts(
        document_dom,
        &stylesheet,
        &font_cache,
        &font_provider,
        options,
        resolver,
        &started,
        &assemble_deadline,
        &bundle,
        diagnostics,
        report_ids,
    )?;
    check_data()?;
    tail(artifacts, &font_provider, &bundle, diagnostics)
}

/// Stop a render that has already needed a data file it does not have
/// (`otisk_asset::data`; never in a build that carries its data).
///
/// Layout is where everything but the FOGRA39 profile is read, so when it is
/// done the list of missing files is as complete as this attempt can make it,
/// and painting the result would be wasted work. The caller that runs the
/// render inside `otisk_asset::data::watch` reports the files by name; this
/// error only ends the render.
fn check_data() -> Result<(), RenderError> {
    if otisk_asset::data::any_missing() {
        return Err(RenderError::Layout("a data file is missing".to_owned()));
    }
    Ok(())
}

/// Bail with [`RenderError::ResourceLimit`] if `started.elapsed()` has
/// exceeded the configured `max_render_seconds`.
///
/// The check uses `u64` seconds throughout — `Duration::as_secs()`
/// truncates toward zero, which is the spec's intended "soft" boundary
/// (the limit is in whole seconds; sub-second overruns are tolerated by
/// design so we never trip a 30-s limit because a render took 30.001 s).
/// Hard ceiling on DOM nesting depth, enforced before any recursive pass
/// runs over the tree.
///
/// Security: the cascade, box-tree build and layout all descend the DOM
/// with native recursion. A small but pathologically nested input
/// (`<div><div><div>…`, tens of KB → thousands of nesting levels) would
/// blow the call stack and abort the process — an uncatchable DoS for a
/// server-side renderer. We reject such a document up front via
/// [`Document::max_depth`] (which is itself iterative and stack-safe).
///
/// 1024 is far beyond any realistic document — browsers cap DOM depth in
/// the same ballpark (Firefox historically ~512), and a Czech book's body
/// nests a couple of dozen levels at most.
///
/// The caller's thread need not hold a document at the limit: a deep one
/// renders on a thread whose stack is sized from its depth (GH #193, see
/// [`crate::render_stack`]).
///
/// Scope note: this guard runs *after* `parse_html`, so it cannot speed up
/// the parse itself. html5ever's tree construction is super-linear on
/// pathologically deep nesting (the HTML spec's in-scope checks scan the
/// open-elements stack), so a deeply nested input still costs O(n²) parse
/// time before being rejected here. That is a bounded, CPU-only slowdown
/// (recoverable, never a crash) — distinct from the uncatchable
/// stack-overflow this guard *does* prevent in the recursive cascade /
/// box-tree / layout passes downstream. Enforcing `max_render_seconds`
/// inside the parse stage (it is only checked at stage boundaries today)
/// is the proper follow-up for the parse-time slowdown.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DOM_DEPTH: usize = 1024;

/// The wasm build's ceiling on DOM nesting depth (GH #205).
///
/// In wasm the recursion uses two stacks. The module's own stack, a fixed
/// region of linear memory, is sized for this limit in
/// `otisk-wasm/build.rs`. The call frames themselves live on the host's
/// native stack, which the module cannot set. How deep a render gets on it
/// depends on the layout: in a dedicated Chrome worker (how
/// `@otisk/preview` usually runs) nested blocks overflow it between 360
/// and 380 levels, nested `inline-table`s between 201 and 208, and nested
/// `inline-block`s, the most expensive path measured, between 185 and
/// 192 (on a `wasm-opt -O` build; `otisk-wasm/README.md` says how today's
/// `-O1` differs). Running out of either stack used to break the instance for every
/// later call (a trap), or leave it leaking stack until a later call
/// trapped (a `RangeError`). 128 stays about 1.45 times under the
/// inline-block figure, so a deeper document gets this limit's error and
/// the instance stays usable. Real documents nest far less: about 20
/// levels in the deepest print templates measured.
#[cfg(target_arch = "wasm32")]
const MAX_DOM_DEPTH: usize = 128;

/// Reject a document whose DOM nests deeper than [`MAX_DOM_DEPTH`] before
/// any recursive pass touches it. Call immediately after `parse_html`.
/// Returns the depth.
fn check_dom_limits(document: &crate::dom::Document) -> Result<usize, RenderError> {
    let depth = document.max_depth();
    if depth > MAX_DOM_DEPTH {
        return Err(RenderError::ResourceLimit(format!(
            "DOM nesting depth {depth} exceeds the {MAX_DOM_DEPTH} limit",
        )));
    }
    Ok(depth)
}

/// Run the part of a render that recurses over a document nested `depth`
/// levels deep on a stack that holds it. See [`crate::render_stack`].
pub(crate) fn on_stack_for<T: Send>(
    depth: usize,
    f: impl FnOnce() -> Result<T, RenderError> + Send,
) -> Result<T, RenderError> {
    crate::render_stack::with_stack_for(depth, f).unwrap_or_else(|error| {
        Err(RenderError::ResourceLimit(format!(
            "no thread could be started for a document nested {depth} levels deep: {error}",
        )))
    })
}

fn check_time(started: &Stopwatch, options: &RenderOptions) -> Result<(), RenderError> {
    let elapsed = started.elapsed_secs();
    let max = u64::from(options.resource_limits.max_render_seconds);
    if elapsed > max {
        return Err(RenderError::ResourceLimit(format!(
            "render took {elapsed}s, exceeds configured max_render_seconds {max}",
        )));
    }
    Ok(())
}

/// The caller's resolver, with every `data:` URL decoded under
/// `ResourceLimits::max_data_url_bytes`.
///
/// [`AssetResolver::resolve`]'s provided body decodes `data:` URLs under
/// the fixed default cap, because `otisk-asset` cannot see the options.
/// Both render front-ends wrap the resolver in this first thing, so every
/// fetch site downstream (`<img>`, CSS images, `@font-face`, `@import`,
/// `@color-profile`, an SVG's `<image>`) applies the configured cap
/// without being handed it. Any other URL goes to the caller's resolver
/// unchanged.
struct DataUrlLimit<'a> {
    inner: &'a dyn AssetResolver,
    max_bytes: usize,
}

impl<'a> DataUrlLimit<'a> {
    fn new(inner: &'a dyn AssetResolver, options: &RenderOptions) -> Self {
        let max_bytes =
            usize::try_from(options.resource_limits.max_data_url_bytes).unwrap_or(usize::MAX);
        Self { inner, max_bytes }
    }
}

impl AssetResolver for DataUrlLimit<'_> {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.inner.fetch(url)
    }

    fn resolve(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if is_data_url(url) {
            return decode_data_url(url, self.max_bytes).map_err(FetchError::from);
        }
        self.inner.resolve(url)
    }
}

/// GH #63 — raise one `W0035 FontDirFileSkipped` per file
/// [`crate::EngineBuilder::with_font_dir`] walked past, naming the path
/// and the reason, plus one `W0036 FontDirNoFamilies` per directory that
/// provisioned no family at all.
///
/// Called from both render front-ends (PDF and raster preview) so the two
/// surfaces agree, and a no-op — not even a loop iteration's worth of
/// work — for the overwhelmingly common empty `skipped_fonts`.
///
/// Deliberately uncapped on the producing side: the count is bounded by
/// the directory the *caller* handed the engine, one entry per file, and
/// which file is the whole content of the report — capping it here would
/// hide exactly the path someone is looking for. The CLI still caps what
/// it *prints* at [`crate::diag::PER_CODE_DIAGNOSTIC_CAP`] lines per code,
/// which is the same treatment `W0004` gets.
fn push_skipped_font_diagnostics(
    options: &RenderOptions,
    bundle: &LocaleBundle,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for skipped in &options.skipped_fonts {
        let mut args = BTreeMap::new();
        args.insert("path".to_owned(), skipped.path.clone());
        args.insert("reason".to_owned(), skipped.reason.detail());
        diagnostics.push(Diagnostic::from_code(
            DiagCode::FontDirFileSkipped,
            DiagCode::FontDirFileSkipped.default_severity(),
            None,
            args,
            bundle,
        ));
    }
    // GH #63 — and one `W0036` per directory that provisioned nothing
    // at all, after the per-file skips it summarises. This is the claim
    // the reader of a build log cannot reconstruct from the `W0035`s
    // without counting them against the directory's contents: *none of
    // them worked*, as opposed to *one of them did not*.
    for dir in &options.font_dirs_without_families {
        let mut args = BTreeMap::new();
        args.insert("dir".to_owned(), dir.path.clone());
        args.insert("count".to_owned(), dir.candidates.to_string());
        args.insert("detail".to_owned(), dir.detail.clone());
        diagnostics.push(Diagnostic::from_code(
            DiagCode::FontDirNoFamilies,
            DiagCode::FontDirNoFamilies.default_severity(),
            None,
            args,
            bundle,
        ));
    }
}

/// Translate one [`FontLoadError`] into a localized diagnostic.
///
/// The mapping is:
///
/// * `FontError::RestrictedEmbedding` → `E0005 FontFsTypeRestricted`
///   (severity `Error` — the font cannot be embedded at all).
/// * everything else → `E0004 FontNotFound` (severity `Warning` —
///   fallback face will take over).
///
/// The bundled fallback family name is interpolated into both messages
/// so the designer knows which face they will see in the output.
fn font_load_error_to_diagnostic(err: &FontLoadError, bundle: &LocaleBundle) -> Diagnostic {
    let family = err.family.as_str().to_owned();
    match &err.error {
        // Issue 375 — a multi-face `.ttc` loaded with no `#index`
        // fragment: the face DID load (face 0), so this is a `W0029`
        // warning, not an `E0004` miss. Surfaces the collection's face
        // count so the author can pick the face they meant.
        FontError::TtcFaceIndexDefaulted(count) => {
            let mut args = BTreeMap::new();
            args.insert("family".to_owned(), family);
            args.insert("count".to_owned(), count.to_string());
            Diagnostic::from_code(
                DiagCode::TtcFaceIndexDefaulted,
                DiagCode::TtcFaceIndexDefaulted.default_severity(),
                None,
                args,
                bundle,
            )
        }
        FontError::RestrictedEmbedding => {
            let mut args = BTreeMap::new();
            args.insert("family".to_owned(), family);
            Diagnostic::from_code(
                DiagCode::FontFsTypeRestricted,
                DiagCode::FontFsTypeRestricted.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // `Fetch`, `Parse`, `InvalidFsType` all share the "fall back to
        // the bundled face" outcome from the designer's point of view —
        // E0004 with the source URL embedded in the message is the
        // right diagnostic.
        _ => {
            let mut args = BTreeMap::new();
            args.insert("family".to_owned(), family);
            args.insert(
                "fallback".to_owned(),
                crate::text::DEFAULT_FAMILY.to_owned(),
            );
            Diagnostic::from_code(
                DiagCode::FontNotFound,
                DiagCode::FontNotFound.default_severity(),
                None,
                args,
                bundle,
            )
        }
    }
}

/// Push one [`PageWarning`]'s diagnostic onto `out`, applying the
/// per-code cap where a single render can legitimately produce many.
///
/// Issue 455 — every pre-455 `PageWarning` was a per-render *tally*
/// (`OverflowTruncated(n)`), so one variant produced at most one
/// diagnostic and no cap was needed. `JustificationFallback` is
/// per-paragraph: a book set on a narrow measure can emit one per
/// paragraph, which would let a single document balloon the diagnostic
/// vector. Cap it at [`PER_CODE_DIAGNOSTIC_CAP`] with the same
/// `W0006 ResourceLimitExceeded` summary the other capped codes use
/// (Issue 424's blurred-shadow drop is the closest precedent).
fn push_page_warning(out: &mut Vec<Diagnostic>, warning: PageWarning, bundle: &LocaleBundle) {
    let capped = matches!(warning, PageWarning::JustificationFallback { .. });
    let diag = page_warning_to_diagnostic(warning, bundle);
    if !capped {
        out.push(diag);
        return;
    }
    emit_capped(
        out,
        diag,
        PER_CODE_DIAGNOSTIC_CAP,
        DiagCode::ResourceLimitExceeded,
        || {
            let mut summary_args = BTreeMap::new();
            summary_args.insert("limit".to_owned(), "justification-fallback".to_owned());
            summary_args.insert(
                "detail".to_owned(),
                format!(
                    "more than {PER_CODE_DIAGNOSTIC_CAP} paragraphs had no feasible Knuth-Plass line break at the justification tolerance; remainder suppressed"
                ),
            );
            Diagnostic::from_code(
                DiagCode::ResourceLimitExceeded,
                Severity::Warning,
                None,
                summary_args,
                bundle,
            )
        },
    );
}

/// Translate one [`PageWarning`] into a localized diagnostic.
///
/// The match is kept exhaustive (no `#[non_exhaustive]` on
/// [`PageWarning`]) so future variants surface as a compile error here
/// rather than a silent drop — exactly how Issue 350's
/// `NestedTableInInlineBlock` arm was forced into existence.
fn page_warning_to_diagnostic(warning: PageWarning, bundle: &LocaleBundle) -> Diagnostic {
    match warning {
        PageWarning::OverflowTruncated(n) => {
            let mut args = BTreeMap::new();
            args.insert("count".to_owned(), n.to_string());
            Diagnostic::from_code(
                DiagCode::OverflowTruncated,
                DiagCode::OverflowTruncated.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // Issue 350 — tables nested inside inline-block interiors are
        // dropped (the v1 inline-block sub-pass is inline-only, Issue
        // 173); `W0024` replaces the pre-350 silent disappearance.
        PageWarning::NestedTableInInlineBlock(n) => {
            let mut args = BTreeMap::new();
            args.insert("count".to_owned(), n.to_string());
            Diagnostic::from_code(
                DiagCode::NestedTableInInlineBlock,
                DiagCode::NestedTableInInlineBlock.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // Issue 357 — percent margin/padding on inline / inline-block /
        // table-internal boxes resolves to 0 (the residual contexts
        // that still read the plain-pt computed edges); `W0025`
        // replaces the pre-357 silent drop.
        PageWarning::PercentEdgeUnsupportedContext(n) => {
            let mut args = BTreeMap::new();
            args.insert("count".to_owned(), n.to_string());
            Diagnostic::from_code(
                DiagCode::PercentEdgeUnsupportedContext,
                DiagCode::PercentEdgeUnsupportedContext.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // Issue 455 — a justified paragraph with no feasible Knuth–Plass
        // break at the advertised tolerance. `W0033` replaces the pre-455
        // silent swap to an unbounded greedy re-break.
        PageWarning::JustificationFallback {
            excerpt,
            emergency_stretch_pt,
        } => {
            let mut args = BTreeMap::new();
            args.insert("excerpt".to_owned(), excerpt);
            args.insert(
                "mode".to_owned(),
                match emergency_stretch_pt {
                    Some(pt) => format!("re-broken with {pt:.1} pt of emergency stretch"),
                    None => "unsettable — re-broken greedily".to_owned(),
                },
            );
            Diagnostic::from_code(
                DiagCode::JustificationFallback,
                DiagCode::JustificationFallback.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // GH #188 — a named page's content runs past its own page box.
        PageWarning::NamedPageContentOverflow {
            page_index_1_based,
            page_name,
        } => {
            let mut args = BTreeMap::new();
            args.insert("page".to_owned(), page_index_1_based.to_string());
            args.insert(
                "name".to_owned(),
                page_name
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" ({name})")),
            );
            Diagnostic::from_code(
                DiagCode::NamedPageContentOverflow,
                DiagCode::NamedPageContentOverflow.default_severity(),
                None,
                args,
                bundle,
            )
        }
        // Issue 314 — a per-page `@page` top margin that is not a whole
        // number of `line-height-step` steps. The page was sunk to the
        // next whole step so it stays in baseline register with its
        // facing page; `W0034` makes that trade visible instead of
        // silently honouring the margin and breaking the spread.
        PageWarning::BaselineGridPageShift {
            page_index_1_based,
            declared_shift_pt,
            applied_shift_pt,
            step_pt,
        } => {
            let mut args = BTreeMap::new();
            args.insert("page".to_owned(), page_index_1_based.to_string());
            args.insert("declared".to_owned(), format!("{declared_shift_pt:.2}"));
            args.insert("applied".to_owned(), format!("{applied_shift_pt:.2}"));
            args.insert("step".to_owned(), format!("{step_pt:.2}"));
            Diagnostic::from_code(
                DiagCode::BaselineGridPageShift,
                DiagCode::BaselineGridPageShift.default_severity(),
                None,
                args,
                bundle,
            )
        }
    }
}

/// Issue 371 — cap on the number of distinct `(codepoint, font)` tofu
/// pairs reported individually before a single "and N more" summary
/// takes over. Bounds the diagnostic vector against a document that is
/// pathologically full of unmapped codepoints (e.g. a whole page of an
/// unsupported script) without flooding the caller.
const FALLBACK_EXHAUSTED_DISTINCT_CAP: usize = 20;

/// Issue 371 — scan the final painted glyph stream for `.notdef` (GID 0)
/// glyphs on visible source codepoints and push one
/// [`DiagCode::FontFallbackExhausted`] (W0028) per distinct
/// `(codepoint, font)` pair, capped at
/// [`FALLBACK_EXHAUSTED_DISTINCT_CAP`] distinct pairs followed by a
/// single "and N more" summary diagnostic.
///
/// This runs on the *post-assembly* page fragments — exactly the glyphs
/// the reader will see — rather than inside the shaping loop, so a
/// cluster that exhausts the fallback chain but is then dropped by line
/// breaking / page overflow correctly produces no warning. It replaces
/// the pre-371 one-shot `eprintln!` behind an `AtomicBool` in
/// `otisk_layout::inline`, which never reached `RenderResult.diagnostics`.
///
/// `fonts_used` is the raw (pre-prune) handle→face slice; a glyph's
/// `font_handle.0` indexes into it (matching
/// `crate::pdf::content::collect_used_glyphs`). The whitespace / control
/// / default-ignorable exemption re-uses
/// [`otisk_layout::inline::is_expected_notdef_codepoint`] — the same
/// predicate the shaper uses to skip the fallback re-shape — so a
/// `.notdef`-on-newline glyph never raises the diagnostic.
///
/// Iteration is deterministic: pairs are collected into a
/// [`std::collections::BTreeSet`] keyed `(codepoint, font_idx)`, so the
/// emitted diagnostics are sorted by codepoint then font index across
/// runs (load-bearing for the WASM-parity diagnostic ordering).
fn collect_fallback_exhausted_diagnostics(
    pages: &[crate::page::Page],
    fonts_used: &[std::sync::Arc<crate::text::FontFace>],
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    use crate::page::fragment::Fragment;

    // Distinct (codepoint, font_idx) pairs that survived to the painted
    // stream as `.notdef` on a visible codepoint. BTreeSet → sorted,
    // deterministic iteration.
    let mut pairs: std::collections::BTreeSet<(u32, usize)> = std::collections::BTreeSet::new();
    for page in pages {
        for f in &page.fragments {
            let Fragment::Glyph(g) = f else { continue };
            if g.glyph.glyph_id != 0 {
                continue;
            }
            let Some(cp) = g.glyph.codepoint else {
                continue;
            };
            // Whitespace / control / default-ignorable codepoints shape
            // as `.notdef` on every face by design — not a missing
            // glyph. Same predicate the shaper used to skip the
            // fallback re-shape (Issue 371).
            if otisk_layout::inline::is_expected_notdef_codepoint(cp) {
                continue;
            }
            let font_idx = g.glyph.font_handle.0 as usize;
            pairs.insert((cp, font_idx));
        }
    }

    if pairs.is_empty() {
        return;
    }

    let total = pairs.len();
    for (i, (cp, font_idx)) in pairs.into_iter().enumerate() {
        if i >= FALLBACK_EXHAUSTED_DISTINCT_CAP {
            // One trailing summary for the remainder, then stop.
            let remaining = total - FALLBACK_EXHAUSTED_DISTINCT_CAP;
            let mut args = BTreeMap::new();
            args.insert("codepoint".to_owned(), "…".to_owned());
            args.insert(
                "char".to_owned(),
                format!("(and {remaining} more distinct codepoint(s) suppressed)"),
            );
            args.insert("font".to_owned(), "*".to_owned());
            diagnostics.push(Diagnostic::from_code(
                DiagCode::FontFallbackExhausted,
                DiagCode::FontFallbackExhausted.default_severity(),
                None,
                args,
                bundle,
            ));
            break;
        }
        let font_name = fonts_used
            .get(font_idx)
            .map(|f| face_family_name(f))
            .unwrap_or_else(|| "unknown".to_owned());
        let mut args = BTreeMap::new();
        // `U+XXXX` form (the message template supplies the `U+` prefix).
        args.insert("codepoint".to_owned(), format!("{cp:04X}"));
        // The character itself when printable; empty otherwise so the
        // message reads naturally for control / non-printable points.
        args.insert("char".to_owned(), printable_char(cp));
        args.insert("font".to_owned(), font_name);
        diagnostics.push(Diagnostic::from_code(
            DiagCode::FontFallbackExhausted,
            DiagCode::FontFallbackExhausted.default_severity(),
            None,
            args,
            bundle,
        ));
    }
}

/// Issue 371 — the source codepoint rendered as a parenthesised
/// `'x'` literal when it is a printable, non-whitespace `char`;
/// otherwise the empty string. Keeps the diagnostic message readable
/// (`U+0041 'A'`) without injecting a control character into the text.
fn printable_char(cp: u32) -> String {
    match char::from_u32(cp) {
        Some(c) if !c.is_control() && !c.is_whitespace() => format!("'{c}'"),
        _ => String::new(),
    }
}

/// Issue 371 — best-effort human-readable family name for a face, for
/// the `FontFallbackExhausted` diagnostic's font context. Prefers the
/// OpenType `name` table's typographic / legacy family record (name IDs
/// 16 / 1); falls back to the full-name (4) and finally the PostScript
/// name (6). Returns `"unknown"` when the face carries no usable name
/// record. ASCII-lossy is acceptable here — the value is informational
/// diagnostic text, not a PDF name object.
fn face_family_name(face: &crate::text::FontFace) -> String {
    use ttf_parser::name_id;
    let names = face.face.names();
    for wanted in [
        name_id::TYPOGRAPHIC_FAMILY,
        name_id::FAMILY,
        name_id::FULL_NAME,
        name_id::POST_SCRIPT_NAME,
    ] {
        if let Some(name) = names.into_iter().find_map(|entry| {
            if entry.name_id != wanted {
                return None;
            }
            entry.to_string().or_else(|| {
                (entry.platform_id == ttf_parser::PlatformId::Macintosh)
                    .then(|| entry.name.iter().map(|&b| b as char).collect())
            })
        }) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "unknown".to_owned()
}

/// Walk the parsed author stylesheet for `Property::Unknown` declarations
/// and push one `E0003` diagnostic per unique occurrence, capped at
/// [`PER_CODE_DIAGNOSTIC_CAP`] per render.
///
/// We iterate rules in source order so the first N unknown properties a
/// designer wrote are the ones they see in the output; the cap is a
/// pure-defensive measure against fuzz / hostile input.
/// Emit one `E0002 ParseCss` per malformed declaration inside an
/// `@page` rule (Issue 34). The cap is shared with the unknown-property
/// path; a hostile stylesheet can't balloon the diagnostic vec.
fn collect_at_page_parse_diagnostics(
    stylesheet: &crate::style::css::parse::Stylesheet,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    // Per-rule invalid declarations in surviving rule bodies.
    for rule in &stylesheet.page_rules {
        for _ in 0..rule.invalid_declarations {
            push_parse_css(
                diagnostics,
                bundle,
                "@page",
                "invalid declaration in @page body",
            );
        }
    }
    // Issue 50 — dropped rules due to unsupported preludes. The body
    // declarations are not applied; the rule is silently absent from
    // `stylesheet.page_rules`. We surface one warning per occurrence
    // so designers find the typo / unsupported pseudo-class.
    for _ in 0..stylesheet.invalid_page_preludes {
        push_parse_css(
            diagnostics,
            bundle,
            "@page",
            "unsupported @page selector (named pages and `:blank` are Phase 4); rule dropped",
        );
    }
}

/// Helper: emit one `ParseCss` diagnostic with the given rule / reason
/// pair, honouring the per-code cap.
fn push_parse_css(
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
    rule: &str,
    reason: &str,
) {
    let mut args = BTreeMap::new();
    args.insert("rule".to_owned(), rule.to_owned());
    args.insert("reason".to_owned(), reason.to_owned());
    let diag = Diagnostic::from_code(
        DiagCode::ParseCss,
        DiagCode::ParseCss.default_severity(),
        None,
        args,
        bundle,
    );
    emit_capped(
        diagnostics,
        diag,
        PER_CODE_DIAGNOSTIC_CAP,
        DiagCode::ResourceLimitExceeded,
        || {
            let mut summary_args = BTreeMap::new();
            summary_args.insert("limit".to_owned(), "parse-css".to_owned());
            summary_args.insert(
                "detail".to_owned(),
                format!(
                    "stylesheet emitted more than {PER_CODE_DIAGNOSTIC_CAP} CSS parse errors; remainder suppressed"
                ),
            );
            Diagnostic::from_code(
                DiagCode::ResourceLimitExceeded,
                Severity::Warning,
                None,
                summary_args,
                bundle,
            )
        },
    );
}

/// Issue 424 — surface every blurred `box-shadow` the rasteriser
/// refuses (padded bitmap over
/// [`crate::pdf::shadow::SHADOW_MAX_DIM`] on either axis) as a
/// `W0031 ShadowRasterLimitExceeded` diagnostic.
///
/// The decision re-uses the shared
/// [`crate::pdf::shadow::shadow_rasterises`] predicate — the same one
/// `build_shadow_images_with_intent` (slot allocation) and
/// `pdf::content::emit_shadow` (the `/SXn Do` reference) consult — so
/// the diagnostic fires exactly for the shadows that are missing from
/// the output. One diagnostic per dropped shadow, capped per render at
/// [`PER_CODE_DIAGNOSTIC_CAP`] with a `W0006` truncation summary
/// (the Issue 422 capped-class pattern).
fn collect_shadow_raster_limit_diagnostics(
    pages: &[crate::page::Page],
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    for page in pages {
        for fragment in &page.fragments {
            let crate::page::fragment::Fragment::Shadow(s) = fragment else {
                continue;
            };
            // Sharp shadows (blur = 0) are emitted as filled paths and
            // never rasterise; only a blurred shadow rejected by the
            // shared predicate is actually dropped.
            if s.blur_radius <= 0.0 || crate::pdf::shadow::shadow_rasterises(s) {
                continue;
            }
            // `blur_radius > 0` guarantees a non-degenerate padded
            // rect, so the dims are always available here; the guard
            // keeps the helper total anyway.
            let Some((width, height)) = crate::pdf::shadow::shadow_padded_dims(s) else {
                continue;
            };
            let mut args = BTreeMap::new();
            args.insert("width".to_owned(), width.to_string());
            args.insert("height".to_owned(), height.to_string());
            args.insert(
                "max".to_owned(),
                crate::pdf::shadow::SHADOW_MAX_DIM.to_string(),
            );
            let diag = Diagnostic::from_code(
                DiagCode::ShadowRasterLimitExceeded,
                DiagCode::ShadowRasterLimitExceeded.default_severity(),
                None,
                args,
                bundle,
            );
            emit_capped(
                diagnostics,
                diag,
                PER_CODE_DIAGNOSTIC_CAP,
                DiagCode::ResourceLimitExceeded,
                || {
                    let mut summary_args = BTreeMap::new();
                    summary_args.insert(
                        "limit".to_owned(),
                        "shadow-raster-limit-exceeded".to_owned(),
                    );
                    summary_args.insert(
                        "detail".to_owned(),
                        format!(
                            "more than {PER_CODE_DIAGNOSTIC_CAP} blurred shadows exceeded the rasteriser size cap; remainder suppressed"
                        ),
                    );
                    Diagnostic::from_code(
                        DiagCode::ResourceLimitExceeded,
                        Severity::Warning,
                        None,
                        summary_args,
                        bundle,
                    )
                },
            );
        }
    }
}

/// Pixels per point of a `filter: blur()` group's image in the PDF, as
/// for a blurred shadow; a group too large for it is drawn at
/// [`FILTER_DENSITY_LARGE`] instead.
#[cfg(feature = "raster-preview")]
const FILTER_DENSITY: f32 = 2.0;
/// The fallback density of a large blurred group.
#[cfg(feature = "raster-preview")]
const FILTER_DENSITY_LARGE: f32 = 1.0;
/// Per-axis cap on a blurred group's image, as for a shadow's.
const FILTER_MAX_DIM: u32 = crate::pdf::shadow::SHADOW_MAX_DIM;

/// `filter: blur()` in the PDF: PDF cannot blur, so each blurred group is
/// painted alone and blurred by the raster preview's painter
/// (`render_blur_group`, the same layer the preview composites) and
/// returned as an `/FX<id>` image with a soft mask, per page. The group's
/// `bbox` is set to exactly the image's placed size, so the content
/// stream places it there instead of the group's form XObject. A group
/// that cannot be rasterised keeps its form, drawn sharp (`blur_sigma`
/// reset to `0`), with a `W0042`.
#[allow(clippy::too_many_arguments)]
fn rasterise_filter_groups(
    document: &mut crate::page::Document,
    fonts_used: &[std::sync::Arc<crate::text::FontFace>],
    arena: &crate::box_tree::tree::BoxArena,
    icc_registry: &crate::color::IccProfileRegistry,
    output_intent: crate::pdf::OutputIntent,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
    started: &Stopwatch,
    options: &RenderOptions,
) -> Result<Vec<Vec<EncodedShadowImage>>, RenderError> {
    let mut out: Vec<Vec<EncodedShadowImage>> = Vec::with_capacity(document.pages.len());
    for (page_idx, page) in document.pages.iter_mut().enumerate() {
        let mut images = Vec::new();
        // Groups already inside a rasterised blur's image: their content
        // is in it, so they are neither rasterised again nor reported.
        // Parents come before children, so one pass sees every parent.
        let mut in_image = vec![false; page.blend_groups.len()];
        for gid in 0..page.blend_groups.len() {
            if page.blend_groups[gid]
                .parent
                .is_some_and(|p| p.0 < gid && in_image[p.0])
            {
                in_image[gid] = true;
                continue;
            }
            let sigma = page.blend_groups[gid].blur_sigma;
            if sigma <= 0.0 {
                continue;
            }
            check_time(started, options)?;
            let raster = rasterise_one_filter_group(page, gid, fonts_used, arena, icc_registry);
            let group = &mut page.blend_groups[gid];
            match raster {
                Some((density, r)) => {
                    let name = crate::pdf::content::filter_image_name(
                        crate::page::fragment::BlendGroupId(gid),
                    );
                    // The image's pixel grid starts at the bbox's top-left;
                    // its placed size is its pixels at `density`.
                    group.bbox_w = r.width_px as f32 / density;
                    group.bbox_h = r.height_px as f32 / density;
                    match crate::pdf::shadow::encode_rgba_image(
                        &name,
                        group.bbox_x,
                        group.bbox_y,
                        r.width_px,
                        r.height_px,
                        &r.rgba,
                        output_intent,
                    ) {
                        Some(img) => images.push(img),
                        None => group.blur_sigma = 0.0,
                    }
                }
                None => group.blur_sigma = 0.0,
            }
            if page.blend_groups[gid].blur_sigma > 0.0 {
                in_image[gid] = true;
                continue;
            }
            let mut args = BTreeMap::new();
            args.insert("page".to_owned(), (page_idx + 1).to_string());
            args.insert("radius".to_owned(), format!("{sigma:.2}"));
            args.insert("max".to_owned(), FILTER_MAX_DIM.to_string());
            let diag = Diagnostic::from_code(
                DiagCode::FilterBlurNotRasterised,
                DiagCode::FilterBlurNotRasterised.default_severity(),
                None,
                args,
                bundle,
            );
            emit_capped(
                diagnostics,
                diag,
                PER_CODE_DIAGNOSTIC_CAP,
                DiagCode::ResourceLimitExceeded,
                || {
                    let mut summary_args = BTreeMap::new();
                    summary_args
                        .insert("limit".to_owned(), "filter-blur-not-rasterised".to_owned());
                    summary_args.insert(
                        "detail".to_owned(),
                        format!(
                            "more than {PER_CODE_DIAGNOSTIC_CAP} blurred elements were drawn sharp; remainder suppressed"
                        ),
                    );
                    Diagnostic::from_code(
                        DiagCode::ResourceLimitExceeded,
                        Severity::Warning,
                        None,
                        summary_args,
                        bundle,
                    )
                },
            );
        }
        out.push(images);
    }
    Ok(out)
}

/// One blurred group's image and its density, or `None` when it cannot
/// be made (too large even at [`FILTER_DENSITY_LARGE`]).
#[cfg(feature = "raster-preview")]
fn rasterise_one_filter_group(
    page: &crate::page::Page,
    gid: usize,
    fonts_used: &[std::sync::Arc<crate::text::FontFace>],
    arena: &crate::box_tree::tree::BoxArena,
    icc_registry: &crate::color::IccProfileRegistry,
) -> Option<(f32, crate::page::raster::RasterGroup)> {
    let ctx = crate::page::raster::RasterContext {
        fonts_used,
        images: &arena.images,
        icc: icc_registry,
    };
    let group = page.blend_groups.get(gid)?;
    let fits = |d: f32| {
        let max = FILTER_MAX_DIM as f32;
        (group.bbox_w * d).ceil() <= max && (group.bbox_h * d).ceil() <= max
    };
    let density = [FILTER_DENSITY, FILTER_DENSITY_LARGE]
        .into_iter()
        .find(|&d| fits(d))?;
    crate::page::raster::render_blur_group(page, gid, density, &ctx).map(|r| (density, r))
}

/// Without a raster backend no group can be rasterised: every blur is
/// drawn sharp and reported.
#[cfg(not(feature = "raster-preview"))]
fn rasterise_one_filter_group(
    _page: &crate::page::Page,
    _gid: usize,
    _fonts_used: &[std::sync::Arc<crate::text::FontFace>],
    _arena: &crate::box_tree::tree::BoxArena,
    _icc_registry: &crate::color::IccProfileRegistry,
) -> Option<(f32, NeverRasterGroup)> {
    None
}

/// Stand-in for `RasterGroup` in a build without `raster-preview`.
#[cfg(not(feature = "raster-preview"))]
struct NeverRasterGroup {
    width_px: u32,
    height_px: u32,
    rgba: Vec<u8>,
}

fn collect_unknown_property_diagnostics(
    stylesheet: &crate::style::css::parse::Stylesheet,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    for rule in &stylesheet.rules {
        for decl in &rule.declarations {
            // Issue 368 — a calc() declared on an out-of-scope property
            // is recorded as `Property::CalcUnsupported`; emit W0027 so
            // the drop is never silent (the pre-368 behaviour).
            if let Property::CalcUnsupported { name } = &decl.property {
                let mut args = BTreeMap::new();
                args.insert("name".to_owned(), name.as_str().to_owned());
                let diag = Diagnostic::from_code(
                    DiagCode::CalcUnsupportedProperty,
                    DiagCode::CalcUnsupportedProperty.default_severity(),
                    None,
                    args,
                    bundle,
                );
                emit_capped(
                    diagnostics,
                    diag,
                    PER_CODE_DIAGNOSTIC_CAP,
                    DiagCode::ResourceLimitExceeded,
                    || {
                        let mut summary_args = BTreeMap::new();
                        summary_args.insert("limit".to_owned(), "calc-unsupported".to_owned());
                        summary_args.insert(
                            "detail".to_owned(),
                            format!(
                                "stylesheet emitted more than {PER_CODE_DIAGNOSTIC_CAP} unsupported-calc declarations; remainder suppressed"
                            ),
                        );
                        Diagnostic::from_code(
                            DiagCode::ResourceLimitExceeded,
                            Severity::Warning,
                            None,
                            summary_args,
                            bundle,
                        )
                    },
                );
                continue;
            }
            if let Property::Unknown { name, .. } = &decl.property {
                // Screen-only properties (animation, transition, scroll
                // snap, pointer / caret / form-control UI, containment)
                // land as `Property::Unknown` on purpose (no PDF
                // semantic). Keep them out of the `W0003` diagnostic
                // stream so shared screen+print stylesheets don't drown
                // the user.
                if crate::style::css::parse::is_print_ignored_property(name.as_str()) {
                    continue;
                }
                // Issue 373 — a custom property (`--<ident>`, CSS Variables 1
                // §2) lands as `Property::Unknown` but is not unknown: Issue
                // 239's var() machinery already captured its value into the
                // stylesheet `var()` map. Skip the `E0003` so documents using
                // CSS variables don't get a spurious warning per `--name`
                // declaration. Genuine unknowns (single-dash vendor prefixes,
                // typos) keep warning.
                if crate::style::css::parse::is_custom_property_name(name.as_str()) {
                    continue;
                }
                // Issue 234 — a `-webkit-mask-*` name is not unknown: the
                // engine knows exactly which standard `mask-*` longhand it
                // aliases, and drops both for the same reason. Saying
                // `Unknown CSS property "-webkit-mask-image"` while saying
                // nothing about the standard `mask-image` beside it reads
                // as "the standard one was honoured", which is how an
                // author deletes the prefixed line and ships an unmasked
                // banner. `W0037` speaks for these instead — per element,
                // and only when the mask would have changed the output.
                if crate::style::css::parse::is_legacy_mask_alias(name.as_str()) {
                    continue;
                }
                let mut args = BTreeMap::new();
                args.insert("name".to_owned(), name.as_str().to_owned());
                let diag = Diagnostic::from_code(
                    DiagCode::UnknownProperty,
                    DiagCode::UnknownProperty.default_severity(),
                    None,
                    args,
                    bundle,
                );
                // When the cap fires, push a single resource-limit
                // summary diagnostic so a downstream consumer knows the
                // list was truncated.
                emit_capped(
                    diagnostics,
                    diag,
                    PER_CODE_DIAGNOSTIC_CAP,
                    DiagCode::ResourceLimitExceeded,
                    || {
                        let mut summary_args = BTreeMap::new();
                        summary_args.insert("limit".to_owned(), "unknown-property".to_owned());
                        summary_args.insert(
                        "detail".to_owned(),
                        format!(
                            "stylesheet emitted more than {PER_CODE_DIAGNOSTIC_CAP} unknown properties; remainder suppressed"
                        ),
                    );
                        Diagnostic::from_code(
                            DiagCode::ResourceLimitExceeded,
                            Severity::Warning,
                            None,
                            summary_args,
                            bundle,
                        )
                    },
                );
            }
        }
    }
}

/// Issue 234 — every CSS Masking 1 property name the cascade can carry,
/// in the order a diagnostic lists them: the spec's own longhand order
/// with the `mask` shorthand first, then the legacy `-webkit-` aliases in
/// the same order.
///
/// This is the enumeration of the family, and it is the one place that
/// has to grow when the family does — `pipeline_tests::
/// mask_property_order_covers_every_parsed_mask_property` walks
/// `Property`'s own `name()` for each `Property::Mask*` variant and fails
/// if a name is missing here, so a future `mask-border` cannot land
/// without either an entry or a deliberate decision to leave it out.
pub(crate) const MASK_PROPERTY_ORDER: &[&str] = &[
    "mask",
    "mask-image",
    "mask-mode",
    "mask-position",
    "mask-repeat",
    "mask-clip",
    "mask-origin",
    "mask-size",
    "mask-composite",
    "mask-type",
    "-webkit-mask",
    "-webkit-mask-image",
    "-webkit-mask-mode",
    "-webkit-mask-position",
    "-webkit-mask-position-x",
    "-webkit-mask-position-y",
    "-webkit-mask-repeat",
    "-webkit-mask-repeat-x",
    "-webkit-mask-repeat-y",
    "-webkit-mask-clip",
    "-webkit-mask-origin",
    "-webkit-mask-size",
    "-webkit-mask-composite",
    "-webkit-mask-box-image",
    "-webkit-mask-box-image-source",
    "-webkit-mask-box-image-slice",
    "-webkit-mask-box-image-width",
    "-webkit-mask-box-image-outset",
    "-webkit-mask-box-image-repeat",
];

/// The CSS Masking 1 property this declaration is, as the author spelled
/// it, or `None` for anything outside the family.
///
/// The shorthand reports itself as `mask` rather than expanding into the
/// eight longhands it sets: the author wrote one declaration and wants to
/// read about one declaration. Legacy `-webkit-` aliases arrive as
/// [`Property::Unknown`] (they are deliberately never parsed — see
/// [`crate::style::css::parse::is_legacy_mask_alias`]) and are recognised
/// by name off [`MASK_PROPERTY_ORDER`], which is also where the returned
/// `&'static str` comes from.
fn mask_property_name(property: &Property) -> Option<&'static str> {
    match property {
        Property::Mask(_) => Some("mask"),
        Property::MaskImage(_) => Some("mask-image"),
        Property::MaskMode(_) => Some("mask-mode"),
        Property::MaskPosition(_) => Some("mask-position"),
        Property::MaskRepeat(_) => Some("mask-repeat"),
        Property::MaskClip(_) => Some("mask-clip"),
        Property::MaskOrigin(_) => Some("mask-origin"),
        Property::MaskSize(_) => Some("mask-size"),
        Property::MaskComposite(_) => Some("mask-composite"),
        Property::MaskType(_) => Some("mask-type"),
        Property::CssWide { name, .. } => MASK_PROPERTY_ORDER
            .iter()
            .copied()
            .find(|known| known == name),
        Property::Unknown { name, .. }
            if crate::style::css::parse::is_legacy_mask_alias(name.as_str()) =>
        {
            MASK_PROPERTY_ORDER
                .iter()
                .copied()
                .find(|known| *known == name.as_str())
        }
        _ => None,
    }
}

/// Would this element's *computed* mask change what gets painted?
///
/// The one thing that can: a mask reference. `mask-image: none` is the
/// initial value (CSS Masking 1 §4.2) and masks nothing, so a document
/// that writes it — or one whose `url(...)` a later declaration overrode
/// back to `none` — must stay silent, and a masking longhand with no
/// reference to act on (`mask-mode: alpha` alone) paints identically to
/// no declaration at all in a conforming UA. Warning on any of those
/// three would be noise, and noise is what gets a diagnostic filtered
/// out of the build log the one time it matters.
///
/// Issue 234 (M2) — delegated to the used-value tier's own
/// [`Mask::paints`](crate::style::computed::style::Mask::paints) rather
/// than re-reading the declared `mask_image` list. The rule is identical
/// (the assembler builds a layer per declared `mask-image` entry and
/// leaves the list empty when none of them is a reference), and putting
/// it in one place is what stops this diagnostic and the mask emit pass
/// from ever disagreeing about what counts as a mask.
///
/// Issue 234 (M3) — and now the backends paint *some* masks, so the
/// question this function answers narrowed from "is this a mask" to "is
/// this a mask nothing paints". The second half is
/// [`Mask::painted_layers`](crate::style::computed::style::Mask::painted_layers),
/// which the page assembler consults to decide what to paint; one
/// predicate, so an element cannot both be masked and be told it was
/// ignored.
///
/// Issue 234 (M6) took `mask-clip: no-clip` off that list — every
/// `mask-clip` value paints — and Issue 234 (M7) narrowed it again:
/// **multi-layer stacks and all four `mask-composite` operators paint**,
/// so none of those raises `W0037` any more, and Issue 234 (M5) made every
/// modelled source kind paint (raster, gradient, external SVG, and a
/// same-document `url(#id)` SVG `<mask>`). What still raises it, per that
/// predicate's own doc comment: a source the engine has no model for
/// (`image-set()`, `cross-fade()`, `element()`) and a layer with no source
/// at all. The test is
/// all-or-nothing over the stack, so one unpaintable layer means the
/// whole element is reported, which is what keeps this diagnostic and the
/// emit pass in agreement about a document that mixes the two.
fn computed_mask_paints(style: &crate::style::computed::style::ComputedStyle) -> bool {
    style.mask.paints() && style.mask.painted_layers().is_none()
}

/// The legacy-alias counterpart of [`computed_mask_paints`]: a
/// `-webkit-` alias that carries the reference itself, with a value that
/// is neither absent nor `none`.
///
/// These never reach a computed style (the parser leaves them
/// [`Property::Unknown`] on purpose), so the raw declaration text is all
/// there is to go on. It is read conservatively — non-empty and not the
/// `none` keyword — which over-reports only for a reference-bearing
/// shorthand that declares no reference (`-webkit-mask: luminance`), a
/// value no real stylesheet writes.
fn legacy_mask_alias_paints(name: &str, raw: &str) -> bool {
    if !crate::style::css::parse::is_legacy_mask_reference_alias(name) {
        return false;
    }
    let value = raw.trim();
    !value.is_empty() && !value.eq_ignore_ascii_case("none")
}

/// A short, author-recognisable identity for one element: `div`,
/// `div#hero`, `div#hero.banner`. Used as the `{$element}` argument of
/// `W0037` so the author can find the declaration that was dropped.
///
/// Bounded on purpose — at most two classes and 96 characters total.
/// `id` and `class` are attacker-controlled strings that land verbatim
/// in a formatted diagnostic message, and the message is retained in
/// `RenderResult::diagnostics` for the life of the render; a fuzz input
/// with a megabyte-long class list must not be able to grow the
/// diagnostic vector by a megabyte per element.
fn element_descriptor(dom: &crate::dom::Document, node_id: crate::dom::NodeId) -> String {
    const MAX_LEN: usize = 96;
    let Some(node) = dom.nodes().get(node_id.0 as usize) else {
        return "<element>".to_owned();
    };
    let crate::dom::NodeKind::Element {
        local_name,
        id,
        classes,
        ..
    } = &node.kind
    else {
        return "<element>".to_owned();
    };
    let mut out = local_name.to_string();
    if let Some(id) = id {
        if !id.is_empty() {
            out.push('#');
            out.push_str(id);
        }
    }
    for class in classes.iter().take(2) {
        if class.is_empty() {
            continue;
        }
        out.push('.');
        out.push_str(class);
    }
    if out.chars().count() > MAX_LEN {
        out = out.chars().take(MAX_LEN - 1).collect::<String>();
        out.push('…');
    }
    out
}

/// Issue 234 — raise one `W0037 MaskDeclarationIgnored` per element whose
/// CSS Masking 1 declarations were dropped, naming every masking property
/// the author put on it.
///
/// The gap this closed: when Issue 234 started, the whole family parsed
/// into `Property::Mask*` and computed onto `ComputedStyle.mask_*`, and
/// nothing downstream read any of it. Measured through the shipped CLI, a
/// `<div>` with `mask-image: url(mask.svg); mask-mode: alpha` rendered
/// byte-identically to the same `<div>` without it, at `exit=0`, and the
/// only thing the engine said about masking was a `W0003` naming the
/// *prefixed* property as unknown, which reads as "the standard one was
/// honoured". The page assembler now paints every mask
/// [`Mask::painted_layers`](crate::style::computed::style::Mask::painted_layers)
/// accepts (2.4.0), so this diagnostic covers what is left: a mask the
/// author declared and nothing paints.
///
/// ## Where it runs, and why here
///
/// Inside [`build_layout_artifacts`], the front-end
/// [`render_into`] and [`build_raster_artifacts_into`] share.
/// Both surfaces therefore report it from one implementation, which is
/// what keeps Issue 297's preview-vs-print diagnostic drift closed by
/// construction rather than by two lists staying in sync by hand.
///
/// ## Granularity: one per element
///
/// Not one per longhand. `mask: url(m.svg) alpha 50% / cover no-repeat
/// content-box border-box add` is one mistake; eight warnings for it is a
/// log nobody reads, and the CLI's per-code cap would then suppress the
/// *eighth element* rather than the eighth longhand. Not one per rule
/// either: a rule is where the author wrote the declaration, but an
/// element is where the dropped mask is visible, and it is the visible
/// thing the author has to go and pre-composite. A rule matching thirty
/// elements is thirty unmasked boxes on the sheet.
///
/// The consequence, stated so it is a decision and not an accident: a
/// masking declaration in a rule that matches **no** element is silent,
/// because nothing was rendered wrong. (`W0003` behaves the other way —
/// it walks the stylesheet — which is right for *that* code: an unknown
/// property name is a typo whether or not it matched.)
///
/// ## Reads only, so the output cannot move
///
/// Both inputs are borrowed immutably and nothing else is touched: this
/// function cannot perturb geometry or emitted bytes. That is a property
/// of the diagnostic pass only. The mask fields it reads are **not**
/// output-neutral: the page assembler and the PDF emitter paint from them,
/// so a change to what counts as a painted mask changes the output, and
/// has to change
/// [`Mask::painted_layers`](crate::style::computed::style::Mask::painted_layers)
/// (which both this pass and the assembler consult) rather than this
/// function alone.
fn collect_mask_ignored_diagnostics(
    dom: &crate::dom::Document,
    matched: &crate::style::css::cascade::MatchedRules,
    style_map: &crate::style::computed::tree::StyleMap,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    for (node_id, declarations) in matched {
        // Fast path for the overwhelming majority of elements: no
        // masking declaration matched, so there is nothing to decide.
        let mut names: Vec<&'static str> = Vec::new();
        let mut alias_paints = false;
        for declaration in declarations {
            let Some(name) = mask_property_name(&declaration.property) else {
                continue;
            };
            if let Property::Unknown {
                name: raw_name,
                raw,
            } = &declaration.property
            {
                alias_paints |= legacy_mask_alias_paints(raw_name.as_str(), raw);
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if names.is_empty() {
            continue;
        }
        let computed_paints = style_map
            .get(node_id)
            .is_some_and(|style| computed_mask_paints(style));
        if !computed_paints && !alias_paints {
            continue;
        }
        // Report in the documented order rather than cascade order, so
        // the message is stable for a given element regardless of which
        // rule contributed which longhand.
        let ordered: Vec<&str> = MASK_PROPERTY_ORDER
            .iter()
            .copied()
            .filter(|known| names.contains(known))
            .collect();
        let mut args = BTreeMap::new();
        args.insert("element".to_owned(), element_descriptor(dom, *node_id));
        args.insert("properties".to_owned(), ordered.join(", "));
        let diag = Diagnostic::from_code(
            DiagCode::MaskDeclarationIgnored,
            DiagCode::MaskDeclarationIgnored.default_severity(),
            None,
            args,
            bundle,
        );
        emit_capped(
            diagnostics,
            diag,
            PER_CODE_DIAGNOSTIC_CAP,
            DiagCode::ResourceLimitExceeded,
            || {
                let mut summary_args = BTreeMap::new();
                summary_args.insert("limit".to_owned(), "mask-declaration-ignored".to_owned());
                summary_args.insert(
                    "detail".to_owned(),
                    format!(
                        "more than {PER_CODE_DIAGNOSTIC_CAP} elements carry a CSS Masking 1 declaration the engine cannot paint; remainder suppressed"
                    ),
                );
                Diagnostic::from_code(
                    DiagCode::ResourceLimitExceeded,
                    Severity::Warning,
                    None,
                    summary_args,
                    bundle,
                )
            },
        );
    }
}

/// Issue 234 (M4) — raise one `W0038 MaskSourceUniformlyOpaque` per
/// element whose painted CSS mask reads a source channel that is fully
/// opaque on every pixel.
///
/// ## The failure this closes
///
/// `mask-mode`'s initial value is `match-source`, and CSS Masking 1 §4.3
/// resolves that to **alpha** for a raster image — measured against
/// Chrome 147 on all six source kinds (masking plan §A3). So the
/// declaration a designer actually writes,
///
/// ```css
/// mask: url(banner-mask.png) center / contain no-repeat;
/// ```
///
/// over a black-and-white PNG reads that PNG's *alpha*, which is 255
/// everywhere, and the black shape they drew is never consulted. Every
/// browser does the same; the engine is right and the author is
/// surprised. Without this diagnostic the surprise arrives as a press
/// proof, and the two things the author might have got wrong — "the
/// engine cannot paint my mask" (`W0037`) and "the engine painted my mask
/// and my mask does nothing" — are indistinguishable on the sheet while
/// having completely different fixes.
///
/// ## What it claims, and what it deliberately does not
///
/// Only the *source* is inspected, so the message claims only what the
/// source proves: the artwork's own shape has no effect. The mask's
/// placement rectangle still cuts — `mask-size: contain` on a
/// differently-proportioned box visibly does — and saying "your mask does
/// nothing" would be false there. A diagnostic that overstates is how a
/// true one gets filtered out of a build log.
///
/// ## Cost
///
/// Zero for a document with no painted mask: the walk short-circuits on
/// [`Mask::painted_layer`](crate::style::computed::style::Mask::painted_layer),
/// which is `None` for every element that declares no mask. For a masked
/// document it decodes each distinct (source, channel) pair once —
/// memoised below — through the same
/// [`otisk_image::coverage_plane`] both backends use, so the answer is
/// exactly the plane that will be painted and not a second reading of the
/// asset.
fn collect_mask_no_effect_diagnostics(
    dom: &crate::dom::Document,
    style_map: &crate::style::computed::tree::StyleMap,
    arena: &crate::box_tree::tree::BoxArena,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) {
    use crate::style::computed::style::MaskModeUsed;
    use crate::style::css::property::MaskModeValue;

    let mut memo: BTreeMap<(usize, bool), bool> = BTreeMap::new();
    for (node_id, style) in style_map {
        // Issue 234 (M7) — deliberately the **single-layer** narrowing of
        // the paint predicate, not the stack one. Over a stack the
        // composited coverage is a function of every layer and of the
        // operators between them: `exclude` and `subtract` turn
        // uniformly-opaque inputs into coverage that very much does cut,
        // so "your source's channel is opaque everywhere, therefore its
        // artwork does nothing" stops being provable from one source. A
        // diagnostic that overstates is how a true one gets filtered out
        // of a build log, so a stack stays silent.
        let Some(layer) = style.mask.painted_layer() else {
            continue;
        };
        // Issue 234 (M5) — `painted_layer()` now admits a gradient, an
        // external SVG and a `url(#m)` mask element as well, and this
        // collector deliberately stays behind on all three. Its contract
        // is that the answer is *exactly* the plane that will be painted,
        // read through the same `coverage_plane` (see the doc comment
        // above), and for those kinds that plane is built by the page
        // assembler from geometry this pass does not have. Guessing it a
        // second time here would be a second reading of the source, which
        // is the failure this whole lane is organised against; W0038
        // reports what it can prove and nothing else. Each kind falls out
        // on its own: a gradient and a `url(#m)` fragment have no
        // `asset_url()`, `used_mask_mode(None)` refuses the `url(#m)` row
        // it cannot resolve without the element, and an SVG carrier
        // reaches `coverage_plane` below and gets `None` from it, because
        // that function does not link a renderer.
        let (Some(used), Some(url)) = (layer.used_mask_mode(None), layer.source.asset_url()) else {
            continue;
        };
        let channel = match used {
            MaskModeUsed::Alpha => otisk_image::MaskCoverage::Alpha,
            MaskModeUsed::Luminance => otisk_image::MaskCoverage::Luminance,
        };
        let Some(image_id) = arena.image_index_by_url.get(url) else {
            // The asset never arrived; `W0011 ImageLoadFailed` already
            // said so and the element paints unmasked. A second warning
            // about the mask it does not have would be noise.
            continue;
        };
        let key = (image_id.idx(), matches!(used, MaskModeUsed::Alpha));
        let uniformly_opaque = *memo.entry(key).or_insert_with(|| {
            arena
                .images
                .get(image_id.idx())
                .and_then(|img| otisk_image::coverage_plane(&img.decoded, channel))
                .is_some_and(|plane| plane.bytes.iter().all(|&b| b == u8::MAX))
        });
        if !uniformly_opaque {
            continue;
        }
        let mut args = BTreeMap::new();
        args.insert("element".to_owned(), element_descriptor(dom, *node_id));
        args.insert(
            "mode".to_owned(),
            match layer.mode {
                MaskModeValue::Alpha => "alpha".to_owned(),
                MaskModeValue::Luminance => "luminance".to_owned(),
                MaskModeValue::MatchSource => "match-source".to_owned(),
            },
        );
        args.insert(
            "channel".to_owned(),
            match used {
                MaskModeUsed::Alpha => "alpha".to_owned(),
                MaskModeUsed::Luminance => "luminance".to_owned(),
            },
        );
        args.insert("source".to_owned(), url.to_owned());
        let diag = Diagnostic::from_code(
            DiagCode::MaskSourceUniformlyOpaque,
            DiagCode::MaskSourceUniformlyOpaque.default_severity(),
            None,
            args,
            bundle,
        );
        emit_capped(
            diagnostics,
            diag,
            PER_CODE_DIAGNOSTIC_CAP,
            DiagCode::ResourceLimitExceeded,
            || {
                let mut summary_args = BTreeMap::new();
                summary_args.insert(
                    "limit".to_owned(),
                    "mask-source-uniformly-opaque".to_owned(),
                );
                summary_args.insert(
                    "detail".to_owned(),
                    format!(
                        "more than {PER_CODE_DIAGNOSTIC_CAP} elements carry a painted CSS mask whose source cuts nothing; remainder suppressed"
                    ),
                );
                Diagnostic::from_code(
                    DiagCode::ResourceLimitExceeded,
                    Severity::Warning,
                    None,
                    summary_args,
                    bundle,
                )
            },
        );
    }
}
