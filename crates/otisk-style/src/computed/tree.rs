//! Document-order traversal that produces a [`StyleMap`].
//!
//! For each element we need its parent's already-computed style to
//! resolve `em`/`rem`/`%`/inheritance. The cleanest way is a recursive
//! DFS over `Document::children` starting at the root: we always reach a
//! parent before any of its descendants.
//!
//! The output is a [`BTreeMap`] keyed by [`NodeId`] so iteration order is
//! deterministic (same guarantee as the cascade output in Issue 13).
//! Each value is `Arc<ComputedStyle>` so Issue 15 (box tree) can share
//! styles across fragments without cloning.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::computed::style::{ComputedStyle, SharedStyle};
use crate::computed::ua_defaults::UA_STYLESHEET;
use crate::css::cascade::{
    cascade_with_pseudos, MatchedRules, Origin, PseudoKind, PseudoMatchedRules,
};
use crate::css::parse::{parse_stylesheet, Stylesheet};
use otisk_dom::{Document, NodeId, NodeKind};

/// Deterministic style map. Keys are element [`NodeId`]s in document
/// order; values are reference-counted so the box tree can share without
/// cloning.
pub type StyleMap = BTreeMap<NodeId, SharedStyle>;

/// Per-(element, pseudo) computed style map (Issue 47).
///
/// Populated by [`compute_tree`] from [`ComputeOptions::pseudo_matched`].
/// Empty when no pseudo-element rules matched any element. Keys iterate
/// in deterministic `(NodeId, PseudoKind)` order because the underlying
/// `BTreeMap` orders the tuple lexicographically.
///
/// The computed style inherits from the originating element, just like
/// an anonymous box — that's also what the CSS Generated Content 3 §2
/// spec demands ("the pseudo-element inherits from the element").
pub type PseudoStyleMap = BTreeMap<(NodeId, PseudoKind), SharedStyle>;

/// Inputs to [`compute_tree`] beyond the document and its matched rules.
///
/// `Default` computes element styles only, with no colour registries:
/// no pseudo-element pass, the naive `(1-c)(1-k)` collapse for
/// `cmyk(...)` / `color(--name ...)`, and no `background_spot`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComputeOptions<'a> {
    /// Rules the cascade matched on `::before` / `::after` (the second
    /// half of [`cascade_with_ua_pseudos`]). With `None` the returned
    /// [`PseudoStyleMap`] is empty.
    pub pseudo_matched: Option<&'a PseudoMatchedRules>,
    /// The document's ICC profile registry. With it, `cmyk(...)` and
    /// `color(--name ...)` declarations reach `ComputedStyle.color`
    /// through the ICC transform instead of the naive collapse.
    pub icc_registry: Option<&'a otisk_color::IccProfileRegistry>,
    /// The document's spot-colour registry. With it, a
    /// `spot-color(<name> [, tint])` background that names a registered
    /// ink populates `ComputedStyle::background_spot`.
    pub spot_registry: Option<&'a otisk_color::SpotColorRegistry>,
}

