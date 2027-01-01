//! DOM + StyleMap → [`BoxArena`] builder.
//!
//! Strategy: depth-first walk in document order. For every node we
//! decide what box(es) to emit based on its `NodeKind` and (for
//! elements) the resolved `display` keyword:
//!
//! | DOM node                      | Action                                      |
//! |-------------------------------|---------------------------------------------|
//! | `Document`                    | Recurse into children; the root box wraps the first emitted block (or an anonymous block if the document is empty). |
//! | `Element { display: none }`   | Skip; subtree not visited (CSS Display 3 §2). |
//! | `Element { display: block }`  | Emit a `Box::Block`; recurse into children.   |
//! | `Element { display: inline }` | Emit a `Box::Inline`; recurse into children.  |
//! | `Element { display: inline-block }` | Emit a `Box::InlineBlock`; recurse into children. |
//! | Flex / grid / table `display` | Hand off to the per-formatting-context constructor (`Box::Flex`, `Box::Table`). |
//! | `Element` per `IGNORED_ELEMENTS` (e.g. `script`, `form`) | Skip the element **and** its subtree, per SPECIFICATION.md §3.1 "Ignorované elementy". |
//! | `Text("…")`                   | Emit a `Box::Text` with the trimmed text; an all-whitespace string between block siblings is dropped (CSS Text 3 §4.1.1). |
//! | `Comment` / `Doctype` / `PI`  | Skip silently.                                |
//!
//! After a block parent's children are all emitted, [`crate::anon::wrap_inline_runs`]
//! folds mixed runs of inline/text children into anonymous blocks.
//!
//! `<h1>`–`<h6>` elements are also captured into
//! [`BuildResult::heading_outline`] in document order for the PDF
//! outline tree. Opt-out is `class="no-bookmark"` on the heading
//! element (whitespace-split, case-sensitive exact match per HTML
//! §3.2.5.7), an attribute designers already use for visual targeting.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::anon::wrap_inline_runs;
use crate::tree::{Box, BoxArena, BoxId, DocumentImage, ImageId, TableKind};
use otisk_asset::AssetResolver;
use otisk_dom::{Document, NodeId, NodeKind};
use otisk_image::{decode, decode_svg_with_resolver, DecodeError, DecodedImage};
use otisk_style::computed::style::{ComputedStyle, Display};
use otisk_style::computed::tree::{PseudoStyleMap, StyleMap};
use otisk_style::css::cascade::PseudoKind;
use otisk_style::css::property::{
    ContentItem, ContentValue, CounterStyle, FloatValue, FlowIntoValue, PositionValue,
    VerticalAlignValue,
};
use otisk_style::running::{RunningElements, StringSetCapture};
use otisk_svg::SvgCascade;
use otisk_text::FontCache;

/// HTML elements whose **content** is ignored, not just visually
/// suppressed, per SPECIFICATION.md §3.1 ("Ignorované elementy" list).
///
/// CSS `display: none` is *visually* identical but semantically
/// different: `display: none` is the cascaded value of a normal element
/// and could in principle be toggled by a future author rule. The
/// elements below have no rendering at all — `<script>`'s contents are
/// program text, `<form>` content is interactive UI that this engine
/// doesn't render. We skip them entirely, matching how a printer treats
/// them.
///
/// Phase 1 treats them like `display: none`: no box for the element,
/// **and** no recursion into its subtree (so `<script>console.log()</script>`
/// doesn't accidentally emit `console.log()` as a text run).
///
/// `<style>` and `<template>` are here too: their text is CSS or inert
/// markup, never page content, wherever they sit. A UA `display: none`
/// would not be enough, because an author rule such as
/// `body > * { display: block }` overrides it and the CSS text would print.
const IGNORED_ELEMENTS: &[&str] = &[
    "script", "noscript", "form", "input", "button", "select", "textarea", "details", "summary",
    "dialog", "audio", "video", "iframe", "embed", "object", "style", "template",
];

/// One image-fetch failure recorded during box-tree construction.
///
/// Surfaced to the caller via [`BuildResult::image_errors`]; the
/// pipeline pumps each entry into a localised diagnostic
/// ([`otisk_diag::DiagCode::ImageLoadFailed`] for raster decode
/// failures, [`otisk_diag::DiagCode::SvgParseError`] for SVG ones —
/// see [`Self::kind`]). For those two kinds the image's `<img>`
/// element is **dropped** from the box tree — the document still
/// renders, just without that particular replaced box. The
/// Issue 358 [`ImageErrorKind::GrayProfileDropped`] kind is
/// warning-only: the image renders, but its embedded gray ICC
/// profile was approximated by the sRGB fallback.
#[derive(Clone, Debug)]
pub struct ImageBuildError {
    /// `src` URL the resolver was queried with.
    pub url: String,
    /// Human-readable failure reason — either a [`otisk_asset::FetchError`]
    /// or a [`otisk_image::DecodeError`].
    pub reason: String,
    /// Issue 252 (Phase 8) — distinguishes SVG parse failures
    /// ([`ImageErrorKind::SvgParse`], maps to `E0020`) from generic
    /// raster decode failures ([`ImageErrorKind::Raster`], maps to
    /// `E0011`). Pre-Issue-252 errors all surface as `Raster` so
    /// existing pipeline code keeps producing `E0011`.
    pub kind: ImageErrorKind,
}

/// Issue 252 — classification of a [`ImageBuildError`] for the
/// downstream diagnostic builder. Mirror of the two error codes the
/// image-decode boundary can surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageErrorKind {
    /// PNG / JPEG / fetch failure — surfaces as `E0011 ImageLoadFailed`.
    Raster,
    /// SVG parse failure — surfaces as `E0020 SvgParseError`.
    SvgParse,
    /// GH #79 — a `<img src="*.pdf">` source was refused: encrypted,
    /// malformed, an out-of-range `#page=N`, optional content, or a
    /// conformance break the engine will not ship (a font in the placed
    /// page with no embedded program). Surfaces as `W0039
    /// PdfImageRejected`, which — unlike `W0011` — says *why*.
    PdfSource,
    /// Issue 358 — a grayscale PNG embedded a Gray-space `iCCP`
    /// profile whose tone curve (`kTRC`) could not be parsed; the
    /// decoded samples were tagged with the bundled sRGB profile
    /// without TRC conversion. The image still renders — surfaces as
    /// `W0026 ImageGrayProfileDropped` (warning, not a drop).
    GrayProfileDropped,
}

/// Issue 465 — report `<image href>`s the resolver could not satisfy.
///
/// usvg drops an unresolvable `<image>` silently, which is how GH#18
/// reached a user as "the image is just blank". Routed through the same
/// `E0011 ImageLoadFailed` surface an HTML `<img>` failure uses, so a
/// missing asset reads identically wherever it was referenced from.
fn report_unresolved_svg_hrefs(
    decoded: &DecodedImage,
    carrier_url: &str,
    image_errors: &mut Vec<ImageBuildError>,
) {
    let DecodedImage::Svg(doc) = decoded else {
        return;
    };
    for href in &doc.unresolved_hrefs {
        image_errors.push(ImageBuildError {
            url: href.clone(),
            reason: format!("SVG <image href> did not resolve (referenced from {carrier_url})"),
            kind: ImageErrorKind::Raster,
        });
    }
}

/// Issue 262 (Phase 9) — per-SVG diagnostic carrier feeding the
/// pipeline's `W0022 SvgCmykColorDropped` surface.
///
/// Replaces the pre-Issue-262 `Vec<String>` of placeholder URLs.
/// Each `<img src="*.svg">` (or background-image / content-url
/// equivalent) lands one entry here at decode time; the pipeline
/// consumes the entries to decide whether and how loudly to fire
/// W0022:
///
/// * `unsupported_count == 0`: no informational diagnostic. The SVG
///   either declared no non-sRGB colours, or every non-sRGB
///   declaration was successfully captured by the parallel-XML
///   recovery pass (and will be honoured at emit time).
/// * `unsupported_count > 0`: emit one W0022 per dropped declaration
///   so authors learn which `device-cmyk(...)` / `color(--name ...)`
///   call failed.
///
/// The `unrecovered_element_paths` carries the synthetic DOM paths
/// of the offending declarations — used as the `element` slot in the
/// W0022 fluent message so the diagnostic points at a specific
/// element. Empty when `unsupported_count == 0`.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgRecoverySite {
    /// The `<img>` source URL (or background-image URL).
    pub url: String,
    /// Number of `device-cmyk(...)` / `color(...)` declarations the
    /// parallel-XML walk recognised but failed to parse. Each one
    /// counts as one dropped colour identity.
    pub unsupported_count: usize,
    /// Element paths (`/svg[0]/g[0]/rect[2]` style) of the dropped
    /// declarations. Today populated only at the head of the dropped
    /// list — Phase 9.1 widens the recovery to give per-failure
    /// diagnostics.
    pub unrecovered_element_paths: Vec<String>,
}

/// Result of [`build_with_resolver`] — the populated arena plus any
/// per-image fetch / decode failures the caller should diagnose.
#[derive(Debug)]
pub struct BuildResult {
    /// The constructed box tree.
    pub arena: BoxArena,
    /// One entry per `<img>` whose resolver fetch or codec decode
    /// failed. The empty vec is the happy path.
    pub image_errors: Vec<ImageBuildError>,
    /// Issue 252 (Phase 8) — URL of every successfully-decoded SVG
    /// `<img>` source. Pre-Issue-262 the pipeline emitted one
    /// `W0022 SvgCmykColorDropped` informational diagnostic per entry
    /// to flag that the SVG surface emit was a no-op placeholder; the
    /// Form XObject embed landed in Issue 253 and the placeholder
    /// rationale evaporated. Issue 262 narrows the diagnostic surface
    /// further — W0022 now fires only for SVG payloads that declared
    /// non-sRGB colours the recovery pass could not honour (malformed
    /// `device-cmyk(...)` declarations, unknown `@spot-color`
    /// references, etc.).
    ///
    /// Each entry now carries `(url, unsupported_count)`: the URL +
    /// the count of unrecoverable non-sRGB declarations the parallel-
    /// XML walk detected. The pipeline emits `unsupported_count`
    /// W0022 diagnostics per URL (one per dropped declaration), with
    /// `url` as the carrier so authors can find the source. Empty
    /// for documents without any SVG `<img>` — the WASM-parity
    /// baseline fixtures hit this branch and the diagnostic vec
    /// stays byte-identical.
    pub svg_placeholder_urls: Vec<SvgRecoverySite>,
    /// Issue 52 — ordered list of `string-set` captures, in document
    /// order. Each entry records the originating element's DOM node id
    /// (so the page-flow loop can map it onto a page index), the
    /// author-chosen string name, and the element's plain-text
    /// descendant content at build time. Empty for documents that
    /// declare no `string-set` properties — the WASM-parity baseline
    /// fixtures hit this branch.
    pub string_set_captures: Vec<StringSetCapture>,
    /// Issue 52 — document-scoped map of running-element names to
    /// their extracted plain-text content. Each entry corresponds to
    /// an element with `position: running(<name>)` in the cascade.
    /// Empty for documents without running elements — the WASM-parity
    /// baseline fixtures hit this branch and the margin-box emitter's
    /// `element(<name>)` resolution short-circuits.
    pub running_elements: RunningElements,
    /// Issue 53 — every `<a href>` box's resolved hyperlink target,
    /// keyed by the [`BoxId`] of the box that wraps the inline-`<a>`
    /// element. The page-flow loop reads this map when emitting
    /// `Fragment::Link` rectangles for each descendant inline run of
    /// an `<a>` element.
    ///
    /// External hrefs (`http://`, `https://`, `mailto:`, `tel:`, …)
    /// are stored verbatim with their [`crate::tree::LinkTarget::External`]
    /// wrapper; internal hrefs (`href="#sec"`) are stripped of the
    /// leading `#` and wrapped in
    /// [`crate::tree::LinkTarget::Internal`]. An empty /
    /// missing href drops the entry (no annotation is emitted).
    ///
    /// Empty for documents without any `<a href>` element — the WASM-
    /// parity baseline fixtures hit this branch.
    pub link_targets: BTreeMap<BoxId, crate::tree::LinkTarget>,
    /// Issue 53 — every box that carries an HTML `id` attribute,
    /// mapped to the id's verbatim string form. The page-flow loop
    /// folds (this map, the resolved box position) into the
    /// document-wide `BTreeMap<String, (page_idx, x, y)>` the PDF
    /// emit pass consumes to resolve internal `href="#id"` targets.
    ///
    /// HTML attribute values are case-sensitive on `id` (HTML §3.2.5.7
    /// — the `id` attribute MUST be unique and the comparison is
    /// case-sensitive), so we preserve the value verbatim. Empty for
    /// documents without any `id` attributes.
    pub element_ids: BTreeMap<BoxId, String>,
    /// Issue 54 — every `<h1>`–`<h6>` heading collected in document
    /// order. Each entry carries the heading's level (1–6), its
    /// trimmed plain-text content, and the originating DOM node id
    /// that the page-flow loop later resolves to a `(page_idx, x,
    /// y)` position. Empty for documents without any heading
    /// element — the WASM-parity baseline fixtures all hit this
    /// branch and the `/Outlines` catalog entry is omitted, so the
    /// produced PDF bytes stay byte-identical to the pre-Issue-54
    /// baseline.
    ///
    /// Opt-out: a heading with the `no-bookmark` token in its
    /// `class` attribute (whitespace-split, exact match) is
    /// skipped. This is the only documented opt-out mechanism for
    /// Phase 3 — Phase 4 may add CSS `bookmark-label: none` per CSS
    /// Generated Content for Paged Media §3.
    pub heading_outline: Vec<HeadingEntry>,
    /// Issue 56 — footnote bodies collected from `float: footnote`
    /// elements in document order. Each entry pins:
    ///
    /// * The DOM `NodeId` of the element that bore the `float: footnote`
    ///   declaration. The page-flow loop resolves this NodeId to a page
    ///   via the synthetic `::footnote-call` box (which carries the same
    ///   `NodeId`) — that's the page the footnote body should land on.
    /// * The auto-incremented `footnote` counter value (1-based;
    ///   resets at document start, NOT per-page) so the page-flow loop
    ///   can produce a stable mapping between calls and bodies.
    /// * The `BoxId` of the footnote-body box (a `Box::Block`) inside
    ///   `arena`. The page-flow loop lays this body out at the bottom
    ///   of its origin page; the body's `Box::Block` is **not** part
    ///   of the main flow (it's not reachable from `arena.root`).
    ///
    /// Empty for documents without any `float: footnote` element —
    /// the WASM-parity baseline fixtures hit this branch and the
    /// produced PDF bytes stay byte-identical to the pre-Issue-56
    /// baseline.
    pub footnotes: Vec<FootnoteEntry>,
    /// Issue 109 — endnote bodies collected from elements with
    /// `flow-into: endnotes` in document order. Each entry pins:
    ///
    /// * A 1-based `endnote` counter value (independent of the
    ///   `footnote` counter). The counter starts at 1 and resets at
    ///   document start, NOT per-page.
    /// * The `BoxId` of the endnote-body box (a `Box::Block`) inside
    ///   `arena`. The body has a synthetic `"<n>. "` marker prepended
    ///   to its children. The body is **not** part of the main flow —
    ///   it's reachable only via this sidecar.
    ///
    /// Empty for documents without any `flow-into: endnotes` element —
    /// the WASM-parity baseline fixtures hit this branch and the
    /// produced PDF bytes stay byte-identical to the pre-Issue-109
    /// baseline.
    pub endnotes: Vec<EndnoteEntry>,
    /// Issue 57 — figure floats (`float: left | right`) collected by
    /// the box-tree builder in document order. Each entry pins the
    /// originating element's `BoxId` (a regular `Box::Block` still
    /// linked into the main flow — taffy sizes it normally; the page
    /// assembler then repositions the box against the appropriate
    /// margin and re-flows surrounding inline lines around the float's
    /// exclusion zone).
    ///
    /// Empty for documents without any `float: left | right` element —
    /// the WASM-parity baseline fixtures hit this branch and the
    /// produced PDF bytes stay byte-identical to the pre-Issue-57
    /// baseline (the active-floats list is empty, the inline pipeline
    /// takes its pre-Issue-57 line-width path, and the float-override
    /// map is empty so taffy's resolved rects survive to emit).
    pub floats: Vec<FloatEntry>,
}

/// Issue 57 — one figure float captured by the box-tree builder.
///
/// `box_id` is the originating element's `Box::Block` — the same box
/// taffy lays out in normal flow. `side` is the resolved float side
/// ([`FloatValue::Left`] or [`FloatValue::Right`]). The page assembler
/// reads this list after layout, computes each float's target position
/// against the containing-block's left / right margin, records the
/// `(x, y, w, h)` exclusion zone, and re-routes overlapping inline
/// lines through a narrowed inline-layout pass.
#[derive(Clone, Copy, Debug)]
pub struct FloatEntry {
    /// `BoxId` of the floated element's root box in `arena`. Always a
    /// `Box::Block` (or anonymous-block wrapper; the builder routes
    /// floats through the same anon-wrap path as ordinary blocks).
    pub box_id: BoxId,
    /// Resolved float side. Only the figure-float values are recorded
    /// here — `FloatValue::Footnote` takes the [`FootnoteEntry`] path,
    /// and `FloatValue::None_` short-circuits the emit.
    pub side: FloatValue,
    /// Issue 303 — `true` when this float is a synthetic
    /// `::first-letter` drop cap (the single-glyph block
    /// [`apply_first_letter`] synthesises for a floated first-letter
    /// pseudo). The page assembler reads this flag to give the cap a
    /// CAP-HEIGHT-aligned vertical PAINT offset (its cap-height lands
    /// on the paragraph's first body line) rather than the figure-
    /// float non-float-baseline lift. `false` for ordinary
    /// `float: left | right` figure floats — they keep the pre-Issue-303
    /// placement, so the existing float goldens stay byte-identical.
    pub drop_cap: bool,
}

/// Issue 56 — one footnote captured by the box-tree builder for the
/// page-flow loop's bottom-of-page area.
///
/// `call_dom_node` is the DOM `NodeId` of the original `float: footnote`
/// element. The synthetic call (`Box::Text` carrying the counter value)
/// is emitted at the source position and carries this same NodeId so
/// the page-flow loop can match call → body. `body_root` is the
/// already-built `Box::Block` (with `::footnote-marker` synthetic text
/// prepended) the page-flow loop lays out at the bottom of the page.
#[derive(Clone, Debug)]
pub struct FootnoteEntry {
    /// 1-based footnote counter value, assigned in document order at
    /// build time.
    pub number: u32,
    /// DOM `NodeId` of the originating `float: footnote` element. The
    /// synthetic call carries this NodeId so the page-flow loop can
    /// resolve call → page → body placement.
    pub call_dom_node: NodeId,
    /// `BoxId` of the footnote body's root block in `arena`. Layout
    /// time computes the body's height by reading this block.
    pub body_root: BoxId,
}

/// Issue 109 — one endnote captured by the box-tree builder for the
/// page-flow loop's document-end endnotes section.
///
/// Mirrors [`FootnoteEntry`] in shape but bottoms out at the document
/// end rather than the bottom of an origin page. Endnotes use a
/// dedicated [`Self::number`] counter ("endnote", document-scoped,
/// 1-based) that is independent of the footnote counter — Issue 109
/// acceptance bullet "Endnotes counter independent of footnote
/// counter."
///
/// `body_root` is a `Box::Block` (with a synthetic `"<n>. "` marker
/// prepended to its children) appended to `arena.boxes` but **not**
/// linked into the main flow — the document-end endnotes pass reads
/// it via [`Self::body_root`] and lays it out as a regular inline-
/// block at the start of the endnotes section.
#[derive(Clone, Debug)]
pub struct EndnoteEntry {
    /// 1-based endnote counter value, assigned in document order at
    /// build time. Independent of the `footnote` counter.
    pub number: u32,
    /// `BoxId` of the endnote body's root block in `arena`. Layout
    /// time computes the body's height by reading this block.
    pub body_root: BoxId,
    /// Originating DOM `NodeId`. Kept for diagnostic + per-section
    /// endnote routing.
    pub origin_dom_node: NodeId,
    /// Issue 135 (closes 109.D) — DOM `NodeId` of the nearest
    /// `<section>` ancestor of [`Self::origin_dom_node`], walking up
    /// the DOM at build time. `None` when the endnote is not nested
    /// inside any `<section>` (the document body is its only
    /// container). The page assembler consults this field only when
    /// the active `@endnotes` rule declares `range: section`; for the
    /// default `range: document` it is ignored.
    pub section_ancestor: Option<NodeId>,
}

/// Issue 54 — one heading captured by the box-tree builder for the
/// PDF outline / bookmark tree.
///
/// The heading-collection pass walks every `<h1>`–`<h6>` element in
/// document order and records `(level, plain-text content, dom
/// node)`. Headings whose `class` attribute carries the
/// `no-bookmark` token (whitespace-split, exact match) are
/// skipped — this is the opt-out documented in the issue spec.
///
/// The `dom_node` field lets the page-flow loop resolve the
/// heading's resolved page index + `(x, y)` after layout by
/// matching against each box's `Box::dom_node`. The PDF emit pass
/// then builds the outline-item tree from the collected
/// `(level, text, page, x, y)` tuples in document order.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadingEntry {
    /// 1..=6 — the HTML heading level (1 for `<h1>`, 6 for `<h6>`).
    /// The PDF outline tree's nesting derives from this: a heading
    /// at level `L` is the parent of every following heading at
    /// level `L' > L` until another heading at level `<= L` closes
    /// the scope (stack-based assembly).
    pub level: u8,
    /// Plain-text content of the heading, whitespace-collapsed and
    /// trimmed. Reused from `element_text_content` — the same
    /// helper Issue 52 uses for `string-set` capture and Issue 52's
    /// running-element extraction. An empty string is preserved
    /// (the heading still produces a bookmark, albeit with an empty
    /// `/Title`; some readers display nothing for it, which is the
    /// expected behaviour for a `<h1></h1>` source).
    pub text: String,
    /// The originating DOM node id. Used by the page-flow loop to
    /// resolve `(page_idx, x, y)` after layout.
    pub dom_node: NodeId,
}

/// Build the box tree (no asset resolver — `<img>` elements are
/// dropped without diagnostic).
///
/// Walks `doc` in document order, resolving each element's `display`
/// keyword via `styles`, and emits boxes per the table in the module
/// docs. Returns a [`BoxArena`] whose `root` is always a `Box::Block`
/// — either the document's first block-displayed root element or an
/// anonymous block wrapping the inline content of an empty / inline-
/// only document.
///
/// Determinism: `Document` walks in document order, `StyleMap` is a
/// `BTreeMap`, anonymous boxes are pushed in traversal order. Byte-
/// equal `(doc, styles)` inputs yield byte-equal `BoxArena` outputs.
///
/// For an end-to-end render with image embedding (Issue 42) use
/// [`build_with_resolver`] — the pipeline does. The bare [`build`]
/// entry point is preserved for the unit tests that pre-date
/// the image surface (`box_tree::tests`, `style::tests`) and for
/// downstream consumers that do not wish to thread a resolver.
#[must_use]
pub fn build(doc: &Document, styles: &StyleMap) -> BoxArena {
    build_with_resolver(doc, styles, &NoResolver).arena
}

/// Issue 344 — number of ASCII `'0'` placeholder digits reserved for a
/// `target-counter(<target>, page)` reference, derived from the
/// `max_pages` resource limit: the decimal digit count of the widest
/// folio the document can legally produce (folios are 1-based page
/// indices, capped at `max_pages`).
///
/// The default 100-page cap yields 3 digits — the "design for 3-digit
/// folios" requirement of the czech-book deliverable. A `max_pages`
/// of `0` (rejected by the pipeline before layout anyway) degrades to
/// 1 digit so the placeholder never collapses to the empty string.
#[must_use]
pub fn folio_placeholder_digits_for_max_pages(max_pages: u32) -> usize {
    (max_pages.max(1).ilog10() + 1) as usize
}

/// Issue 344 — placeholder digit count used by the box-tree entry
/// points that do not thread a `max_pages` limit
/// ([`build`] / [`build_with_resolver`] /
/// [`build_with_resolver_and_pseudos`]): the digit count of the
/// engine's default `max_pages = 100` resource limit
/// (`folio_placeholder_digits_for_max_pages(100) == 3`). Kept as a
/// plain const (rather than depending on `otisk-options`) so the
/// box-tree crate stays below the options crate in the dependency
/// graph; the pipeline always threads the live limit through
/// [`build_with_resolver_pseudos_and_fonts`].
pub const DEFAULT_FOLIO_PLACEHOLDER_DIGITS: usize = 3;

