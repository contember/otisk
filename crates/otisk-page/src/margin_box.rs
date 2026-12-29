//! Issue 51 — `@page` margin-box emission.
//!
//! Margin boxes (`@top-left { content: ... }` and the five siblings)
//! render text inside the page's margin strips: the top strip
//! (`y ∈ [0, margins.top]`) for `@top-*`, the bottom strip
//! (`y ∈ [page.h - margins.bottom, page.h]`) for `@bottom-*`. Each
//! strip is split into three equal horizontal thirds; the left / center
//! / right slot owns its third.
//!
//! ## Pipeline integration
//!
//! Margin-box content is a pure function of `(page index, page count,
//! parsed margin-box rules)` — the same input that drives Issue 49's
//! page-counter substitution. The pipeline runs the emit pass **after**
//! [`crate::apply_per_page_geometry`] (so per-page `margins`
//! reflect any `@page :first` / `:left` / `:right` overrides) and
//! **before** [`crate::substitute_page_counters`] (so any
//! `counter(page)` / `counter(pages)` placeholder glyphs we emit get
//! rewritten by the post-layout pass).
//!
//! ## Determinism
//!
//! `emit_margin_boxes` mutates each page's `fragments` vec by appending
//! freshly-shaped glyph fragments at deterministic positions. The
//! rustybuzz shape pass is deterministic for identical input
//! (`(text, font, font_size)`); the slot rectangle is computed by pure
//! arithmetic on already-resolved point values; the alignment helper is
//! a single subtraction. Two renders of the same document produce
//! byte-identical fragment vectors.
//!
//! ## WASM parity invariant
//!
//! The emit pass short-circuits on three layers:
//!
//! 1. Documents whose stylesheet contains no `@page` rule with a non-
//!    empty `margin_boxes` vec skip the entire walk. The 5 baseline
//!    WASM-parity fixtures (none of which declare margin boxes) hit
//!    this layer.
//! 2. Pages whose resolved margin-box list is empty (e.g. an
//!    `@page :first` with margin boxes on page 1 but no rule on
//!    pages 2 / 3) pass through with no rewrite.
//! 3. Margin boxes whose resolved `content` is empty (no `content`
//!    declaration, or `content: none`, or `content: ""`) are silently
//!    skipped — no glyph fragments emitted.
//!
//! Any change that breaks any of these short-circuits will shift the
//! SHA-256 hashes in `tests/wasm_parity.rs`.
//!
//! ## Layout model
//!
//! Each margin box has a single-line layout: the content string is
//! shaped end-to-end and placed at the slot's `y` baseline, horizontally
//! anchored according to the slot's default alignment. Multi-line text
//! and overflow handling are Phase 4 follow-ups — the typical use of
//! margin boxes is a 1–3 word header / footer that easily fits on one
//! line.

use crate::fragment::{Fragment, PlacedGlyph};
use crate::Document;
use otisk_layout::inline::{FontHandle, FontProvider, FontStyle, GlyphFragment};
use otisk_style::atom::AtomString;
use otisk_style::computed::counters::format_counter;
use otisk_style::css::property::{
    ContentItem, ContentValue, FontStyleValue, PageCounterKind, PageCounterRef, PageCounterTag,
};
use otisk_style::css::value::Color;
use otisk_style::css::{MarginBoxSlot, ParsedMarginBox, ParsedPageRule};
use otisk_style::running::RunningElements;
use otisk_text::DEFAULT_FAMILY;

/// One resolved margin box ready to emit. Built per-page by the
/// pipeline: the cascade of `@page` rules per CSS Paged Media 3 §3.4 is
/// folded onto the bare-page margin-box list and any `:first` /
/// `:left` / `:right` per-page additions.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedMarginBox {
    /// Which slot the box occupies (drives the slot rectangle).
    pub slot: MarginBoxSlot,
    /// Pre-substitution text. May contain ASCII `'0'` placeholder
    /// characters for `counter(page)` / `counter(pages)` references —
    /// the [`PageCounterRef`] list records their byte ranges so the
    /// Issue 49 substitution pass can rewrite them.
    pub text: String,
    /// `counter(page)` / `counter(pages)` placeholder ranges inside
    /// [`Self::text`]. Empty for static content.
    pub page_counter_refs: Vec<PageCounterRef>,
    /// Resolved fill colour. The shape pass sets this on every emitted
    /// glyph.
    ///
    /// Issue 98 (closes DEVIATIONS 73.E) — typed [`Color`] so margin-box
    /// text honours author-declared `cmyk(...)` / `device-cmyk(...)` /
    /// `color(--name …)` end-to-end under a CMYK output intent.
    pub color: Color,
    /// Resolved font size in points.
    pub font_size_pt: f32,
    /// Resolved font family chain. Empty falls back to the bundled
    /// default family.
    pub font_family: Vec<AtomString>,
    /// Issue 378 — resolved `font-weight` (1..=1000). Margin boxes carry
    /// no own `font-weight` declaration (the parser doesn't accept one),
    /// so this is always the inherited document-root value; threaded into
    /// the font lookup so a bold body face yields bold folios.
    pub font_weight: u16,
    /// Issue 378 — resolved `font-style`. Inherited from the document
    /// root (no margin-box own declaration); threaded into the font
    /// lookup so an italic body face yields italic folios.
    pub font_style: FontStyleValue,
    /// Issue 378 — resolved `letter-spacing` in points. Inherited from
    /// the document root; added between adjacent glyph advances in the
    /// single-line shape path so tracked body text yields tracked folios.
    pub letter_spacing: f32,
    /// Issue 286 — `element(<name>)` references in this margin box's
    /// `content` value, in source order. Each entry is the
    /// author-chosen running-element identifier.
    ///
    /// When the margin-box emit pass sees a non-empty list, it
    /// consults `arena.running_elements` for each name and, on a hit,
    /// re-lays the registered box's subtree constrained to the
    /// margin-box geometry. The element's full CSS (font, color,
    /// padding, …) is preserved end-to-end.
    ///
    /// Empty for the existing Issue-52 text-only path: a margin box
    /// whose `content` is `string(<name>)` or `counter()` or string
    /// literal has no element references and uses the single-line
    /// shape-and-paint pipeline. The WASM-parity baseline fixtures
    /// hit this branch (no `element()` reference in any rule).
    pub element_refs: Vec<String>,
}

/// Issue 378 — the document-root (`<body>`) computed font/colour values
/// that a margin box inherits when it declares no own value.
///
/// Per css-page-3 §7.2 the page context — and therefore each margin box
/// — inherits inherited properties from the ROOT element. Issue 123
/// already threaded `color` through this seam; Issue 378 widens it to the
/// full inherited font set so folios / running heads render in the book
/// face at the book size by default. An author declaration inside the
/// margin box (`@bottom-center { font-size: 9pt }`) still wins — only the
/// properties the parser accepts on a margin box (`color`, `font-size`,
/// `font-family`) can be overridden; `font-weight` / `font-style` /
/// `letter-spacing` always take the inherited value (the parser exposes
/// no margin-box surface for them today).
#[derive(Clone, Debug, PartialEq)]
pub struct BodyFontDefaults {
    /// Document-root `color` (Issue 123).
    pub color: Color,
    /// Document-root `font-size` in points.
    pub font_size_pt: f32,
    /// Document-root `font-family` fallback chain. Empty falls back to
    /// the bundled default family.
    pub font_family: Vec<AtomString>,
    /// Document-root `font-weight` (1..=1000).
    pub font_weight: u16,
    /// Document-root `font-style`.
    pub font_style: FontStyleValue,
    /// Document-root `letter-spacing` in points.
    pub letter_spacing: f32,
}

impl Default for BodyFontDefaults {
    fn default() -> Self {
        Self {
            color: Color::Rgb(otisk_style::css::value::Rgb::new(0, 0, 0)),
            font_size_pt: otisk_style::computed::style::DEFAULT_FONT_SIZE_PT,
            font_family: vec![AtomString::from(DEFAULT_FAMILY)],
            font_weight: 400,
            font_style: FontStyleValue::Normal,
            letter_spacing: 0.0,
        }
    }
}

/// Resolve the margin-box list for a given 1-based `page_index`.
///
/// CSS Paged Media 3 §3.4: walk every matching `@page` rule in cascade
/// order (Default-bucket rules in source order, then parity, then
/// `:first`) and merge the margin boxes targeting the same slot
/// **per declaration** (Issue 415): each of `content` / `color` /
/// `font-size` / `font-family` is folded individually — a later rule's
/// declared property overrides, its undeclared properties inherit the
/// earlier value. `@page { @bottom-center { content: counter(page) } }
/// @page :first { @bottom-center { color: red } }` therefore recolors
/// the inherited folio on page 1 instead of blanking it (the old
/// whole-box `insert` replaced the slot with a `content: None` box).
///
/// Returns the resolved margin-box list in slot order so the page
/// assembler emits fragments in a deterministic order (which keeps the
/// per-page byte output byte-stable across renders).
///
/// Issue 418 — `total_pages` is the laid-out document's page count
/// (known here because margin boxes resolve per page *after*
/// pagination); it sizes the `counter(pages)` placeholder reservation
/// exactly, and `page_index_1_based` sizes the `counter(page)` one.
#[must_use]
pub fn resolve_margin_boxes_for_page(
    page_index_1_based: u32,
    total_pages: usize,
    page_rules: &[ParsedPageRule],
    body_defaults: &BodyFontDefaults,
    page_strings: &std::collections::BTreeMap<String, String>,
    running_elements: &RunningElements,
) -> Vec<ResolvedMarginBox> {
    resolve_margin_boxes_for_named_page(
        page_index_1_based,
        None,
        total_pages,
        page_rules,
        body_defaults,
        page_strings,
        running_elements,
    )
}