/// Compute the [`StyleMap`] for every element in `doc`, plus the
/// [`PseudoStyleMap`] for every `(element, ::before | ::after)` pair in
/// [`ComputeOptions::pseudo_matched`].
///
/// Walks the DOM in document order so parents land in the map before
/// their children, then computes each element against its parent's
/// already-resolved style.
///
/// `matched` must be the cascade output for `doc` against a stylesheet
/// that *already includes* the UA defaults (use [`cascade_with_ua`] or
/// [`cascade_with_ua_pseudos`]).
///
/// A pseudo-element style inherits from the *originating element*'s
/// computed style (CSS Generated Content 3 §2), and its matched
/// declarations apply on top through the same
/// [`crate::computed::compute::compute`] pass, so it honours
/// `font-size: 2em`, `color: red`, etc. exactly as a real element would.
/// A pair without matched rules gets no entry; the box-tree builder
/// treats a missing entry as `content: normal` (no synthetic box).
#[must_use]
pub fn compute_tree(
    doc: &Document,
    matched: &MatchedRules,
    opts: &ComputeOptions<'_>,
) -> (StyleMap, PseudoStyleMap) {
    let mut out: StyleMap = BTreeMap::new();
    let root_default = ComputedStyle::default();
    let root_font_size = resolve_root_font_size(doc, matched, &root_default, opts);

    walk(
        doc,
        doc.root,
        &root_default,
        matched,
        root_font_size,
        opts,
        &mut out,
    );

    // Pseudo-element pass. `BTreeMap` iteration order over the key tuple
    // is deterministic, so the resulting map is reproducible.
    let mut pseudo_out: PseudoStyleMap = BTreeMap::new();
    for ((node_id, kind), decls) in opts.pseudo_matched.into_iter().flatten() {
        let parent_style = out.get(node_id).map(|a| (**a).clone()).unwrap_or_default();
        let style = crate::computed::compute::compute(
            decls,
            &parent_style,
            root_font_size,
            opts.icc_registry,
            opts.spot_registry,
        );
        pseudo_out.insert((*node_id, *kind), Arc::new(style));
    }

    (out, pseudo_out)
}

/// Two-pass companion to [`crate::css::cascade::cascade`]: parses the UA default stylesheet
/// and the author stylesheet, runs cascade against both with the UA
/// origin marked lower-priority, and returns the merged [`MatchedRules`].
///
/// Keeping this separate from Issue 13's `cascade()` means that function
/// stays a pure "one stylesheet → MatchedRules" transform. The price is
/// running the matcher twice; with a ≤ 50-declaration UA sheet this is
/// negligible.
#[must_use]
pub fn cascade_with_ua(doc: &Document, author: &Stylesheet) -> MatchedRules {
    let (regular, _pseudos) = cascade_with_ua_pseudos(doc, author);
    regular
}

/// Same as [`cascade_with_ua`] but also returns the per-pseudo-element
/// [`PseudoMatchedRules`] (Issue 47). The UA stylesheet contains no
/// pseudo-element rules in Phase 3, but the path is symmetric in case a
/// future Issue lands UA `::before` defaults (e.g. list markers in
/// `::before`).
#[must_use]
pub fn cascade_with_ua_pseudos(
    doc: &Document,
    author: &Stylesheet,
) -> (MatchedRules, PseudoMatchedRules) {
    let ua = parse_stylesheet(UA_STYLESHEET);
    cascade_layered_with_pseudos(doc, &ua, author)
}

/// Internal: run `cascade_with_pseudos` for both stylesheets and merge
/// with the UA origin overridden to [`Origin::UserAgent`].
///
/// `pub(crate)` so tests can inject a synthetic UA sheet through the
/// same origin-override path (Issue 410 pins that a UA `!important`
/// beats an author `!important` — unobservable via [`cascade_with_ua`]
/// because the real UA sheet declares no `!important`).
pub(crate) fn cascade_layered_with_pseudos(
    doc: &Document,
    ua: &Stylesheet,
    author: &Stylesheet,
) -> (MatchedRules, PseudoMatchedRules) {
    let (mut ua_matched, mut ua_pseudo) = cascade_with_pseudos(doc, ua);
    // Re-stamp every UA declaration's origin so the cascade key sorts it
    // *below* author rules. `cascade()` emits everything as `Author`; the
    // override is what makes the layering work.
    for decls in ua_matched.values_mut() {
        for d in decls {
            d.key.origin = Origin::UserAgent;
        }
    }
    for decls in ua_pseudo.values_mut() {
        for d in decls {
            d.key.origin = Origin::UserAgent;
        }
    }
    let (author_matched, author_pseudo) = cascade_with_pseudos(doc, author);

    // Merge regular rules.
    let mut out: MatchedRules = BTreeMap::new();
    for (id, ua_decls) in &ua_matched {
        out.insert(*id, ua_decls.clone());
    }
    for (id, author_decls) in &author_matched {
        out.entry(*id)
            .or_default()
            .extend(author_decls.iter().cloned());
    }
    for v in out.values_mut() {
        v.sort_by_key(|m| m.key);
    }

    // Merge pseudo rules with the same precedence-via-key invariant.
    let mut pseudo_out: PseudoMatchedRules = BTreeMap::new();
    for (key, ua_decls) in &ua_pseudo {
        pseudo_out.insert(*key, ua_decls.clone());
    }
    for (key, author_decls) in &author_pseudo {
        pseudo_out
            .entry(*key)
            .or_default()
            .extend(author_decls.iter().cloned());
    }
    for v in pseudo_out.values_mut() {
        v.sort_by_key(|m| m.key);
    }

    (out, pseudo_out)
}