/// Issue 52 — concatenate the plain-text descendant content of a DOM
/// element. Walks the DOM subtree rooted at `node` in document order,
/// returning the joined text of every [`NodeKind::Text`] descendant.
/// Ignored elements ([`is_ignored_element`]) and their subtrees are
/// skipped — matching the box-tree builder's body-flow disposition so
/// `string-set` / `running()` capture the same text the user would see
/// on the page. Comments / doctypes / PIs contribute nothing.
///
/// Returns the empty string when the subtree contains no visible text;
/// the caller decides whether an empty capture is meaningful (the
/// box-tree builder records empty captures so the margin-box resolver
/// sees a deterministic mapping).
fn element_text_content(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    fn walk(doc: &Document, node: NodeId, out: &mut String) {
        match &doc.node(node).kind {
            NodeKind::Element { local_name, .. } => {
                if is_ignored_element(local_name) {
                    return;
                }
                for child in doc.children(node) {
                    walk(doc, child, out);
                }
            }
            NodeKind::Text(s) => {
                out.push_str(s);
            }
            NodeKind::Document
            | NodeKind::Doctype { .. }
            | NodeKind::Comment(_)
            | NodeKind::ProcessingInstruction(_) => {}
        }
    }
    walk(doc, node, &mut out);
    // Collapse runs of whitespace to a single space and trim — matches
    // the visual disposition of inline text in body flow (CSS Text 3
    // §4.1.1). Margin boxes typically want the trimmed form anyway
    // (the user-visible "chapter title" rarely has leading newlines).
    //
    // Issue 401 — only the CSS collapsible set (space / tab / CR / LF
    // / FF) collapses; U+00A0 NO-BREAK SPACE is content and survives
    // verbatim (a running header capturing `v\u{00A0}Praze` keeps the
    // binding space).
    let mut collapsed = String::with_capacity(out.len());
    let mut last_was_space = true;
    for c in out.chars() {
        if is_css_collapsible_whitespace(c) {
            if !last_was_space {
                collapsed.push(' ');
                last_was_space = true;
            }
        } else {
            collapsed.push(c);
            last_was_space = false;
        }
    }
    collapsed
        .trim_matches(is_css_collapsible_whitespace)
        .to_owned()
}

/// Build the box tree with both an asset resolver and a populated
/// [`PseudoStyleMap`] (Issue 47 generated content).
///
/// This is the full Phase 3 entry point — the pipeline calls it so
/// `::before` / `::after` rules emit synthetic inline-text boxes at
/// the start / end of the originating element's children.
///
/// Passing an empty pseudo map is identical to [`build_with_resolver`]
/// — the box-tree builder skips the synthetic-box emission whenever
/// the lookup returns nothing for `(node_id, kind)`. The WASM parity
/// baseline relies on this: Phase 1/2 fixtures pass an empty pseudo
/// map and produce byte-identical output.
pub fn build_with_resolver_and_pseudos(
    doc: &Document,
    styles: &StyleMap,
    pseudos: &PseudoStyleMap,
    resolver: &dyn AssetResolver,
) -> BuildResult {
    build_inner(
        doc,
        styles,
        pseudos,
        resolver,
        None,
        DEFAULT_FOLIO_PLACEHOLDER_DIGITS,
        None,
    )
}

/// Issue 252 (Phase 8) — same as [`build_with_resolver_and_pseudos`]
/// but with an extra `font_cache` parameter the SVG decode pass
/// projects into a `fontdb::Database` so SVG `<text>` resolves
/// against the same faces as HTML text. Pass `None` to fall back to
/// the empty fontdb (matches the pre-Issue-252 path for raster-only
/// documents; SVG `<text>` then renders against usvg's built-in
/// fallback chain).
///
/// The cache is borrowed (not consumed) — the engine pipeline keeps
/// the same cache for HTML font lookups and PDF font emit. This
/// entry point is the production code path used by
/// `crate::pipeline::render`; tests + spike crates may continue to
/// use [`build_with_resolver_and_pseudos`] (no SVG fixtures → no
/// behavioural difference).
///
/// Issue 344 — `max_pages` is the configured page-count resource
/// limit; it sizes the `target-counter()` folio placeholder via
/// [`folio_placeholder_digits_for_max_pages`] so the layout pass
/// reserves honest width for the widest folio the document can
/// produce. Pass the same value the page-flow loop is given.
///
/// `intent` is the colour family of the document's output intent. A
/// placed PDF page (`<img src="logo.pdf">`) that paints in an unmanaged
/// device space the intent does not back is refused with an image error
/// (ISO 15930-7 §6.2.4). `None` skips that check; the pipeline always
/// passes `Some`.
pub fn build_with_resolver_pseudos_and_fonts(
    doc: &Document,
    styles: &StyleMap,
    pseudos: &PseudoStyleMap,
    resolver: &dyn AssetResolver,
    font_cache: &FontCache,
    max_pages: u32,
    intent: Option<otisk_image::IntentSpace>,
) -> BuildResult {
    build_inner(
        doc,
        styles,
        pseudos,
        resolver,
        Some(font_cache),
        folio_placeholder_digits_for_max_pages(max_pages),
        intent,
    )
}

/// Build the box tree with an active asset resolver for `<img>`
/// embedding (Issue 42).
///
/// The resolver is queried once per unique `src` URL; successful
/// fetches feed [`otisk_image::decode`] and land in
/// [`BoxArena::images`]. Failures (network/fs error, unsupported
/// format, oversize image, …) are recorded in
/// [`BuildResult::image_errors`] — the offending `<img>` element is
/// dropped from the tree but does **not** abort the render.
///
/// The arena layout is byte-identical to [`build`]'s for documents
/// without `<img>` elements; the WASM-parity SHA-256 baseline keys
/// off this invariant.
pub fn build_with_resolver(
    doc: &Document,
    styles: &StyleMap,
    resolver: &dyn AssetResolver,
) -> BuildResult {
    build_inner(
        doc,
        styles,
        &PseudoStyleMap::new(),
        resolver,
        None,
        DEFAULT_FOLIO_PLACEHOLDER_DIGITS,
        None,
    )
}

/// Shared engine for [`build_with_resolver`] and
/// [`build_with_resolver_and_pseudos`]. The only difference between
/// the two public entry points is whether `pseudos` carries any
/// entries: an empty map produces the pre-Issue-47 box tree byte-
/// identically.
fn build_inner(
    doc: &Document,
    styles: &StyleMap,
    pseudos: &PseudoStyleMap,
    resolver: &dyn AssetResolver,
    font_cache: Option<&FontCache>,
    folio_placeholder_digits: usize,
    intent: Option<otisk_image::IntentSpace>,
) -> BuildResult {
    let mut arena = BoxArena {
        boxes: Vec::new(),
        root: BoxId(0),
        images: Vec::new(),
        image_index_by_url: BTreeMap::new(),
        // Issue 266 (Phase 9) — inline `<svg>` canonical-content-hash
        // dedup table. See `BoxArena::inline_svg_index_by_hash` and
        // `register_inline_svg` / `compute_inline_svg_hash`.
        inline_svg_index_by_hash: BTreeMap::new(),
        mask_element_image_by_id: BTreeMap::new(),
        icc_pool: Vec::new(),
        cell_spans: BTreeMap::new(),
        col_spans: BTreeMap::new(),
        cell_rowspan_sentinels: BTreeSet::new(),
        block_bearing_cells: BTreeSet::new(),
        // Issue 286 — `position: running(<name>)` hoist side-table. The
        // box-tree builder populates this map as it walks the DOM;
        // empty for documents without any `position: running()`.
        running_elements: BTreeMap::new(),
        // Issue 353 — abs boxes hoisted out of positioned inlines
        // (Issue 352) whose CB approximation stays the host block.
        // Populated by `anon::hoist_abs_from_inline_descendants`.
        abs_anchored_to_host_block: BTreeSet::new(),
        // Issue 453 — derived child/parent table, filled in on demand
        // after the build walk finishes (nothing inside the build asks
        // for a parent).
        parent_cache: std::sync::OnceLock::new(),
    };
    let mut image_errors: Vec<ImageBuildError> = Vec::new();
    let mut string_set_captures: Vec<StringSetCapture> = Vec::new();
    let mut running_elements: RunningElements = BTreeMap::new();
    let mut link_targets: BTreeMap<BoxId, crate::tree::LinkTarget> = BTreeMap::new();
    let mut element_ids: BTreeMap<BoxId, String> = BTreeMap::new();
    let mut heading_outline: Vec<HeadingEntry> = Vec::new();
    let mut footnotes: Vec<FootnoteEntry> = Vec::new();
    // Issue 109 — endnote bodies in document order. Independent of the
    // footnote sidecar; the page-flow loop reads this list to lay out
    // the document-end endnotes section.
    let mut endnotes: Vec<EndnoteEntry> = Vec::new();
    // Issue 56 — 1-based footnote counter, auto-incremented at every
    // `float: footnote` element in document order. Stored as a local
    // u32 the build walk borrows mutably via `BuildContext::footnote_counter`.
    let mut footnote_counter: u32 = 0;
    // Issue 109 — 1-based endnote counter, auto-incremented at every
    // `flow-into: endnotes` element in document order. Independent of
    // the footnote counter — Issue 109 acceptance bullet "Endnotes
    // counter independent of footnote counter."
    let mut endnote_counter: u32 = 0;
    // Issue 108 — nested-footnote chain state. `footnote_outer_number`
    // tracks the enclosing top-level footnote's number while the walk
    // is inside its body (None at document top level); the inner
    // counter tracks how many nested footnotes have appeared inside
    // the current outer footnote.
    let mut footnote_outer_number: Option<u32> = None;
    let mut footnote_inner_counter: u32 = 0;
    // Issue 57 — figure floats captured in document order.
    let mut floats: Vec<FloatEntry> = Vec::new();
    // Issue 252 — lazily-built fontdb projection from the engine's
    // font registry. Built on first SVG decode, then reused for every
    // subsequent SVG hit in the same document.
    let mut cached_fontdb: Option<fontdb::Database> = None;
    // Issue 262 (Phase 9) — per-SVG recovery sites. Each entry
    // records the URL + the parallel-XML recovery plan's
    // `unsupported_count` so the pipeline can decide whether to
    // surface `W0022 SvgCmykColorDropped` (only when a non-sRGB
    // declaration was dropped during recovery; recovered ones are
    // silent).
    let mut svg_placeholder_urls: Vec<SvgRecoverySite> = Vec::new();

    // The root box is a synthetic block wrapping whatever the DOM's
    // document node holds. We give it a default style — the box tree's
    // root is structural, not styled; layout will treat it as the
    // initial containing block (Issue 16).
    let root_style: Arc<ComputedStyle> = Arc::new(ComputedStyle::default());
    let mut root_children: Vec<BoxId> = Vec::new();
    let mut ctx = BuildContext {
        resolver,
        image_errors: &mut image_errors,
        font_cache,
        cached_fontdb: &mut cached_fontdb,
        svg_placeholder_urls: &mut svg_placeholder_urls,
        pseudos,
        string_set_captures: &mut string_set_captures,
        running_elements: &mut running_elements,
        link_targets: &mut link_targets,
        element_ids: &mut element_ids,
        heading_outline: &mut heading_outline,
        footnotes: &mut footnotes,
        footnote_counter: &mut footnote_counter,
        footnote_outer_number: &mut footnote_outer_number,
        footnote_inner_counter: &mut footnote_inner_counter,
        endnotes: &mut endnotes,
        endnote_counter: &mut endnote_counter,
        floats: &mut floats,
        folio_placeholder_digits,
        intent,
    };
    // Issue 43 — register every `background-image` URL, and Issue 234
    // (M2) every `mask-image` URL, declared in the cascade, so the PDF
    // emit pass can find a pre-registered [`ImageId`] when it walks each
    // box's computed style. The pass walks `styles` in document order
    // (BTreeMap ordering); duplicates hit the dedup cache that `<img>`
    // shares, so a URL referenced by both an `<img>` and a
    // `background-image` produces one [`DocumentImage`] entry (the
    // cache-sharing invariant the issue acceptance pins) — and a mask
    // that reuses an `<img>`'s artwork costs nothing extra.
    register_style_image_urls(styles, &mut arena, &mut ctx);
    // Issue 234 (M5) — then the SVG `<mask>` elements a same-document
    // `mask-image: url(#m)` names. Not an asset fetch (nothing is
    // missing, so nothing may warn); a separate pass because it needs the
    // DOM, which the URL pass above does not.
    register_mask_element_sources(doc, styles, &mut arena, &mut ctx);

    build_children(
        doc,
        styles,
        doc.root,
        &root_style,
        &mut arena,
        &mut root_children,
        &mut ctx,
    );
    let root_children = wrap_inline_runs(&mut arena, root_children, &root_style);

    let root_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Block {
        children: root_children,
        style: root_style,
        dom_node: None,
    });
    arena.root = root_id;

    BuildResult {
        arena,
        image_errors,
        svg_placeholder_urls,
        string_set_captures,
        running_elements,
        link_targets,
        element_ids,
        heading_outline,
        footnotes,
        endnotes,
        floats,
    }
}

/// Issue 43 / Issue 234 (M2) — register every image URL a *stylesheet*
/// declared: `background-image` layers, then `mask-image` layers.
///
/// Runs once before the box-tree walk so the per-box emit pass can
/// look up an [`ImageId`] by URL without re-fetching. URLs that fail
/// the resolver fetch or codec decode push an [`ImageBuildError`]
/// into the context just like an `<img>` failure would; the
/// background-image declaration then surfaces as a "no XObject" miss
/// at emit time and the box paints with only its background colour
/// (which is the correct fallback per CSS Backgrounds 3 §3.10), and a
/// mask source that never arrives leaves the element unmasked.
///
/// **A failed mask source is never silent.** It takes the same
/// [`ImageBuildError`] path an `<img>` takes, so the pipeline turns it
/// into `W0011 ImageLoadFailed` (or `E0020 SvgParseError` for an SVG
/// that fetched but would not parse) — no new code, and no new way for
/// a missing asset to read differently depending on where it was
/// referenced from. That recurring defect class is exactly what GH #29 /
/// #33 / #63 are about; a mask is the worst place to reintroduce it,
/// because a mask that fails *open* prints the artwork the author asked
/// to cut away.
///
/// The walk visits [`StyleMap`] in `BTreeMap` order so the
/// registration order is deterministic across runs and the resulting
/// `images` vector is byte-identical for byte-equal inputs. Within one
/// element the background layers register before the mask layers; a
/// document with no mask declaration registers exactly what it
/// registered before Issue 234 (M2), in the same order.
fn register_style_image_urls(styles: &StyleMap, arena: &mut BoxArena, ctx: &mut BuildContext<'_>) {
    for style in styles.values() {
        // Issue 441 — register the top layer's URL plus every lower
        // layer's URL (`background.layers`). Iterating top-then-lower
        // keeps the registration order deterministic and byte-identical
        // for single-layer backgrounds (the lower-layer loop is empty).
        let layer_urls = style.background.image.as_deref().into_iter().chain(
            style
                .background
                .layers
                .iter()
                .filter_map(|l| l.image.as_deref()),
        );
        // Issue 234 (M2) — then every mask layer's fetchable source.
        // `asset_url()` is what decides fetchability: it skips a
        // gradient (painted, not fetched), an `<image>` function the
        // engine has no model for, and a **same-document fragment**
        // `url(#m)`, which names an SVG `<mask>` element rather than an
        // asset — handing that to the resolver would manufacture a
        // fetch failure for a reference that is not missing at all.
        // `url(m.svg#id)` *is* fetched: the file is an asset and the
        // fragment selects within it (plan issue M5).
        let mask_urls = style
            .mask
            .layers
            .iter()
            .filter_map(|layer| layer.source.asset_url());
        for url in layer_urls.chain(mask_urls) {
            // Re-use the `<img>` registration path — same dedup, same
            // diagnostic surface. We discard the returned `ImageId`
            // because the assembler looks it up by URL at paint time.
            // Issue 224 — `image-rendering` is inherited per §5.5, so
            // the element's resolved style is the right source even
            // for background-image registrations.
            // Issue 261 — the host element's resolved style also
            // carries the SVG cascade (font-family / font-size /
            // color) used when the background URL turns out to be an
            // SVG. Raster-only carriers ignore the SvgCascade.
            let _ = fetch_and_register_image(
                arena,
                ctx,
                url,
                style.image_rendering,
                &SvgCascade::from_computed_style(style),
            );
        }
    }
}

/// Serialise the `<svg>` at `svg_root` with a **usable viewport**.
///
/// The canonical way to park a CSS mask in an HTML document is a carrier
/// that renders nothing:
///
/// ```html
/// <svg width="0" height="0"><mask id="m">…</mask></svg>
/// ```
///
/// `width="0"` makes an SVG document invalid — usvg rejects it — so read
/// literally the commonest authoring of the feature would fail to parse.
/// The copy this pass feeds to usvg therefore drops the root's `width` /
/// `height` and carries a `viewBox` instead: usvg then defaults the
/// viewport to 100 % of the viewBox, which is the design space the mask's
/// `userSpaceOnUse` children were authored in. The box the mask is
/// finally stretched onto is the masked element's painting area, so the
/// viewport is a *unit system*, not a size.
///
/// A carrier that already declares both a positive size and a viewBox is
/// left byte-for-byte alone. Otherwise the non-positive `width` /
/// `height` are dropped and, if there is no viewBox either, one is
/// invented from the declared size or — when there is none — from
/// `0 0 100 100`. That last is a guess and is documented as one: a
/// carrier with neither a viewBox nor a positive size states no design
/// space at all, and 100 units square is the least surprising one to
/// pick.
fn normalise_mask_carrier_viewport(doc: &Document, svg_root: NodeId) -> String {
    let serialised = serialize_svg_subtree(doc, svg_root);
    let Some(tag_end) = serialised.find('>') else {
        return serialised;
    };
    let (tag, rest) = serialised.split_at(tag_end);
    let attr = |name: &str| -> Option<f32> {
        let NodeKind::Element { attrs, .. } = &doc.node(svg_root).kind else {
            return None;
        };
        attrs
            .iter()
            .find(|(k, _)| {
                let local: &str = &k.local;
                local == name
            })
            .and_then(|(_, v)| otisk_svg::parse_length_attr(v))
    };
    // A positive declared size is left alone — the author said what the
    // design space is. Anything else (zero, negative, absent) is replaced
    // by a viewBox, which usvg then takes the viewport from.
    let declared = match (attr("width"), attr("height")) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some((w, h)),
        _ => None,
    };
    let has_view_box = tag.contains("viewBox=");
    if declared.is_some() && has_view_box {
        return serialised;
    }
    let mut out = String::with_capacity(serialised.len() + 32);
    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\"");
    // Keep every attribute except the two the viewBox replaces; the
    // namespace is re-declared above because the serialiser only adds it
    // when the author did not.
    for piece in split_root_attributes(tag) {
        let name = piece.split('=').next().unwrap_or("");
        if matches!(name, "width" | "height" | "xmlns") {
            continue;
        }
        out.push(' ');
        out.push_str(piece);
    }
    if !has_view_box {
        let (vw, vh) = declared.unwrap_or((100.0, 100.0));
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!(" viewBox=\"0 0 {vw} {vh}\""));
    }
    out.push_str(rest);
    out
}