/// [`resolve_margin_boxes_for_page`] for a page named `page_name` (CSS
/// Paged Media 3 §3.3): its `@page <name>` margin boxes join the cascade.
#[must_use]
pub fn resolve_margin_boxes_for_named_page(
    page_index_1_based: u32,
    page_name: Option<&str>,
    total_pages: usize,
    page_rules: &[ParsedPageRule],
    body_defaults: &BodyFontDefaults,
    page_strings: &std::collections::BTreeMap<String, String>,
    running_elements: &RunningElements,
) -> Vec<ResolvedMarginBox> {
    // Issue 415 — walk every matching rule in cascade order (shared
    // iterator from `at_page.rs` — Default-bucket rules in source
    // order, then parity, then `:first`) and fold each margin box's
    // declared properties into the per-slot merged box. A later box's
    // declared field overrides; its `None` fields inherit the earlier
    // value.
    let mut by_slot: std::collections::BTreeMap<u8, ParsedMarginBox> =
        std::collections::BTreeMap::new();
    for rule in crate::at_page::matching_named_rules_in_cascade_order(
        page_index_1_based,
        page_name,
        page_rules,
    ) {
        for mb in &rule.margin_boxes {
            // The slot's discriminant ordering is the cascade
            // collapsing key. Encode each slot to a fixed u8 so two
            // `@top-left` rules in different specificity buckets collide
            // into the same map entry.
            let merged = by_slot
                .entry(slot_key(mb.slot))
                .or_insert_with(|| ParsedMarginBox {
                    slot: mb.slot,
                    ..ParsedMarginBox::default()
                });
            if mb.content.is_some() {
                merged.content = mb.content.clone();
            }
            if mb.color.is_some() {
                merged.color = mb.color.clone();
            }
            if mb.font_size.is_some() {
                merged.font_size = mb.font_size;
            }
            if mb.font_family.is_some() {
                merged.font_family = mb.font_family.clone();
            }
            // Diagnostics for bad declarations are pumped at parse
            // time; carry the tally across the merge for honesty.
            merged.invalid_declarations = merged
                .invalid_declarations
                .saturating_add(mb.invalid_declarations);
        }
    }

    // Materialise into `ResolvedMarginBox` in slot order.
    by_slot
        .into_values()
        .filter_map(|mb| {
            resolve_one(
                &mb,
                page_index_1_based,
                total_pages,
                body_defaults,
                page_strings,
                running_elements,
            )
        })
        .collect()
}

/// Stable per-slot key for `BTreeMap` ordering. Slot order is fixed in
/// source order (top-left → top-center → top-right → bottom-left →
/// bottom-center → bottom-right) so the emitted fragments land in the
/// same vector position across renders.
fn slot_key(slot: MarginBoxSlot) -> u8 {
    match slot {
        MarginBoxSlot::TopLeft => 0,
        MarginBoxSlot::TopCenter => 1,
        MarginBoxSlot::TopRight => 2,
        MarginBoxSlot::BottomLeft => 3,
        MarginBoxSlot::BottomCenter => 4,
        MarginBoxSlot::BottomRight => 5,
    }
}

/// Materialise one [`ParsedMarginBox`] into a [`ResolvedMarginBox`].
/// Returns `None` when the box has no `content` or its `content`
/// resolves to an empty string — the caller drops them from the list
/// so the emit walk doesn't even shape them.
fn resolve_one(
    mb: &ParsedMarginBox,
    page_index_1_based: u32,
    total_pages: usize,
    body_defaults: &BodyFontDefaults,
    page_strings: &std::collections::BTreeMap<String, String>,
    running_elements: &RunningElements,
) -> Option<ResolvedMarginBox> {
    let content = mb.content.as_ref()?;
    let mut refs: Vec<PageCounterRef> = Vec::new();
    let mut element_refs: Vec<String> = Vec::new();
    let text = content_to_text(
        content,
        &mut refs,
        &mut element_refs,
        page_index_1_based,
        total_pages,
        page_strings,
        running_elements,
    );
    // Issue 286 — a margin box with only `element(<name>)` references
    // and no other content may legitimately resolve to an empty text
    // string (the registered running element's plain-text fallback
    // wasn't recorded, or the resolver didn't bake it in). Keep the
    // box around in that case so the box-paint path can still find
    // the registered subtree and re-lay it.
    if text.is_none() && element_refs.is_empty() {
        return None;
    }
    let text = text.unwrap_or_default();
    Some(ResolvedMarginBox {
        slot: mb.slot,
        text,
        page_counter_refs: refs,
        // Issue 98 — typed `Color`. Margin-box `color` declarations
        // ride straight through; absent declarations inherit the
        // cascaded body `color` verbatim (CMYK / `color(--name …)`
        // declarations survive end-to-end).
        color: mb
            .color
            .clone()
            .unwrap_or_else(|| body_defaults.color.clone()),
        font_size_pt: mb.font_size.unwrap_or(body_defaults.font_size_pt),
        font_family: match &mb.font_family {
            // The CSS font-family value is parsed into a comma-joined
            // AtomString by `parse_font_family_value`; recover the
            // ordered chain by splitting on `,` so the font-cache
            // lookup sees each name independently.
            Some(joined) => joined
                .as_str()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(AtomString::from)
                .collect(),
            None => body_defaults.font_family.clone(),
        },
        // Issue 378 — `font-weight` / `font-style` / `letter-spacing`
        // have no margin-box parser surface, so they always inherit the
        // document-root computed value. Threading them lets bold / italic
        // / tracked body faces propagate to folios and running heads.
        font_weight: body_defaults.font_weight,
        font_style: body_defaults.font_style,
        letter_spacing: body_defaults.letter_spacing,
        // Issue 286 — every `element(<name>)` in source order. The
        // emit pass uses this to decide between the legacy single-
        // line shape path and the new full-subtree paint path.
        element_refs,
    })
}