/// Compute the document root element's font-size before walking the rest
/// of the tree. We need this for `rem` resolution on descendants.
fn resolve_root_font_size(
    doc: &Document,
    matched: &MatchedRules,
    default: &ComputedStyle,
    opts: &ComputeOptions<'_>,
) -> f32 {
    if let Some(root_elem) = first_element_child(doc, doc.root) {
        if let Some(decls) = matched.get(&root_elem) {
            // Bootstrap: resolve the root with itself as the "root font
            // size" — the only `font-size` rule on the root resolves
            // against the default if it uses `em`, or yields its own
            // value if absolute.
            let s = crate::computed::compute::compute(
                decls,
                default,
                default.font_size,
                opts.icc_registry,
                opts.spot_registry,
            );
            return s.font_size;
        }
    }
    default.font_size
}

fn first_element_child(doc: &Document, parent: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(parent).first_child;
    while let Some(id) = cur {
        if matches!(doc.node(id).kind, NodeKind::Element { .. }) {
            return Some(id);
        }
        cur = doc.node(id).next_sibling;
    }
    None
}

fn walk(
    doc: &Document,
    node: NodeId,
    parent_style: &ComputedStyle,
    matched: &MatchedRules,
    root_font_size: f32,
    opts: &ComputeOptions<'_>,
    out: &mut StyleMap,
) {
    let is_element = matches!(doc.node(node).kind, NodeKind::Element { .. });

    // The synthetic Document root (NodeId(0)) isn't an element; skip it
    // but recurse into its children using `parent_style` as the seed.
    let style_for_children: ComputedStyle = if is_element {
        let empty = Vec::new();
        let decls = matched.get(&node).unwrap_or(&empty);
        let style = crate::computed::compute::compute(
            decls,
            parent_style,
            root_font_size,
            opts.icc_registry,
            opts.spot_registry,
        );
        let shared: SharedStyle = Arc::new(style.clone());
        out.insert(node, shared);
        style
    } else {
        parent_style.clone()
    };

    let mut child = doc.node(node).first_child;
    while let Some(c) = child {
        walk(
            doc,
            c,
            &style_for_children,
            matched,
            root_font_size,
            opts,
            out,
        );
        child = doc.node(c).next_sibling;
    }
}

/// Snapshot helper for the determinism test. Renders the map to a
/// stable, line-oriented string. Same format choice as
/// [`crate::css::cascade::format_matched`]: one line per
/// element, fields in fixed order.
#[must_use]
pub fn format_style_map(doc: &Document, map: &StyleMap) -> String {
    use crate::computed::style::format_computed;
    use std::fmt::Write as _;
    let mut out = String::new();
    for (id, style) in map {
        let tag = match &doc.node(*id).kind {
            NodeKind::Element { local_name, .. } => local_name.to_string(),
            _ => "<non-element>".to_owned(),
        };
        let _ = writeln!(out, "node={} tag={} {}", id.0, tag, format_computed(style));
    }
    out
}