/// Split a serialised start tag into its `name="value"` pieces.
///
/// The serialiser ([`serialize_node`]) writes exactly `name="value"` with
/// single-space separators and XML-escaped values, so a quote-aware scan
/// over its own output is total — this never sees arbitrary author XML.
fn split_root_attributes(tag: &str) -> Vec<&str> {
    let after_name = match tag.find(char::is_whitespace) {
        Some(at) => &tag[at + 1..],
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    let bytes = after_name.as_bytes();
    let (mut start, mut in_quotes) = (0_usize, false);
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b' ' if !in_quotes => {
                if i > start {
                    out.push(&after_name[start..i]);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < after_name.len() {
        out.push(&after_name[start..]);
    }
    out
}

/// Issue 234 (M5) — register the inline `<svg>` carrier behind every
/// same-document `mask-image: url(#m)` declaration.
///
/// ## Why this is not just another URL
///
/// `url(#m)` names an SVG `<mask>` element **in this document**. Nothing
/// is fetched, so it must never reach the asset resolver (that would
/// manufacture a `W0011` for a reference that is not missing), and a
/// fragment that resolves to nothing is not an error either — CSS
/// Masking 1 simply leaves the element unmasked.
///
/// ## Why the carrier is re-serialised instead of reused
///
/// usvg keeps only the masks something **references**: `Tree::masks()` is
/// filled by walking resolved groups. The canonical way to author a CSS
/// mask is a carrier that references nothing at all —
///
/// ```html
/// <svg width="0" height="0"><mask id="m">…</mask></svg>
/// ```
///
/// — so parsing that carrier as-is yields a tree with an empty `masks()`
/// and the mask would be silently unpaintable, which is the failure mode
/// this lane keeps refusing. The pass therefore serialises the `<svg>`
/// subtree (the same [`serialize_svg_subtree`] the inline-`<svg>` path
/// uses) and appends one synthetic referencing group before the closing
/// tag:
///
/// ```svg
/// <g mask="url(#m)"><rect width="100%" height="100%" fill="#000"/></g>
/// ```
///
/// The group exists only to make usvg *retain* the mask; nothing renders
/// it. `width="100%" height="100%"` is deliberate: `maskUnits`'s default
/// is `objectBoundingBox`, so this pins the mask's resolved rectangle to
/// the carrier's own viewport — the same box the page assembler
/// rasterises the mask's children over, and the box its intrinsic size
/// comes from. Without it the referencing bbox (and so the mask rect)
/// would depend on whatever the retention device happened to be.
///
/// The result is registered as its own [`DocumentImage`] under the
/// synthetic URL `mask-element-#<id>`, kept out of
/// [`BoxArena::image_index_by_url`] (not an asset) and out of
/// [`BoxArena::inline_svg_index_by_hash`] (not the tree the carrier
/// renders from — it has an extra group). A document with no `url(#…)`
/// mask does no work and registers nothing.
fn register_mask_element_sources(
    doc: &Document,
    styles: &StyleMap,
    arena: &mut BoxArena,
    ctx: &mut BuildContext<'_>,
) {
    // Deterministic order, and the empty-set short circuit that keeps
    // every mask-free document byte-identical.
    let wanted: BTreeSet<&str> = styles
        .values()
        .flat_map(|style| style.mask.layers.iter())
        .filter_map(|layer| layer.source.fragment_id())
        .filter(|id| !id.is_empty())
        .collect();
    if wanted.is_empty() {
        return;
    }
    for id in wanted {
        let Some(svg_root) = svg_carrier_of_mask(doc, id) else {
            // No `<mask id="…">` anywhere in the document. Per CSS
            // Masking 1 an unresolvable reference leaves the element
            // unmasked; the assembler reaches the same conclusion from
            // the absent map entry.
            continue;
        };
        // The carrier's own cascade (font-family / font-size / color)
        // resolves text and `currentColor` inside the mask exactly as it
        // would inside the rendered `<svg>` — Issue 261's rule, applied
        // to the same element.
        let cascade = styles
            .get(&svg_root)
            .map_or_else(SvgCascade::default, |style| {
                SvgCascade::from_computed_style(style)
            });
        let source = svg_source_referencing_mask(doc, svg_root, id);
        if ctx.cached_fontdb.is_none() {
            let db = match ctx.font_cache {
                Some(cache) => cache.to_fontdb(),
                None => fontdb::Database::new(),
            };
            *ctx.cached_fontdb = Some(db);
        }
        let fontdb_for_decode = ctx
            .cached_fontdb
            .as_ref()
            .expect("cached_fontdb populated above")
            .clone();
        let synthetic_url = format!("mask-element-#{id}");
        let decoded = match decode_svg_with_resolver(
            source.as_bytes(),
            &cascade,
            fontdb_for_decode,
            Some(ctx.resolver),
        ) {
            Ok(d) => d,
            Err(e) => {
                // The carrier itself is malformed. That IS worth saying —
                // it is the same defect an `<img src="broken.svg">` has,
                // and it reaches the author as `E0020 SvgParseError`.
                ctx.image_errors.push(ImageBuildError {
                    url: synthetic_url,
                    reason: format!("mask element decode: {e}"),
                    kind: ImageErrorKind::SvgParse,
                });
                continue;
            }
        };
        intern_svg_profiles(&mut arena.icc_pool, &decoded);
        let image_id = ImageId(arena.images.len() as u32);
        arena.images.push(DocumentImage {
            url: synthetic_url,
            decoded,
            // Ignored for an SVG carrier, as in `register_inline_svg`.
            icc_pool_idx: 0,
            image_rendering: otisk_style::css::property::ImageRenderingValue::default(),
        });
        arena
            .mask_element_image_by_id
            .insert(id.to_owned(), image_id);
    }
}

/// The nearest enclosing `<svg>` element of the first `<mask id="…">` in
/// the document that carries `id`, in node order.
///
/// Node order (not tree order) is the tie-break for a duplicate id, which
/// is malformed HTML anyway; what matters is that it is deterministic.
fn svg_carrier_of_mask(doc: &Document, id: &str) -> Option<NodeId> {
    for idx in 0..u32::try_from(doc.len()).unwrap_or(u32::MAX) {
        let node_id = NodeId(idx);
        let NodeKind::Element {
            local_name,
            id: element_id,
            ..
        } = &doc.node(node_id).kind
        else {
            continue;
        };
        if local_name.as_ref() != "mask" || element_id.as_deref() != Some(id) {
            continue;
        }
        let mut cursor = doc.node(node_id).parent;
        while let Some(ancestor) = cursor {
            if let NodeKind::Element { local_name, .. } = &doc.node(ancestor).kind {
                if local_name.as_ref() == "svg" {
                    return Some(ancestor);
                }
            }
            cursor = doc.node(ancestor).parent;
        }
    }
    None
}

/// Serialise the `<svg>` subtree at `svg_root` with a synthetic group
/// referencing `#id` appended, so usvg retains that `<mask>` element.
///
/// See [`register_mask_element_sources`] for why the reference has to be
/// manufactured and why the referencing box is the carrier's viewport.
fn svg_source_referencing_mask(doc: &Document, svg_root: NodeId, id: &str) -> String {
    let serialised = normalise_mask_carrier_viewport(doc, svg_root);
    let retain = format!(
        "<g mask=\"url(#{})\"><rect width=\"100%\" height=\"100%\" fill=\"#000\"/></g>",
        escape_xml_attr(id)
    );
    match serialised.rfind("</svg>") {
        Some(at) => {
            let mut out = String::with_capacity(serialised.len() + retain.len());
            out.push_str(&serialised[..at]);
            out.push_str(&retain);
            out.push_str(&serialised[at..]);
            out
        }
        // A childless `<svg/>` cannot contain a `<mask>`, so this arm is
        // unreachable via `svg_carrier_of_mask`; returning the source
        // unchanged keeps the function total (usvg then finds no mask and
        // the element paints unmasked).
        None => serialised,
    }
}

/// Resolver stub used by the no-resolver [`build`] entry point — every
/// fetch returns `NotPermitted` so `<img>` elements drop silently.
struct NoResolver;
impl AssetResolver for NoResolver {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
        Err(otisk_asset::FetchError::NotPermitted)
    }
}

/// Mutable side-channels threaded through the recursive build walk.
///
/// Bundled into a struct so the per-arm `emit_node` arms can fetch
/// images without a function-signature explosion. The fields are
/// borrowed `&mut` from the outer caller so each `<img>` element can
/// register decoded bytes into the arena and append error entries
/// without splitting up the walk.
pub(super) struct BuildContext<'a> {
    /// Asset resolver — queried once per unique `<img src>`.
    resolver: &'a dyn AssetResolver,
    /// Per-image fetch / decode failures, in encounter order.
    image_errors: &'a mut Vec<ImageBuildError>,
    /// Issue 252 (Phase 8) — the engine's font registry, projected to
    /// `fontdb::Database` on the first SVG decode that hits the codec
    /// path. Cached as `Option<fontdb::Database>` interior to the
    /// build pass; `None` until the first SVG is decoded. The
    /// projection is expensive (one `Vec<u8>` clone per face), so
    /// hoisting it to once-per-render here keeps the per-`<img>`
    /// cost flat. `None` ALSO means "no FontCache passed in" — the
    /// SVG decode then falls back to an empty fontdb (usvg's
    /// built-in fallback resolves anything missing).
    font_cache: Option<&'a FontCache>,
    /// Issue 252 — lazily-built fontdb cached for SVG decode reuse.
    /// First SVG-bearing `<img>` populates this; subsequent SVGs
    /// clone it cheaply (fontdb `Database::Clone` clones the SlotMap,
    /// not the `Arc<Vec<u8>>` font bodies — bytes are shared).
    cached_fontdb: &'a mut Option<fontdb::Database>,
    /// Issue 262 (Phase 9) — recovery sites: one entry per
    /// successfully-decoded SVG carrying the URL + the count of
    /// non-sRGB declarations the parallel-XML walk could not
    /// recover. The pipeline turns each entry with
    /// `unsupported_count > 0` into one `W0022 SvgCmykColorDropped`
    /// informational diagnostic per dropped declaration.
    svg_placeholder_urls: &'a mut Vec<SvgRecoverySite>,
    /// Issue 47 — resolved `::before` / `::after` styles per element.
    /// Empty when the document has no matching pseudo-element rules
    /// (the byte-identical pre-Issue-47 path).
    pseudos: &'a PseudoStyleMap,
    /// Issue 52 — accumulator for `string-set` captures in document
    /// order.
    string_set_captures: &'a mut Vec<StringSetCapture>,
    /// Issue 52 — document-scoped running-element map. Latest-named
    /// declaration wins (the builder walks in document order and
    /// inserts on capture, so `BTreeMap::insert`'s "replace existing"
    /// semantics naturally produce last-write-wins).
    running_elements: &'a mut RunningElements,
    /// Issue 53 — `<a href>` targets, keyed by the inline box's
    /// [`BoxId`]. Populated by [`emit_node`] when it sees an `<a>`
    /// element with a non-empty `href` attribute.
    link_targets: &'a mut BTreeMap<BoxId, crate::tree::LinkTarget>,
    /// Issue 53 — every box whose originating element declares an
    /// HTML `id` attribute. The page-flow loop folds this together
    /// with each box's resolved page index to produce the
    /// `BTreeMap<id, (page, x, y)>` the PDF emit pass consumes when
    /// resolving internal `href="#id"` references.
    element_ids: &'a mut BTreeMap<BoxId, String>,
    /// Issue 54 — every `<h1>`–`<h6>` heading in document order.
    /// The page-flow loop later resolves each entry's `dom_node`
    /// to a `(page_idx, x, y)` position; the PDF emit pass
    /// consumes the resolved tuples to build the `/Outlines`
    /// tree. Empty for documents without any heading element —
    /// the WASM-parity baseline fixtures hit this branch.
    heading_outline: &'a mut Vec<HeadingEntry>,
    /// Issue 56 — footnote bodies in document order. Populated by the
    /// `float: footnote` arm in [`emit_node`]; empty for documents
    /// without any `float: footnote` element (the WASM-parity baseline
    /// fixtures hit this branch).
    footnotes: &'a mut Vec<FootnoteEntry>,
    /// Issue 56 — running 1-based `footnote` counter. Incremented at
    /// every **top-level** `float: footnote` element in document
    /// order; resets at document start (NOT per-page). The synthetic
    /// call carries the post-increment value.
    ///
    /// Nested footnotes (Issue 108 — closes Phase 4 deviation 91.B)
    /// do **not** bump this counter — they carry a chained label
    /// derived from the outer footnote's value plus a sub-counter
    /// (e.g. `"1a"`, `"1b"`); see [`Self::footnote_outer_number`]
    /// and [`Self::footnote_inner_counter`].
    footnote_counter: &'a mut u32,
    /// Issue 108 — `Some(n)` when the build walk is currently
    /// inside the body of a top-level footnote whose number is `n`;
    /// `None` at the document top level. A nested `float: footnote`
    /// encountered while this is `Some(n)` becomes a chained
    /// footnote whose marker is `"<n><letter>"` where `<letter>` is
    /// derived from `footnote_inner_counter`.
    footnote_outer_number: &'a mut Option<u32>,
    /// Issue 109 — endnote bodies in document order. Populated by the
    /// `flow-into: endnotes` arm in [`emit_node`]; empty for documents
    /// without any `flow-into: endnotes` element (the WASM-parity
    /// baseline fixtures hit this branch).
    endnotes: &'a mut Vec<EndnoteEntry>,
    /// Issue 109 — running 1-based `endnote` counter, incremented at
    /// every `flow-into: endnotes` element in document order. Resets
    /// at document start (NOT per-page or per-section). Independent of
    /// [`Self::footnote_counter`].
    endnote_counter: &'a mut u32,
    /// Issue 108 — 0-based count of nested footnotes encountered so
    /// far inside the current outer footnote's body. Resets to `0`
    /// when [`Self::footnote_outer_number`] flips back to `None`.
    /// The sub-letter is `'a' + footnote_inner_counter` so the first
    /// nested footnote gets `"a"`, the second `"b"`, etc. After
    /// `'z'` the chain rolls over to `'{'` and onward in raw ASCII
    /// (best-effort — twenty-six nested footnotes inside a single
    /// outer footnote is well beyond any realistic document; the
    /// spec acceptance only pins one chained marker).
    footnote_inner_counter: &'a mut u32,
    /// Issue 57 — figure floats (`float: left | right`) collected in
    /// document order. Each entry is pushed once per `emit_node` call
    /// that resolves a float; the page assembler later reads the list
    /// and computes target rects against the containing-block margins.
    floats: &'a mut Vec<FloatEntry>,
    /// Issue 344 — number of ASCII `'0'` bytes reserved for every
    /// `target-counter(<target>, page)` placeholder, derived from the
    /// configured `max_pages` resource limit (see
    /// [`folio_placeholder_digits_for_max_pages`]). The placeholder
    /// width is what the line breaker and the flex item measurement
    /// see, so it must cover the widest folio the document can
    /// produce — a 100-page cap reserves 3 digits.
    folio_placeholder_digits: usize,
    /// The colour family of the document's output intent, handed to
    /// [`otisk_image::decode_pdf`] so a placed PDF page painting in a
    /// device space the intent does not back is refused. `None` skips
    /// that check.
    intent: Option<otisk_image::IntentSpace>,
}

impl<'a> BuildContext<'a> {
    /// Record a float entry for the page assembler. Encapsulates the
    /// internal `floats` field so per-FC construct functions in
    /// sibling modules can record floats without needing direct
    /// field-level visibility.
    pub(super) fn record_float(&mut self, box_id: BoxId, side: FloatValue) {
        self.floats.push(FloatEntry {
            box_id,
            side,
            drop_cap: false,
        });
    }

    /// Issue 303 — record a synthetic `::first-letter` drop-cap float.
    /// Identical to [`Self::record_float`] but flags the entry as a
    /// drop cap so the page assembler aligns the cap's cap-height with
    /// the paragraph's first body line (rather than applying the
    /// figure-float non-float-baseline lift).
    pub(super) fn record_drop_cap_float(&mut self, box_id: BoxId, side: FloatValue) {
        self.floats.push(FloatEntry {
            box_id,
            side,
            drop_cap: true,
        });
    }

    /// Issue 291 — the computed style of a `(node, pseudo)` pair, or
    /// `None` when no rule matched it. Encapsulates the private
    /// `pseudos` map so sibling per-FC construct modules can read the
    /// `::marker` style without field-level visibility.
    pub(super) fn pseudo_style(
        &self,
        node: NodeId,
        kind: PseudoKind,
    ) -> Option<Arc<ComputedStyle>> {
        self.pseudos.get(&(node, kind)).cloned()
    }
}

/// Issue 47 — resolve a [`ContentValue`] into the actual string the
/// box-tree builder should emit, or `None` when the pseudo-element
/// generates no box.
///
/// String items are concatenated in source order. Issue 48 also
/// materialises author [`ContentItem::Counter`] into resolved strings
/// **before** this function runs (see
/// [`otisk_style::computed::counters::resolve_counters`]). `Other`
/// items (`attr(...)`, `url(...)`, …) are silently dropped — Phase 4
/// will land `attr()` and `url()`.
///
/// Issue 49 — page-flow counters (`counter(page)` / `counter(pages)`):
/// the Issue 48 resolver deliberately *leaves* these as
/// [`ContentItem::Counter`] because their value is not yet known. This
/// helper emits a run of `folio_placeholder_digits` ASCII `'0'`
/// placeholder bytes for each such reference (Issue 418 — the honest
/// reservation Issue 344 introduced for `target-counter()`) and
/// accumulates the byte ranges in `refs` so the post-layout
/// substitution pass can locate the placeholders.
///
/// Returns `None` for `normal`, `none`, an empty item list, and a
/// list whose only items resolve to the empty string. The box-tree
/// builder treats `None` as "no synthetic box" so the resulting tree
/// is byte-identical to the pre-Issue-47 path on those inputs.
fn resolve_content_to_string(
    content: &ContentValue,
    refs: &mut Vec<otisk_style::css::property::PageCounterRef>,
    target_refs: &mut Vec<otisk_style::css::property::TargetCounterRef>,
    leader_refs: &mut Vec<otisk_style::css::property::LeaderRef>,
    doc: &Document,
    node: NodeId,
    folio_placeholder_digits: usize,
) -> Option<String> {
    use otisk_style::css::property::{
        LeaderRef, PageCounterKind, PageCounterRef, TargetCounterRef, TargetSpec,
    };
    match content {
        ContentValue::Normal | ContentValue::None_ => None,
        ContentValue::Items(items) => {
            let mut out = String::new();
            for item in items {
                match item {
                    ContentItem::String(s) => out.push_str(s),
                    ContentItem::Counter { name, style } => {
                        // Issue 49 — page-flow reserved counters get a
                        // placeholder; author counters were already
                        // rewritten to `String` by the Issue 48 resolver
                        // so any `Counter` we see here is a page-flow
                        // reference.
                        if let Some(kind) = PageCounterKind::from_counter_name(name) {
                            let byte_start = out.len();
                            // Issue 418 — honest reservation (the
                            // Issue 344 treatment ported from
                            // `target-counter()`): the placeholder is
                            // `folio_placeholder_digits` ASCII '0'
                            // bytes (the decimal digit count of the
                            // configured `max_pages` cap) instead of
                            // the original single '0', so the K-P
                            // line breaker reserves honest width for
                            // the widest page number the document can
                            // produce. The post-layout substitution
                            // right-anchors the resolved value at the
                            // run's right edge — a narrower value
                            // leaves its slack on the left instead of
                            // overlapping what follows on the line.
                            // The literal characters are just width
                            // carriers — the post-layout pass
                            // identifies the glyphs via the inline
                            // layer's `page_counter` tag.
                            for _ in 0..folio_placeholder_digits.max(1) {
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
                        // Author counters that survived the resolver
                        // (because their `counter-reset` / `-increment`
                        // never named them) get the implicit-root zero
                        // formatted decimal — same fallback the resolver
                        // applies internally.
                    }
                    ContentItem::StringRef { .. } | ContentItem::ElementRef { .. } => {
                        // Issue 52 — `string()` / `element()` only make
                        // sense inside an `@page { @top-* { content: …
                        // } }` margin box, where the post-layout
                        // running-string substitution pass resolves
                        // them. If an author writes `string(name)` in a
                        // pseudo-element's `content` (where the cascade
                        // does land), the body-flow text would need a
                        // page-aware placeholder. Phase 3 silently
                        // drops the reference in body flow — the
                        // documented surface is "margin box only".
                    }
                    ContentItem::Counters { .. } => {
                        // Issue 85 — `counters()` is always resolved
                        // to a `String` by the Issue 48 resolver
                        // before we get here. A surviving `Counters`
                        // item would mean the resolver was bypassed
                        // (currently unreachable); drop silently.
                    }
                    ContentItem::Attr { name } => {
                        // Issue 108 — `attr(<name>)` resolves to the
                        // string value of the named attribute on the
                        // originating element. A missing attribute
                        // contributes the empty string (CSS Values 4
                        // §10.7 — the fallback grammar lands in a
                        // follow-up; for now the absent-attribute
                        // case degrades to empty, matching the
                        // browser-default behaviour).
                        if let Some(v) = element_attr_value(doc, node, name) {
                            out.push_str(v);
                        }
                    }
                    ContentItem::Url { url } => {
                        // Issue 108 — `url(<url>)` in `content:`
                        // designates an inline image. Phase 5's
                        // best-effort path emits the URL verbatim as
                        // a text fallback (so a downstream visual-
                        // diff can still identify the marker). True
                        // inline-image emission of the URL target is
                        // a Phase 6 follow-up — see DEVIATIONS.md.
                        out.push_str(url);
                    }
                    ContentItem::TargetCounter(tc) => {
                        // Issue 329 — `target-counter(<target>, page)`.
                        // Resolve the target spec to a concrete
                        // fragment id now (we have the originating
                        // element in hand, so `attr(href)` resolves
                        // here), then emit an ASCII digit '0'
                        // placeholder run and record the byte range +
                        // id. The post-layout pass
                        // `crate::page::substitute_target_counters`
                        // looks the id up in `element_positions` and
                        // substitutes the resolved folio.
                        //
                        // Issue 344 — the run is
                        // `folio_placeholder_digits` bytes wide (the
                        // decimal digit count of the configured
                        // `max_pages` cap) instead of the original
                        // single '0', so the line breaker and the
                        // flex-item measurement reserve honest width
                        // for the widest folio the document can
                        // produce. The substitution pass right-anchors
                        // the resolved folio at the run's right edge,
                        // so a narrower folio leaves its slack on the
                        // left (invisible in the flush-right TOC
                        // column) instead of overlapping what follows.
                        //
                        // Only the `page` counter is resolved (the TOC
                        // folio case). Other counter names parse but
                        // emit nothing — see DEVIATIONS.md Issue 329.
                        if tc.counter_name == "page" {
                            let target_id = match &tc.target {
                                TargetSpec::Attr(attr_name) => {
                                    element_attr_value(doc, node, attr_name)
                                        .map(|v| v.strip_prefix('#').unwrap_or(v).to_owned())
                                }
                                TargetSpec::Fragment(id) => Some(id.clone()),
                            };
                            if let Some(id) = target_id.filter(|s| !s.is_empty()) {
                                let byte_start = out.len();
                                for _ in 0..folio_placeholder_digits.max(1) {
                                    out.push('0');
                                }
                                let byte_end = out.len();
                                target_refs.push(TargetCounterRef {
                                    byte_start,
                                    byte_end,
                                    target_id: id,
                                    style: tc.style,
                                });
                            }
                        }
                    }
                    ContentItem::Leader { pattern, min_width } => {
                        // Issue 377 — `leader(<string>)` dot leaders
                        // (book TOC fill). Emit a single ASCII space
                        // placeholder byte and record its range plus the
                        // fill pattern. The inline-layout pass tags the
                        // placeholder cluster's glyph with a `LeaderTag`,
                        // recognises it in the K-P item builder, and
                        // replaces it with a high-stretch leader glue
                        // that fills the line's leftover space with
                        // repeated `pattern` glyphs at line-emit time.
                        // The placeholder is a real space so the cluster
                        // shapes cleanly (it never reaches the glyph
                        // stream — the leader glue supersedes it).
                        let byte_start = out.len();
                        out.push(' ');
                        let byte_end = out.len();
                        leader_refs.push(LeaderRef {
                            byte_start,
                            byte_end,
                            pattern: pattern.clone(),
                            // The compute pass resolved it to `pt`.
                            min_width: min_width.map(|l| l.value),
                        });
                    }
                    ContentItem::Other(_) => {
                        // Silently dropped — forward-compat sink for
                        // CSS Generated Content 3 tokens this issue
                        // hasn't landed yet (`open-quote`,
                        // `close-quote`, future image functions, …).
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

/// Issue 108 — read the value of an attribute on a DOM element by
/// local name, ignoring namespace (matching the same convention
/// [`img_src_attribute`] uses for `<img src>`). Returns `None` when
/// `node` is not an element, or when no attribute with `name` is
/// present, or when the value is empty.
///
/// The lookup walks the element's attribute map linearly; the DOM
/// stores attributes in a `BTreeMap<QualName, String>` so iteration
/// order is deterministic and the linear scan is cheap (HTML
/// elements typically carry a handful of attributes).
fn element_attr_value<'d>(doc: &'d Document, node_id: NodeId, name: &str) -> Option<&'d str> {
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return None;
    };
    for (k, v) in attrs {
        if k.local.as_ref() == name && !v.is_empty() {
            return Some(v.as_str());
        }
    }
    None
}

/// Issue 47 — emit a synthetic [`Box::Text`] child for an element's
/// `::before` / `::after` pseudo-element when the resolved `content`
/// produces a non-empty string.
///
/// Issue 134 — when the resolved `content` contains a `url(...)` item
/// whose target the asset resolver successfully fetches and decodes,
/// the synthetic box is a [`Box::Image`] instead of a [`Box::Text`]:
/// the URL is allocated an [`ImageId`] via the shared
/// [`fetch_and_register_image`] helper (the same helper `<img>` and
/// `background-image` use) and the resulting box flows in the
/// surrounding inline context at the pseudo-element's position. If
/// the resolver fetch fails the function falls back to the Issue 108
/// text-marker disposition (the URL string verbatim) so author intent
/// still surfaces in the rendered document.
///
/// The synthetic box inherits the pseudo-element's computed style (in
/// turn inheriting from the originating element). Returns `None` when
/// no pseudo style is registered for `(node, kind)` (the most common
/// case — no rule matched), when `content` is `normal` / `none`, or
/// when the resolved string is empty.
fn make_pseudo_text_box(
    arena: &mut BoxArena,
    doc: &Document,
    node: NodeId,
    kind: PseudoKind,
    ctx: &mut BuildContext<'_>,
) -> Option<BoxId> {
    let pseudo_style = ctx.pseudos.get(&(node, kind))?.clone();
    // Issue 134 — try the inline-image disposition first. The first
    // `url(...)` item whose target the resolver returns is rendered
    // as an inline image; the box-tree builder allocates one shared
    // `ImageId` per unique URL via `fetch_and_register_image` (the
    // same dedup cache `<img>` and `background-image` populate). On
    // resolver failure the synthetic box falls through to the text
    // path below — the URL verbatim, matching the Issue 108
    // best-effort marker disposition.
    if let Some(id) = try_pseudo_image_box(arena, &pseudo_style, node, ctx) {
        return Some(id);
    }
    let mut page_counter_refs = Vec::new();
    let mut target_counter_refs = Vec::new();
    let mut leader_refs = Vec::new();
    let text = resolve_content_to_string(
        &pseudo_style.content,
        &mut page_counter_refs,
        &mut target_counter_refs,
        &mut leader_refs,
        doc,
        node,
        ctx.folio_placeholder_digits,
    )?;
    let id = BoxId(arena.boxes.len() as u32);
    // Generated text inherits the same DOM node id as the originating
    // element so downstream passes that key off `Box::Text.dom_node`
    // (e.g. inline-segment language resolution) see a consistent
    // identity. The originating element's `lang` ancestry has already
    // been walked when we resolve the text node's language at inline-
    // layout time — re-using the element's node id is the simplest
    // way to preserve that walk.
    arena.boxes.push(Box::Text {
        text,
        style: pseudo_style,
        dom_node: node,
        // Issue 47 does not plumb a language onto pseudo-element text
        // (the originating element's `lang` resolves at layout time
        // anyway because the K-P pipeline walks the ancestor chain
        // off the DOM node id). `None` matches the conservative
        // disposition the existing collector uses for anonymous-wrap
        // text — hyphenation is skipped, no behaviour regression.
        lang: None,
        page_counter_refs,
        target_counter_refs,
        leader_refs,
    });
    Some(id)
}

/// Issue 134 — emit a synthetic [`Box::Image`] for a pseudo-element
/// whose `content` value resolves to an asset-resolvable `url(...)`.
///
/// Walks the resolved [`ContentValue::Items`] looking for the first
/// [`ContentItem::Url`] whose target [`fetch_and_register_image`]
/// successfully fetches **and** decodes. On a hit, the function
/// allocates a synthetic [`Box::Image`] with the originating
/// element's [`NodeId`] as its `dom_node` (mirroring the
/// `Box::Text` synthetic-pseudo identity convention from Issue 47)
/// and returns its [`BoxId`].
///
/// Returns `None` when:
///   * `content` is `normal` / `none` (no items to walk),
///   * no `url(...)` item is present (the pure text / counter /
///     attr disposition — Issue 47/48/108),
///   * every `url(...)` item fails resolver fetch or codec decode
///     (the caller falls back to the text-marker path so the URL
///     string still surfaces in the rendered output — Issue 108).
///
/// The image inherits the pseudo-element's computed `style`; CSS
/// `width` / `height` if authored override the intrinsic pixel size,
/// otherwise the image renders at its intrinsic dimensions (1 px =
/// 1 pt at 72 DPI).
fn try_pseudo_image_box(
    arena: &mut BoxArena,
    pseudo_style: &Arc<ComputedStyle>,
    node: NodeId,
    ctx: &mut BuildContext<'_>,
) -> Option<BoxId> {
    let items = match &pseudo_style.content {
        ContentValue::Items(items) => items,
        ContentValue::Normal | ContentValue::None_ => return None,
    };
    for item in items {
        let ContentItem::Url { url } = item else {
            continue;
        };
        // The shared dedup cache means every pseudo-element that
        // references the same URL — and every `<img>` /
        // `background-image` that references it as well — produces
        // one PDF XObject. A resolver failure pushes a diagnostic
        // into `ctx.image_errors`; we skip and let the caller fall
        // back to the text-marker disposition.
        if let Some(image_idx) = fetch_and_register_image(
            arena,
            ctx,
            url,
            pseudo_style.image_rendering,
            // Issue 261 — `content: url(*.svg)` resolves currentColor /
            // font-family / font-size from the pseudo-element's
            // computed cascade (which already inherits from the host
            // element per CSS Pseudo-Elements 4 §3).
            &SvgCascade::from_computed_style(pseudo_style),
        ) {
            let decoded = &arena.images[image_idx.idx()].decoded;
            // Issue 367 — orientation-corrected display dims (see
            // `image_display_dims`); the pseudo-element's resolved
            // cascade supplies `image-orientation`.
            let (intrinsic_w, intrinsic_h) =
                image_display_dims(decoded, pseudo_style.image_orientation);
            // Allocate the bare `Box::Image` leaf first.
            let image_id = BoxId(arena.boxes.len() as u32);
            arena.boxes.push(Box::Image {
                style: pseudo_style.clone(),
                image_idx,
                intrinsic_w,
                intrinsic_h,
                dom_node: node,
            });
            // Wrap the image in an anonymous `Box::Block` so the
            // §9.2.1.1 anonymous-block fixup in
            // [`crate::anon::wrap_inline_runs`] (which
            // classifies a bare `Box::Image` as inline) sees a
            // clearly block-shaped pseudo-child and wraps any
            // adjacent inline-text siblings in their own anonymous
            // block. This matches the disposition of the layout-side
            // classifiers in `crate::layout::block::classify_block_children`
            // and the taffy bridge, both of which already treat
            // `Box::Image` as block-shaped per the Issue 42
            // deviation. Without this wrapper, a `<p class="m">…</p>`
            // whose `::before` resolves to an image would mix a
            // block-classified image with sibling text under one
            // parent: `wrap_inline_runs` would leave the text un-
            // wrapped, the taffy walk would route the image to its
            // own node but drop the inline-text sibling (the
            // block-only recursion in `build_block_node` skips
            // non-block-shaped children when the parent is mixed),
            // and the body copy would vanish from the rendered page.
            //
            // The wrapper inherits the pseudo-element's style so
            // author margins / padding / background on the pseudo-
            // element are honoured at the block level. The block's
            // `dom_node` is `None` — it's an anonymous structural
            // box, not a real DOM node — same convention
            // `wrap_inline_runs` uses for the inline-run anonymous
            // blocks.
            //
            // GH issue #45 generalised the *classifier* half of this
            // workaround: `wrap_inline_runs` now wraps any bare in-flow
            // replaced leaf that sits beside inline content. This
            // wrapper is NOT made redundant by that, for two reasons,
            // so it stays:
            //
            //   * it fires even when the pseudo image has no inline
            //     sibling at all (`<p class="m"></p>` whose `::before`
            //     is the only child), where the general pass
            //     deliberately leaves a lone replaced child bare, and
            //   * it carries the **pseudo-element's own** computed
            //     style, not the §9.4.1 anonymous-box style the general
            //     pass uses, which is what keeps author margins /
            //     padding / background on the pseudo-element visible.
            let block_id = BoxId(arena.boxes.len() as u32);
            arena.boxes.push(Box::Block {
                children: vec![image_id],
                style: pseudo_style.clone(),
                dom_node: None,
            });
            return Some(block_id);
        }
    }
    None
}

/// Issue 47 — wrap an element's already-built children with synthetic
/// `::before` and `::after` text boxes when the cascade registered a
/// matching content string.
///
/// The synthetic `::before` box is prepended to the head of the
/// children vec; the `::after` box is appended to the tail. Element
/// instances without any registered pseudo-element style pass through
/// the function with the input vec returned unchanged — this is the
/// byte-identical pre-Issue-47 path the WASM-parity baseline keys off.
///
/// Issue 134 — the threaded [`BuildContext`] reference lets the
/// pseudo emit-helper route `content: url(...)` through the shared
/// asset resolver / image-cache; pseudo-element rules whose
/// `content` value carries no `url(...)` token take the byte-
/// identical Issue 47/48/108 text path.
///
/// Determinism: the [`PseudoStyleMap`] is a `BTreeMap`; the
/// `(NodeId, PseudoKind)` key order is fixed. Two builds of the same
/// document + cascade produce byte-identical child vectors.
pub(super) fn add_pseudo_children(
    arena: &mut BoxArena,
    doc: &Document,
    node: NodeId,
    mut children: Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) -> Vec<BoxId> {
    if ctx.pseudos.is_empty() {
        return children;
    }
    let before = make_pseudo_text_box(arena, doc, node, PseudoKind::Before, ctx);
    let after = make_pseudo_text_box(arena, doc, node, PseudoKind::After, ctx);
    if let Some(b) = before {
        children.insert(0, b);
    }
    if let Some(a) = after {
        children.push(a);
    }
    children
}

/// Issue 296 — split the first typographic letter unit out of an
/// element's content and restyle it per a matched `::first-letter`
/// rule (CSS Pseudo-Elements 4 §4.1).
///
/// Called from [`crate::block::construct`] *after* the
/// `::before` / `::after` and list-marker synthetic boxes are layered
/// in but *before* the anonymous-block / inline-run wrap, so the
/// resulting first-letter box participates in §9.2.1.1 wrapping (and,
/// when floated, in the Issue 57 float exclusion machinery) exactly
/// like any other inline-level child.
///
/// Behaviour:
///   * No `(node, FirstLetter)` pseudo style registered, or the
///     resolved style carries no applicable declarations → the input
///     `children` vector is returned unchanged (byte-identical
///     pre-Issue-296 path; the WASM-parity baseline keys off this).
///   * Otherwise the first in-flow [`Box::Text`] in document order is
///     located, its first-letter unit (leading opening punctuation +
///     the first letter + trailing combining marks, §4.1) is split off,
///     and:
///       - **`float: left | right`** — the unit becomes a `Box::Block`
///         recorded as a float ([`BuildContext::record_float`]); it is
///         inserted at the head of `children` so it precedes the
///         remaining run, and the surrounding lines wrap around it
///         (drop cap).
///       - **otherwise** — the unit becomes a `Box::Inline` wrapping a
///         `Box::Text`, inserted immediately before the (now shortened)
///         original text box so it flows inline at the restyled size.
///
/// The original text box's text is replaced with the remainder; if the
/// whole run was consumed (a one-character paragraph) the original box
/// is left empty (a zero-length `Box::Text`, harmless to layout).
pub(super) fn apply_first_letter(
    arena: &mut BoxArena,
    node: NodeId,
    mut children: Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) -> Vec<BoxId> {
    let Some(pseudo_style) = ctx.pseudo_style(node, PseudoKind::FirstLetter) else {
        return children;
    };
    // Locate the first in-flow `Box::Text` (in `children` order) whose
    // content yields a non-empty first-letter unit. We only descend
    // into transparent `Box::Inline` wrappers — block-level / atomic
    // children (Block / InlineBlock / Image / Svg / Table / Flex)
    // terminate the search per §4.1 ("the first letter of the first
    // formatted line"): an element whose first in-flow content is a
    // block gets no first-letter box here (a documented simplification
    // — see the deferral note).
    let Some(target) = find_first_text_box(arena, &children) else {
        return children;
    };
    let Box::Text { text, .. } = arena.get(target) else {
        return children;
    };
    let Some((unit, rest)) = split_first_letter_unit(text) else {
        return children;
    };

    // Rewrite the original run to hold only the remainder. Re-borrow
    // mutably now that the split decision is made.
    let (orig_dom_node, orig_lang) = {
        let Box::Text {
            text: t,
            dom_node,
            lang,
            ..
        } = arena.get_mut(target)
        else {
            return children;
        };
        *t = rest;
        (*dom_node, *lang)
    };

    // The first-letter text leaf carries the pseudo-element's computed
    // style and re-uses the originating run's DOM node id (the Issue
    // 47.1 synthetic-identity convention — keeps `dom_node`-keyed
    // passes consistent and WASM parity byte-stable).
    let unit_text_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text: unit,
        style: Arc::clone(&pseudo_style),
        dom_node: orig_dom_node,
        lang: orig_lang,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });

    let floated = matches!(pseudo_style.float, FloatValue::Left | FloatValue::Right);
    if floated {
        // Drop-cap path: wrap the unit in a `Box::Block` and record it
        // as a float (Issue 57). The block inherits the pseudo style so
        // the float's font-size / line-height / padding / margin / color
        // all apply; the page assembler reads `BuildResult::floats` to
        // position it and reflow the surrounding lines around it.
        let block_id = BoxId(arena.boxes.len() as u32);
        arena.boxes.push(Box::Block {
            children: vec![unit_text_id],
            style: pseudo_style.clone(),
            dom_node: None,
        });
        ctx.record_drop_cap_float(block_id, pseudo_style.float);
        children.insert(0, block_id);
    } else {
        // Inline path: wrap the unit in a `Box::Inline` so the restyled
        // letter flows in the line ahead of the remaining run. Insert it
        // immediately before the original text box (which now holds the
        // remainder) wherever that box sits in `children`.
        let inline_id = BoxId(arena.boxes.len() as u32);
        arena.boxes.push(Box::Inline {
            children: vec![unit_text_id],
            style: pseudo_style,
            dom_node: None,
        });
        if let Some(pos) = children.iter().position(|c| *c == target) {
            children.insert(pos, inline_id);
        } else {
            children.insert(0, inline_id);
        }
    }
    children
}

/// Issue 296 — find the first in-flow [`Box::Text`] reachable from a
/// list of sibling boxes, descending only through transparent
/// `Box::Inline` wrappers (CSS Pseudo-Elements 4 §4.1: the first letter
/// of the first formatted line). Returns the `BoxId` of that text leaf,
/// or `None` when the first in-flow content is block-level / atomic
/// (no first-letter box is generated in that case).
fn find_first_text_box(arena: &BoxArena, children: &[BoxId]) -> Option<BoxId> {
    for &c in children {
        match arena.get(c) {
            Box::Text { text, .. } => {
                // Skip leading boxes that are pure whitespace — they
                // carry no letter; the first-letter unit is the first
                // *typographic* letter (§4.1).
                if text.chars().any(|ch| !ch.is_whitespace()) {
                    return Some(c);
                }
            }
            Box::Inline {
                children: inner, ..
            } => {
                if let Some(found) = find_first_text_box(arena, inner) {
                    return Some(found);
                }
            }
            // Block-level / atomic / inline-block children terminate the
            // search: the element's first formatted content is not a
            // bare text run, so §4.1 does not place a first-letter box.
            _ => return None,
        }
    }
    None
}

/// Issue 296 — split the leading first-letter *unit* off a text run per
/// CSS Pseudo-Elements 4 §4.1.
///
/// The unit is: any leading whitespace (preserved in the unit so the
/// remainder starts cleanly) + a run of leading opening-punctuation
/// characters (Unicode `Ps`/`Pi`/`Pf`/`Po` "preceding" punctuation —
/// approximated here by the common quote / bracket / dash set authors
/// actually use) + the first base letter + any immediately-following
/// combining marks. Returns `(unit, remainder)`, or `None` when the run
/// contains no letter at all (e.g. pure punctuation or whitespace) so
/// the caller leaves the run untouched.
fn split_first_letter_unit(text: &str) -> Option<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;

    // Leading whitespace is collapsed away by the inline shaper at the
    // start of a block, but keep it inside the unit so the split point
    // is stable and the remainder doesn't gain a spurious leading
    // space.
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    // Leading opening punctuation that precedes the first letter is part
    // of the first-letter unit (§4.1 — e.g. an opening quote `"` + the
    // letter both render at drop-cap size).
    while i < chars.len() && is_leading_punctuation(chars[i]) {
        i += 1;
    }
    // The first base letter (any alphabetic / numeric character — §4.1
    // treats the first *typographic letter unit*; digits opening a
    // paragraph count).
    if i >= chars.len() || !is_first_letter_base(chars[i]) {
        return None;
    }
    i += 1;
    // Trailing combining marks attach to the base letter (§4.1).
    while i < chars.len() && is_combining_mark(chars[i]) {
        i += 1;
    }
    // Trailing closing punctuation immediately after the letter (a
    // closing quote in `"A"`-style openings) also joins the unit (§4.1).
    while i < chars.len() && is_trailing_punctuation(chars[i]) {
        i += 1;
    }

    let unit: String = chars[..i].iter().collect();
    let rest: String = chars[i..].iter().collect();
    Some((unit, rest))
}

/// Opening punctuation that precedes the first letter and joins the
/// first-letter unit (§4.1). Covers the quote / bracket characters
/// authors actually open paragraphs with.
fn is_leading_punctuation(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '\u{2018}'
            | '\u{201C}'
            | '\u{2039}'
            | '\u{00AB}'
            | '('
            | '['
            | '{'
            | '\u{00BF}'
            | '\u{00A1}'
    )
}

/// Closing punctuation that immediately follows the first letter and
/// joins the first-letter unit (§4.1 — the matching close of a leading
/// open, e.g. `"A"`).
fn is_trailing_punctuation(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | '\u{2019}' | '\u{201D}' | '\u{203A}' | '\u{00BB}' | ')' | ']' | '}'
    )
}

/// The first *base* character of the first-letter unit — an alphabetic
/// letter or a digit (a paragraph may open with a number).
fn is_first_letter_base(c: char) -> bool {
    c.is_alphabetic() || c.is_numeric()
}

/// Unicode combining mark (general categories Mn / Mc / Me) that
/// attaches to the preceding base letter. Detected via the combining-
/// diacritical and common combining ranges; a base + its accents form
/// one typographic letter unit (§4.1).
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F     // Combining Diacritical Marks
            | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
            | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
            | 0x20D0..=0x20FF // Combining Diacritical Marks for Symbols
            | 0xFE20..=0xFE2F // Combining Half Marks
    )
}