/// Resolve a [`ContentValue`] to a plain string. Mirrors the box-tree
/// builder's [`otisk_box_tree::build::resolve_content_to_string`] in
/// purpose: string fragments concatenate verbatim, `counter(page)` /
/// `counter(pages)` emit an ASCII `'0'` placeholder run with the
/// matching [`PageCounterRef`] recorded, and unsupported items (author
/// counters that survived the resolver, `attr()`, `url()`, …) are
/// silently dropped.
///
/// Issue 418 — honest reservation, exact form: margin boxes resolve
/// per page *after* pagination, so the resolved counter value is known
/// here. The placeholder is one `'0'` byte per character of the
/// formatted value (`page_index_1_based` for `counter(page)`,
/// `total_pages` for `counter(pages)`), so the single-line slot
/// alignment (centre / right anchor) is computed against the real
/// substituted width and a multi-digit value never overlaps the text
/// that follows it. Single-character values keep the pre-418
/// single-`'0'` placeholder byte-identical.
#[allow(clippy::too_many_arguments)]
fn content_to_text(
    content: &ContentValue,
    refs: &mut Vec<PageCounterRef>,
    element_refs: &mut Vec<String>,
    page_index_1_based: u32,
    total_pages: usize,
    page_strings: &std::collections::BTreeMap<String, String>,
    running_elements: &RunningElements,
) -> Option<String> {
    match content {
        ContentValue::Normal | ContentValue::None_ => None,
        ContentValue::Items(items) => {
            let mut out = String::new();
            for item in items {
                match item {
                    ContentItem::String(s) => out.push_str(s),
                    ContentItem::Counter { name, style } => {
                        if let Some(kind) = PageCounterKind::from_counter_name(name) {
                            // Issue 418 — size the reservation from
                            // the exact formatted value (see the
                            // function doc above). The '0' bytes are
                            // pure width carriers — the Issue-49
                            // post-layout pass identifies the glyphs
                            // via the inline layer's `page_counter`
                            // tag and replaces the run with the
                            // re-shaped resolved value,
                            // right-anchored at the run's right edge.
                            let value: i32 = match kind {
                                PageCounterKind::Page => {
                                    i32::try_from(page_index_1_based).unwrap_or(i32::MAX)
                                }
                                PageCounterKind::Pages => {
                                    i32::try_from(total_pages).unwrap_or(i32::MAX)
                                }
                            };
                            let reserve = format_counter(value, *style).chars().count().max(1);
                            let byte_start = out.len();
                            for _ in 0..reserve {
                                out.push('0');
                            }
                            let byte_end = out.len();
                            refs.push(PageCounterRef {
                                byte_start,
                                byte_end,
                                kind,
                                style: *style,
                            });
                        }
                        // Non-page-flow counters: dropped (the Issue 48
                        // resolver should have rewritten them to
                        // `String` already; we can't re-resolve here
                        // without re-running the resolver against a
                        // synthetic DOM, which is out of scope).
                    }
                    // Issue 52 — `string(<name>)`. The per-page rolling
                    // map already encodes the "latest-seen at-or-before
                    // the current page wins" rule (built before the
                    // margin-box pass runs), so we resolve inline.
                    // Unknown names emit nothing — same disposition as
                    // CSS Generated Content 3 §2 for unresolved
                    // counter() references.
                    ContentItem::StringRef { name } => {
                        if let Some(value) = page_strings.get(name) {
                            out.push_str(value);
                        }
                    }
                    // Issue 52 / Issue 286 — `element(<name>)`.
                    // Document-scoped: the running-element map
                    // carries one entry per running-element name
                    // (latest declaration in document order wins).
                    //
                    // Issue 52 (the original surface) baked the
                    // element's plain-text content directly into
                    // the margin-box text — the resulting single-
                    // line shaped run was painted via the legacy
                    // glyph emit path. Issue 286 widens this: every
                    // `element()` reference is also recorded in
                    // `element_refs` so the box-paint path
                    // can look up the registered subtree in
                    // `arena.running_elements` and re-lay it
                    // constrained to the margin-box geometry,
                    // preserving the element's CSS (font, color,
                    // padding, …) end-to-end. Unknown names emit
                    // nothing — same disposition as CSS Generated
                    // Content 3 §2 for unresolved counter()
                    // references.
                    ContentItem::ElementRef { name } => {
                        element_refs.push(name.clone());
                        if let Some(value) = running_elements.get(name) {
                            out.push_str(value);
                        }
                    }
                    ContentItem::Counters { .. } => {
                        // Issue 85 — `counters()` in a margin-box
                        // context. The Issue 48 resolver runs over the
                        // body cascade only; margin-box `content`
                        // values reach this resolver still carrying
                        // the typed `Counters` variant. The counter
                        // environment at the page-flow boundary is not
                        // recorded, so we cannot reproduce nested
                        // values here — silently drop (margin-box
                        // counter use is documented as `counter(page)`
                        // / `counter(pages)` only).
                    }
                    ContentItem::Attr { .. } => {
                        // Issue 108 — `attr()` is documented for
                        // pseudo-elements that have an originating
                        // element (`::before` / `::after` /
                        // `::footnote-marker` / `::footnote-call`).
                        // A margin-box `content:` value has no
                        // originating DOM element (it belongs to a
                        // page-flow `@page { @top-left { … } }`
                        // bucket), so `attr()` here resolves to the
                        // empty string by definition. Silently
                        // drop.
                    }
                    ContentItem::Url { .. } => {
                        // Issue 108 — `url()` in a margin-box
                        // context likewise has no inline-image
                        // emission today (the margin-box pipeline
                        // emits glyph fragments only). Phase 6 may
                        // wire image rendering for margin boxes.
                        // Silently drop.
                    }
                    ContentItem::TargetCounter(_) => {
                        // Issue 329 — `target-counter()` (auto TOC
                        // folios) resolves against body-flow element
                        // positions; it has no meaning in a per-page
                        // margin box. Silently drop.
                    }
                    ContentItem::Leader { .. } => {
                        // Issue 377 — `leader()` dot leaders are a
                        // body-flow line-fill construct (TOC entries);
                        // they have no meaning in a fixed-width margin
                        // box (a running header/footer line is not
                        // justified to fill). Silently drop.
                    }
                    ContentItem::Other(_) => {
                        // Forward-compat sink (`open-quote`,
                        // `close-quote`, future image functions).
                    }
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
    }
}

/// Emit margin-box glyph fragments into every page's fragment list.
///
/// This is the Issue 51 post-layout pass invoked from the engine
/// pipeline. It runs after the per-page geometry cascade
/// ([`crate::apply_per_page_geometry`]) and before the page-
/// counter substitution ([`crate::substitute_page_counters`]) so
/// the substitution pass also rewrites any `counter(page)` /
/// `counter(pages)` placeholders emitted from margin boxes.
///
/// `body_defaults` carries the document root's cascaded inherited
/// font/colour values (Issue 123 color + Issue 378 font); margin boxes
/// that don't declare their own `color` / `font-size` / `font-family`
/// inherit from it, and `font-weight` / `font-style` / `letter-spacing`
/// always take the inherited value (no margin-box parser surface).
#[allow(clippy::too_many_arguments)]
pub fn emit_margin_boxes(
    document: &mut Document,
    page_rules: &[ParsedPageRule],
    body_defaults: &BodyFontDefaults,
    per_page_strings: &otisk_style::running::PerPageStrings,
    running_elements: &RunningElements,
    arena: &otisk_box_tree::tree::BoxArena,
    font_provider: &dyn FontProvider,
) {
    // Layer 1 short-circuit: no rule carries a non-empty margin_boxes
    // list. The 5 WASM-parity baseline fixtures hit this. Walking
    // every rule's `margin_boxes.is_empty()` is O(N) in rule count
    // but each check is one indirection; for the typical zero-rule
    // doc the cost is a single bool.
    let has_any_margin_box = page_rules.iter().any(|r| !r.margin_boxes.is_empty());
    if !has_any_margin_box {
        return;
    }

    let empty_strings: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    // Issue 418 — the page count is settled (this pass runs after
    // pagination); it sizes the exact `counter(pages)` placeholder
    // reservation inside `resolve_margin_boxes_for_page`.
    let total_pages = document.pages.len();
    for (i, page) in document.pages.iter_mut().enumerate() {
        // Issue 318 — **the blank-page decision.** A page that exists
        // only because a `break-before: recto | verso` had to skip a
        // page of the wrong side carries *nothing*: no running head, no
        // folio, no rule, no ornament. That is near-universal house
        // practice — a reader who turns to the blank verso facing a
        // chapter opening and finds a running head reading the title of
        // the chapter that just ended sees a mistake, and so does the
        // publisher's proofreader. The page is still counted (the folio
        // it does not print is still spent), so `counter(page)` on the
        // following recto is right and a `target-counter()` reference
        // across the blank resolves to the true folio.
        //
        // The page is *skipped*, not blanked after the fact: nothing is
        // resolved, shaped or measured for it. The `@page :blank`
        // selector would be the CSS surface for overriding this — it is
        // deliberately NOT built here (see the Issue 318 ledger), because
        // `PageSelector::matches` is a pure function of the page index
        // and teaching it about blankness means threading layout output
        // into every `@page` descriptor resolver. That is not free, and
        // the issue says not to build it unless it is.
        if page.is_inserted_blank {
            continue;
        }
        let page_index_1_based = (i as u32).saturating_add(1);
        let page_strings = per_page_strings.get(i).unwrap_or(&empty_strings);
        let resolved = resolve_margin_boxes_for_named_page(
            page_index_1_based,
            page.name.as_deref(),
            total_pages,
            page_rules,
            body_defaults,
            page_strings,
            running_elements,
        );
        // Layer 2 short-circuit: page has no resolved margin boxes
        // (e.g. only `@page :first { @top-center { ... } }` exists and
        // the current page is page 2). Pass-through — no rewrite.
        if resolved.is_empty() {
            continue;
        }

        let page_width = page.size.width();
        let page_height = page.size.height();
        for mb in &resolved {
            // Issue 286 — dispatch: when the margin box references at
            // least one running element AND that element is
            // registered in `arena.running_elements`, take the new
            // box-paint path. The path re-lays the registered
            // subtree constrained to the margin-box geometry and
            // paints the resulting fragments — preserving the
            // element's CSS (font, color, padding, …) end-to-end.
            //
            // When the lookup misses (unknown identifier) OR the
            // box has no element refs, fall back to the legacy
            // Issue 51 / Issue 52 single-line shape path. This
            // keeps the WASM-parity baseline byte-identical for the
            // existing 5 fixtures (none of which reference an
            // `element()`).
            let has_resolved_element_ref = mb
                .element_refs
                .iter()
                .any(|n| arena.running_elements.contains_key(n));
            if has_resolved_element_ref {
                emit_running_element_margin_box(
                    page,
                    mb,
                    page_width,
                    page_height,
                    page.margins.top,
                    page.margins.right,
                    page.margins.bottom,
                    page.margins.left,
                    &resolved,
                    arena,
                    font_provider,
                );
                continue;
            }
            emit_one_margin_box(
                page,
                mb,
                page_width,
                page_height,
                page.margins.top,
                page.margins.right,
                page.margins.bottom,
                page.margins.left,
                font_provider,
            );
        }
    }
}

/// Issue 286 / 287 — emit a margin box whose `content: element(<name>)`
/// resolves to a registered running element.
///
/// Looks up each name in `element_refs` against
/// `arena.running_elements`, runs a fresh BFC sub-layout (Issue 287)
/// over the registered subtree at the slot width, and emits the
/// resulting fragments at the slot's `(x, y)` origin.
///
/// **Issue 287 — `display: flex` carrier semantics.** The Issue 286 v1
/// MVP routed every running element through `measure_inline_block`,
/// which flattens block / flex / table children to inline runs. That
/// dropped the `<footer display:flex; justify-content: space-between>`
/// two-column layout — the canonical invoice footer band collapsed to
/// one wrapping line. Issue 287 swaps `measure_inline_block` for
/// [`otisk_layout::block::layout_subtree_at`] with
/// [`SubtreeRootShape::OwnDisplay`], so the running element's own
/// `display` drives the layout: flex containers lay their children out
/// as flex items, blocks stack vertically, tables run the table-
/// layout pass.
///
/// Multiple `element()` references in a single `content` list are
/// concatenated vertically in source order. A reference whose name
/// has no entry in `arena.running_elements` is silently skipped —
/// matching CSS Generated Content 3 §2's "unresolved reference"
/// disposition for missing counter / string lookups.
#[allow(clippy::too_many_arguments)]
fn emit_running_element_margin_box(
    page: &mut crate::Page,
    mb: &ResolvedMarginBox,
    page_width: f32,
    _page_height: f32,
    margin_top: f32,
    margin_right: f32,
    margin_bottom: f32,
    margin_left: f32,
    resolved: &[ResolvedMarginBox],
    arena: &otisk_box_tree::tree::BoxArena,
    font_provider: &dyn FontProvider,
) {
    // Slot rectangle: per CSS Paged Media 3 §5.3.4, the strip is split
    // into present margin boxes. The legacy text path uses fixed thirds
    // (centre-third for `*-center`); the running-element path adopts a
    // pragmatic approximation matching Chrome's invoice rendering — when
    // a `*-center` margin box is the only present box in its half of
    // the strip, it expands to take the unused thirds. The other-half
    // boxes (corner / opposite slot) retain their third-width
    // allocation so the legacy text path stays byte-identical.
    let strip_x = margin_left;
    let strip_w = (page_width - margin_left - margin_right).max(0.0);
    let third_w = strip_w / 3.0;

    // Identify presence of adjacent slots in the same horizontal strip.
    let mb_is_top = mb.slot.is_top();
    let mb_is_bottom = mb.slot.is_bottom();
    let adjacent_present = |target: MarginBoxSlot| -> bool {
        resolved.iter().any(|other| {
            std::ptr::eq(other, mb).not()
                && other.slot == target
                && (!other.text.is_empty() || !other.element_refs.is_empty())
        })
    };
    use std::ops::Not;
    let (left_slot, right_slot) = if mb_is_top {
        (MarginBoxSlot::TopLeft, MarginBoxSlot::TopRight)
    } else if mb_is_bottom {
        (MarginBoxSlot::BottomLeft, MarginBoxSlot::BottomRight)
    } else {
        return; // Side-middle slots: deferred (parser doesn't route).
    };
    let left_present = adjacent_present(left_slot);
    let right_present = adjacent_present(right_slot);

    // Per-slot (x, available_width). For `*-left` and `*-right` the
    // partition mirrors the legacy path (a strict horizontal third).
    // For `*-center` carrying a running element, we expand the slot
    // into the unused adjacent thirds and — when an adjacent box IS
    // present — still grant the running element most of the strip
    // width, leaving only a narrow "right-aligned-text" reserve for
    // the present adjacent slot. This matches Chrome's invoice
    // rendering: the `<footer display:flex; justify-content:space-
    // between>` carrier reaches close to the strip's right edge so
    // its right flex item anchors at the strip's right edge, while
    // the `@bottom-right { content: "Page X of Y" }` still renders
    // right-aligned just past the running element's right edge.
    //
    // The reserve width is a fixed `strip_w / 6` (≈ half a strip
    // third) — small enough for a single-line page counter / short
    // metadata, large enough that the visual overlap of two single-
    // line texts at distinct y baselines does not collide. A v2 of
    // CSS Paged Media §5.3.4 (per-slot max-content sizing) is out of
    // scope for Issue 287.
    let reserve = strip_w / 6.0;
    let (third_x, available_w) = match mb.slot.horizontal_third() {
        0 => (strip_x, third_w),
        2 => (strip_x + 2.0 * third_w, third_w),
        _ => match (left_present, right_present) {
            (true, true) => (strip_x + reserve, strip_w - 2.0 * reserve),
            (true, false) => (strip_x + reserve, strip_w - reserve),
            (false, true) => (strip_x, strip_w - reserve),
            (false, false) => (strip_x, strip_w),
        },
    };
    let available_w = available_w.max(0.0);
    if available_w <= 0.0 {
        return;
    }

    // Vertical band: top strip is `[0, margin_top]`, bottom strip is
    // `[page_height - margin_bottom, page_height]`. Same arithmetic as
    // the legacy emit path (`emit_one_margin_box`).
    let page_h = page.size.height();
    let (band_y, band_h) = if mb.slot.is_top() {
        (0.0, margin_top)
    } else if mb.slot.is_bottom() {
        (page_h - margin_bottom, margin_bottom)
    } else {
        // Side-middle slots — deferred to Issue 51.1; the parser
        // doesn't route any rule here today.
        return;
    };

    // Issue 287 — run a fresh BFC sub-layout for every referenced
    // running element. The sub-layout respects the element's own
    // `display` (flex / block / table); the cell-subtree case
    // continues to use `SubtreeRootShape::Cell` (synthetic
    // flex/column root) via `layout_cell_subtree_with_table_sizes`.
    let mut measurer = otisk_layout::inline::EngineInlineMeasurer::new(arena, font_provider);
    let empty_table_sizes: std::collections::BTreeMap<otisk_box_tree::tree::BoxId, (f32, f32)> =
        std::collections::BTreeMap::new();
    let mut subtrees: Vec<(otisk_box_tree::tree::BoxId, otisk_layout::block::LayoutTree)> =
        Vec::new();
    let mut total_h: f32 = 0.0;
    for name in &mb.element_refs {
        let Some(box_id) = arena.running_elements.get(name).copied() else {
            continue;
        };
        let subtree = otisk_layout::block::layout_subtree_at(
            arena,
            box_id,
            available_w,
            &empty_table_sizes,
            otisk_layout::block::SubtreeRootShape::OwnDisplay,
            &mut measurer,
        );
        let root_h = subtree.boxes.get(&box_id).map_or(0.0, |r| r.h);
        total_h += root_h;
        subtrees.push((box_id, subtree));
    }
    if subtrees.is_empty() {
        return;
    }

    // Centre the stack vertically inside the band. `total_h` may
    // exceed `band_h` (a tall running element); in that case we
    // anchor at the top of the band and let the overflow extend
    // beyond — the v1 disposition matches Chrome's "no clipping"
    // behaviour for margin boxes.
    let stack_top_y = if total_h <= band_h {
        band_y + (band_h - total_h) / 2.0
    } else {
        band_y
    };

    let mut y_cursor = stack_top_y;
    for (root_box_id, subtree) in &subtrees {
        let root_rect = subtree.boxes.get(root_box_id).copied();
        let root_h = root_rect.map_or(0.0, |r| r.h);
        // Origin where the running element's content-box top-left lands
        // on the page. The sub-layout's coordinates are root-relative;
        // we add `(third_x, y_cursor)` to map them to page coordinates.
        let origin_x = third_x;
        let origin_y = y_cursor;
        paint_running_subtree(
            page,
            arena,
            &measurer,
            *root_box_id,
            subtree,
            origin_x,
            origin_y,
        );
        y_cursor += root_h;
    }
}

/// Issue 287 — paint a running-element subtree's fragments into a
/// page's fragment list. Walks the [`otisk_layout::block::LayoutTree`]
/// and emits per-box backgrounds + borders + inline glyphs, mirroring
/// the cell-subtree walker
/// (`crate::assemble::emit_cell_block_subtree`) but without the
/// page-break locator (margin boxes never span pages).
///
/// `origin_x` / `origin_y` are the page coordinates where the running
/// element's root rect's top-left should land. Per-descendant offsets
/// in the sub-layout add to these origins.
#[allow(clippy::too_many_arguments)]
fn paint_running_subtree(
    page: &mut crate::Page,
    arena: &otisk_box_tree::tree::BoxArena,
    measurer: &otisk_layout::inline::EngineInlineMeasurer<'_>,
    root_id: otisk_box_tree::tree::BoxId,
    subtree: &otisk_layout::block::LayoutTree,
    origin_x: f32,
    origin_y: f32,
) {
    use crate::fragment::{BorderFragment, RectFragment};
    use otisk_box_tree::tree::Box as TreeBox;
    use otisk_layout::inline::GlyphFragment as InlineGlyph;

    // The root rect serves as the (0,0) of the painted output — every
    // descendant's `(rect.x, rect.y)` becomes a page-space coordinate
    // by adding `origin_x / origin_y` after subtracting the root's
    // own offset.
    let Some(root_rect) = subtree.boxes.get(&root_id).copied() else {
        return;
    };
    let off_x = origin_x - root_rect.x;
    let off_y = origin_y - root_rect.y;

    for (box_id, rect) in &subtree.boxes {
        let bx = rect.x + off_x;
        let by = rect.y + off_y;
        let bw = rect.w;
        let bh = rect.h;
        let style = arena.get(*box_id).style();

        // Background + border emission. Mirrors the cell-subtree
        // walker; uses the same border-edge helpers indirectly via
        // ComputedStyle. We always paint the root's background too —
        // the running element's `<footer>` may have its own
        // `background-color` (rare but legal).
        if let Some(bg) = style.background_color.as_ref() {
            page.fragments.push(Fragment::Rect(RectFragment {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                fill: Some(bg.clone()),
                spot: style.background_spot.clone(),
                overprint_fill: None,
                radii: crate::assemble::clamp_radii_to_box(style.border_radii, bw, bh),
            }));
        }
        let edges = crate::assemble::border_edges_from(&style.border);
        if edges.any_visible() {
            page.fragments.push(Fragment::Border(BorderFragment {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                edges,
                radii: crate::assemble::clamp_radii_to_box(style.border_radii, bw, bh),
                overprint_stroke: None,
            }));
        }

        // Inline-bearing blocks: paint cached line + glyph fragments.
        // The inline measurer was invoked by the sub-layout's
        // `compute_layout_with_measure` closure for every leaf-inline
        // block, so a `cached(box_id, inner_w)` lookup finds the
        // shaped layout.
        // Issue 357 — percent padding inside the margin-box sub-layout
        // reads through the sub-tree's used (taffy-resolved) values.
        let used_pad = subtree.used_padding(*box_id, style);
        let pad_lr = used_pad.left + used_pad.right;
        let bw_lr = style.border.left.width + style.border.right.width;
        let inner_w = (bw - pad_lr - bw_lr).max(0.0);
        let inset_top = used_pad.top + style.border.top.width;
        let inset_left = used_pad.left + style.border.left.width;

        if let TreeBox::Block { children, .. } = arena.get(*box_id) {
            let inline_only = !children.is_empty()
                && children.iter().all(|c| {
                    matches!(arena.get(*c), TreeBox::Inline { .. } | TreeBox::Text { .. })
                });
            if inline_only {
                // Issue 62 — taffy's `rect.w` may round (e.g. 161.0 vs
                // the measurer-cached 160.6299); look up by BoxId via
                // `cached_for_box` to sidestep the `to_bits` mismatch.
                // Fall back to the explicit `cached(box_id, inner_w)`
                // for parity with the cell-subtree walker if the
                // BoxId-keyed lookup misses.
                let inline = measurer
                    .cached_for_box(*box_id)
                    .or_else(|| measurer.cached(*box_id, inner_w));
                if let Some(inline) = inline {
                    for line in &inline.line_fragments {
                        let line_y_top = by + inset_top + line.y_top;
                        let page_x_origin = bx + inset_left;
                        for g in &line.glyphs {
                            let page_x = page_x_origin + g.x;
                            let inner = InlineGlyph {
                                x: page_x,
                                ..g.clone()
                            };
                            let glyph_y = line_y_top + g.y_offset_pt;
                            page.fragments.push(Fragment::Glyph(PlacedGlyph {
                                x: page_x,
                                y: glyph_y,
                                glyph: inner,
                                overprint_fill: None,
                            }));
                        }
                    }
                }
            }
        }
    }
}

/// Emit one resolved margin box into `page.fragments`.
#[allow(clippy::too_many_arguments)]
fn emit_one_margin_box(
    page: &mut crate::Page,
    mb: &ResolvedMarginBox,
    page_width: f32,
    page_height: f32,
    margin_top: f32,
    margin_right: f32,
    margin_bottom: f32,
    margin_left: f32,
    font_provider: &dyn FontProvider,
) {
    if mb.text.is_empty() {
        return;
    }

    // Resolve the font handle. The `font_family` chain is tried in
    // order; if nothing matches the provider's fallback fires (the
    // bundled face) and we still get a usable handle.
    let chain = if mb.font_family.is_empty() {
        vec![AtomString::from(DEFAULT_FAMILY)]
    } else {
        mb.font_family.clone()
    };
    // Issue 378 — the inherited document-root weight / style drive the
    // face match so a bold or italic body face yields bold / italic
    // folios. The legacy hard-coded `(400, Normal)` matched the bundled
    // regular face for every fixture; documents whose body uses the
    // default face at default weight/style resolve to the same handle
    // and stay byte-identical.
    let style_key = match mb.font_style {
        FontStyleValue::Normal => FontStyle::Normal,
        FontStyleValue::Italic | FontStyleValue::Oblique(_) => FontStyle::Italic,
    };
    let handle = font_provider
        .lookup(&chain, mb.font_weight, style_key)
        .unwrap_or(FontHandle::BUNDLED);

    // Shape the text end-to-end and tag glyphs whose source byte falls
    // inside one of the `page_counter_refs` placeholder ranges. The
    // Issue 49 post-layout substitution pass keys off the `page_counter`
    // glyph tag to identify placeholder glyphs and rewrite them with
    // the resolved page-counter value.
    let shaped = shape_text_with_refs(
        &mb.text,
        &mb.page_counter_refs,
        handle,
        mb.font_size_pt,
        font_provider,
    );
    if shaped.is_empty() {
        return;
    }

    // Slot rectangle: horizontal third of the top / bottom margin
    // strip. The three thirds split the page width between `margin_left`
    // and `page_width - margin_right`; the corner regions (left of
    // `margin_left`, right of `page_width - margin_right`) are reserved
    // for the four corner boxes (Issue 51.1 follow-up) and intentionally
    // skipped here.
    let strip_x = margin_left;
    let strip_w = (page_width - margin_left - margin_right).max(0.0);
    let third_w = strip_w / 3.0;
    let third_x = match mb.slot.horizontal_third() {
        0 => strip_x,
        1 => strip_x + third_w,
        _ => strip_x + 2.0 * third_w,
    };

    // Vertical band: top strip is `[0, margin_top]`, bottom strip is
    // `[page_height - margin_bottom, page_height]`.
    let (band_y, band_h) = if mb.slot.is_top() {
        (0.0, margin_top)
    } else if mb.slot.is_bottom() {
        (page_height - margin_bottom, margin_bottom)
    } else {
        // Side-middle slots are deferred to Issue 51.1; the parser
        // doesn't route any rule here today.
        return;
    };

    // Issue 378 — inherited `letter-spacing` adds tracking after every
    // glyph (CSS Text 3 §8.2). Zero for the common case (no body
    // `letter-spacing`), keeping the emit byte-identical; a non-zero
    // value widens the line and re-anchors the right/center alignment.
    let letter_spacing = mb.letter_spacing;

    // Total shaped width (sum of the pen advances + per-glyph tracking;
    // the Issue 362 GPOS placement offsets are paint-time deltas and
    // stay out of this).
    #[allow(clippy::cast_precision_loss)]
    let total_advance: f32 =
        shaped.iter().map(|g| g.advance).sum::<f32>() + letter_spacing * shaped.len() as f32;

    // Horizontal alignment within the slot. Default per slot name:
    // *-left → left, *-center → centered, *-right → right.
    let baseline_x = match mb.slot.horizontal_third() {
        0 => third_x,
        1 => third_x + (third_w - total_advance) / 2.0,
        _ => third_x + third_w - total_advance,
    };

    // Vertical baseline: the band's vertical mid-point shifted down by
    // half the font's ascender so the line sits in the middle of the
    // band visually. The exact "vertical-align" property (CSS Paged
    // Media 3 §5.3) is Phase 4 — Phase 3 ships the "middle of the
    // band, baseline-shifted" approximation that works for typical
    // header / footer text on the standard A4 / Letter 25mm margin.
    //
    // Issue 416 — `PlacedGlyph.y` is the LINE-BOX TOP by the engine-
    // wide convention (see the `otisk-pdf` content.rs module header):
    // both backends derive the baseline by adding the resolved face's
    // ascent themselves. The intended band-center baseline is
    // `band_y + band_h/2 + font_size*0.35`, so the stored top is that
    // baseline minus the face's ascent — the pre-416 emit stored the
    // baseline itself, so the backends added the ascent a second time
    // and every header / footer / folio painted one full ascent below
    // its band center. Contrast the running-element paint path above
    // (`glyph_y = line_y_top + g.y_offset_pt`), which always stored a
    // top.
    let intended_baseline_y = band_y + band_h / 2.0 + mb.font_size_pt * 0.35;
    let face_wrapper = font_provider.face(handle);
    let ascent_pt = f32::from(face_wrapper.face.ascender()) * mb.font_size_pt
        / f32::from(face_wrapper.face.units_per_em());
    let line_y_top = intended_baseline_y - ascent_pt;

    let mut pen_x = baseline_x;
    for sg in shaped {
        let advance = sg.advance;
        page.fragments.push(Fragment::Glyph(PlacedGlyph {
            x: pen_x,
            y: line_y_top,
            glyph: GlyphFragment {
                x: pen_x,
                glyph_id: sg.glyph_id,
                advance,
                font_handle: handle,
                // Issue 98 (closes DEVIATIONS 73.E) — `ResolvedMarginBox.color`
                // widened to typed `Color`; the typed carrier flows
                // straight into the glyph fragment so author-declared
                // `cmyk(...)` / `device-cmyk(...)` / `color(--name …)`
                // on margin-box text survives end-to-end through the
                // same emit-time dispatch helper as body glyph runs.
                color: mb.color.clone(),
                font_size_pt: mb.font_size_pt,
                codepoint: sg.codepoint,
                // Issue 281 — margin-box content is shaped per-codepoint
                // (no cluster aggregation), so the additional-codepoints
                // seam stays empty here. The CMap fallback still emits
                // the single-codepoint form via `codepoint` above.
                additional_codepoints: Vec::new(),
                page_counter: sg.page_counter,
                // Issue 329 — `target-counter()` (auto TOC folios) is a
                // body-flow feature; margin-box content never carries a
                // target-counter tag.
                target_counter: None,
                // Margin-box content is not part of an `<a href>` element.
                link_box: None,
                // Margin-box content has no `vertical-align` cascade
                // path today (Issue 92 ships inline-only); the bare
                // initial value is the right answer.
                baseline_shift_pt: 0.0,
                y_offset_pt: 0.0,
                text_decoration: otisk_style::computed::style::TextDecorationLine::None,
                // Issue 206 — margin-box glyphs paint without any
                // text-decoration sub-fields; defaults mirror the
                // ComputedStyle initial values.
                text_decoration_color: None,
                text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
                text_decoration_thickness: None,
                // Issue 227 — margin-box glyphs don't paint a
                // decoration so the offset is irrelevant; default
                // `None` matches the ComputedStyle initial.
                text_underline_offset: None,
                // Issue 330 — margin-box text never carries the
                // synthesized line-end break hyphen.
                is_break_hyphen: false,
                is_word_space: false,
                // Issue 362 — GPOS placement offsets threaded from the
                // shaper so combining marks in header / footer text
                // attach to their base. Zero for GPOS-less text (every
                // existing margin-box fixture) — byte-identical emit.
                gpos_x_offset_pt: sg.gpos_x_offset_pt,
                gpos_y_offset_pt: sg.gpos_y_offset_pt,
                // Issue 377 — margin-box glyphs are never leaders (the
                // `leader()` content item is dropped in margin boxes).
                leader: None,
            },
            // Margin-box glyphs are not part of the document box tree, so
            // the auto-overprint heuristic doesn't fire on them.
            overprint_fill: None,
        }));
        // Issue 378 — advance the pen by the glyph advance plus the
        // inherited letter-spacing tracking (0 for the default body).
        pen_x += advance + letter_spacing;
    }
}

/// Issue 362 — one shaped margin-box glyph. Replaces the former
/// `(glyph_id, advance, codepoint, page_counter)` tuple so the GPOS
/// placement offsets (mark / cursive attachment) survive from the
/// shaper to the glyph emit — the tuple silently dropped
/// `pos.x_offset` / `pos.y_offset`, misplacing combining marks in
/// header / footer text exactly like the body-flow bug.
struct ShapedMarginGlyph {
    glyph_id: u32,
    /// Horizontal advance in points (pen movement).
    advance: f32,
    /// GPOS x placement offset in points (paint-time delta — never
    /// enters the pen / `total_advance` math).
    gpos_x_offset_pt: f32,
    /// GPOS y placement offset in points, +up (rustybuzz convention).
    gpos_y_offset_pt: f32,
    codepoint: Option<u32>,
    /// Issue 418 — the full page-counter tag (kind + declared style +
    /// placeholder offset) instead of the bare kind, so the
    /// post-layout substitution renders the declared counter style
    /// and can group the multi-character reservation run.
    page_counter: Option<PageCounterTag>,
}

/// Shape the text and tag glyphs that fall inside a page-counter
/// placeholder range. Used when the resolved margin box carries
/// `page_counter_refs` so the Issue 49 substitution pass can locate
/// the placeholders. The `refs` ranges are byte offsets inside `text`.
fn shape_text_with_refs(
    text: &str,
    refs: &[PageCounterRef],
    handle: FontHandle,
    font_size_pt: f32,
    font_provider: &dyn FontProvider,
) -> Vec<ShapedMarginGlyph> {
    let face_wrapper = font_provider.face(handle);
    // Issue 412 — cached rustybuzz face at the recorded collection
    // index, not a fresh index-0 re-parse (wrong face for `.ttc#N`).
    let Some(rb_face) = face_wrapper.rb_face() else {
        return Vec::new();
    };
    let upem = f32::from(face_wrapper.face.units_per_em());
    let scale = font_size_pt / upem;

    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(text);
    buf.set_direction(rustybuzz::Direction::LeftToRight);
    buf.set_script(rustybuzz::script::LATIN);
    let glyph_buf = rustybuzz::shape(rb_face, &[], buf);

    let infos = glyph_buf.glyph_infos();
    let positions = glyph_buf.glyph_positions();
    let mut out: Vec<ShapedMarginGlyph> = Vec::with_capacity(infos.len());
    let mut current_cluster: Option<u32> = None;
    for (info, pos) in infos.iter().zip(positions.iter()) {
        #[allow(clippy::cast_precision_loss)]
        let advance = pos.x_advance as f32 * scale;
        // Issue 362 — GPOS placement offsets, scaled to points. Paint-
        // time deltas only: they stay out of `advance` (the pen) and
        // the slot-alignment `total_advance` sum.
        #[allow(clippy::cast_precision_loss)]
        let gpos_x_offset_pt = pos.x_offset as f32 * scale;
        #[allow(clippy::cast_precision_loss)]
        let gpos_y_offset_pt = pos.y_offset as f32 * scale;
        let is_new_cluster = Some(info.cluster) != current_cluster;
        let cluster_byte = info.cluster as usize;
        let codepoint = if is_new_cluster {
            text.get(cluster_byte..)
                .and_then(|s| s.chars().next())
                .map(|c| c as u32)
        } else {
            None
        };
        current_cluster = Some(info.cluster);
        // Issue 418 — carry kind + declared style + the cluster's byte
        // offset within the placeholder run (the Issue 344 grouping
        // mechanism) so the substitution pass can render the declared
        // style and consume the whole reservation as ONE substitution.
        let page_counter = refs
            .iter()
            .find(|r| cluster_byte >= r.byte_start && cluster_byte < r.byte_end)
            .map(|r| PageCounterTag {
                kind: r.kind,
                style: r.style,
                placeholder_offset: cluster_byte - r.byte_start,
            });
        out.push(ShapedMarginGlyph {
            glyph_id: info.glyph_id,
            advance,
            gpos_x_offset_pt,
            gpos_y_offset_pt,
            codepoint,
            page_counter,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::PageSize;
    use crate::Page;
    use otisk_layout::inline::BundledFontProvider;
    use otisk_style::computed::style::DEFAULT_FONT_SIZE_PT;
    use otisk_style::css::property::{ContentItem, ContentValue, CounterStyle};
    use otisk_style::css::value::Rgb;
    use otisk_style::css::PageSelector;
    use otisk_style::running::PerPageStrings;
    use std::collections::BTreeMap;

    // Issue 98 — body color widened to typed `Color`. Issue 378 — the
    // helper now yields the full inherited font set bundled into
    // [`BodyFontDefaults`]. The defaults pin the UA-default document
    // root: sRGB(0,0,0) at the bundled face / default size / weight 400 /
    // normal style / zero tracking — the same values a `<body>` with no
    // explicit font declarations cascades to, so the margin-box emit is
    // byte-identical for the default-body corpus.
    fn body_defaults() -> BodyFontDefaults {
        BodyFontDefaults {
            color: Color::Rgb(Rgb::new(0, 0, 0)),
            font_size_pt: DEFAULT_FONT_SIZE_PT,
            font_family: vec![AtomString::from(DEFAULT_FAMILY)],
            font_weight: 400,
            font_style: FontStyleValue::Normal,
            letter_spacing: 0.0,
        }
    }

    /// Empty per-page strings + empty running elements — matches the
    /// pre-Issue-52 disposition for the existing margin-box tests.
    fn empty_running() -> (PerPageStrings, RunningElements) {
        (Vec::new(), BTreeMap::new())
    }

    fn make_doc(pages: usize) -> Document {
        Document {
            pages: (0..pages).map(|_| Page::default()).collect(),
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        }
    }

    /// Issue 286 — empty arena helper for margin-box tests that don't
    /// exercise the `element(<name>)` box-paint path. A blank arena
    /// makes `arena.running_elements` look-ups all miss, which routes
    /// the resolver back through the legacy Issue-52 text-only path.
    fn empty_arena() -> otisk_box_tree::tree::BoxArena {
        use otisk_box_tree::tree::{BoxArena, BoxId};
        BoxArena {
            boxes: Vec::new(),
            root: BoxId(0),
            images: Vec::new(),
            image_index_by_url: BTreeMap::new(),
            inline_svg_index_by_hash: BTreeMap::new(),
            mask_element_image_by_id: BTreeMap::new(),
            icc_pool: Vec::new(),
            cell_spans: BTreeMap::new(),
            col_spans: BTreeMap::new(),
            cell_rowspan_sentinels: std::collections::BTreeSet::new(),
            block_bearing_cells: std::collections::BTreeSet::new(),
            running_elements: BTreeMap::new(),
            abs_anchored_to_host_block: std::collections::BTreeSet::new(),
            parent_cache: std::sync::OnceLock::new(),
        }
    }

    fn rule_with_box(mb: ParsedMarginBox) -> ParsedPageRule {
        ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![mb],
            ..ParsedPageRule::default()
        }
    }

    fn content_string(s: &str) -> Option<ContentValue> {
        Some(ContentValue::Items(vec![ContentItem::String(s.into())]))
    }

    fn content_page_counter() -> Option<ContentValue> {
        Some(ContentValue::Items(vec![
            ContentItem::String("Page ".into()),
            ContentItem::Counter {
                name: "page".into(),
                style: CounterStyle::Decimal,
            },
            ContentItem::String(" of ".into()),
            ContentItem::Counter {
                name: "pages".into(),
                style: CounterStyle::Decimal,
            },
        ]))
    }

    /// Empty rule list short-circuits — no fragments added.
    #[test]
    fn empty_rule_list_is_no_op() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(2);
        let bd = body_defaults();
        let (pps, run) = empty_running();
        emit_margin_boxes(&mut doc, &[], &bd, &pps, &run, &empty_arena(), &provider);
        for page in &doc.pages {
            assert!(page.fragments.is_empty(), "no margin boxes => no fragments");
        }
    }

    /// A rule with empty `margin_boxes` short-circuits — no fragments added.
    #[test]
    fn rule_without_margin_boxes_is_no_op() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let rule = ParsedPageRule {
            selector: PageSelector::Default,
            ..ParsedPageRule::default()
        };
        let (pps, run) = empty_running();
        emit_margin_boxes(
            &mut doc,
            &[rule],
            &bd,
            &pps,
            &run,
            &empty_arena(),
            &provider,
        );
        assert!(doc.pages[0].fragments.is_empty());
    }

    /// `@top-center { content: "Hello" }` emits glyphs on every page.
    #[test]
    fn top_center_emits_glyphs_on_every_page() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(2);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::TopCenter,
            content: content_string("Hi"),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        {
            let (pps, run) = empty_running();
            emit_margin_boxes(
                &mut doc,
                &[rule_with_box(mb)],
                &bd,
                &pps,
                &run,
                &empty_arena(),
                &provider,
            );
        }
        for page in &doc.pages {
            assert!(
                !page.fragments.is_empty(),
                "every page must carry at least one glyph for the @top-center margin box"
            );
        }
    }

    /// Issue 416 — `PlacedGlyph.y` stores the LINE-BOX TOP, not the
    /// baseline. The backends (PDF + raster) derive the baseline by
    /// adding the resolved face's ascent, so the stored `y` plus that
    /// ascent must reproduce the documented band-center baseline
    /// (`band_y + band_h/2 + font_size*0.35`). Pre-416 the emit stored
    /// the baseline itself; the backends added the ascent a second
    /// time and every header / footer / folio painted one full ascent
    /// below its band center.
    #[test]
    fn issue_416_margin_box_glyph_y_plus_ascent_is_band_center_baseline() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::TopCenter,
            content: content_string("Hi"),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        {
            let (pps, run) = empty_running();
            emit_margin_boxes(
                &mut doc,
                &[rule_with_box(mb)],
                &bd,
                &pps,
                &run,
                &empty_arena(),
                &provider,
            );
        }
        let page = &doc.pages[0];

        // The backend-side ascent for the resolved (bundled) face at
        // the body default size — the same value `glyph_baseline_pdf_y`
        // (PDF) and the raster painter add to `PlacedGlyph.y`.
        let handle = provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled provider resolves the default family");
        let face_wrapper = provider.face(handle);
        let ascent_pt = f32::from(face_wrapper.face.ascender()) * DEFAULT_FONT_SIZE_PT
            / f32::from(face_wrapper.face.units_per_em());
        assert!(ascent_pt > 0.0, "bundled face has a positive ascent");

        // Top band is `[0, margin_top]`; the documented band-center
        // baseline is its mid-point plus the 0.35em optical shift.
        let band_h = page.margins.top;
        let expected_baseline = band_h / 2.0 + DEFAULT_FONT_SIZE_PT * 0.35;

        let mut glyphs = 0u32;
        for f in &page.fragments {
            if let Fragment::Glyph(p) = f {
                glyphs += 1;
                assert!(
                    ((p.y + ascent_pt) - expected_baseline).abs() < 1e-3,
                    "stored top + backend ascent must reproduce the band-center \
                     baseline: y={} + ascent={} vs expected baseline {}",
                    p.y,
                    ascent_pt,
                    expected_baseline
                );
                assert!(
                    (p.y - expected_baseline).abs() > 1e-3,
                    "glyph y must NOT be the baseline itself (the pre-416 bug)"
                );
            }
        }
        assert!(glyphs > 0, "the margin box must emit glyphs");
    }

    /// `@bottom-center { content: counter(page) "/" counter(pages) }`
    /// emits placeholder glyphs tagged with `PageCounterKind`. The
    /// Issue-49 substitution pass later rewrites them.
    #[test]
    fn bottom_center_emits_page_counter_placeholders() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(3);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: content_page_counter(),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        {
            let (pps, run) = empty_running();
            emit_margin_boxes(
                &mut doc,
                &[rule_with_box(mb)],
                &bd,
                &pps,
                &run,
                &empty_arena(),
                &provider,
            );
        }
        // Every page should now carry glyphs; at least two of them per
        // page (one for `counter(page)` and one for `counter(pages)`)
        // must be tagged with `Some(PageCounterKind::*)`.
        for page in &doc.pages {
            let mut tagged = 0u32;
            for f in &page.fragments {
                if let Fragment::Glyph(p) = f {
                    if p.glyph.page_counter.is_some() {
                        tagged += 1;
                    }
                }
            }
            assert!(
                tagged >= 2,
                "each page should have ≥ 2 page-counter-tagged glyphs from the bottom-center margin box, got {tagged}"
            );
        }
    }

    /// `text-align`-by-slot-name: `@top-left` lands at the left
    /// margin, `@top-right` lands near the right margin.
    #[test]
    fn slot_alignment_anchors_text_per_slot() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let left = ParsedMarginBox {
            slot: MarginBoxSlot::TopLeft,
            content: content_string("L"),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let right = ParsedMarginBox {
            slot: MarginBoxSlot::TopRight,
            content: content_string("R"),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let rule = ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![left, right],
            ..ParsedPageRule::default()
        };
        {
            let (pps, run) = empty_running();
            emit_margin_boxes(
                &mut doc,
                &[rule],
                &bd,
                &pps,
                &run,
                &empty_arena(),
                &provider,
            );
        }
        // Two glyphs total — one per box (single ASCII char each).
        let mut xs: Vec<f32> = Vec::new();
        for f in &doc.pages[0].fragments {
            if let Fragment::Glyph(p) = f {
                xs.push(p.x);
            }
        }
        assert_eq!(xs.len(), 2, "expected one glyph per box, got {}", xs.len());
        // Left glyph lower-x than right glyph.
        let (min_x, max_x) = (xs[0].min(xs[1]), xs[0].max(xs[1]));
        let page_width = doc.pages[0].size.width();
        assert!(
            min_x < page_width / 3.0,
            "@top-left glyph should land in the left third (x={min_x}, page_w={page_width})"
        );
        assert!(
            max_x > 2.0 * page_width / 3.0,
            "@top-right glyph should land in the right third (x={max_x}, page_w={page_width})"
        );
    }

    /// An empty `content` (`""`) drops the margin box silently —
    /// resolves to `None`, no fragments emitted.
    #[test]
    fn empty_content_string_emits_nothing() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::TopCenter,
            content: Some(ContentValue::Items(vec![ContentItem::String("".into())])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        {
            let (pps, run) = empty_running();
            emit_margin_boxes(
                &mut doc,
                &[rule_with_box(mb)],
                &bd,
                &pps,
                &run,
                &empty_arena(),
                &provider,
            );
        }
        assert!(doc.pages[0].fragments.is_empty());
    }

    /// Cascade order: `@page :first { @top-center { ... } }` overrides
    /// the bare `@page { @top-center { ... } }` on page 1 only.
    #[test]
    fn first_overrides_default_on_page_one_only() {
        let bare = ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::TopCenter,
                content: content_string("bare"),
                color: None,
                font_size: None,
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let first = ParsedPageRule {
            selector: PageSelector::First,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::TopCenter,
                content: content_string("first"),
                color: None,
                font_size: None,
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let bd = body_defaults();
        let page1 = resolve_margin_boxes_for_page(
            1,
            2,
            &[bare.clone(), first.clone()],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        let page2 = resolve_margin_boxes_for_page(
            2,
            2,
            &[bare, first],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(page1.len(), 1);
        assert_eq!(page1[0].text, "first");
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].text, "bare");
    }

    /// Issue 415 (d) — margin-box slot properties merge **per
    /// declaration** across the cascade: `@page { @bottom-center {
    /// content: counter(page) } } @page :first { @bottom-center {
    /// color: red } }` keeps the Default-bucket folio content on page
    /// 1 and recolors it red (the old whole-box replacement blanked
    /// the folio because the `:first` box carried `content: None`).
    #[test]
    fn issue_415_first_color_override_keeps_default_content() {
        let bare = ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::BottomCenter,
                content: content_page_counter(),
                color: None,
                font_size: None,
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let red = Color::Rgb(Rgb::new(255, 0, 0));
        let first = ParsedPageRule {
            selector: PageSelector::First,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::BottomCenter,
                content: None,
                color: Some(red.clone()),
                font_size: None,
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let bd = body_defaults();
        let page1 = resolve_margin_boxes_for_page(
            1,
            2,
            &[bare.clone(), first.clone()],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(page1.len(), 1, "folio must not disappear on page 1");
        assert!(
            !page1[0].text.is_empty(),
            "page 1 folio inherits the Default-bucket content"
        );
        assert_eq!(page1[0].color, red, "page 1 folio recolors red");
        // Page 2 — only the bare rule matches: body-default colour.
        let page2 = resolve_margin_boxes_for_page(
            2,
            2,
            &[bare, first],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(page2.len(), 1);
        assert_eq!(
            page2[0].color,
            body_defaults().color,
            "page 2 folio keeps the inherited body colour"
        );
    }

    /// Issue 415 — two rules in the *same* (Default) bucket declaring
    /// different slots both contribute, and two Default-bucket boxes
    /// targeting the same slot fold per field in source order.
    #[test]
    fn issue_415_same_bucket_boxes_union_and_fold() {
        let rule_a = ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::BottomCenter,
                content: content_string("folio"),
                color: None,
                font_size: None,
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let rule_b = ParsedPageRule {
            selector: PageSelector::Default,
            margin_boxes: vec![ParsedMarginBox {
                slot: MarginBoxSlot::BottomCenter,
                content: None,
                color: None,
                font_size: Some(9.0),
                font_family: None,
                invalid_declarations: 0,
            }],
            ..ParsedPageRule::default()
        };
        let bd = body_defaults();
        let resolved = resolve_margin_boxes_for_page(
            1,
            1,
            &[rule_a, rule_b],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].text, "folio",
            "first rule's content survives the same-bucket fold"
        );
        assert!(
            (resolved[0].font_size_pt - 9.0).abs() < 1e-6,
            "second rule's font-size applies"
        );
    }

    // -----------------------------------------------------------------------
    // Issue 378 — margin boxes inherit the document-root font
    // -----------------------------------------------------------------------

    /// A `non-default` document root with a declared book face / size:
    /// the bundled UA sentinel is replaced by an author-facing body.
    fn book_body() -> BodyFontDefaults {
        BodyFontDefaults {
            color: Color::Rgb(Rgb::new(0, 0, 0)),
            font_size_pt: 20.0,
            font_family: vec![AtomString::from("Book Face"), AtomString::from("serif")],
            font_weight: 700,
            font_style: FontStyleValue::Italic,
            letter_spacing: 1.5,
        }
    }

    /// Issue 378 — a margin box that declares no own font properties
    /// inherits the document-root face + size verbatim. This is the
    /// probe from the issue: a `body { font-size: 20pt; font-family: ... }`
    /// document with a `@bottom-center { content: counter(page) }` folio
    /// must yield a folio resolved at 20pt in the book face, NOT the
    /// bundled face at 12pt.
    #[test]
    fn issue_378_folio_inherits_body_face_and_size() {
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: content_page_counter(),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let bd = book_body();
        let resolved = resolve_margin_boxes_for_page(
            1,
            1,
            &[rule_with_box(mb)],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(resolved.len(), 1);
        let folio = &resolved[0];
        assert!(
            (folio.font_size_pt - 20.0).abs() < 1e-6,
            "folio must inherit the 20pt body size, got {}",
            folio.font_size_pt
        );
        assert_eq!(
            folio.font_family,
            vec![AtomString::from("Book Face"), AtomString::from("serif")],
            "folio must inherit the full body font-family chain"
        );
        // Issue 378 sweep — weight / style / letter-spacing also inherit.
        assert_eq!(folio.font_weight, 700, "folio must inherit body weight");
        assert_eq!(
            folio.font_style,
            FontStyleValue::Italic,
            "folio must inherit body style"
        );
        assert!(
            (folio.letter_spacing - 1.5).abs() < 1e-6,
            "folio must inherit body letter-spacing, got {}",
            folio.letter_spacing
        );
    }

    /// Issue 378 — an author declaration inside the margin box still
    /// wins over the inherited body default for the three overridable
    /// properties (`color` / `font-size` / `font-family`). The
    /// non-overridable inherited props (weight / style / letter-spacing)
    /// continue to track the body.
    #[test]
    fn issue_378_author_margin_box_override_wins() {
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: content_page_counter(),
            color: Some(Color::Rgb(Rgb::new(10, 20, 30))),
            font_size: Some(9.0),
            font_family: Some(AtomString::from("Folio Face")),
            invalid_declarations: 0,
        };
        let bd = book_body();
        let resolved = resolve_margin_boxes_for_page(
            1,
            1,
            &[rule_with_box(mb)],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(resolved.len(), 1);
        let folio = &resolved[0];
        assert!(
            (folio.font_size_pt - 9.0).abs() < 1e-6,
            "author font-size: 9pt must win over the 20pt body default"
        );
        assert_eq!(
            folio.font_family,
            vec![AtomString::from("Folio Face")],
            "author font-family must win over the body chain"
        );
        assert_eq!(
            folio.color,
            Color::Rgb(Rgb::new(10, 20, 30)),
            "author color must win over the body color"
        );
        // The parser exposes no margin-box surface for weight / style /
        // letter-spacing, so those keep tracking the inherited body.
        assert_eq!(folio.font_weight, 700);
        assert_eq!(folio.font_style, FontStyleValue::Italic);
        assert!((folio.letter_spacing - 1.5).abs() < 1e-6);
    }

    /// Issue 378 — the UA-default body (the pre-378 hard-coded values)
    /// still resolves to the bundled face at 12pt / weight 400 / normal /
    /// zero tracking, so documents whose body uses the default face stay
    /// byte-identical. Pins the determinism contract.
    #[test]
    fn issue_378_default_body_resolves_to_ua_defaults() {
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: content_string("x"),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let bd = body_defaults();
        let resolved = resolve_margin_boxes_for_page(
            1,
            1,
            &[rule_with_box(mb)],
            &bd,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
        );
        assert_eq!(resolved.len(), 1);
        let folio = &resolved[0];
        assert!((folio.font_size_pt - DEFAULT_FONT_SIZE_PT).abs() < 1e-6);
        assert_eq!(folio.font_family, vec![AtomString::from(DEFAULT_FAMILY)]);
        assert_eq!(folio.font_weight, 400);
        assert_eq!(folio.font_style, FontStyleValue::Normal);
        assert_eq!(folio.letter_spacing, 0.0);
    }

    /// `shape_text_with_refs` tags glyphs whose source byte falls
    /// inside a `PageCounterRef` range. (Direct unit test on the
    /// shape helper — separate from the integration `emit_margin_boxes`
    /// test above.)
    #[test]
    fn shape_with_refs_tags_placeholder_glyphs() {
        let provider = BundledFontProvider::new();
        let handle = provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled handle");
        // "X0Y" — placeholder at byte 1..=2 (the digit '0').
        let refs = vec![PageCounterRef {
            byte_start: 1,
            byte_end: 2,
            kind: PageCounterKind::Page,
            style: CounterStyle::Decimal,
        }];
        let out = shape_text_with_refs("X0Y", &refs, handle, 12.0, &provider);
        // The middle glyph (digit '0') should be tagged; outer two
        // should not.
        assert!(!out.is_empty(), "shape must produce glyphs");
        let tagged_count = out.iter().filter(|g| g.page_counter.is_some()).count();
        assert!(
            tagged_count >= 1,
            "expected at least one tagged glyph for the placeholder, got {tagged_count}"
        );
    }

    /// Issue 362 — the margin-box shaper threads GPOS placement
    /// offsets instead of dropping them. `q` + combining caron U+030C
    /// (no precomposed q-caron in the bundled face) attaches the
    /// caron with `x_offset = -307` font units; at 12pt / upem 1000
    /// the shaped glyph must carry `gpos_x_offset_pt ≈ -3.684` while
    /// its advance stays 0 (offsets never move the pen).
    #[test]
    fn issue_362_shape_with_refs_threads_gpos_offsets() {
        let provider = BundledFontProvider::new();
        let handle = provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled handle");
        let out = shape_text_with_refs("q\u{030C}", &[], handle, 12.0, &provider);
        assert_eq!(out.len(), 2, "q + caron shape to two glyphs");
        let base = &out[0];
        let mark = &out[1];
        assert_eq!(base.gpos_x_offset_pt, 0.0, "base q carries no offset");
        assert_eq!(base.gpos_y_offset_pt, 0.0, "base q carries no offset");
        let scale = 12.0 / 1000.0;
        assert!(
            (mark.gpos_x_offset_pt - (-307.0 * scale)).abs() < 1e-3,
            "caron must carry the GPOS x offset (-307 units): got {}",
            mark.gpos_x_offset_pt
        );
        assert!(
            mark.advance.abs() < 1e-3,
            "mark advance must stay 0 (paint-time delta, not pen movement)"
        );
    }

    /// Issue 362 control — plain ASCII margin-box text (every existing
    /// fixture) shapes with zero GPOS offsets, keeping the emit
    /// byte-identical.
    #[test]
    fn issue_362_ascii_margin_text_has_zero_gpos_offsets() {
        let provider = BundledFontProvider::new();
        let handle = provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled handle");
        let out = shape_text_with_refs("Page 7 of 9", &[], handle, 12.0, &provider);
        assert!(!out.is_empty());
        for g in &out {
            assert_eq!(g.gpos_x_offset_pt, 0.0);
            assert_eq!(g.gpos_y_offset_pt, 0.0);
        }
    }

    // -----------------------------------------------------------------------
    // Issue 52 — string() / element() inline resolution
    // -----------------------------------------------------------------------

    /// `@top-left { content: string(chapter) }` resolves against the
    /// per-page rolling map at margin-box emit time. Page 1 carries
    /// "One", page 2 carries "Two" — exercising the latest-seen
    /// at-or-before semantics.
    #[test]
    fn string_function_resolves_per_page() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(2);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::TopLeft,
            content: Some(ContentValue::Items(vec![ContentItem::StringRef {
                name: "chapter".into(),
            }])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let mut p0 = BTreeMap::new();
        p0.insert("chapter".to_owned(), "One".to_owned());
        let mut p1 = BTreeMap::new();
        p1.insert("chapter".to_owned(), "Two".to_owned());
        let pps: PerPageStrings = vec![p0, p1];
        let run = BTreeMap::new();
        emit_margin_boxes(
            &mut doc,
            &[rule_with_box(mb)],
            &bd,
            &pps,
            &run,
            &empty_arena(),
            &provider,
        );
        // Each page should carry at least one glyph from the
        // resolved string. (The per-page text differs in length but
        // the shaped output is non-empty on both — we don't compare
        // exact glyph counts because the bundled font may not have
        // every codepoint.)
        for (i, page) in doc.pages.iter().enumerate() {
            let glyph_count = page
                .fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Glyph(_)))
                .count();
            assert!(
                glyph_count > 0,
                "page {i}: expected at least one glyph for the resolved string"
            );
        }
    }

    /// `@bottom-center { content: element(footer) }` resolves against
    /// the document-scoped running-element map. The same value is
    /// rendered on every page (running elements are document-scoped
    /// per CSS GCPM 3 §3.2).
    #[test]
    fn element_function_resolves_running_element_text() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(2);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: Some(ContentValue::Items(vec![ContentItem::ElementRef {
                name: "footer".into(),
            }])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let pps: PerPageStrings = vec![BTreeMap::new(), BTreeMap::new()];
        let mut run = BTreeMap::new();
        run.insert("footer".to_owned(), "Footer text".to_owned());
        emit_margin_boxes(
            &mut doc,
            &[rule_with_box(mb)],
            &bd,
            &pps,
            &run,
            &empty_arena(),
            &provider,
        );
        for (i, page) in doc.pages.iter().enumerate() {
            let glyph_count = page
                .fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Glyph(_)))
                .count();
            assert!(
                glyph_count > 0,
                "page {i}: expected glyphs from element(footer) resolution"
            );
        }
    }

    /// Issue 286 — `@bottom-center { content: element(footer); }` paints
    /// the registered running-element subtree's full inline layout, not
    /// the single-line text shape. When `arena.running_elements` is
    /// populated with a hoisted BoxId, the emit pass takes the new
    /// box-paint path and the resulting glyph fragments preserve the
    /// element's own font / colour cascade.
    #[test]
    fn issue_286_element_ref_routes_to_box_paint_path() {
        use otisk_box_tree::tree::{Box as TreeBox, BoxId};
        use std::sync::Arc;
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: Some(ContentValue::Items(vec![ContentItem::ElementRef {
                name: "footer".into(),
            }])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        // Construct a minimal arena with one running-element box: a
        // `Box::Block` wrapping a single `Box::Text`. The text run's
        // style is the default ComputedStyle so the bundled font picks
        // it up.
        let mut arena = empty_arena();
        let style = Arc::new(otisk_style::computed::style::ComputedStyle::default());
        // Reserve the root first so we can give the arena a sane
        // `root` index; the running element lives off-root.
        let root_id = BoxId(arena.boxes.len() as u32);
        arena.boxes.push(TreeBox::Block {
            children: Vec::new(),
            style: style.clone(),
            dom_node: None,
        });
        arena.root = root_id;
        let text_id = BoxId(arena.boxes.len() as u32);
        arena.boxes.push(TreeBox::Text {
            text: "Footer text".into(),
            style: style.clone(),
            dom_node: otisk_dom::NodeId(0),
            lang: None,
            page_counter_refs: Vec::new(),
            target_counter_refs: Vec::new(),
            leader_refs: Vec::new(),
        });
        let block_id = BoxId(arena.boxes.len() as u32);
        arena.boxes.push(TreeBox::Block {
            children: vec![text_id],
            style: style.clone(),
            dom_node: None,
        });
        arena.running_elements.insert("footer".into(), block_id);

        let pps: PerPageStrings = vec![BTreeMap::new()];
        let run: RunningElements = BTreeMap::new(); // intentionally empty — exercise the box-paint path
        emit_margin_boxes(
            &mut doc,
            &[rule_with_box(mb)],
            &bd,
            &pps,
            &run,
            &arena,
            &provider,
        );
        // The box-paint path should have emitted at least one glyph
        // for "Footer text".
        let glyphs: usize = doc.pages[0]
            .fragments
            .iter()
            .filter(|f| matches!(f, Fragment::Glyph(_)))
            .count();
        assert!(
            glyphs > 0,
            "expected glyphs from the box-paint element() resolution, got {glyphs}"
        );
    }

    /// Issue 286 — when `element(<name>)` references an unknown name
    /// (no entry in `arena.running_elements` AND no plain-text fallback
    /// in the running-elements text map), the margin box drops
    /// silently. Same disposition as CSS Generated Content 3 §2 for
    /// unresolved counter / string references.
    #[test]
    fn issue_286_element_ref_unknown_name_drops_silently() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::BottomCenter,
            content: Some(ContentValue::Items(vec![ContentItem::ElementRef {
                name: "missing".into(),
            }])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let pps: PerPageStrings = vec![BTreeMap::new()];
        let run: RunningElements = BTreeMap::new();
        emit_margin_boxes(
            &mut doc,
            &[rule_with_box(mb)],
            &bd,
            &pps,
            &run,
            &empty_arena(),
            &provider,
        );
        assert!(
            doc.pages[0].fragments.is_empty(),
            "unresolved element() must emit no fragments"
        );
    }

    /// `string(unknown)` with no captured string emits nothing — the
    /// margin box drops silently (same disposition as `content:""`).
    #[test]
    fn string_function_unknown_name_emits_nothing() {
        let provider = BundledFontProvider::new();
        let mut doc = make_doc(1);
        let bd = body_defaults();
        let mb = ParsedMarginBox {
            slot: MarginBoxSlot::TopLeft,
            content: Some(ContentValue::Items(vec![ContentItem::StringRef {
                name: "missing".into(),
            }])),
            color: None,
            font_size: None,
            font_family: None,
            invalid_declarations: 0,
        };
        let pps: PerPageStrings = vec![BTreeMap::new()];
        let run = BTreeMap::new();
        emit_margin_boxes(
            &mut doc,
            &[rule_with_box(mb)],
            &bd,
            &pps,
            &run,
            &empty_arena(),
            &provider,
        );
        assert!(doc.pages[0].fragments.is_empty());
    }

    // -----------------------------------------------------------------
    // Issue 412 — `.ttc#N` face-index threading in the re-shape helper
    // -----------------------------------------------------------------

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

    /// Run [`shape_text_with_refs`] (no counter refs) against a single
    /// fixed face, projecting the comparable `(glyph_id, advance)` pairs.
    fn margin_shaped_via(face: otisk_text::FontFace, text: &str) -> Vec<(u32, f32)> {
        let provider = FixedFaceProvider { face };
        shape_text_with_refs(text, &[], FontHandle::BUNDLED, 10.0, &provider)
            .into_iter()
            .map(|g| (g.glyph_id, g.advance))
            .collect()
    }

    /// Issue 412 (test a) — margin-box text must shape with the
    /// collection face the handle resolved to (face 1 == Bold), not
    /// with the pre-412 hardcoded face 0 (== Regular).
    #[test]
    fn issue_412_shape_text_with_refs_uses_selected_ttc_face() {
        let ttc = otisk_text::test_ttc::build_ttc(&[
            otisk_text::DEFAULT_FONT_BYTES,
            otisk_text::cache::BOLD_FONT_BYTES,
        ]);
        let via_face1 = margin_shaped_via(
            otisk_text::FontFace::parse_indexed(ttc, 1).expect("face 1 parses"),
            "Header 1",
        );
        let bold = margin_shaped_via(
            otisk_text::FontFace::from_static(otisk_text::cache::BOLD_FONT_BYTES).unwrap(),
            "Header 1",
        );
        let regular = margin_shaped_via(
            otisk_text::FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES).unwrap(),
            "Header 1",
        );
        assert_eq!(via_face1, bold, "face 1 must shape as standalone Bold");
        assert_ne!(
            via_face1, regular,
            "face 1 must differ from face 0 (the pre-412 hardcoded index)"
        );
    }

    /// Issue 412 (test c) — standalone-font regression pin: identical
    /// to the old index-0 re-parse for `face_index == 0`.
    #[test]
    fn issue_412_shape_text_with_refs_face_zero_matches_pre_412_reshape() {
        let provider = BundledFontProvider::new();
        let handle = provider
            .lookup(&[AtomString::from(DEFAULT_FAMILY)], 400, FontStyle::Normal)
            .expect("bundled provider resolves the default family");
        let shaped: Vec<(u32, f32)> = shape_text_with_refs("Page 1", &[], handle, 10.0, &provider)
            .into_iter()
            .map(|g| (g.glyph_id, g.advance))
            .collect();

        // Pre-412 oracle: fresh index-0 re-parse of the same bytes.
        let face_wrapper = provider.face(handle);
        let rb_face = rustybuzz::Face::from_slice(&face_wrapper.bytes, 0).unwrap();
        let scale = 10.0 / f32::from(face_wrapper.face.units_per_em());
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str("Page 1");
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