/// Walk the children of `parent` (a DOM node) and emit boxes for each.
///
/// `parent_style_for_anon` is the style used for any anonymous block
/// boxes generated under this parent. For the document root it's the
/// default; for block elements it's that element's computed style.
pub(super) fn build_children(
    doc: &Document,
    styles: &StyleMap,
    parent: NodeId,
    parent_style_for_anon: &Arc<ComputedStyle>,
    arena: &mut BoxArena,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    // We need to know whether the parent has any block children so we
    // can decide how to handle whitespace-only text between block
    // siblings — collapse it away. We do a two-pass walk: first collect
    // candidate children with their classifications, then emit.
    let dom_children: Vec<NodeId> = doc.children(parent).collect();

    // Whitespace stripping: detect whether *any* sibling will produce a
    // block-level box. If so, all-whitespace text between blocks
    // collapses to nothing (CSS Text 3 §4.1.1 "white-space-stripping").
    let any_block_sibling = dom_children
        .iter()
        .any(|c| produces_block_box(doc, styles, *c));

    for child in dom_children {
        emit_node(
            doc,
            styles,
            child,
            parent_style_for_anon,
            any_block_sibling,
            arena,
            out,
            ctx,
        );
    }
}

/// `true` iff `id` is an element whose computed `display` would emit a
/// `Box::Block`. Used by the whitespace-stripping check.
///
/// Treats ignored elements (`<script>`, `<form>`, …) as non-block — they
/// emit no box at all, so they don't trigger whitespace collapse on
/// their siblings. This matches what a print renderer does: the
/// `<script>` itself is invisible *and* gone, so whitespace around it
/// is the same whitespace it would have been without the `<script>`.
fn produces_block_box(doc: &Document, styles: &StyleMap, id: NodeId) -> bool {
    match &doc.node(id).kind {
        NodeKind::Element { local_name, .. } => {
            if is_ignored_element(local_name) {
                return false;
            }
            // Issue 56 — `float: footnote` removes the element from
            // inline flow entirely; the source position emits only a
            // tiny inline call. Treat the element as non-block so
            // whitespace around it stays preserved (the call sits in
            // a sentence — `<p>Text<span class="fn">…</span> more.</p>`
            // would otherwise collapse the trailing space).
            if let Some(s) = styles.get(&id) {
                // Issue 401 — `display: none` generates no box at all
                // (CSS Display 3 §2), so the element can never act as
                // a block sibling. Checked *before* the `<img>`
                // replaced-element early-return below: a hidden image
                // must not be a phantom block that strips the
                // whitespace around it (`foo <img style="display:
                // none"> bar` keeps its inter-word space).
                if matches!(s.display, Display::None) {
                    return false;
                }
                if matches!(s.float, FloatValue::Footnote) {
                    return false;
                }
                // Issue 109 — `flow-into: endnotes` removes the
                // element from normal flow entirely (the entire
                // subtree is collected into the endnotes sidecar);
                // treat as non-block for whitespace-collapse purposes
                // so surrounding text continues to flow naturally.
                if matches!(
                    s.flow_into,
                    otisk_style::css::property::FlowIntoValue::Endnotes
                ) {
                    return false;
                }
            }
            // Issue 42 — `<img>` is a replaced element that the
            // box-tree builder treats as block-level for layout
            // (CSS Images 3 §3.4 reduction documented in
            // DEVIATIONS.md). It triggers whitespace stripping on
            // sibling text just like a `<div>` would.
            if is_img_element(local_name) {
                return true;
            }
            let display = styles.get(&id).map_or(Display::Inline, |s| s.display);
            // `display: flex` is a block-level flex container (§4 of CSS
            // Flexbox 1) — for whitespace stripping it counts as a
            // block sibling. `inline-flex` is an inline-level box and
            // does NOT trigger whitespace collapse on siblings.
            //
            // Issue 38: table-related variants are block-level
            // siblings *except* `inline-table` (CSS 2.1 §17 — the
            // wrapper has block-level outside on `table`, inline-level
            // on `inline-table`). The internal table-* roles (row /
            // cell / caption / column / column-group / row-group)
            // never appear as a *peer* sibling of regular block
            // content at HTML parse time, but if an author wrote
            // e.g. `<div style="display:table-row">` next to a `<p>`
            // we still want the surrounding whitespace to behave as
            // it would around any other block-level neighbour.
            matches!(
                display,
                Display::Block
                    | Display::Flex
                    | Display::Grid
                    | Display::Table
                    | Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup
                    | Display::TableRow
                    | Display::TableCell
                    | Display::TableColumnGroup
                    | Display::TableColumn
                    | Display::TableCaption
            )
        }
        _ => false,
    }
}

fn is_ignored_element(local_name: &markup5ever::LocalName) -> bool {
    let name: &str = local_name;
    IGNORED_ELEMENTS.contains(&name)
}

/// True for the HTML `<img>` element. Replaced elements aren't covered
/// by the cascade's `display` keyword — they get a dedicated box
/// variant ([`Box::Image`]) regardless of what the author set
/// `display` to.
fn is_img_element(local_name: &markup5ever::LocalName) -> bool {
    let name: &str = local_name;
    name == "img"
}

/// Issue 401 — the CSS Text 3 §4.1 "document white space" set: SPACE,
/// TAB, CR, LF, FF. Only these characters are *collapsible* under the
/// collapsing `white-space` modes. Deliberately narrower than
/// [`char::is_whitespace`] (the Unicode predicate), which also matches
/// U+00A0 NO-BREAK SPACE — NBSP is non-collapsible by spec and must
/// survive box-tree construction (Czech one-letter-preposition binding
/// makes `&nbsp;`-only nodes common in real manuscripts).
pub(crate) fn is_css_collapsible_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{0C}')
}

/// Issue 401 — `true` when an inter-block text node consists only of
/// collapsible whitespace *and* the governing `white-space` mode
/// actually collapses it (CSS Text 3 §4.1.1):
///
/// * `normal` / `nowrap` — collapse everything in the set;
/// * `pre` / `pre-wrap` — preserve every character: never strip;
/// * `pre-line` — collapses spaces/tabs but preserves newlines as
///   forced breaks: a space-only node still strips, a node containing
///   a newline must survive.
pub(crate) fn should_strip_inter_block_whitespace(
    text: &str,
    white_space: otisk_style::computed::style::WhiteSpaceValue,
) -> bool {
    if white_space.preserves_spaces() {
        return false;
    }
    if !text.chars().all(is_css_collapsible_whitespace) {
        // A non-collapsible character (NBSP, letters, …) is real
        // content; the node is never whitespace-only.
        return false;
    }
    if white_space.preserves_newlines() && text.contains('\n') {
        // `pre-line`: the newline is a forced break and must survive.
        return false;
    }
    true
}

/// Walk `node`'s ancestor chain looking for a `lang="..."` HTML
/// attribute (Issue 45). Returns the first BCP-47 tag that resolves to
/// a known [`otisk_text::Lang`] via the fallback matrix in
/// [`otisk_text::Lang::from_bcp47`]; falls back to `None` if no
/// ancestor sets the attribute or every ancestor's tag is outside the
/// four supported primary subtags.
///
/// Phase 2 walks every ancestor; the issue brief's "non-immediate
/// ancestor lang inheritance is Phase 3" caveat refers to the
/// xml:lang / dir / unicode-bidi precedence matrix, not to ordinary
/// `lang="..."` inheritance — which every HTML user agent does. The
/// resolution is monotonic (no parent override of a deeper-set
/// language) because a `lang` attribute on a descendant element
/// already gets picked up by walking from *that* descendant's parent
/// chain — the text node inherits its closest ancestor's
/// declaration.
fn resolve_lang_for_text(doc: &Document, text_node: NodeId) -> Option<otisk_text::Lang> {
    let mut current = doc.node(text_node).parent;
    while let Some(node_id) = current {
        if let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind {
            for (k, v) in attrs {
                let name: &str = &k.local;
                if name == "lang" && !v.is_empty() {
                    if let Some(lang) = otisk_text::Lang::from_bcp47(v) {
                        return Some(lang);
                    }
                    // A `lang="..."` that doesn't resolve to one of the
                    // four supported variants short-circuits the walk:
                    // the author asked for a specific language, so we
                    // refuse to silently fall back to an ancestor's
                    // (potentially unrelated) tag.
                    return None;
                }
            }
        }
        current = doc.node(node_id).parent;
    }
    None
}

/// Issue 53 — pull the `href` attribute out of an `<a>` element's
/// attribute map. Returns `None` when no `href` attribute is present
/// or the value is empty / pure whitespace.
fn anchor_href(doc: &Document, node_id: NodeId) -> Option<&str> {
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return None;
    };
    for (k, v) in attrs {
        let name: &str = &k.local;
        if name == "href" {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(v.as_str());
            }
        }
    }
    None
}

/// Issue 53 — true iff `local_name` is the HTML `<a>` element. Phase
/// 3 ships hyperlink emission for the HTML anchor specifically; the
/// SVG / MathML `<a>` flavours have different semantics. SVG handling:
/// see crates/otisk/src/svg/ + Issue 256.
fn is_anchor_element(local_name: &markup5ever::LocalName) -> bool {
    let name: &str = local_name;
    name == "a"
}

/// Issue 53 — classify a raw `href` value into a [`LinkTarget`].
///
/// * `href="#id"` → [`LinkTarget::Internal(id)`].
/// * Anything else → [`LinkTarget::External(href)`]. We do not
///   validate scheme — `http://`, `https://`, `mailto:`, `tel:`,
///   `data:` and `ftp:` all roll into the same external bucket,
///   matching what every browser does when surfacing the link as a
///   clickable URI annotation.
///
/// A bare `#` (empty fragment) returns `None`: PDF readers would
/// render the annotation but it would point at "the current page"
/// with no useful destination, so we drop it. Whitespace is trimmed
/// before classification.
fn classify_href(href: &str) -> Option<crate::tree::LinkTarget> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(fragment) = trimmed.strip_prefix('#') {
        let id = fragment.trim();
        if id.is_empty() {
            return None;
        }
        return Some(crate::tree::LinkTarget::Internal(id.to_owned()));
    }
    Some(crate::tree::LinkTarget::External(trimmed.to_owned()))
}

/// Issue 53 — read an element's `id` attribute (lifted at parse
/// time onto [`NodeKind::Element::id`]). Returns `None` when the
/// element has no `id`.
fn element_id_value(doc: &Document, node_id: NodeId) -> Option<String> {
    let NodeKind::Element { id, .. } = &doc.node(node_id).kind else {
        return None;
    };
    id.as_ref().map(|s| {
        let v: &str = s;
        v.to_owned()
    })
}

/// Issue 53 — register `box_id` as the carrier for `node`'s HTML
/// `id` attribute if it has one.
///
/// The page-flow loop will fold this BoxId-keyed map together with
/// each box's resolved page index to produce the
/// `BTreeMap<String, (page_idx, x, y)>` the PDF emit pass consumes.
/// No-op when the element has no `id` — the WASM-parity baseline
/// fixtures hit this branch and the resulting `BuildResult` carries
/// an empty `element_ids` map.
pub(super) fn record_element_id(
    ctx: &mut BuildContext<'_>,
    doc: &Document,
    node: NodeId,
    box_id: BoxId,
) {
    if let Some(id) = element_id_value(doc, node) {
        ctx.element_ids.insert(box_id, id);
    }
}

/// Issue 54 — return `Some(level)` when `local_name` is one of the
/// six HTML heading tags `<h1>` … `<h6>`; `None` otherwise.
///
/// The opt-out for the auto-generated outline is the `no-bookmark`
/// class token (whitespace-split, case-sensitive exact match per
/// HTML §3.2.5.7 "class" — class names are case-sensitive in CSS
/// Level 3 quirks-aware mode and we do not run quirks, see
/// `dom::tree::NodeKind::Element::classes`). The check lives in
/// [`heading_is_bookmarkable`], which is consulted before the
/// capture is pushed onto [`BuildContext::heading_outline`].
fn heading_level(local_name: &markup5ever::LocalName) -> Option<u8> {
    let name: &str = local_name;
    match name {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

/// Issue 54 — return `false` when the heading element carries the
/// `no-bookmark` class token (opt-out), `true` otherwise.
///
/// The class list is already split per `dom::tree::NodeKind::Element::classes`
/// at parse time (HTML §3.2.5.7 — whitespace-separated tokens, case-
/// sensitive). We scan the slice linearly: heading elements typically
/// carry one or two classes, so an O(n) check is cheaper than building
/// a hashset.
fn heading_is_bookmarkable(doc: &Document, node_id: NodeId) -> bool {
    let NodeKind::Element { classes, .. } = &doc.node(node_id).kind else {
        return true;
    };
    for c in classes {
        let s: &str = c;
        if s == "no-bookmark" {
            return false;
        }
    }
    true
}

/// Issue 54 — push a [`HeadingEntry`] for `node` when `local_name`
/// is one of `<h1>`–`<h6>` and the heading isn't opted out via the
/// `no-bookmark` class token.
///
/// The captured text is the heading element's plain-text descendant
/// content, whitespace-collapsed + trimmed by [`element_text_content`]
/// (the same helper Issue 52 uses for `string-set` captures). No-op
/// for every non-heading element. Documents without any `<h1>`–`<h6>`
/// produce an empty `heading_outline`, in which case the PDF emit pass
/// omits the `/Outlines` entry from the catalog and the bytes stay
/// byte-identical to the pre-Issue-54 path (the WASM-parity baseline
/// keys off this invariant).
fn record_heading_outline(
    ctx: &mut BuildContext<'_>,
    doc: &Document,
    node: NodeId,
    local_name: &markup5ever::LocalName,
) {
    let Some(level) = heading_level(local_name) else {
        return;
    };
    if !heading_is_bookmarkable(doc, node) {
        return;
    }
    let text = element_text_content(doc, node);
    ctx.heading_outline.push(HeadingEntry {
        level,
        text,
        dom_node: node,
    });
}

/// Issue 56 — handle a `float: footnote` element (CSS GCPM 3 §3).
///
/// The element is removed from inline flow at its source position. We
/// emit (in order):
///
/// 1. **Inline call.** A synthetic `Box::Text` carrying the formatted
///    1-based `footnote` counter value (UA default style: 0.83×
///    parent font-size to approximate the CSS-spec `vertical-align:
///    super` superscript appearance). The synthetic box's
///    `dom_node` is the originating element's `NodeId` so the
///    page-flow loop can resolve the call's page.
/// 2. **Footnote body.** A separate `Box::Block` built from the
///    element's own children, prepended with a `::footnote-marker`
///    text box (UA default: `"N. "`, decimal). The body block is
///    appended to `arena.boxes` but **not** linked into the
///    parent's children — it lives only in
///    [`BuildContext::footnotes`].
///
/// Author overrides via `::footnote-call { content: ... }` and
/// `::footnote-marker { content: ... }` are honoured when the pseudo
/// style is registered in `ctx.pseudos`; otherwise the UA-default
/// auto-counter content is emitted.
#[allow(clippy::too_many_arguments)]
fn emit_footnote(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    elem_style: &Arc<ComputedStyle>,
    arena: &mut BoxArena,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    // Issue 108 — distinguish top-level vs. nested footnote. A
    // top-level footnote (the common case) bumps the document
    // counter; a nested footnote (encountered while we are recursing
    // inside another footnote body — `footnote_outer_number` is
    // `Some`) inherits the outer number and gets a sub-letter.
    let is_nested = ctx.footnote_outer_number.is_some();
    let (number, marker_label, label_for_call) =
        if let Some(outer_number) = *ctx.footnote_outer_number {
            // Nested — derive label from outer + sub-counter.
            let sub_idx = *ctx.footnote_inner_counter;
            *ctx.footnote_inner_counter = ctx.footnote_inner_counter.saturating_add(1);
            // Best-effort: take the byte at `'a' + sub_idx`; clamps via
            // saturating cast — well-formed documents stay inside `a..=z`.
            let sub_letter = char::from(b'a' + (sub_idx.min(25) as u8));
            let label = format!("{outer_number}{sub_letter}");
            // The "number" field on FootnoteEntry remains the outer
            // value (so the page-flow loop can group nested entries
            // with their parent in document order); the chained label
            // drives the marker / call text.
            (outer_number, label.clone(), label)
        } else {
            // Top-level — increment the document-scoped counter.
            *ctx.footnote_counter = ctx.footnote_counter.saturating_add(1);
            let n = *ctx.footnote_counter;
            // Empty marker label signals to the resolver that
            // `counter(footnote)` should format the bare decimal number
            // rather than the chained label.
            (n, String::new(), String::new())
        };

    // ---- 1. Synthetic ::footnote-call box at the source position.
    //
    // UA default: superscripted decimal counter. Author may override
    // via `::footnote-call { content: ... }`; we look the pseudo up
    // first and only fall through to the auto-counter default if no
    // pseudo style matched.
    let call_text = footnote_call_text(doc, ctx.pseudos, node, number, &label_for_call)
        .unwrap_or_else(|| {
            if label_for_call.is_empty() {
                number.to_string()
            } else {
                label_for_call.clone()
            }
        });
    // Inherit from the element's computed style, then apply the UA
    // default superscript reduction (0.83× font-size) and the
    // element's `color`. The font-size factor is the CSS-spec
    // `vertical-align: super` font-size fold (font-size * 0.83 — see
    // CSS Inline 3 §4.1).
    let call_style = make_footnote_call_style(ctx.pseudos, node, elem_style);
    let call_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text: call_text,
        style: call_style,
        dom_node: node,
        // Footnote calls don't carry a lang — the call glyph is a
        // numeric digit, language-agnostic. The K-P pipeline reads
        // None as "no hyphenation", which is what we want here.
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });
    out.push(call_id);

    // ---- 2. Footnote body box, stashed in the footnotes sidecar.
    //
    // The body is a Block with the marker text prepended to its
    // children. We recurse into the element's children using the
    // element's own style as the inheritance parent, then wrap with
    // anonymous-block fixup (same as a regular block).
    let mut body_children: Vec<BoxId> = Vec::new();
    let marker_text = footnote_marker_text(doc, ctx.pseudos, node, number, &marker_label)
        .unwrap_or_else(|| {
            if marker_label.is_empty() {
                format!("{number}. ")
            } else {
                format!("{marker_label}. ")
            }
        });
    let marker_style = make_footnote_marker_style(ctx.pseudos, node, elem_style);
    let marker_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text: marker_text,
        style: marker_style,
        dom_node: node,
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });
    body_children.push(marker_id);

    // Issue 108 — enter nesting scope for the recursive build. The
    // outer-number is `number` (the value the current footnote was
    // just assigned; for a nested footnote, this is the outer's
    // number, so further nesting flattens onto the same chain).
    // The inner counter resets only when we enter a top-level
    // footnote; nested footnotes share the outer's inner counter
    // (Phase 5 ships single-level chaining — `"1a"`, `"1b"`; doubly
    // nested chains `"1aa"` are not in scope).
    let saved_outer = *ctx.footnote_outer_number;
    let saved_inner = *ctx.footnote_inner_counter;
    if !is_nested {
        *ctx.footnote_outer_number = Some(number);
        *ctx.footnote_inner_counter = 0;
    }

    // Build the original element's children into the body block.
    build_children(
        doc,
        styles,
        node,
        elem_style,
        arena,
        &mut body_children,
        ctx,
    );

    // Restore the nesting scope on the way out.
    *ctx.footnote_outer_number = saved_outer;
    *ctx.footnote_inner_counter = saved_inner;
    let body_children = wrap_inline_runs(arena, body_children, elem_style);

    let body_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Block {
        children: body_children,
        // The body inherits the element's own style for font / color
        // defaults; layout treats it as a regular block (the
        // `float: footnote` keyword is read by the box-tree builder
        // only, the layout pass doesn't re-consult it).
        style: elem_style.clone(),
        dom_node: Some(node),
    });

    ctx.footnotes.push(FootnoteEntry {
        number,
        call_dom_node: node,
        body_root: body_id,
    });
}

/// Issue 109 — handle a `flow-into: endnotes` element (CSS GCPM 3 §6).
///
/// The element is removed from normal flow entirely. We build a
/// footnote-style body block (with a synthetic `"N. "` marker
/// prepended to its children) and stash it into
/// [`BuildContext::endnotes`] for the page-flow loop's document-end
/// endnotes pass.
///
/// Issue 135 (closes Phase 6 deviation 109.C) — also emits a synthetic
/// `::endnote-call` superscript text box at the source position,
/// mirroring [`emit_footnote`]'s `::footnote-call` shape. The call
/// inherits the originating element's style and applies the UA-default
/// `vertical-align: super` + `font-size: 0.83em` reduction so the
/// number paints as a visible superscript glyph at the source location.
///
/// Issue 135 (closes 109.D) — additionally walks up the DOM at build
/// time to record the nearest `<section>` ancestor of the originating
/// element on [`EndnoteEntry::section_ancestor`]. The page assembler
/// reads that field when the active `@endnotes` rule declares
/// `range: section` to partition endnotes by group.
#[allow(clippy::too_many_arguments)]
fn emit_endnote(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    elem_style: &Arc<ComputedStyle>,
    arena: &mut BoxArena,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    // Increment the dedicated endnote counter — independent of
    // `footnote_counter` (Issue 109 acceptance bullet).
    *ctx.endnote_counter = ctx.endnote_counter.saturating_add(1);
    let number = *ctx.endnote_counter;

    // Issue 135 (closes 109.C) — synthetic `::endnote-call` superscript
    // glyph at the source position. Mirrors the `::footnote-call`
    // synthesis in [`emit_footnote`]: clone the element's style, shrink
    // the font-size to 0.83× (CSS Inline 3 §4.1 `vertical-align: super`
    // reduction), and raise the baseline via `vertical-align: super`.
    // The call text is the decimal endnote counter — author overrides
    // via a future `::endnote-call { content: ... }` pseudo are
    // explicitly out of scope (Issue 135 ships the UA-default glyph
    // only).
    let call_text = number.to_string();
    let mut call_style: ComputedStyle = (**elem_style).clone();
    call_style.font_size *= 0.83;
    call_style.vertical_align = VerticalAlignValue::Super;
    // The element's `flow-into: endnotes` is irrelevant on the
    // synthetic call — reset it so a future pass that re-consults the
    // call box's `flow-into` doesn't re-route the call as an endnote.
    call_style.flow_into = FlowIntoValue::None_;
    let call_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text: call_text,
        style: Arc::new(call_style),
        dom_node: node,
        // The call carries no `lang` — the numeric glyph is
        // language-agnostic (mirrors the footnote-call decision in
        // [`emit_footnote`]).
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });
    out.push(call_id);

    // Build the body block. The marker is a `"N. "` text box prepended
    // to the element's recursively-built children. The marker inherits
    // the element's own computed style for font / colour defaults
    // (matching the footnote-marker UA default behaviour).
    let mut body_children: Vec<BoxId> = Vec::new();
    let marker_text = format!("{number}. ");
    let marker_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Text {
        text: marker_text,
        style: elem_style.clone(),
        dom_node: node,
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    });
    body_children.push(marker_id);

    // Build the original element's children into the body block. The
    // element's `flow-into` is irrelevant on the recursion — endnotes
    // contain regular block / inline content.
    build_children(
        doc,
        styles,
        node,
        elem_style,
        arena,
        &mut body_children,
        ctx,
    );
    let body_children = wrap_inline_runs(arena, body_children, elem_style);

    let body_id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Block {
        children: body_children,
        style: elem_style.clone(),
        dom_node: Some(node),
    });

    // Issue 135 (closes 109.D) — walk up the DOM at build time to find
    // the nearest `<section>` ancestor of the originating element. The
    // page assembler consults this field only when
    // `@endnotes { range: section }` declared; for the default
    // `range: document` it is ignored.
    let section_ancestor = nearest_section_ancestor(doc, node);

    ctx.endnotes.push(EndnoteEntry {
        number,
        body_root: body_id,
        origin_dom_node: node,
        section_ancestor,
    });
}

/// Issue 135 (closes 109.D) — walk up the DOM from `node` looking for
/// the nearest `<section>` ancestor. Returns `None` when no
/// `<section>` ancestor is found (the endnote lives at document scope).
fn nearest_section_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cursor = doc.node(node).parent;
    while let Some(id) = cursor {
        if let NodeKind::Element { local_name, .. } = &doc.node(id).kind {
            if local_name.as_ref() == "section" {
                return Some(id);
            }
        }
        cursor = doc.node(id).parent;
    }
    None
}

/// Resolve `::footnote-call`'s content. Returns `Some(text)` when an
/// author rule registered an explicit `content: ...` (Issue 56 honours
/// the pseudo style if one was matched); `None` otherwise so the
/// caller falls back to the UA-default auto-counter.
///
/// Issue 108 — `attr(<name>)` resolves against the originating element
/// via [`element_attr_value`]; `url(<url>)` falls back to the URL
/// string verbatim (best-effort text marker — inline-image emission
/// is a Phase 6 follow-up). Both close Phase 4 deviation 91.A.
fn footnote_call_text(
    doc: &Document,
    pseudos: &PseudoStyleMap,
    node: NodeId,
    number: u32,
    marker_label: &str,
) -> Option<String> {
    let style = pseudos.get(&(node, PseudoKind::FootnoteCall))?;
    match &style.content {
        ContentValue::Normal | ContentValue::None_ => None,
        ContentValue::Items(items) => {
            // Phase 3 author content for `::footnote-call`:
            // concatenate string items; `counter(footnote)` resolves
            // to the current counter value. Issue 108 adds `attr()`
            // and `url()` resolution.
            let mut out = String::new();
            for it in items {
                match it {
                    ContentItem::String(s) => out.push_str(s),
                    ContentItem::Counter { name, style } => {
                        if name == "footnote" {
                            // Issue 108 — for nested footnotes, the
                            // chained label ("1a", "1b", …) overrides
                            // the bare decimal counter so author
                            // content like `content: "[" counter(footnote) "]"`
                            // produces `"[1a]"` rather than `"[2]"`.
                            if !marker_label.is_empty() {
                                out.push_str(marker_label);
                            } else {
                                out.push_str(&otisk_style::computed::counters::format_counter(
                                    number as i32,
                                    *style,
                                ));
                            }
                        } else if name == "footnote-call" {
                            // Some authors write `counter(footnote-call)` —
                            // map to the same value as `footnote`.
                            if !marker_label.is_empty() {
                                out.push_str(marker_label);
                            } else {
                                out.push_str(&otisk_style::computed::counters::format_counter(
                                    number as i32,
                                    *style,
                                ));
                            }
                        }
                        // Other counters drop silently — the
                        // resolver already replaced author counters
                        // upstream (Issue 48) so they would arrive
                        // as `ContentItem::String` if matched. A
                        // surviving `Counter` here means the name
                        // wasn't `footnote` and isn't a page-flow
                        // counter.
                    }
                    ContentItem::Attr { name } => {
                        if let Some(v) = element_attr_value(doc, node, name) {
                            out.push_str(v);
                        }
                    }
                    ContentItem::Url { url } => {
                        // Best-effort: emit the URL as a text
                        // fallback. Inline-image emission of
                        // `url()` in `content:` is a Phase 6
                        // follow-up — see DEVIATIONS.md.
                        out.push_str(url);
                    }
                    _ => {}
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

/// Resolve `::footnote-marker`'s content. Mirrors
/// [`footnote_call_text`] but the UA default is `"N. "` (decimal
/// counter + dot + space) rather than the bare digit.
///
/// Issue 108 — `attr()` / `url()` resolution + nested-footnote
/// chained-label override (`marker_label`). When the marker label is
/// non-empty (a nested footnote), `counter(footnote)` resolves to
/// the label instead of the bare decimal counter so author content
/// like `content: counter(footnote) ". "` produces `"1a. "` for a
/// nested footnote rather than the document-scoped sequential
/// number.
fn footnote_marker_text(
    doc: &Document,
    pseudos: &PseudoStyleMap,
    node: NodeId,
    number: u32,
    marker_label: &str,
) -> Option<String> {
    let style = pseudos.get(&(node, PseudoKind::FootnoteMarker))?;
    match &style.content {
        ContentValue::Normal | ContentValue::None_ => None,
        ContentValue::Items(items) => {
            let mut out = String::new();
            for it in items {
                match it {
                    ContentItem::String(s) => out.push_str(s),
                    ContentItem::Counter { name, style } => {
                        if name == "footnote" {
                            if !marker_label.is_empty() {
                                out.push_str(marker_label);
                            } else {
                                out.push_str(&otisk_style::computed::counters::format_counter(
                                    number as i32,
                                    *style,
                                ));
                            }
                        }
                    }
                    ContentItem::Attr { name } => {
                        // Issue 108 — `attr(<name>)` resolves
                        // against the originating element. Missing
                        // attribute → empty contribution.
                        if let Some(v) = element_attr_value(doc, node, name) {
                            out.push_str(v);
                        }
                    }
                    ContentItem::Url { url } => {
                        // Issue 108 — best-effort text fallback for
                        // image markers. Inline-image emission is a
                        // Phase 6 follow-up.
                        out.push_str(url);
                    }
                    _ => {}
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

/// Build the computed style for a `::footnote-call` synthetic text box.
///
/// UA default: inherit from the originating element, then apply
/// `font-size: 0.83em` (CSS-spec `vertical-align: super` font-size
/// reduction) AND `vertical-align: super` (Issue 92 — the baseline
/// raise the synthetic call needs to render visibly above the body
/// line, not flush with it). Author overrides via
/// `::footnote-call { font-size: ... }` / `{ vertical-align: ... }`
/// take precedence.
fn make_footnote_call_style(
    pseudos: &PseudoStyleMap,
    node: NodeId,
    elem_style: &Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    if let Some(pseudo) = pseudos.get(&(node, PseudoKind::FootnoteCall)) {
        return pseudo.clone();
    }
    // UA default: clone element style + shrink font-size to 0.83× +
    // raise the baseline (Issue 92 — `vertical-align: super`).
    let mut s: ComputedStyle = (**elem_style).clone();
    s.font_size *= 0.83;
    s.vertical_align = VerticalAlignValue::Super;
    // The element's own `float: footnote` is irrelevant on the
    // synthetic call (no re-recursion); reset to None_ so a future
    // pass that consults the call's `float` field doesn't trip.
    s.float = FloatValue::None_;
    let _ = CounterStyle::Decimal; // type used at format-time
    Arc::new(s)
}

/// Build the computed style for a `::footnote-marker` synthetic text
/// box. UA default: inherit from the element (no font-size change —
/// the marker renders at the body's font-size).
fn make_footnote_marker_style(
    pseudos: &PseudoStyleMap,
    node: NodeId,
    elem_style: &Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    if let Some(pseudo) = pseudos.get(&(node, PseudoKind::FootnoteMarker)) {
        return pseudo.clone();
    }
    let mut s: ComputedStyle = (**elem_style).clone();
    s.float = FloatValue::None_;
    Arc::new(s)
}

/// Issue 53 — register `box_id` as the carrier for the `<a href>`
/// hyperlink on `node` if the element is an HTML anchor with a
/// non-empty `href`. No-op for every other element.
pub(super) fn record_link_target(
    ctx: &mut BuildContext<'_>,
    doc: &Document,
    node: NodeId,
    local_name: &markup5ever::LocalName,
    box_id: BoxId,
) {
    if !is_anchor_element(local_name) {
        return;
    }
    let Some(href) = anchor_href(doc, node) else {
        return;
    };
    let Some(target) = classify_href(href) else {
        return;
    };
    ctx.link_targets.insert(box_id, target);
}

/// Issue 256 — true iff `local_name` is the HTML `<svg>` element.
/// Inline `<svg>` carries its own viewport (viewBox + width / height
/// attributes) and emits a dedicated [`Box::Svg`] variant — distinct
/// from `<img src="*.svg">` (which goes through [`Box::Image`] +
/// `DecodedImage::Svg`).
fn is_svg_element(local_name: &markup5ever::LocalName) -> bool {
    let name: &str = local_name;
    name == "svg"
}

/// Issue 256 / Issue 385 — parse a CSS length attribute like SVG's
/// `width="100"` / `width="100px"` into resolved CSS pixels. Delegates
/// to the shared [`otisk_svg::parse_length_attr`] so the inline-`<svg>`
/// path and the `<img src="*.svg">` decode path use one parser and
/// cannot diverge.
fn parse_svg_length_attr(value: &str) -> Option<f32> {
    otisk_svg::parse_length_attr(value)
}

/// Issue 256 / Issue 385 — parse the four numbers in an SVG
/// `viewBox="x y w h"` attribute. Delegates to the shared
/// [`otisk_svg::parse_view_box`] (see [`parse_svg_length_attr`] for the
/// unification rationale).
fn parse_svg_viewbox(value: &str) -> Option<(f32, f32, f32, f32)> {
    otisk_svg::parse_view_box(value)
}

/// Issue 256 — read the `<svg>` element's viewport-defining attributes
/// out of `node`'s attribute map. Returns a populated
/// [`crate::tree::SvgViewport`] — every field defaults to
/// `None` / empty when the corresponding attribute is absent so the
/// layout intrinsic-size resolution can fall back to the CSS 2.1
/// §10.3.2 default replaced-element size (300 × 150).
fn extract_svg_viewport(doc: &Document, node_id: NodeId) -> crate::tree::SvgViewport {
    let mut vp = crate::tree::SvgViewport::default();
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return vp;
    };
    for (k, v) in attrs {
        let name: &str = &k.local;
        match name {
            // GH issue #32 — a `width` / `height` attribute is either an
            // absolute length (→ `width`) or a percentage (→
            // `width_percent`); the two parsers are complements and at
            // most one of them accepts any given value. Before #32 the
            // percentage form was simply dropped, so `width="100%"`
            // (what every icon pipeline emits) was indistinguishable
            // from an absent attribute.
            "width" => {
                vp.width = parse_svg_length_attr(v);
                vp.width_percent = otisk_svg::parse_percentage_attr(v);
            }
            "height" => {
                vp.height = parse_svg_length_attr(v);
                vp.height_percent = otisk_svg::parse_percentage_attr(v);
            }
            "viewBox" | "viewbox" => vp.view_box = parse_svg_viewbox(v),
            "preserveAspectRatio" | "preserveaspectratio" => {
                vp.preserve_aspect_ratio = v.clone();
            }
            _ => {}
        }
    }
    vp
}

/// Issue 256 — serialize the `<svg>` DOM subtree at `node_id` back to
/// XML bytes that `usvg::Tree::from_data` can parse. The DOM at this
/// point holds the SVG element + its descendants as `NodeKind::Element`
/// / `NodeKind::Text` / `NodeKind::Comment` slots; html5ever has
/// already stripped the original source. We re-emit a minimal,
/// well-formed XML document with the SVG namespace declared on the
/// root so usvg's roxmltree-backed parser accepts the result.
///
/// Comments and processing instructions inside the subtree are dropped
/// — usvg ignores them anyway, and emitting CDATA / PI markers is
/// fiddly. Text nodes are XML-escaped via [`escape_xml_text`].
/// Attribute values are escaped via [`escape_xml_attr`].
///
/// The SVG namespace is always added to the root element when the
/// `xmlns` attribute is missing — html5ever's HTML parser implicitly
/// switches into the SVG namespace when it encounters `<svg>` in HTML
/// content, but our serialiser would otherwise produce a no-namespace
/// document that usvg rejects.
fn serialize_svg_subtree(doc: &Document, node_id: NodeId) -> String {
    let mut out = String::with_capacity(256);
    serialize_node(doc, node_id, &mut out, /* is_root = */ true);
    out
}

fn serialize_node(doc: &Document, node_id: NodeId, out: &mut String, is_root: bool) {
    use std::fmt::Write as _;
    match &doc.node(node_id).kind {
        NodeKind::Element {
            local_name,
            attrs,
            id,
            classes,
            ..
        } => {
            out.push('<');
            out.push_str(local_name);
            // For the SVG root, force-declare the SVG namespace unless
            // an `xmlns` attribute is already present in the attribute
            // map. html5ever's HTML parser puts `<svg>` into the SVG
            // namespace implicitly; usvg's XML parser requires the
            // explicit declaration.
            let has_xmlns = attrs.keys().any(|k| {
                let name: &str = &k.local;
                name == "xmlns"
            });
            if is_root && !has_xmlns {
                out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
            }
            if let Some(eid) = id {
                let _ = write!(out, " id=\"{}\"", escape_xml_attr(eid));
            }
            if !classes.is_empty() {
                out.push_str(" class=\"");
                for (i, c) in classes.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    let s: &str = c;
                    out.push_str(&escape_xml_attr(s));
                }
                out.push('"');
            }
            for (k, v) in attrs {
                let name: &str = &k.local;
                let _ = write!(out, " {}=\"{}\"", name, escape_xml_attr(v));
            }
            // Detect empty content to emit self-closing form for
            // common void cases (`<rect/>`, `<circle/>`, …).
            let has_child = doc.children(node_id).next().is_some();
            if !has_child {
                out.push_str("/>");
                return;
            }
            out.push('>');
            for child in doc.children(node_id) {
                serialize_node(doc, child, out, /* is_root = */ false);
            }
            let _ = write!(out, "</{}>", local_name);
        }
        NodeKind::Text(s) => {
            out.push_str(&escape_xml_text(s));
        }
        // Comments / PIs / doctype inside an SVG subtree are dropped:
        // usvg ignores them and the serializer stays simple.
        NodeKind::Document
        | NodeKind::Comment(_)
        | NodeKind::ProcessingInstruction(_)
        | NodeKind::Doctype { .. } => {}
    }
}

/// Issue 256 — XML escape for attribute values (quote attribute style,
/// `"..."`). Escapes `&`, `<`, `>`, `"`. Single-quote not needed
/// because we always use double-quoted attributes.
fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Issue 256 — XML escape for text content. Escapes `&`, `<`, `>`.
fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Issue 367 — the orientation-corrected intrinsic dimensions layout
/// should size an `<img>` box from, given the source's EXIF Orientation
/// and the element's CSS `image-orientation`.
///
/// `decoded.width()` / `height()` already swap axes for the EXIF
/// 90°/270° family (orientations 5–8), which is correct for the default
/// `image-orientation: from-image`. But `none` opts out of EXIF (so the
/// stored axes must NOT be swapped) and `<angle> flip?` substitutes the
/// author transform (the swap follows the declared quarter-turn parity
/// instead). This helper applies the resolved rule so the box tree
/// sizes the replaced element correctly in every case.
#[must_use]
fn image_display_dims(
    decoded: &DecodedImage,
    image_orientation: otisk_style::css::property::ImageOrientationValue,
) -> (u32, u32) {
    use otisk_style::css::property::ImageOrientationValue;
    // Stored (pre-orientation) sample axes. For non-JPEG variants the
    // EXIF orientation is 1 so `width()`/`height()` already equal these.
    let stored = (
        decoded.exif_orientation(),
        decoded.width(),
        decoded.height(),
    );
    // Recover the stored (un-swapped) dimensions regardless of the EXIF
    // swap baked into `width()`/`height()`.
    let (stored_w, stored_h) = if otisk_image::exif_orientation_swaps_axes(stored.0) {
        (stored.2, stored.1)
    } else {
        (stored.1, stored.2)
    };
    let swap = match image_orientation {
        ImageOrientationValue::FromImage => otisk_image::exif_orientation_swaps_axes(stored.0),
        ImageOrientationValue::None_ => false,
        ImageOrientationValue::Rotation(rot) => rot.quarter_turns % 2 == 1,
    };
    if swap {
        (stored_h, stored_w)
    } else {
        (stored_w, stored_h)
    }
}

/// Issue 256 — decode the serialised SVG subtree and register a
/// [`DocumentImage`] entry. Mirrors `fetch_and_register_image`'s SVG
/// branch but operates on bytes already held in memory (no asset
/// resolver — the bytes come from the html5ever DOM directly).
///
/// **Issue 266 (Phase 9) — canonical-content-hash dedup.** Before
/// allocating a new [`ImageId`], compute a SHA-256 over the
/// serialised SVG bytes salted with a deterministic encoding of the
/// resolved [`SvgCascade`] (so cascade-different occurrences of
/// identical bytes do NOT merge — see
/// [`compute_inline_svg_hash`]). On a hit in
/// [`BoxArena::inline_svg_index_by_hash`] the existing [`ImageId`]
/// is returned; on a miss we run the usvg parse, push a fresh
/// [`DocumentImage`], and insert the entry. This means N identical
/// inline `<svg>` instances (typical icon-menu pattern) produce ONE
/// Form XObject in the PDF and N `Do` invocations — closes
/// DEVIATIONS 258.G.
///
/// Returns the allocated (or deduped) [`ImageId`] on success, or
/// pushes an [`ImageBuildError`] and returns `None` on parse failure.
///
/// The synthetic URL `inline-svg-#<node_id>` is recorded only for
/// diagnostic purposes — it never goes through the asset resolver and
/// never collides with author-supplied `<img src>` URLs because
/// `arena.image_index_by_url` is only consulted for `<img>` elements
/// (the inline path does NOT insert into the URL dedup map; it uses
/// the separate `inline_svg_index_by_hash` table).
fn register_inline_svg(
    arena: &mut BoxArena,
    ctx: &mut BuildContext<'_>,
    doc: &Document,
    node_id: NodeId,
    image_rendering: otisk_style::css::property::ImageRenderingValue,
    cascade: &SvgCascade,
) -> Option<ImageId> {
    let serialised = serialize_svg_subtree(doc, node_id);
    let bytes = serialised.as_bytes();
    // Issue 266 — canonical-content-hash dedup. The hash is computed
    // BEFORE the usvg parse so identical inline-`<svg>` occurrences
    // (with matching cascades) skip the parse entirely on the second
    // and subsequent hits — both a wall-time win (the parse is the
    // dominant cost) and a file-size win (one Form XObject instead of
    // N). Cascade-different occurrences NON-dedupe — see
    // `compute_inline_svg_hash`.
    let hash = compute_inline_svg_hash(bytes, cascade);
    if let Some(&id) = arena.inline_svg_index_by_hash.get(&hash) {
        return Some(id);
    }
    // Lazily project the engine's FontCache into a fontdb (same lazy
    // pattern as `fetch_and_register_image`'s SVG branch).
    if ctx.cached_fontdb.is_none() {
        let db = match ctx.font_cache {
            Some(cache) => cache.to_fontdb(),
            None => fontdb::Database::new(),
        };
        *ctx.cached_fontdb = Some(db);
    }
    let fontdb_for_decode = ctx
        .cached_fontdb
        .as_ref()
        .expect("cached_fontdb populated above")
        .clone();
    // Issue 261 — cascade is now derived from the host `<svg>`
    // element's `ComputedStyle` by the caller (SvgCascade::from_computed_style).
    // Pre-261 this was a hard-coded `SvgCascade::default()` (Times New Roman
    // 12pt black) which dropped the surrounding HTML `font-family` /
    // `color` chain.
    let synthetic_url = format!("inline-svg-#{}", node_id.0);
    // The page assembler maps the viewBox into the laid-out box; for that
    // the render viewport must hold the whole viewBox (see
    // `otisk_svg::fit_root_to_view_box`). Rewritten before the one parse.
    let fitted = otisk_svg::fit_root_to_view_box(bytes);
    let bytes = fitted.as_deref().unwrap_or(bytes);
    let decoded =
        match decode_svg_with_resolver(bytes, cascade, fontdb_for_decode, Some(ctx.resolver)) {
            Ok(d) => d,
            Err(DecodeError::SvgParseFailed(msg)) => {
                ctx.image_errors.push(ImageBuildError {
                    url: synthetic_url,
                    reason: msg,
                    kind: ImageErrorKind::SvgParse,
                });
                return None;
            }
            Err(e) => {
                ctx.image_errors.push(ImageBuildError {
                    url: synthetic_url,
                    reason: format!("inline SVG decode: {e}"),
                    kind: ImageErrorKind::SvgParse,
                });
                return None;
            }
        };
    report_unresolved_svg_hrefs(&decoded, &synthetic_url, ctx.image_errors);
    intern_svg_profiles(&mut arena.icc_pool, &decoded);
    // Ignored for an SVG carrier, as for `<img src="*.svg">`.
    let icc_pool_idx = 0_usize;
    let id = ImageId(arena.images.len() as u32);
    arena.images.push(DocumentImage {
        url: synthetic_url,
        decoded,
        icc_pool_idx,
        image_rendering,
    });
    // Issue 266 — record the hash → id mapping so subsequent identical
    // inline `<svg>` occurrences (with identical cascades) reuse this
    // entry. We deliberately do NOT insert into
    // `arena.image_index_by_url` — the URL dedup key is only meaningful
    // for `<img src>` URLs and the synthetic `inline-svg-#<node_id>`
    // tag is unique per occurrence by construction.
    arena.inline_svg_index_by_hash.insert(hash, id);
    Some(id)
}

/// Issue 266 (Phase 9) — canonical-content hash for inline `<svg>`
/// dedup. Salted with a deterministic encoding of the resolved
/// [`SvgCascade`] so two SVGs with identical bytes but different
/// surrounding HTML cascades (e.g. inside `color: red` vs
/// `color: blue`) NON-dedupe — Issue 261's cascade-fonts plumbing
/// resolves `currentColor` / `font-family` / `font-size` at parse
/// time, so the resulting `usvg::Tree`s differ.
///
/// **Hash domain.** We hash the *post-engine-canonicalisation* bytes
/// — the output of [`serialize_svg_subtree`], not the raw HTML source.
/// The serialiser already normalises a number of incidentals (attribute
/// ordering follows the attrs vector's insertion order, the `xmlns`
/// is forced onto the root, empty elements become self-closing,
/// comments/PIs are dropped). Two `<svg>` subtrees that round-trip to
/// the same serialiser output therefore produce the same key.
///
/// **What does NOT dedupe** (deliberate — false-miss is safe; false-hit
/// would be a correctness bug):
///
/// + Whitespace-only differences inside the source HTML that the
///   html5ever parser preserves into the DOM. Two `<svg width="100">`
///   vs `<svg  width="100">` (two spaces) round-trip to identical
///   serialiser output and DO dedupe; `<svg width="100">` vs
///   `<svg width="100.0">` do NOT (different attribute bytes). The
///   issue spec calls this out as an accepted future-issue optimisation
///   (re-serialise the `usvg::Tree` for stronger canonicalisation).
///
/// **Salt encoding** (`SvgCascade`):
///
/// + 4-byte big-endian length of `font_family`, then UTF-8 bytes
/// + 4-byte big-endian IEEE-754 bits of `font_size`
/// + 3 raw bytes of `current_color` (R, G, B)
///
/// Big-endian widths are deterministic across host endianness;
/// `f32::to_be_bytes` is bit-stable.
///
/// `BTreeMap<[u8;32], ImageId>` keyed iteration plus this deterministic
/// hash guarantee the dedup is byte-stable across renders — required
/// by the engine's wasm_parity invariant.
fn compute_inline_svg_hash(canonical_bytes: &[u8], cascade: &SvgCascade) -> [u8; 32] {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(canonical_bytes);
    // Domain-separation byte between content and salt so an attacker
    // can't construct a content/salt pair that collides with a
    // different content/salt pair via shared trailing bytes. Cheap
    // belt-and-braces; SHA-256 already makes this near-impossible.
    hasher.update(b"\x00CASCADE\x00");
    let fam = cascade.font_family.as_bytes();
    hasher.update((fam.len() as u32).to_be_bytes());
    hasher.update(fam);
    hasher.update(cascade.font_size.to_be_bytes());
    hasher.update(cascade.current_color);
    hasher.finalize().into()
}

/// Pull the `src` attribute out of an `<img>` element's attribute map.
/// Returns `None` when no `src` attribute is present or the value is
/// empty.
fn img_src_attribute(doc: &Document, node_id: NodeId) -> Option<&str> {
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return None;
    };
    for (k, v) in attrs {
        // html5ever / markup5ever store attribute names in `QualName`s;
        // we match on the local string ignoring namespace.
        let name: &str = &k.local;
        if name == "src" && !v.is_empty() {
            return Some(v.as_str());
        }
    }
    None
}

/// Fetch, decode, and register an `<img>`'s source. Returns the
/// allocated [`ImageId`] on success, or pushes an
/// [`ImageBuildError`] into the context and returns `None` on
/// failure.
///
/// Duplicate URLs hit the dedup cache: the resolver is only called
/// once per unique `src`, and every subsequent `<img>` referencing the
/// same URL shares the same [`ImageId`]. This is the load-bearing
/// caching guarantee Issue 42 ships — multiple `<img src="logo.png">`
/// in the same document produce one PDF XObject.
fn fetch_and_register_image(
    arena: &mut BoxArena,
    ctx: &mut BuildContext<'_>,
    url: &str,
    image_rendering: otisk_style::css::property::ImageRenderingValue,
    svg_cascade: &SvgCascade,
) -> Option<ImageId> {
    if let Some(id) = arena.image_index_by_url.get(url) {
        return Some(*id);
    }
    // GH #79 — `logo.pdf#page=2` selects a page, so the fragment is not
    // part of what the resolver is asked for. Split it off for the fetch
    // and keep the full string as the dedup key, so two `<img>`s naming
    // different pages of one file stay two images. `#page=` is the only
    // fragment shape this touches; anything else is passed through
    // unchanged, and a same-document `url(#id)` mask never reaches here
    // (it goes through `register_mask_element_sources`).
    let (fetch_url, pdf_page_index) = otisk_pdfsrc::split_page_fragment(url);
    // Issue 372 — `resolve` intercepts `data:` URLs (inline base64 /
    // percent-encoded images) before resolver dispatch; all other URLs
    // fall through to the configured resolver's `fetch`.
    let bytes = match ctx.resolver.resolve(&fetch_url) {
        Ok(b) => b,
        Err(e) => {
            ctx.image_errors.push(ImageBuildError {
                url: url.to_owned(),
                reason: format!("asset fetch: {e}"),
                kind: ImageErrorKind::Raster,
            });
            return None;
        }
    };
    // GH #79 — sniff for a source PDF before everything else. A PDF has
    // no raster codec and no usvg parse; it is spliced into the output as
    // a Form XObject, the same shape the SVG carrier takes. The decode is
    // also where the conformance gate lives — see `otisk_image::decode_pdf`.
    if otisk_pdfsrc::is_pdf(&bytes) {
        let decoded = match otisk_image::decode_pdf(&bytes, pdf_page_index, ctx.intent) {
            Ok(d) => d,
            Err(e) => {
                ctx.image_errors.push(ImageBuildError {
                    url: url.to_owned(),
                    reason: e.to_string(),
                    kind: ImageErrorKind::PdfSource,
                });
                return None;
            }
        };
        // A placed page brings its own colour spaces (often CMYK, often
        // spot); there is no raster sample plane to tag, so it skips the
        // ICC pool exactly as an SVG carrier does.
        let id = ImageId(arena.images.len() as u32);
        arena.images.push(DocumentImage {
            url: url.to_owned(),
            decoded,
            icc_pool_idx: 0,
            image_rendering,
        });
        arena.image_index_by_url.insert(url.to_owned(), id);
        return Some(id);
    }

    // Issue 252 (Phase 8) — sniff for SVG BEFORE the raster path.
    // SVG bytes never satisfy the PNG/JPEG codec and would surface
    // as `UnsupportedFormat` in `decode()`; routing them through
    // `decode_svg` instead produces a `DecodedImage::Svg` carrier
    // and an `E0020 SvgParseError` (rather than `E0011`) on failure.
    if otisk_svg::is_svg(&bytes) {
        // Lazily project the engine's FontCache into a fontdb the
        // first time an SVG hits this path. Subsequent SVGs reuse
        // the same projection via a cheap `Clone` (fontdb's
        // `Database::Clone` clones the SlotMap, not the
        // `Arc<Vec<u8>>` font bodies — bytes are shared).
        if ctx.cached_fontdb.is_none() {
            let db = match ctx.font_cache {
                Some(cache) => cache.to_fontdb(),
                None => fontdb::Database::new(),
            };
            *ctx.cached_fontdb = Some(db);
        }
        let fontdb_for_decode = ctx
            .cached_fontdb
            .as_ref()
            .expect("cached_fontdb populated above")
            .clone();
        // Issue 261 — cascade is now derived from the host element's
        // (`<img>`, background-image carrier, or `content: url`
        // pseudo-element) `ComputedStyle` by the caller. Pre-261 this
        // was a hard-coded `SvgCascade::default()`; the surrounding
        // HTML `font-family` / `color` chain is now honoured.
        let decoded = match decode_svg_with_resolver(
            &bytes,
            svg_cascade,
            fontdb_for_decode,
            Some(ctx.resolver),
        ) {
            Ok(d) => d,
            Err(DecodeError::SvgParseFailed(msg)) => {
                ctx.image_errors.push(ImageBuildError {
                    url: url.to_owned(),
                    reason: msg,
                    kind: ImageErrorKind::SvgParse,
                });
                return None;
            }
            Err(e) => {
                ctx.image_errors.push(ImageBuildError {
                    url: url.to_owned(),
                    reason: format!("SVG decode: {e}"),
                    kind: ImageErrorKind::SvgParse,
                });
                return None;
            }
        };
        report_unresolved_svg_hrefs(&decoded, url, ctx.image_errors);
        intern_svg_profiles(&mut arena.icc_pool, &decoded);
        // An SVG as a whole has no raster colour space to tag, so the
        // index is a sentinel the PDF emitter ignores for the
        // `DecodedImage::Svg` variant.
        let icc_pool_idx = 0_usize;
        let id = ImageId(arena.images.len() as u32);
        arena.images.push(DocumentImage {
            url: url.to_owned(),
            decoded,
            icc_pool_idx,
            image_rendering,
        });
        arena.image_index_by_url.insert(url.to_owned(), id);
        // Issue 262 (Phase 9) — record the URL + the parallel-XML
        // recovery plan's unsupported_count so the pipeline can
        // surface a `W0022 SvgCmykColorDropped` informational only
        // when the SVG declared a non-sRGB colour we couldn't
        // recover. SVGs without any CMYK / spot / ICC-named colours
        // (the common case + every pre-Issue-262 fixture) hit
        // `unsupported_count == 0` and produce no W0022 surface.
        let (unsupported_count, unrecovered_paths) = {
            // Re-borrow the just-pushed decoded image to read its
            // recovery plan. We use the index we just inserted.
            let img = &arena.images[id.0 as usize];
            if let otisk_image::DecodedImage::Svg(doc) = &img.decoded {
                let plan = doc.cmyk_recovery.as_ref();
                // Issue 432 — out-of-scope gradients (multi-spot: ≥2
                // distinct spot inks per gradient) stay on the 389 sRGB
                // approximation and must keep W0022 firing for the
                // dropped ink identity. Count one per such gradient.
                let oos_gradients = doc
                    .gradient_recovery
                    .iter()
                    .filter(|g| g.is_out_of_scope())
                    .count();
                let total_unsupported = plan.unsupported_count + oos_gradients;
                let paths: Vec<String> = if total_unsupported > 0 {
                    // The parallel-XML walk doesn't record the
                    // element_path on unsupported entries today — Phase
                    // 9.1 widens this. For now we surface the URL
                    // alone; authors can still cross-reference against
                    // their source SVG via the URL.
                    vec![format!("{url}: {total_unsupported} unrecovered")]
                } else {
                    Vec::new()
                };
                (total_unsupported, paths)
            } else {
                (0, Vec::new())
            }
        };
        ctx.svg_placeholder_urls.push(SvgRecoverySite {
            url: url.to_owned(),
            unsupported_count,
            unrecovered_element_paths: unrecovered_paths,
        });
        return Some(id);
    }
    let decoded: DecodedImage = match decode(&bytes) {
        Ok(d) => d,
        Err(DecodeError::UnsupportedFormat) => {
            ctx.image_errors.push(ImageBuildError {
                url: url.to_owned(),
                reason:
                    "image decode: unsupported format (engine supports PNG + JPEG + WebP + SVG + PDF)"
                        .to_owned(),
                kind: ImageErrorKind::Raster,
            });
            return None;
        }
        Err(e) => {
            ctx.image_errors.push(ImageBuildError {
                url: url.to_owned(),
                reason: format!("image decode: {e}"),
                kind: ImageErrorKind::Raster,
            });
            return None;
        }
    };
    // Issue 79 — sniff the source bytes for an embedded ICC profile
    // and assign the image a slot in the document-wide ICC pool. Pure
    // metadata read; pixel data already round-tripped through
    // `decode()` above so any malformed source has already been
    // rejected by the `image` crate. Issue 358 — the slot assignment
    // can record a `W0026 GrayProfileDropped` warning into
    // `ctx.image_errors` (warning-only; the image still registers).
    let icc_pool_idx = assign_icc_pool_slot(arena, &bytes, &decoded, url, ctx.image_errors);
    let id = ImageId(arena.images.len() as u32);
    arena.images.push(DocumentImage {
        url: url.to_owned(),
        decoded,
        icc_pool_idx,
        // Issue 224 — first-use wins: subsequent `<img>` references
        // to the same URL reuse the cached `ImageId` and inherit this
        // value via the shared XObject's `/Interpolate` boolean.
        image_rendering,
    });
    arena.image_index_by_url.insert(url.to_owned(), id);
    Some(id)
}

/// Issue 79 + Issue 103 + GH #50 — pick the ICC pool slot for a
/// freshly-decoded image.
///
/// Strategy:
///
/// 1. Sniff the source bytes (PNG `iCCP` / JPEG APP2 `ICC_PROFILE` /
///    WebP `ICCP`).
/// 2. If an embedded profile is present and parses cleanly through
///    [`IccProfile::load`]'s header validator, **embed it verbatim**
///    in the pool — this is the Issue 103 preserved-source-ICC path
///    for wide-gamut images (Display-P3, Adobe-RGB, ProPhoto-RGB,
///    Photoshop CMYK, etc.). The engine never colour-converts at
///    emit time; the embedded bytes flow into a `/ICCBased <ref>`
///    stream that the image XObject's `/ColorSpace` references.
///    **Issue 358 exception:** a Gray-space `iCCP` on a decoded PNG
///    (gray planes always expand to 3-channel RGB) routes to the
///    bundled sRGB profile instead — `otisk_image::decode` already
///    applied the profile's tone curve at decode when parsable, and
///    surfaces a `W0026` warning here when it wasn't.
///    **GH #50 exception:** a WebP whose `ICCP` declares anything but
///    3 components likewise routes to the bundled sRGB fallback —
///    WebP decodes to RGB unconditionally, so no other `/N` can tag
///    the XObject.
/// 3. Otherwise pick a bundled fallback based on the source colour
///    class:
///    * Gray → sRGB (with a documented chromatic-mismatch deviation —
///      we don't bundle sGray). The PDF uses `/N 1` and the engine
///      writes only the Gray channel into the XObject, so the reader
///      will TRC-encode through sRGB's Gray approximation.
///    * RGB → bundled sRGB (3144-byte HP/Microsoft sRGB v2 profile).
///    * CMYK → bundled Coated FOGRA39.
///
/// Pool entries are deduplicated by content equality + `/N` so every
/// untagged RGB image shares a single sRGB stream object in the
/// emitted PDF (the "embed-once" rule from the issue brief). When a
/// document mixes tagged + untagged images the pool grows to one
/// entry per distinct embedded profile + one for the bundled
/// fallback; the dedup invariant is exercised by Issue 103's
/// `issue_103_mixed_tagged_and_untagged_images_get_independent_colorspaces`.
///
/// **Output intent independence** (Issue 103 §Scope): the document's
/// `OutputIntent / DestOutputProfile` is fixed at sRGB / FOGRA39 by
/// `crate::pdf::emit::OutputIntent`; per-image ICC profiles flow
/// through the pool independently. veraPDF / PDF/X-4 §6.2.4 permits
/// mixed per-image profiles when the document output intent is
/// declared — preserved profiles do not invalidate conformance.
///
/// **Validation tolerance** (Issue 103 §Out-of-scope): the engine
/// does NOT validate the embedded profile beyond [`IccProfile::load`]'s
/// header checks (size, `acsp` magic, colour-space tag). Tag-table
/// and A2B/B2A LUT validation lands in Phase 6 — defects in the
/// embedded bytes are surfaced by the consuming PDF reader at view
/// time, not rejected here.
fn assign_icc_pool_slot(
    arena: &mut crate::tree::BoxArena,
    bytes: &[u8],
    decoded: &DecodedImage,
    url: &str,
    image_errors: &mut Vec<ImageBuildError>,
) -> usize {
    use otisk_color::IccProfile;
    use otisk_image::icc_detect::{sniff_jpeg, sniff_png, sniff_webp, SourceColorClass};
    use otisk_image::PngColorTreatment;

    let is_jpeg_decoded = matches!(decoded, DecodedImage::Jpeg { .. });
    if is_jpeg_decoded && otisk_jpeg::cmyk_samples(bytes).is_some() {
        let pool = &mut arena.icc_pool;
        return match crate::cmyk_jpeg::own_profile(bytes) {
            Some(own) => intern_icc_blob(pool, &own, 4),
            None => intern_icc_blob(pool, IccProfile::fogra39().bytes_or_empty(), 4),
        };
    }
    // GH #50 — WebP decodes onto the same `RgbDeviceRgb` carrier PNG
    // uses, so the carrier alone cannot tell the two apart; dispatch
    // the sniffer on the container signature instead. Before #50 a
    // WebP fell through to `sniff_png`, which rejected it at the
    // signature check and returned `None` — every WebP was therefore
    // tagged with the bundled sRGB fallback regardless of what its
    // `ICCP` chunk said.
    let is_webp_source = !is_jpeg_decoded && otisk_image::is_webp(bytes);
    let sniff = if is_jpeg_decoded {
        sniff_jpeg(bytes)
    } else if is_webp_source {
        sniff_webp(bytes)
    } else {
        sniff_png(bytes)
    };
    // Trust an embedded profile only if it parses through our minimal
    // header validator — that guards against malformed `iCCP` blobs
    // that would otherwise cause PDF readers to reject the document
    // at view time. A failed parse silently falls through to the
    // bundled fallback path (the spec recommends sRGB as the
    // "what would the source have meant?" default).
    if let Some(s) = &sniff {
        if let Some(icc_bytes) = &s.embedded_icc {
            // Issue 358 — a Gray-space iCCP profile on a PNG cannot
            // tag the always-RGB-expanded XObject (the emitter's
            // `/N == 3` guard would silently drop it to /DeviceRGB,
            // the pre-358 defect). `otisk_image::decode` derives the
            // same treatment from the same sniff:
            //
            // * `GrayIccpTrc` — decode applied the profile's kTRC
            //   (gray → linear → sRGB-encoded neutral), so the
            //   bundled sRGB fallback is the *truthful* tag now.
            // * `GrayIccpUnsupported` — the kTRC was unparsable;
            //   decode passed the samples through. Tag sRGB (same
            //   visual output as pre-358) and surface a `W0026`
            //   warning instead of dropping the profile silently.
            //
            // JPEG passthrough keeps its native channel count, so
            // gray JPEG ICC profiles intern verbatim as before.
            if !is_jpeg_decoded
                && !is_webp_source
                && matches!(decoded, DecodedImage::RgbDeviceRgb { .. })
            {
                match otisk_image::treatment_for_png(s) {
                    PngColorTreatment::GrayIccpTrc => {
                        let srgb = IccProfile::srgb();
                        return intern_icc_blob(&mut arena.icc_pool, srgb.bytes(), 3);
                    }
                    PngColorTreatment::GrayIccpUnsupported => {
                        image_errors.push(ImageBuildError {
                            url: url.to_owned(),
                            reason: "gray iCCP profile has no parsable kTRC tone curve; \
                                     samples tagged sRGB without TRC conversion"
                                .to_owned(),
                            kind: ImageErrorKind::GrayProfileDropped,
                        });
                        let srgb = IccProfile::srgb();
                        return intern_icc_blob(&mut arena.icc_pool, srgb.bytes(), 3);
                    }
                    _ => {}
                }
            }
            if let Ok(profile) = IccProfile::load(icc_bytes) {
                let n = profile.n_components() as i32;
                // GH #50 — a WebP always decodes to a 3-channel RGB
                // plane (the format has no gray or CMYK mode), so a
                // profile declaring any other `/N` cannot legally tag
                // this XObject. Interning it anyway would trip the
                // emitter's `/N == 3` guard and drop the image to a
                // bare `/DeviceRGB` — strictly worse than the sRGB
                // tag it gets today. Fall through to the bundled
                // fallback instead, which is what a WebP with a
                // *broken* `ICCP` already does, and what a PNG with
                // an unparsable `iCCP` has always done.
                if !(is_webp_source && n != 3) {
                    return intern_icc_blob(&mut arena.icc_pool, icc_bytes, n);
                }
            }
        }
    }
    let class = sniff.map(|s| s.class).unwrap_or(SourceColorClass::Rgb);
    let (profile, n) = match class {
        SourceColorClass::Cmyk => (IccProfile::fogra39(), 4),
        SourceColorClass::Gray | SourceColorClass::Rgb => {
            // Bundled sRGB. Grayscale fallback documented as a small
            // chromatic mismatch (see DEVIATIONS.md 79.X — the
            // bundled assets do not include an sGray profile, so the
            // gray-channel XObject is tagged with the 3-component
            // sRGB profile via PDF's `/N 1` Gray-from-RGB inheritance
            // path). PDF readers accept this and the visual result
            // is closer to sRGB's TRC than DeviceGray would have
            // been.
            //
            // We always tag with `n = 3` (sRGB's actual component
            // count). The pdf-writer / PDF spec requires `/N` to
            // match the profile header; tagging a Gray XObject with
            // an sRGB profile would mismatch, so for Gray sources we
            // still pick sRGB but the *image XObject* keeps its
            // single-component pixel data + DeviceGray fallback at
            // emit time (a follow-up profile bundle will replace
            // this with a real sGray when we ship one).
            (IccProfile::srgb(), 3)
        }
    };
    // Only a PDF embeds the pool. The pipeline checks it for a FOGRA39 that
    // was never supplied before it writes one, so a raster preview of the
    // same document does without the file.
    intern_icc_blob(&mut arena.icc_pool, profile.bytes_or_empty(), n)
}

/// Put the profiles of the CMYK JPEGs inside an SVG into the ICC pool, where
/// the PDF emitter finds them again by content. Everything else in an SVG
/// brings its own colour spaces, and its `icc_pool_idx` stays unused.
fn intern_svg_profiles(pool: &mut Vec<crate::tree::IccPoolEntry>, decoded: &DecodedImage) {
    if let DecodedImage::Svg(doc) = decoded {
        crate::cmyk_jpeg::SvgCmykJpegs::of(doc).intern(pool);
    }
}

/// Append `bytes` to `pool` unless an existing entry already has the
/// same content and `/N` — returns the slot index either way. The
/// scan is linear: pools are tiny in practice (≤ 3 distinct profiles
/// per document — sRGB + maybe an embedded one or two) and a hash
/// would cost more than the comparison.
fn intern_icc_blob(
    pool: &mut Vec<crate::tree::IccPoolEntry>,
    bytes: &[u8],
    n_components: i32,
) -> usize {
    for (i, e) in pool.iter().enumerate() {
        if e.n_components == n_components && e.bytes == bytes {
            return i;
        }
    }
    pool.push(crate::tree::IccPoolEntry {
        bytes: bytes.to_vec(),
        n_components,
    });
    pool.len() - 1
}

/// Emit zero or more boxes for `node`, appending their ids to `out`.
#[allow(clippy::too_many_arguments)]
fn emit_node(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    parent_style_for_anon: &Arc<ComputedStyle>,
    parent_has_block_sibling: bool,
    arena: &mut BoxArena,
    out: &mut Vec<BoxId>,
    ctx: &mut BuildContext<'_>,
) {
    match &doc.node(node).kind {
        NodeKind::Element { local_name, .. } => {
            if is_ignored_element(local_name) {
                // SPECIFICATION.md §3.1: ignored elements (`<script>`,
                // `<form>`, …) generate no box and we DO NOT recurse
                // into them. Their content is program text or form UI,
                // never visible output.
                return;
            }
            // Issue 178 — `<br>` is a void element that produces a
            // mandatory line break. Emit a synthetic `Box::Text` with
            // text "\n" and the parent's style overridden to
            // `white-space: pre` so the inline shaper's Issue 175
            // forced-break path treats the newline as a `MINUS_INF`
            // penalty. The element generates no other box.
            if local_name.as_ref() == "br" {
                let parent_style = parent_style_for_anon.as_ref().clone();
                let mut br_style = parent_style;
                br_style.white_space = otisk_style::computed::style::WhiteSpaceValue::Pre;
                let id = BoxId(arena.boxes.len() as u32);
                arena.boxes.push(Box::Text {
                    text: "\n".to_string(),
                    style: Arc::new(br_style),
                    dom_node: node,
                    lang: resolve_lang_for_text(doc, node),
                    page_counter_refs: Vec::new(),
                    target_counter_refs: Vec::new(),
                    leader_refs: Vec::new(),
                });
                out.push(id);
                return;
            }
            // Issue 355 — `<wbr>` is a void element that provides a
            // zero-width line-break opportunity (WHATWG rendering:
            // `wbr { content: "\200B" }`). Mirror the `<br>` synthesis
            // above: emit a synthetic `Box::Text` carrying U+200B ZERO
            // WIDTH SPACE; the inline item builder maps the U+200B
            // cluster to a zero-width *unflagged* `Item::Penalty` — a
            // legal break with NO hyphen glyph and NO advance. Unlike
            // the U+00AD soft hyphen (Issue 319), the opportunity is
            // honoured even under `hyphens: none` (it is an explicit
            // author break, not a hyphenation hint — matches browsers).
            if local_name.as_ref() == "wbr" {
                let id = BoxId(arena.boxes.len() as u32);
                arena.boxes.push(Box::Text {
                    text: "\u{200B}".to_string(),
                    style: Arc::clone(parent_style_for_anon),
                    dom_node: node,
                    lang: resolve_lang_for_text(doc, node),
                    page_counter_refs: Vec::new(),
                    target_counter_refs: Vec::new(),
                    leader_refs: Vec::new(),
                });
                out.push(id);
                return;
            }
            // Issue 42 — replaced element fast-path. Replaced elements
            // are not covered by the cascade's `display` keyword; we
            // dispatch to `Box::Image` regardless of the cascaded
            // `display` value (CSS Images 3 §3.4).
            if is_img_element(local_name) {
                let style = styles
                    .get(&node)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(ComputedStyle::default()));
                if matches!(style.display, Display::None) {
                    return;
                }
                let Some(src) = img_src_attribute(doc, node) else {
                    // No `src` attribute (or empty) — silently drop the
                    // element. HTML §4.8.3 makes `src` required;
                    // browsers render a broken-image placeholder, but
                    // for a print engine the right behaviour is to
                    // omit the box entirely.
                    return;
                };
                let src_owned = src.to_owned();
                if let Some(image_idx) = fetch_and_register_image(
                    arena,
                    ctx,
                    &src_owned,
                    style.image_rendering,
                    // Issue 261 — when `src` points at an SVG, the
                    // `<img>` element's resolved style supplies the
                    // cascade for `currentColor` / `font-family` /
                    // `font-size` resolution inside the SVG.
                    &SvgCascade::from_computed_style(&style),
                ) {
                    let decoded = &arena.images[image_idx.idx()].decoded;
                    // Issue 367 — size the box from the
                    // orientation-corrected display dimensions
                    // (EXIF swap honoured / overridden per
                    // `image-orientation`).
                    let (intrinsic_w, intrinsic_h) =
                        image_display_dims(decoded, style.image_orientation);
                    let id = BoxId(arena.boxes.len() as u32);
                    arena.boxes.push(Box::Image {
                        style,
                        image_idx,
                        intrinsic_w,
                        intrinsic_h,
                        dom_node: node,
                    });
                    out.push(id);
                }
                // Fetch/decode failure already pushed an error into
                // `ctx.image_errors`; drop the `<img>` box.
                return;
            }
            // Issue 256 (Phase 8) — inline `<svg>` element. SVG handling:
            // see crates/otisk/src/svg/ + Issue 256. The element is a
            // vector replaced-like box; the box-tree builder serialises
            // its DOM subtree, parses it with usvg, and emits a
            // dedicated `Box::Svg` variant (distinct from `Box::Image`
            // so layout can specialise for inline / block / inline-block
            // semantics in later refinements). Like `<img>`, the
            // `display` keyword is ignored for the variant choice (CSS
            // Images 3 §3.4 — replaced elements aren't covered by
            // cascade `display`); the surrounding layout pass uses
            // `style.display` to position the resulting box.
            if is_svg_element(local_name) {
                let style = styles
                    .get(&node)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(ComputedStyle::default()));
                if matches!(style.display, Display::None) {
                    return;
                }
                let viewport = extract_svg_viewport(doc, node);
                // Issue 261 — the inline `<svg>` element's resolved
                // style already carries the surrounding HTML cascade's
                // `font-family` / `font-size` / `color` (CSS Cascade
                // sees the `<svg>` element no differently from any
                // other element); project it into `SvgCascade` so
                // usvg's parse resolves `<text>` and `currentColor`
                // against the same values as the surrounding HTML.
                if let Some(image_idx) = register_inline_svg(
                    arena,
                    ctx,
                    doc,
                    node,
                    style.image_rendering,
                    &SvgCascade::from_computed_style(&style),
                ) {
                    let id = BoxId(arena.boxes.len() as u32);
                    arena.boxes.push(Box::Svg {
                        style,
                        image_idx,
                        viewport,
                        dom_node: node,
                    });
                    out.push(id);
                }
                // Parse / decode failure already pushed an error into
                // `ctx.image_errors`; drop the `<svg>` box entirely.
                return;
            }
            let style = styles
                .get(&node)
                .cloned()
                .unwrap_or_else(|| Arc::new(ComputedStyle::default()));

            // Issue 56 — `float: footnote` (CSS GCPM 3 §3). The element
            // is removed from inline flow at its source position. We
            // emit a synthetic inline `::footnote-call` text box (the
            // auto-incremented counter, formatted via the UA-default
            // superscript style) in its place, and stash a separate
            // footnote-body block (with `::footnote-marker` prefix)
            // into the [`BuildContext::footnotes`] sidecar for the
            // page-flow loop to render at the bottom of the page.
            //
            // The footnote subtree is **not** linked into the parent's
            // children — the body lives only in `arena.boxes`
            // (reachable through `FootnoteEntry::body_root`) and the
            // page-flow loop lays it out separately at bottom-of-page.
            if matches!(style.float, FloatValue::Footnote)
                && !matches!(style.display, Display::None)
            {
                emit_footnote(doc, styles, node, &style, arena, out, ctx);
                return;
            }

            // Issue 109 — `flow-into: endnotes` (CSS GCPM 3 §6). The
            // element is removed from normal flow entirely; its
            // content is collected into
            // [`BuildContext::endnotes`] for the page-flow loop's
            // document-end endnotes pass. Unlike `float: footnote`,
            // **no** synthetic inline call is emitted at the source
            // position — endnotes are referenced by author content
            // (typically a numbered `<a href="#endnote-N">`) rather
            // than auto-generated calls. Phase 5 ships the routing +
            // counter machinery; author call markers are a Phase 6
            // refinement.
            if matches!(
                style.flow_into,
                otisk_style::css::property::FlowIntoValue::Endnotes
            ) && !matches!(style.display, Display::None)
            {
                emit_endnote(doc, styles, node, &style, arena, out, ctx);
                return;
            }

            // Issue 52 / Issue 286 — `position: running(<name>)`. The
            // element is removed from body flow and registered as a
            // running element available to margin boxes via `content:
            // element(<name>)`.
            //
            // Issue 286 hoist: we build the element's subtree fully
            // (cascade + child traversal) and stash the resulting
            // [`BoxId`] in `arena.running_elements` under the
            // author-chosen name. The margin-box emit pass looks up
            // the registered box and re-lays it constrained to the
            // margin-box geometry on every page — preserving the
            // element's CSS (font, color, padding, …) end-to-end.
            //
            // The plain-text extraction kept for backward compat
            // (Issue 52's tests assert this surface) — the margin-box
            // resolver prefers the box-tree hoist when both are
            // available.
            //
            // The element's subtree is not recursed into for body
            // emission, but `string-set` declarations on descendants
            // are also ignored (a running element is conceptually
            // out-of-flow — its content is the running element's
            // text, not separate page-anchored captures).
            if let PositionValue::Running(name) = &style.position {
                let text = element_text_content(doc, node);
                ctx.running_elements.insert(name.clone(), text);
                // Issue 286 — hoist the element's subtree into the
                // arena. Issue 287 — honour the running element's
                // computed `display` so a `<footer style="position:
                // running(footer); display: flex">` carrier becomes a
                // `Box::Flex` (not a `Box::Block`), preserving the
                // flex / grid / table semantics at margin-box re-paint
                // time. The pre-Issue-287 hoist forced every running
                // element to `Box::Block`, dropping `display: flex` on
                // the floor and collapsing the invoice's two-column
                // footer band to a single inline line.
                let mut subtree_children: Vec<BoxId> = Vec::new();
                build_children(doc, styles, node, &style, arena, &mut subtree_children, ctx);
                match style.display {
                    // Issue 438 — a grid carrier hoists the same way as a
                    // flex carrier: grid items are blockified
                    // (`wrap_flex_items`) and the container is a
                    // `Box::Flex` carrier the taffy bridge promotes to
                    // `taffy::Display::Grid` by reading `style.display`.
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => {
                        // `wrap_flex_items` may push anonymous-block
                        // wrappers into the arena; compute `body_id`
                        // AFTER it so the carrier's index is correct.
                        let subtree_children = wrap_flex_items(arena, subtree_children, &style);
                        let body_id = BoxId(arena.boxes.len() as u32);
                        arena.boxes.push(Box::Flex {
                            children: subtree_children,
                            style: style.clone(),
                            dom_node: Some(node),
                        });
                        arena.running_elements.insert(name.clone(), body_id);
                    }
                    _ => {
                        // Default / `display: block` (and any non-flex
                        // non-table display the v1 hoist treats as
                        // block) — keep the Issue 286 disposition.
                        let subtree_children = wrap_inline_runs(arena, subtree_children, &style);
                        let body_id = BoxId(arena.boxes.len() as u32);
                        arena.boxes.push(Box::Block {
                            children: subtree_children,
                            style: style.clone(),
                            dom_node: Some(node),
                        });
                        arena.running_elements.insert(name.clone(), body_id);
                    }
                }
                return;
            }

            // Issue 52 — `string-set: <name> content()`. Capture the
            // element's text content into the named string. The
            // element still renders in body flow (the capture is
            // additive); the page-flow loop maps the originating DOM
            // node onto a page later, and the margin-box emitter folds
            // (captures, node→page) into a per-page rolling map.
            for entry in &style.string_set {
                let text = element_text_content(doc, node);
                ctx.string_set_captures.push(StringSetCapture {
                    node,
                    name: entry.name.clone(),
                    value: text,
                });
            }

            // Issue 54 — record this element in the PDF outline-
            // bookmark list if it's an `<h1>`–`<h6>` heading. The
            // capture is keyed on the originating DOM node id so
            // the page-flow loop can later resolve it to a
            // `(page_idx, x, y)` position via the same plumbing
            // Issue 53 uses for `element_ids`. We record **before**
            // dispatching on `display` so a heading with
            // `display: inline` (rare but allowed — e.g.
            // `<h1 style="display:inline">`) still produces a
            // bookmark. `display: none` headings are skipped
            // implicitly: they generate no box, so the page-flow
            // loop never finds a position for the entry and the
            // emit pass drops it from the tree. We additionally
            // honour the `no-bookmark` class opt-out documented
            // on [`HeadingEntry`].
            if !matches!(style.display, Display::None) {
                record_heading_outline(ctx, doc, node, local_name);
            }

            // Issue 57 — `float: left | right` (CSS 2.1 §9.5). The
            // element renders as a block-level box regardless of its
            // declared `display` (CSS 2.1 §9.7 — "If float has a value
            // other than none, the box is floated and display is set
            // to block"). We route the box through the standard
            // `Display::Block` path so taffy sizes it normally; the
            // page assembler later reads `BuildResult::floats` to
            // reposition the box against the containing-block margin
            // and to re-flow surrounding inline lines around its
            // exclusion zone. Phase 3 ships single-side single-float
            // wrap-around — see DEVIATIONS.md 57.2 for the
            // multiple-stacked-floats deferral.
            let figure_float_side = match style.float {
                FloatValue::Left | FloatValue::Right => Some(style.float),
                FloatValue::None_ | FloatValue::Footnote => None,
                // Issue 112 — logical-direction floats are resolved to
                // physical `Left` / `Right` by the compute pass'
                // `fixup_logical_floats` (CSS Logical Properties 1 §3,
                // closes DEVIATIONS 57.4); they must never reach the
                // box-tree builder. Defensive arm: collapse to `None`
                // so the box still lays out if the resolver was bypassed.
                FloatValue::InlineStart | FloatValue::InlineEnd => None,
            };

            // CSS Display 3 §3.3 ("Display Property Blockification") +
            // CSS 2.1 §9.7. A box that is floated (Issue 57) or
            // absolutely positioned (Issue 248) has its used `display`
            // outside axis forced to `block`; the inside axis is
            // preserved. Operationally:
            //
            //   inline           → block
            //   inline-block     → block       (flow-root collapses to flow)
            //   inline-flex      → flex
            //   inline-table     → table
            //
            // Hoisting this as a single pre-dispatch transformation
            // lets each per-FC constructor handle the routed-in case
            // uniformly with naturally-block-outside elements. Float
            // entry push fires through the same `figure_float_side`
            // parameter; abs-pos has `figure_float_side = None` so no
            // float entry is recorded (only Block actually records,
            // see `block::construct`). For Block-outside variants and
            // the `display: none` / internal-table types
            // `outside()` / `inside()` return `None` and the original
            // value is preserved verbatim.
            let blockify = figure_float_side.is_some()
                || matches!(
                    style.position,
                    PositionValue::Absolute | PositionValue::Fixed
                );
            let effective_display =
                match (blockify, style.display.outside(), style.display.inside()) {
                    (
                        true,
                        Some(otisk_style::computed::style::DisplayOutside::Inline),
                        Some(inside),
                    ) => Display::from_parts(
                        otisk_style::computed::style::DisplayOutside::Block,
                        inside,
                    ),
                    _ => style.display,
                };

            match effective_display {
                Display::None => {
                    // CSS Display 3 §2: subtree not rendered. Skip.
                }
                Display::Block => {
                    super::block::construct(
                        arena,
                        doc,
                        styles,
                        node,
                        style,
                        local_name,
                        figure_float_side,
                        out,
                        ctx,
                    );
                }
                // Grid containers share the flex constructor: both blockify
                // their items and emit a `Box::Flex` carrier. The taffy
                // bridge reads `style.display` and promotes a grid
                // carrier's taffy node to `taffy::Display::Grid`.
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => {
                    super::flex::construct(arena, doc, styles, node, style, local_name, out, ctx);
                }
                // Issue 38 — CSS 2.1 §17 table-related display values
                // route through `Box::Table { kind, .. }`. The kind tag
                // mirrors the computed display so Issue 39's layout
                // pass can dispatch on it without re-reading
                // `style.display`.
                //
                // Phase 2 anonymous-table HTML fixup (CSS 2.1 §17.2.1
                // "Anonymous table objects" — wrapping stray content
                // in anonymous `table-row` / `table-cell` boxes when a
                // table parent has the wrong child shape) is
                // deliberately deferred to Phase 3. Phase 2 emits a
                // `Box::Table` for every element whose computed
                // `display` is one of the ten variants, and uses
                // `wrap_inline_runs` to collapse stray text inside a
                // table sub-tree into anonymous *blocks* (not table
                // cells). The full fixup pass lands later — this
                // issue is cascade-only and the layout pass (Issue
                // 39) will surface any cases where the simpler
                // wrapping is observably wrong.
                Display::Table
                | Display::InlineTable
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableRow
                | Display::TableCell
                | Display::TableColumnGroup
                | Display::TableColumn
                | Display::TableCaption => {
                    super::table::construct(arena, doc, styles, node, style, local_name, out, ctx);
                }
                Display::Inline | Display::InlineBlock => {
                    super::inline::construct(arena, doc, styles, node, style, local_name, out, ctx);
                }
            }
        }
        NodeKind::Text(s) => {
            // Whitespace stripping per CSS Text 3 §4.1.1: an
            // all-whitespace text node between block siblings collapses
            // to nothing. If the parent has *no* block-level sibling,
            // whitespace text is preserved (the parent is an
            // inline-natural container — `<p>foo bar</p>` — where the
            // space carries meaning).
            //
            // Issue 401 — "whitespace" means the CSS collapsible set
            // (space / tab / CR / LF / FF), NOT Unicode whitespace: an
            // `&nbsp;`-only node is real content and survives. And the
            // strip only applies when the governing `white-space` mode
            // (the parent's — text nodes share the parent's style
            // entry, see below) actually collapses the characters:
            // `pre` / `pre-wrap` preserve everything; `pre-line`
            // preserves newline-containing nodes.
            if parent_has_block_sibling
                && should_strip_inter_block_whitespace(s, parent_style_for_anon.white_space)
            {
                return;
            }
            // The text run itself takes the parent's style for `color`
            // / `font-*` inheritance. Since the cascade pass only
            // populates `styles` for elements, text nodes share the
            // parent's entry — which is what `parent_style_for_anon`
            // already points at.
            let id = BoxId(arena.boxes.len() as u32);
            // Issue 45 — resolve the BCP-47 `lang` attribute by walking
            // ancestor elements. Recorded onto every text run so the
            // inline-layout pass can pick the active hyphenator without
            // re-walking the DOM. `None` means "no ancestor declared a
            // recognised language"; the K-P pipeline then treats this
            // run as language-agnostic regardless of `hyphens: auto`.
            let lang = resolve_lang_for_text(doc, node);
            arena.boxes.push(Box::Text {
                text: s.clone(),
                style: parent_style_for_anon.clone(),
                dom_node: node,
                lang,
                page_counter_refs: Vec::new(),
                target_counter_refs: Vec::new(),
                leader_refs: Vec::new(),
            });
            out.push(id);
        }
        // Document / Doctype / Comment / ProcessingInstruction:
        // boxgenerated nothing. We don't even recurse into Document
        // because the top-level builder is what called us; nested
        // Document nodes are impossible in the html5ever tree.
        NodeKind::Document
        | NodeKind::Doctype { .. }
        | NodeKind::Comment(_)
        | NodeKind::ProcessingInstruction(_) => {}
    }
}

/// Wrap every contiguous run of inline / text children of a flex
/// container in an anonymous block — CSS Flexbox 1 §4 "blockification" of
/// flex items.
///
/// Implementation note: the anonymous-block rule used for block parents
/// (`box_tree::anon::wrap_inline_runs`) only fires when block + inline
/// children are *mixed*; a flex container's all-inline children would
/// otherwise stay inline and the taffy bridge would not be able to emit
/// a flex item for them. We re-use the same anonymous-block ctor (it
/// already inherits the right computed-style fields) but force the wrap
/// even when no block sibling is present.
pub(super) fn wrap_flex_items(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    // Block-natural children (Block / Flex / Table / Image / Svg) are
    // already valid flex items on their own; only inline / inline-block
    // element children and contiguous text runs need wrapping. If every
    // child is already block-natural we can skip the wrap entirely —
    // byte-identical fast path for the common `<flex><div>…</div>…</flex>`
    // shape exercised by the `flexbox_row` parity fixture.
    let all_block_natural = children.iter().all(|c| {
        matches!(
            arena.get(*c),
            Box::Block { .. }
                | Box::Flex { .. }
                | Box::Table { .. }
                | Box::Image { .. }
                | Box::Svg { .. }
        )
    });
    if all_block_natural {
        return children;
    }
    // Per CSS Flexbox 1 §4: each in-flow element child becomes its own
    // flex item; each contiguous text-run sequence between element
    // children is collapsed into ONE anonymous block container flex item.
    // See `push_anon_block_for_flex` for the per-child policy.
    use crate::anon::push_anon_block_for_flex;
    push_anon_block_for_flex(arena, children, parent_style)
}

/// Issue 60 — parse the `colspan` / `rowspan` HTML attributes off a
/// `<td>` / `<th>` element. Returns `(colspan, rowspan, rs_sentinel)`
/// where `colspan` / `rowspan` are clamped into the `1..=u32::MAX`
/// range. Missing attributes return `1`. Negative / non-numeric values
/// clamp to `1` — matching HTML §4.9.11 "Reflecting content attributes"
/// rules for `unsigned long` reflection (the spec lets browsers also
/// handle negative as `1`, which is what every UA does in practice).
///
/// Issue 87 (60.4) — `rowspan="0"` is HTML's "span to end of row-group"
/// sentinel (§4.9.11). The concrete row-count is resolved by the
/// table-layout pass once it knows how many rows the containing
/// `<thead>` / `<tbody>` / `<tfoot>` carries. We surface the sentinel
/// via the third tuple component (`true` ⇒ caller stores the cell into
/// `arena.cell_rowspan_sentinels`); the numeric `rowspan` keeps the
/// placeholder `1` so existing grid-construction code stays well-typed
/// when it consults `cell_span()` and the sentinel set isn't checked
/// (every code path that reads `cell_span()` is paired with a sentinel
/// check at layout time).
pub(super) fn cell_spans_from_attrs(doc: &Document, node_id: NodeId) -> (u32, u32, bool) {
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return (1, 1, false);
    };
    let mut colspan: u32 = 1;
    let mut rowspan: u32 = 1;
    let mut rowspan_sentinel = false;
    for (k, v) in attrs {
        let name: &str = &k.local;
        match name {
            "colspan" => {
                colspan = parse_span_attr(v);
            }
            "rowspan" => {
                // `rowspan="0"` is the HTML "span to end of row-group"
                // sentinel — detect it BEFORE the clamp-to-1 path
                // collapses zero values. Whitespace-trimmed, ASCII-
                // decimal `"0"` (any number of leading zeros) is the
                // recognised form per §2.4.4.2 "rules for parsing
                // non-negative integers".
                if is_literal_zero(v) {
                    rowspan_sentinel = true;
                    rowspan = 1;
                } else {
                    rowspan = parse_span_attr(v);
                }
            }
            _ => {}
        }
    }
    (colspan, rowspan, rowspan_sentinel)
}

/// `true` if `v` (after trimming ASCII whitespace) is an ASCII-decimal
/// representation of zero (`"0"`, `"00"`, `"+0"` etc.). Used to detect
/// the `rowspan="0"` sentinel before the generic `parse_span_attr`
/// collapses zero / negative inputs to `1`. Non-numeric strings, signs
/// other than `+`, and any value with a non-zero digit return `false`.
fn is_literal_zero(v: &str) -> bool {
    let t = v.trim();
    if t.is_empty() {
        return false;
    }
    let bytes = t.as_bytes();
    let mut i = 0;
    if bytes[0] == b'+' {
        i = 1;
    }
    if i >= bytes.len() {
        return false;
    }
    while i < bytes.len() {
        if bytes[i] != b'0' {
            return false;
        }
        i += 1;
    }
    true
}

/// Issue 86 (60.3) — parse the `span` HTML attribute off a `<col>`
/// element. Returns the parsed value clamped into `1..=1000` per HTML
/// §4.9.3 ("a valid non-negative integer greater than zero"). Missing
/// / zero / negative / non-numeric values clamp to `1` — the same
/// rules the cell span path uses.
pub(super) fn col_span_from_attrs(doc: &Document, node_id: NodeId) -> u32 {
    let NodeKind::Element { attrs, .. } = &doc.node(node_id).kind else {
        return 1;
    };
    for (k, v) in attrs {
        if &*k.local == "span" {
            return parse_span_attr(v);
        }
    }
    1
}

/// Parse one of the HTML span attributes as an unsigned integer clamped
/// to `1..=` per HTML §4.9.11. `"0"` collapses to `1` here — callers
/// that care about the `rowspan="0"` "span to end of row-group" sentinel
/// must detect the literal zero BEFORE invoking this helper (see
/// [`cell_spans_from_attrs`]).
fn parse_span_attr(v: &str) -> u32 {
    let trimmed = v.trim();
    if trimmed.is_empty() {
        return 1;
    }
    match trimmed.parse::<i64>() {
        Ok(n) if n > 0 => {
            if n > 1_000 {
                // Defensive cap: HTML5 spec says 1000 max for colspan;
                // we apply it to both axes to keep grid allocation
                // bounded.
                1_000
            } else {
                n as u32
            }
        }
        _ => 1,
    }
}

/// Issue 38 — map a computed `Display` (table-related variants only)
/// onto the [`TableKind`] tag carried by [`Box::Table`].
///
/// Returns `TableKind::Wrapper` for both `Table` and `InlineTable` —
/// the box-tree node is the same; the cascaded `display` on the
/// carried style is what tells Issue 39's layout pass which outside
/// disposition (block vs. inline) to render with.
///
/// Insert synthetic `<br>`-style forced-break Text nodes between
/// consecutive block-shaped children of a table-cell.
///
/// The inline measurer walks `Box::Block` / `Box::Flex` / `Box::Table`
/// children of a cell transparently (Issue 38 deferred fixup at
/// `layout::inline::collect_segments_with_links`'s walk). Without
/// breakers between them, the combined inline content from two
/// sibling blocks merges into one inline run on the same line:
///
///   `<div display:table-cell><a display:block>name 1</a><a
///   display:block>org 1</a></div>` → `name 1org 1` on one line.
///
/// Per CSS 2.1 §17.5.1 each table-cell establishes a BFC and block
/// children stack vertically. Until proper block-layout-inside-cell
/// lands (an architectural change to `layout::table` —
/// `measure_cell_preferred_width` would need a block sub-pass),
/// this helper preserves the visual effect by emitting a Text node
/// `"\n"` with `white-space: pre` between consecutive blocks. The
/// inline pipeline (`layout::inline.rs` line 2284) translates that
/// newline into a forced `MINUS_INFINITE` penalty, breaking the
/// line.
///
/// Issue 259 — does `children` contain at least one block-shaped box?
///
/// "Block-shaped" mirrors the inline walker's transparent-descent set
/// at `layout::inline::collect_segments_with_links` (Issue 38 deferred
/// fixup): `Box::Block` / `Box::Flex` / `Box::Table { Wrapper }` /
/// `Box::Image` / `Box::Svg`. Note: nested table sub-pieces
/// (`Row` / `RowGroup` / `Cell` / `Caption` / `Column` / `ColumnGroup`)
/// are NOT block-shaped — they only exist inside a `Wrapper` and are
/// laid out by the table grid pass, not by block flow.
///
/// Used by the box-tree builder to tag a cell as block-bearing and
/// route it through the block-formatting-context sub-layout in
/// `layout::table` instead of the inline-only fast path.
pub(super) fn cell_has_block_child(arena: &BoxArena, children: &[BoxId]) -> bool {
    children.iter().any(|c| {
        matches!(
            arena.get(*c),
            Box::Block { .. }
                | Box::Flex { .. }
                | Box::Table {
                    kind: TableKind::Wrapper,
                    ..
                }
                | Box::Image { .. }
                | Box::Svg { .. }
        )
    })
}

/// Issue 259 — gated. Cells whose children contain ANY block-shaped
/// box (`Box::Block` / `Box::Flex` / `Box::Table { Wrapper }` /
/// `Box::Image` / `Box::Svg`) take the new sub-layout path
/// (`arena.block_bearing_cells`) and skip this helper entirely — they
/// don't need the synthetic break because the block sub-layout already
/// stacks block children with their own backgrounds, borders, padding
/// and margins. This helper now only fires for the rare residual case
/// where two block-shaped siblings happen to slip past the tag (defensive
/// degradation) — in practice, after Issue 259 lands the tag covers
/// every multi-block cell and this body is effectively dead code for
/// `cell_has_block_child(...) == false` cells.
///
/// Limitations (residual fallback only):
/// * Block backgrounds / borders / padding / margins on the cell's
///   block children are NOT rendered (the block boxes are walked
///   transparently in the inline measurer, so the page assembler
///   never sees them as block boxes).
/// * Each "line" still occupies the full cell width — block-level
///   `width` declarations on those children are ignored.
#[doc(hidden)]
pub(super) fn insert_block_break_separators(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
    parent_node: NodeId,
) -> Vec<BoxId> {
    if children.len() < 2 {
        return children;
    }
    let is_block = |arena: &BoxArena, id: BoxId| -> bool {
        matches!(
            arena.get(id),
            Box::Block { .. }
                | Box::Flex { .. }
                | Box::Table { .. }
                | Box::Image { .. }
                | Box::Svg { .. }
        )
    };
    if !children
        .windows(2)
        .any(|w| is_block(arena, w[0]) && is_block(arena, w[1]))
    {
        return children;
    }
    // Synthesise once: `<br>`-style `\n` Text node with
    // `white-space: pre`. We clone the cell's computed style so
    // `font-size` / `line-height` (which determine the synthetic line's
    // height contribution) match the surrounding cell content.
    let mut br_style = (**parent_style).clone();
    br_style.white_space = otisk_style::computed::style::WhiteSpaceValue::Pre;
    let br_style = Arc::new(br_style);

    let mut out: Vec<BoxId> = Vec::with_capacity(children.len() * 2 - 1);
    let mut prev_was_block = false;
    for c in children {
        let cur_is_block = is_block(arena, c);
        if cur_is_block && prev_was_block {
            let br_id = BoxId(arena.boxes.len() as u32);
            arena.boxes.push(Box::Text {
                text: "\n".to_string(),
                style: br_style.clone(),
                // Synthetic — attribute to the cell itself for any
                // downstream pass that keys off `dom_node`.
                dom_node: parent_node,
                lang: None,
                page_counter_refs: Vec::new(),
                target_counter_refs: Vec::new(),
                leader_refs: Vec::new(),
            });
            out.push(br_id);
        }
        out.push(c);
        prev_was_block = cur_is_block;
    }
    out
}

/// Panics on a non-table `Display`; the caller in `emit_node` only
/// invokes this after matching on the ten table variants, so any
/// fall-through here would be a logic bug.
pub(super) fn table_kind_for(display: Display) -> TableKind {
    match display {
        Display::Table | Display::InlineTable => TableKind::Wrapper,
        Display::TableRowGroup => TableKind::RowGroup,
        Display::TableHeaderGroup => TableKind::HeaderGroup,
        Display::TableFooterGroup => TableKind::FooterGroup,
        Display::TableRow => TableKind::Row,
        Display::TableCell => TableKind::Cell,
        Display::TableColumnGroup => TableKind::ColumnGroup,
        Display::TableColumn => TableKind::Column,
        Display::TableCaption => TableKind::Caption,
        other => unreachable!(
            "table_kind_for called with non-table Display::{other:?}; \
             box-tree builder must match on table variants before invoking"
        ),
    }
}

#[cfg(test)]
mod issue_256_svg_parse_tests {
    //! Issue 256 — unit tests for the inline-`<svg>` attribute parsers
    //! ([`parse_svg_length_attr`] + [`parse_svg_viewbox`]). Cover the
    //! happy-path numeric formats, the `px` suffix the SVG spec
    //! tolerates, and the comma / whitespace mix viewBox uses to
    //! separate its four numbers.
    use super::{parse_svg_length_attr, parse_svg_viewbox};

    #[test]
    fn length_attr_accepts_bare_number() {
        assert_eq!(parse_svg_length_attr("100"), Some(100.0));
        assert_eq!(parse_svg_length_attr("12.5"), Some(12.5));
        assert_eq!(parse_svg_length_attr("0"), Some(0.0));
    }

    #[test]
    fn length_attr_accepts_px_suffix() {
        assert_eq!(parse_svg_length_attr("100px"), Some(100.0));
        assert_eq!(parse_svg_length_attr(" 50px "), Some(50.0));
    }

    #[test]
    fn length_attr_rejects_unparseable() {
        assert_eq!(parse_svg_length_attr(""), None);
        assert_eq!(parse_svg_length_attr("   "), None);
        assert_eq!(parse_svg_length_attr("abc"), None);
        assert_eq!(parse_svg_length_attr("NaN"), None); // f32 parses NaN
                                                        // but is_finite filter rejects it.
        assert_eq!(parse_svg_length_attr("inf"), None);
    }

    #[test]
    fn viewbox_accepts_space_separated() {
        let parsed = parse_svg_viewbox("0 0 100 50").expect("must parse");
        assert_eq!(parsed, (0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn viewbox_accepts_comma_separated() {
        let parsed = parse_svg_viewbox("10,20,300,400").expect("must parse");
        assert_eq!(parsed, (10.0, 20.0, 300.0, 400.0));
    }

    #[test]
    fn viewbox_accepts_mixed_whitespace_and_commas() {
        let parsed = parse_svg_viewbox("  0, 0  100,  50 ").expect("must parse");
        assert_eq!(parsed, (0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn viewbox_rejects_short_input() {
        assert_eq!(parse_svg_viewbox("0 0 100"), None);
        assert_eq!(parse_svg_viewbox(""), None);
    }

    #[test]
    fn viewbox_rejects_non_numeric() {
        assert_eq!(parse_svg_viewbox("0 0 abc 50"), None);
    }
}

#[cfg(test)]
mod issue_266_inline_svg_hash_tests {
    //! Issue 266 — unit tests for the inline-`<svg>` canonical-content-
    //! hash function ([`compute_inline_svg_hash`]). These tests pin
    //! determinism (two calls on the same input produce the same key)
    //! and cascade-distinctness (changing any `SvgCascade` field
    //! changes the key, so cascade-different inline `<svg>` payloads
    //! cannot false-positive-dedupe).
    use super::compute_inline_svg_hash;
    use otisk_svg::SvgCascade;

    fn cascade_default() -> SvgCascade {
        SvgCascade {
            font_family: "Times New Roman".to_owned(),
            font_size: 12.0,
            current_color: [0, 0, 0],
        }
    }

    #[test]
    fn hash_is_deterministic_across_calls() {
        let bytes = b"<svg xmlns='http://www.w3.org/2000/svg'><rect width='10' height='10'/></svg>";
        let cascade = cascade_default();
        let h1 = compute_inline_svg_hash(bytes, &cascade);
        let h2 = compute_inline_svg_hash(bytes, &cascade);
        assert_eq!(
            h1, h2,
            "same bytes + same cascade must produce byte-identical hash",
        );
    }

    #[test]
    fn hash_is_distinct_across_body_bytes() {
        let cascade = cascade_default();
        let h1 = compute_inline_svg_hash(b"<svg><rect/></svg>", &cascade);
        let h2 = compute_inline_svg_hash(b"<svg><circle/></svg>", &cascade);
        assert_ne!(
            h1, h2,
            "different inline-`<svg>` bodies must hash to different keys",
        );
    }

    #[test]
    fn hash_is_distinct_across_current_color() {
        let bytes = b"<svg><path stroke='currentColor'/></svg>";
        let red = SvgCascade {
            current_color: [255, 0, 0],
            ..cascade_default()
        };
        let blue = SvgCascade {
            current_color: [0, 0, 255],
            ..cascade_default()
        };
        let h_red = compute_inline_svg_hash(bytes, &red);
        let h_blue = compute_inline_svg_hash(bytes, &blue);
        assert_ne!(
            h_red, h_blue,
            "identical SVG bytes under different `current_color` MUST \
             hash distinctly — the cascade-aware dedup relies on this \
             invariant (Issue 266 acceptance)",
        );
    }

    #[test]
    fn hash_is_distinct_across_font_family() {
        let bytes = b"<svg><text>hi</text></svg>";
        let c_a = SvgCascade {
            font_family: "Inter".to_owned(),
            ..cascade_default()
        };
        let c_b = SvgCascade {
            font_family: "Times New Roman".to_owned(),
            ..cascade_default()
        };
        assert_ne!(
            compute_inline_svg_hash(bytes, &c_a),
            compute_inline_svg_hash(bytes, &c_b),
            "different `font_family` salt must produce different keys",
        );
    }

    #[test]
    fn hash_is_distinct_across_font_size() {
        let bytes = b"<svg><text>hi</text></svg>";
        let c_a = SvgCascade {
            font_size: 12.0,
            ..cascade_default()
        };
        let c_b = SvgCascade {
            font_size: 14.0,
            ..cascade_default()
        };
        assert_ne!(
            compute_inline_svg_hash(bytes, &c_a),
            compute_inline_svg_hash(bytes, &c_b),
            "different `font_size` salt must produce different keys",
        );
    }

    #[test]
    fn hash_length_prefix_blocks_concatenation_collisions() {
        // Two cascades whose serialised salt would otherwise overlap
        // if the encoding skipped the length prefix on `font_family`.
        // ("A" + 12.0 + RGB) vs ("" + 12.0 + RGB) — without the length
        // prefix the trailing bytes could be made to collide; with the
        // prefix the keys differ.
        let bytes = b"<svg/>";
        let c_a = SvgCascade {
            font_family: "A".to_owned(),
            font_size: 12.0,
            current_color: [0, 0, 0],
        };
        let c_b = SvgCascade {
            font_family: String::new(),
            font_size: 12.0,
            current_color: [0, 0, 0],
        };
        assert_ne!(
            compute_inline_svg_hash(bytes, &c_a),
            compute_inline_svg_hash(bytes, &c_b),
        );
    }
}

#[cfg(test)]
mod issue_367_image_orientation_tests {
    //! Issue 367 — the box tree sizes an `<img>` from the
    //! orientation-corrected display dimensions. `from-image` honours
    //! the EXIF axis swap (orientations 5–8); `none` opts out; an
    //! explicit `<angle>` substitutes the author transform.
    use super::image_display_dims;
    use otisk_image::DecodedImage;
    use otisk_style::css::property::{ImageOrientationRotation, ImageOrientationValue};

    /// Stored 4×5 JPEG carrier with a chosen EXIF orientation. Bytes are
    /// irrelevant for the dimension calculation, so a placeholder magic
    /// is fine.
    fn jpeg(orientation: u8) -> DecodedImage {
        DecodedImage::Jpeg {
            bytes: vec![0xFF, 0xD8, 0xFF],
            width: 4,
            height: 5,
            orientation,
        }
    }

    #[test]
    fn from_image_swaps_axes_for_90_270_family() {
        // Identity / mirror / 180° → no swap (4×5).
        for ori in [1, 2, 3, 4] {
            assert_eq!(
                image_display_dims(&jpeg(ori), ImageOrientationValue::FromImage),
                (4, 5),
                "ori {ori}"
            );
        }
        // 90° / 270° family → swapped (5×4).
        for ori in [5, 6, 7, 8] {
            assert_eq!(
                image_display_dims(&jpeg(ori), ImageOrientationValue::FromImage),
                (5, 4),
                "ori {ori}"
            );
        }
    }

    #[test]
    fn none_override_keeps_stored_axes() {
        // `image-orientation: none` ignores EXIF entirely, even for an
        // orientation-6 source — the stored 4×5 axes are preserved.
        assert_eq!(
            image_display_dims(&jpeg(6), ImageOrientationValue::None_),
            (4, 5)
        );
    }

    #[test]
    fn angle_override_swaps_by_quarter_turn_parity() {
        // A 90° author rotation swaps axes regardless of EXIF (here
        // EXIF is identity).
        let q1 = ImageOrientationValue::Rotation(ImageOrientationRotation {
            quarter_turns: 1,
            flip: false,
        });
        assert_eq!(image_display_dims(&jpeg(1), q1), (5, 4));
        // A 180° author rotation does not swap.
        let q2 = ImageOrientationValue::Rotation(ImageOrientationRotation {
            quarter_turns: 2,
            flip: false,
        });
        assert_eq!(image_display_dims(&jpeg(1), q2), (4, 5));
    }
}
