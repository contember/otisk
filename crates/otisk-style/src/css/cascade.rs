//! Cascade per CSS Cascading and Inheritance Level 4 §6.
//!
//! Per-element collection: walk every rule, run
//! [`selectors::matching::matches_selector`] on each selector
//! individually (so we get *that* selector's specificity, not the
//! whole list's max), and on match push every declaration into the
//! element's collection with its associated [`MatchKey`] sort key.
//! Inside each element's list, sort by:
//!
//! 1. **Origin and importance** — the combined eight-bucket order of
//!    CSS Cascade §6.1 (the engine uses six: it has no animation or
//!    transition origins). The `!important` buckets *reverse* origin
//!    precedence, so UA `!important` outranks author `!important`:
//!
//!    ```text
//!    UA normal < user normal < author normal
//!             < author !important < user !important < UA !important
//!    ```
//!
//!    See [`MatchKey::precedence`]. The cascade pass itself only emits
//!    author rules; [`crate::computed::tree`] re-stamps UA-sheet
//!    declarations with [`Origin::UserAgent`] before the merge sort.
//! 2. **Specificity** — per CSS Selectors 4 §17. We use
//!    [`selectors::parser::Selector::specificity`], the precomputed `u32`
//!    encoding `(0, A, B, C)` packed as the Servo `selectors` crate
//!    stores it. Higher = stronger.
//! 3. **Source order** — `(rule.source_order, declaration_index)`, lower
//!    sorts earlier so the *later* declaration ends up at the end of the
//!    vec. (CSS Cascade §6.4.4.)
//!
//! Determinism: the output is a [`BTreeMap`] keyed by [`NodeId`] so
//! callers see elements in document order, and each element's
//! `Vec<MatchedDeclaration>` is sorted by the deterministic key chain
//! above. No hashing is involved.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::parser::{Component, Selector};

use crate::atom::AtomString;
use crate::css::parse::{ParsedDeclaration, Stylesheet};
use crate::css::property::Property;
use crate::selectors::{ElementRef, GsSelectorImpl, PseudoElement};
use otisk_dom::{Document, NodeId, NodeKind};

/// Where a declaration came from. The cascade pass itself only emits
/// [`Origin::Author`]; [`crate::computed::tree`] re-stamps UA-sheet
/// declarations to [`Origin::UserAgent`] before the merge.
///
/// The derived `Ord` (UA < user < author) is only the *normal*-bucket
/// half of CSS Cascade 4 §6.1 — `!important` buckets reverse it. Never
/// compare `Origin` directly for cascade precedence; go through
/// [`MatchKey::precedence`].
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Origin {
    /// CSS Cascade Level 4 §6.1 "user-agent" origin — the engine's UA
    /// default stylesheet (see [`crate::computed::tree::cascade_with_ua`]).
    UserAgent = 0,
    /// CSS Cascade Level 4 §6.1 "user" origin. *Not* used yet.
    User = 1,
    /// CSS Cascade Level 4 §6.1 "author" origin — everything the
    /// document supplies (stylesheets and inline `style` attributes).
    Author = 2,
}

/// CSS selector specificity, copied verbatim from
/// [`selectors::parser::Selector::specificity`]. The Servo crate packs
/// `(A, B, C)` into a single `u32` such that higher = stronger; we keep
/// the packed form because it sorts the right way directly.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Specificity(pub u32);

/// Composite sort key for one matched declaration.
///
/// All components are `Copy`. The explicit [`Ord`] compares the
/// combined origin-importance [`MatchKey::precedence`] rank first —
/// the eight-bucket order of CSS Cascade Level 4 §6.1, of which the
/// engine uses six (no animation / transition origins). Crucially the
/// `!important` buckets *reverse* origin precedence, so a derived
/// field-order comparison over `(origin, important, …)` would be
/// spec-wrong (it would let author `!important` outrank UA
/// `!important`). After the precedence rank, ties resolve by
/// `specificity`, then `source_order`, then `decl_index`.
///
/// Important detail: we *include* `decl_index` (the declaration's
/// position within its rule's `declarations` vec) so two `!important`
/// declarations for the same property on the same selector still
/// resolve deterministically — later wins, as the spec demands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatchKey {
    pub origin: Origin,
    /// `true` for `!important`. Importance does not simply sort above
    /// non-important within the same origin — it selects the §6.1
    /// bucket via [`MatchKey::precedence`], and the important buckets
    /// reverse origin order (UA `!important` strongest of all).
    pub important: bool,
    pub specificity: Specificity,
    pub source_order: u32,
    pub decl_index: u32,
}

impl MatchKey {
    /// CSS Cascade Level 4 §6.1 origin-and-importance precedence rank.
    /// Higher rank wins. The normal buckets order UA < user < author;
    /// the `!important` buckets sit above all of them and *reverse*
    /// origin precedence:
    ///
    /// | rank | bucket               |
    /// |------|----------------------|
    /// | 0    | user-agent normal    |
    /// | 1    | user normal          |
    /// | 2    | author normal        |
    /// | 3    | author `!important`  |
    /// | 4    | user `!important`    |
    /// | 5    | user-agent `!important` |
    ///
    /// (§6.1 specifies eight buckets; the engine has no animation or
    /// transition origins, so those two never occur.) The mapping is
    /// injective — a rank uniquely identifies `(origin, important)` —
    /// so [`Ord`] below stays consistent with the derived [`PartialEq`].
    #[must_use]
    pub fn precedence(origin: Origin, important: bool) -> u8 {
        match (origin, important) {
            (Origin::UserAgent, false) => 0,
            (Origin::User, false) => 1,
            (Origin::Author, false) => 2,
            (Origin::Author, true) => 3,
            (Origin::User, true) => 4,
            (Origin::UserAgent, true) => 5,
        }
    }
}

impl Ord for MatchKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        Self::precedence(self.origin, self.important)
            .cmp(&Self::precedence(other.origin, other.important))
            .then_with(|| self.specificity.cmp(&other.specificity))
            .then_with(|| self.source_order.cmp(&other.source_order))
            .then_with(|| self.decl_index.cmp(&other.decl_index))
    }
}

impl PartialOrd for MatchKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// One declaration that matched an element. Cloning is cheap — the
/// property carries either small primitives or a single `AtomString`
/// / `String`.
#[derive(Clone, Debug)]
pub struct MatchedDeclaration {
    pub key: MatchKey,
    pub property: Property,
    /// `byte offset` of the declaration's first token in the source
    /// stylesheet, copied from [`ParsedDeclaration::source_offset`].
    /// Useful for Issue 26 diagnostics; not load-bearing.
    pub source_offset: u32,
}

/// Per-element cascade result. Deterministic iteration (BTreeMap), each
/// element's vec sorted by [`MatchKey`].
pub type MatchedRules = BTreeMap<NodeId, Vec<MatchedDeclaration>>;

/// Pseudo-element kinds the engine collects cascade rules for.
///
/// Issue 47 only honours [`Self::Before`] and [`Self::After`] — the two
/// generated-content pseudos. Other CSS pseudo-elements
/// (`::first-letter`, `::first-line`, `::marker`) are parsed by the
/// selectors adapter but the cascade does not yet collect them; the
/// `match_pseudo_element` arm in [`crate::selectors`] short-
/// circuits to false so author rules targeting them simply contribute
/// no declarations.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PseudoKind {
    /// `::before` — synthetic inline-text box prepended to the
    /// originating element's children.
    Before,
    /// `::after` — synthetic inline-text box appended to the
    /// originating element's children.
    After,
    /// Issue 56 — `::footnote-call` (CSS GCPM 3 §3). The auto-generated
    /// marker (typically a superscript counter) inserted in-flow at the
    /// source position of an element with `float: footnote`.
    FootnoteCall,
    /// Issue 56 — `::footnote-marker` (CSS GCPM 3 §3). The auto-
    /// generated marker at the start of the footnote body rendered at
    /// the bottom of the page.
    FootnoteMarker,
    /// Issue 291 — `::marker` (CSS Lists 3 §3.4 / Pseudo-Elements 4).
    /// Styles the list-item marker (bullet / number) independently of
    /// the item content — author rules may set `color` / `font-*` /
    /// `content` on it. Consumed by the box-tree's list-marker emit.
    Marker,
    /// Issue 296 — `::first-letter` (CSS Pseudo-Elements 4 §4.1).
    /// Restyles the first typographic letter unit (leading punctuation,
    /// the first letter, then trailing combining marks) of the first
    /// in-flow text of the originating element. Unlike `::before` /
    /// `::after` this is NOT generated content — the box-tree builder
    /// splits the existing text run and emits the first-letter unit as
    /// its own inline-level (or, with `float: left`, floated drop-cap)
    /// box carrying this pseudo style. Only the §4.1-applicable
    /// property subset cascades into the bucket (see
    /// [`first_letter_applicable`]).
    FirstLetter,
}

impl PseudoKind {
    /// Iterator over every pseudo-element kind the engine collects.
    /// Used by [`cascade`] when running the per-pseudo matching pass
    /// and by callers that want a stable iteration order for snapshots.
    #[must_use]
    pub fn all() -> &'static [PseudoKind] {
        &[
            PseudoKind::Before,
            PseudoKind::After,
            PseudoKind::FootnoteCall,
            PseudoKind::FootnoteMarker,
            PseudoKind::Marker,
            PseudoKind::FirstLetter,
        ]
    }

    /// CSS spelling with the leading `::` prefix.
    #[must_use]
    pub fn as_css(self) -> &'static str {
        match self {
            PseudoKind::Before => "::before",
            PseudoKind::After => "::after",
            PseudoKind::FootnoteCall => "::footnote-call",
            PseudoKind::FootnoteMarker => "::footnote-marker",
            PseudoKind::Marker => "::marker",
            PseudoKind::FirstLetter => "::first-letter",
        }
    }
}

/// Per-(element, pseudo) cascade result. Issue 47 ships the
/// `::before` / `::after` arms; future issues (`::first-letter`, …)
/// would extend [`PseudoKind`] and the cascade walk.
///
/// Keyed by `(NodeId, PseudoKind)` so iteration order is deterministic
/// (`BTreeMap` orders the tuple lexicographically). An empty entry per
/// `(NodeId, PseudoKind)` pair is **not** seeded — only pairs that
/// match at least one selector appear.
pub type PseudoMatchedRules = BTreeMap<(NodeId, PseudoKind), Vec<MatchedDeclaration>>;

/// Run the cascade for every element in `doc` against `stylesheet`.
///
/// Returns a [`MatchedRules`] map keyed by element [`NodeId`]. Only
/// selectors *without* a pseudo-element contribute to this map;
/// `::before` / `::after` rules are collected by [`cascade_with_pseudos`].
/// Elements that match no rules still get a (deterministically empty)
/// entry; this lets callers iterate `matched.keys()` to know which
/// nodes are elements without re-walking the DOM. Computed-style
/// resolution (Issue 14) is what *uses* the vec, walking it from the
/// end to find the winning declaration per property.
#[must_use]
pub fn cascade(doc: &Document, stylesheet: &Stylesheet) -> MatchedRules {
    let (regular, _pseudos) = cascade_with_pseudos(doc, stylesheet);
    regular
}

/// Run the cascade for every element in `doc` against `stylesheet`,
/// returning both the regular [`MatchedRules`] and the per-pseudo-
/// element [`PseudoMatchedRules`].
///
/// Issue 47 introduced the per-pseudo bucket. Each selector in a
/// stylesheet rule may end in a pseudo-element (`p::before`,
/// `h1::after`, …); the matching pass routes those declarations into
/// the pseudo bucket keyed on `(NodeId, PseudoKind)`. Selectors
/// without a pseudo-element keep their existing path into
/// [`MatchedRules`]. Both buckets are sorted by [`MatchKey`] so
/// computed-style resolution sees deterministic precedence.
#[must_use]
pub fn cascade_with_pseudos(
    doc: &Document,
    stylesheet: &Stylesheet,
) -> (MatchedRules, PseudoMatchedRules) {
    let mut out: MatchedRules = BTreeMap::new();
    let mut pseudo_out: PseudoMatchedRules = BTreeMap::new();

    // Visit every element in document order. We pre-seed entries so that
    // even elements that match nothing have a deterministic key set.
    for (id, _) in doc
        .nodes()
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(n.kind, NodeKind::Element { .. }))
    {
        out.insert(NodeId(id as u32), Vec::new());
    }

    let mut caches = SelectorCaches::default();
    // The element-id set is fixed for the whole cascade (every element key
    // is inserted above; the rule loop only pushes declarations into
    // existing buckets via `entry().or_default()`, never adds keys). Build
    // it once instead of re-collecting a fresh `Vec` of every element on
    // every rule iteration — that inner `collect()` was an O(rules ×
    // elements) allocation on top of the O(rules × elements) match work.
    let elem_ids: Vec<NodeId> = out.keys().copied().collect();

    // Index every selector by a *necessary* key of its rightmost (subject)
    // compound so each element only tests selectors that can possibly match
    // it (see [`RuleBuckets`] / [`rightmost_bucket_key`]). This turns the
    // cascade from O(rules × elements) into roughly O(matching candidates).
    // It does not change which (rule, selector) pairs match — a selector
    // bucketed under key K can match an element only if the element carries
    // K — and a debug-build cross-check re-verifies that superset property
    // on every render.
    let rules = &stylesheet.rules;
    let mut buckets = RuleBuckets::default();
    for (ri, rule) in rules.iter().enumerate() {
        for (si, selector) in rule.selectors.slice().iter().enumerate() {
            buckets.insert(ri, si, rightmost_bucket_key(selector));
        }
    }

    for &elem_id in &elem_ids {
        let element = ElementRef::new(doc, elem_id);
        let candidates = buckets.candidates_for(doc, elem_id);
        #[cfg(debug_assertions)]
        debug_assert_bucketing_superset(doc, rules, elem_id, &candidates, &mut caches);
        // For each candidate selector, match individually so we use *that*
        // selector's specificity (selectors in a comma list can differ —
        // `p, .foo` contributes 0,0,0,1 *or* 0,0,1,0 depending on which side
        // matched). Push order is irrelevant: each element's vec is sorted
        // by `MatchKey` below.
        for (ri, si) in candidates {
            let rule = &rules[ri];
            let selector = &rule.selectors.slice()[si];
            // Classify by pseudo-element first so we pick the
            // matching mode the `selectors` crate expects.
            let pseudo_kind = selector.pseudo_element().and_then(pseudo_to_kind);
            // A selector that ends in a pseudo-element we **don't** support
            // (`::first-line`, …) contributes no declarations to any bucket.
            if selector.pseudo_element().is_some() && pseudo_kind.is_none() {
                continue;
            }
            let matching_mode = if pseudo_kind.is_some() {
                MatchingMode::ForStatelessPseudoElement
            } else {
                MatchingMode::Normal
            };
            let mut ctx = MatchingContext::new(
                matching_mode,
                None,
                &mut caches,
                QuirksMode::NoQuirks,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            if !matches_selector(selector, 0, None, &element, &mut ctx) {
                continue;
            }
            let specificity = Specificity(selector.specificity());
            match pseudo_kind {
                Some(kind) => {
                    let bucket = pseudo_out.entry((elem_id, kind)).or_default();
                    for (decl_idx, decl) in rule.declarations.iter().enumerate() {
                        // Issue 296 — `::first-letter` only accepts the
                        // §4.1-applicable property subset; drop everything
                        // else (e.g. `display` / `position` / `width`) so it
                        // never reaches the resolved pseudo style. Other
                        // pseudo kinds keep the full declaration set.
                        if kind == PseudoKind::FirstLetter
                            && !first_letter_applicable(decl.property.name())
                        {
                            continue;
                        }
                        bucket.push(matched_decl(
                            decl,
                            Origin::Author,
                            specificity,
                            rule.source_order,
                            decl_idx as u32,
                        ));
                    }
                }
                None => {
                    let bucket = out.entry(elem_id).or_default();
                    for (decl_idx, decl) in rule.declarations.iter().enumerate() {
                        bucket.push(matched_decl(
                            decl,
                            Origin::Author,
                            specificity,
                            rule.source_order,
                            decl_idx as u32,
                        ));
                    }
                }
            }
        }
    }

    // Issue 180 — HTML inline-style attribute (`<div style="…">`)
    // declarations sort *above* every selector-matched author rule
    // per CSS Cascade Level 4 §6.4.2. Walk every element with a
    // `style` attribute, parse the attribute value as a declaration
    // block, and stamp `Specificity(u32::MAX)` + `source_order: u32::MAX`
    // so the inline rules win the cascade against any specificity an
    // author-supplied selector could produce. Important declarations
    // continue to sort above non-important ones within the same
    // origin via the existing `important` key field.
    for (elem_id, _) in doc
        .nodes()
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(n.kind, NodeKind::Element { .. }))
    {
        let nid = NodeId(elem_id as u32);
        let NodeKind::Element { attrs, .. } = &doc.node(nid).kind else {
            continue;
        };
        let style_value = attrs.iter().find_map(|(k, v)| {
            let name: &str = &k.local;
            if name.eq_ignore_ascii_case("style") {
                Some(v.as_str())
            } else {
                None
            }
        });
        let Some(text) = style_value else { continue };
        let decls = crate::css::parse::parse_inline_style(text);
        let bucket = out.entry(nid).or_default();
        for (decl_idx, decl) in decls.iter().enumerate() {
            bucket.push(matched_decl(
                decl,
                Origin::Author,
                Specificity(u32::MAX),
                u32::MAX,
                decl_idx as u32,
            ));
        }
    }

    // Sort each element's vec by the composite cascade key. Using a
    // stable sort means equal keys (which shouldn't happen given
    // `decl_index` is unique within `(source_order, …)`) keep their
    // insertion order, but we don't rely on that.
    for v in out.values_mut() {
        v.sort_by_key(|m| m.key);
    }
    for v in pseudo_out.values_mut() {
        v.sort_by_key(|m| m.key);
    }

    (out, pseudo_out)
}

/// A *necessary* key of a selector's rightmost (subject) compound — the
/// most selective of id / class / tag, or [`BucketKey::Universal`] when the
/// rightmost compound pins none of those (`*`, attribute-only, `:is(...)`,
/// a bare pseudo, …). A selector filed under a concrete key can only match
/// an element that carries that key, which is what lets the cascade skip
/// testing it against every other element.
enum BucketKey {
    Id(AtomString),
    Class(AtomString),
    /// Lowercased tag name — type-selector matching is ASCII-case-
    /// insensitive (see `style::selectors::ElementRef::has_local_name`),
    /// so both this key and the element lookup use the lowercased form.
    Tag(AtomString),
    Universal,
}

/// Extract the [`BucketKey`] from a selector's rightmost compound.
///
/// `Selector::iter()` yields exactly the rightmost compound's components
/// (it stops at the first combinator), so this never keys off an ancestor
/// part of a descendant/child selector. Preference id > class > tag mirrors
/// selectivity; anything else (attribute, `:is`, universal, bare pseudo)
/// falls through to [`BucketKey::Universal`] so it is always tested — being
/// over-inclusive is safe, only under-inclusion would drop a match.
fn rightmost_bucket_key(selector: &Selector<GsSelectorImpl>) -> BucketKey {
    let mut id: Option<AtomString> = None;
    let mut class: Option<AtomString> = None;
    let mut tag: Option<AtomString> = None;
    for component in selector.iter() {
        match component {
            Component::ID(name) => id = Some(name.clone()),
            Component::Class(name) => class = Some(name.clone()),
            Component::LocalName(local) => tag = Some(local.lower_name.clone()),
            _ => {}
        }
    }
    if let Some(id) = id {
        BucketKey::Id(id)
    } else if let Some(class) = class {
        BucketKey::Class(class)
    } else if let Some(tag) = tag {
        BucketKey::Tag(tag)
    } else {
        BucketKey::Universal
    }
}

/// Rules indexed by the [`BucketKey`] of each selector. Keys are
/// [`AtomString`]; element lookups go through `AtomString: Borrow<str>`, so
/// the element's own id / class / (lowercased) tag `&str` index the maps
/// without allocating an `AtomString` per lookup. Entries are
/// `(rule_index, selector_index)`.
#[derive(Default)]
struct RuleBuckets {
    by_id: FxHashMap<AtomString, Vec<(usize, usize)>>,
    by_class: FxHashMap<AtomString, Vec<(usize, usize)>>,
    by_tag: FxHashMap<AtomString, Vec<(usize, usize)>>,
    universal: Vec<(usize, usize)>,
}

impl RuleBuckets {
    fn insert(&mut self, rule_idx: usize, sel_idx: usize, key: BucketKey) {
        let entry = (rule_idx, sel_idx);
        match key {
            BucketKey::Id(k) => self.by_id.entry(k).or_default().push(entry),
            BucketKey::Class(k) => self.by_class.entry(k).or_default().push(entry),
            BucketKey::Tag(k) => self.by_tag.entry(k).or_default().push(entry),
            BucketKey::Universal => self.universal.push(entry),
        }
    }

    /// The `(rule, selector)` pairs that could match `elem_id`: the
    /// universal bucket plus the element's id / class / tag buckets. Sorted
    /// then deduped so the result is deterministic and each pair is tested
    /// at most once (an element with a repeated class would otherwise
    /// gather a class bucket twice).
    fn candidates_for(&self, doc: &Document, elem_id: NodeId) -> Vec<(usize, usize)> {
        let mut out = self.universal.clone();
        if let NodeKind::Element {
            local_name,
            id,
            classes,
            ..
        } = &doc.node(elem_id).kind
        {
            let tag_lower = local_name.to_ascii_lowercase();
            if let Some(v) = self.by_tag.get(&tag_lower[..]) {
                out.extend_from_slice(v);
            }
            if let Some(id) = id {
                if let Some(v) = self.by_id.get(&**id) {
                    out.extend_from_slice(v);
                }
            }
            for class in classes {
                if let Some(v) = self.by_class.get(&**class) {
                    out.extend_from_slice(v);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Debug-only safety net for [`rightmost_bucket_key`] / [`RuleBuckets`].
///
/// Brute-forces every `(rule, selector)` against `elem_id` and asserts that
/// every pair which *would be collected* (matches and is not an unsupported
/// pseudo) is present in `candidates`. If bucketing ever drops a real match
/// — a wrong key, a case mismatch, an unhandled selector shape — this trips
/// in tests. Compiled out entirely in release, so the optimisation pays no
/// cost there.
#[cfg(debug_assertions)]
fn debug_assert_bucketing_superset(
    doc: &Document,
    rules: &[crate::css::parse::Rule],
    elem_id: NodeId,
    candidates: &[(usize, usize)],
    caches: &mut SelectorCaches,
) {
    let element = ElementRef::new(doc, elem_id);
    for (ri, rule) in rules.iter().enumerate() {
        for (si, selector) in rule.selectors.slice().iter().enumerate() {
            let pseudo_kind = selector.pseudo_element().and_then(pseudo_to_kind);
            if selector.pseudo_element().is_some() && pseudo_kind.is_none() {
                // Not collected either way — bucketing need not include it.
                continue;
            }
            let matching_mode = if pseudo_kind.is_some() {
                MatchingMode::ForStatelessPseudoElement
            } else {
                MatchingMode::Normal
            };
            let mut ctx = MatchingContext::new(
                matching_mode,
                None,
                caches,
                QuirksMode::NoQuirks,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            if matches_selector(selector, 0, None, &element, &mut ctx) {
                debug_assert!(
                    candidates.binary_search(&(ri, si)).is_ok(),
                    "selector bucketing missed a match: rule {ri} selector {si} \
                     matched element {elem_id:?} but was not a candidate",
                );
            }
        }
    }
}

/// Map a parsed [`PseudoElement`] onto the [`PseudoKind`] the cascade
/// collects rules for. Returns `None` for pseudo-elements outside the
/// Issue 47 scope (`::first-letter`, `::first-line`, `::marker`).
fn pseudo_to_kind(pe: &PseudoElement) -> Option<PseudoKind> {
    match pe {
        PseudoElement::Before => Some(PseudoKind::Before),
        PseudoElement::After => Some(PseudoKind::After),
        PseudoElement::FootnoteCall => Some(PseudoKind::FootnoteCall),
        PseudoElement::FootnoteMarker => Some(PseudoKind::FootnoteMarker),
        PseudoElement::Marker => Some(PseudoKind::Marker),
        // Issue 296 — `::first-letter` is now wired through the cascade
        // (the box-tree builder splits the first typographic letter unit
        // into its own box carrying this pseudo style). `::first-line`
        // stays deferred (`None`) — it restyles the first *formatted*
        // line and reflows when the style changes inline metrics, a
        // separate, harder feature (see DEVIATIONS Issue 47.2).
        PseudoElement::FirstLetter => Some(PseudoKind::FirstLetter),
        PseudoElement::FirstLine => None,
    }
}

/// Issue 296 — `true` iff `property_name` is in the CSS Pseudo-Elements
/// 4 §4.1 set of properties that apply to `::first-letter`. The cascade
/// drops every other property from the `::first-letter` bucket (so e.g.
/// `display` / `position` / `width` declared on a `::first-letter` rule
/// silently have no effect — they would otherwise leak into the
/// resolved pseudo style and mis-shape the synthetic first-letter box).
///
/// §4.1 allows: all font properties, `color`, all background
/// properties, `text-decoration` (+ its longhands / related text
/// properties), `text-shadow`, `text-transform`, `letter-spacing`,
/// `word-spacing`, `line-height`, `float`, `vertical-align` (only when
/// the box is not floated — enforced at box-build time), plus the
/// box-model properties (`margin` / `padding` / `border`).
#[must_use]
pub(crate) fn first_letter_applicable(property_name: &str) -> bool {
    // Family prefixes that cover the whole applicable longhand set.
    if property_name.starts_with("font")
        || property_name.starts_with("background")
        || property_name.starts_with("text-decoration")
        || property_name.starts_with("margin")
        || property_name.starts_with("padding")
        || property_name.starts_with("border")
    {
        return true;
    }
    matches!(
        property_name,
        "color"
            | "text-shadow"
            | "text-transform"
            | "letter-spacing"
            | "word-spacing"
            | "line-height"
            | "float"
            | "vertical-align"
    )
}

fn matched_decl(
    decl: &ParsedDeclaration,
    origin: Origin,
    specificity: Specificity,
    source_order: u32,
    decl_index: u32,
) -> MatchedDeclaration {
    MatchedDeclaration {
        key: MatchKey {
            origin,
            important: decl.important,
            specificity,
            source_order,
            decl_index,
        },
        property: decl.property.clone(),
        source_offset: decl.source_offset,
    }
}

// -----------------------------------------------------------------------------
// Snapshot helper (tests + future diagnostics)
// -----------------------------------------------------------------------------

/// Render a [`MatchedRules`] map to a stable, human-readable string.
///
/// Format is intentionally terse, one line per (element, declaration):
///
/// ```text
/// node=5 tag=h1 origin=author imp=0 spec=0x00000001 order=0 decl=0 name=font-size
/// ```
///
/// The hex specificity makes the `(A, B, C)` triple easy to read — the
/// Servo crate packs them as `(A << 20) | (B << 10) | C`. Tests compare
/// this format byte-for-byte for the determinism check.
#[must_use]
pub fn format_matched(doc: &Document, matched: &MatchedRules) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for (id, decls) in matched {
        if decls.is_empty() {
            continue;
        }
        let tag = match &doc.node(*id).kind {
            NodeKind::Element { local_name, .. } => local_name.to_string(),
            _ => "<non-element>".to_owned(),
        };
        for decl in decls {
            let _ = writeln!(
                out,
                "node={} tag={} origin={:?} imp={} spec=0x{:08x} order={} decl={} name={}",
                id.0,
                tag,
                decl.key.origin,
                u8::from(decl.key.important),
                decl.key.specificity.0,
                decl.key.source_order,
                decl.key.decl_index,
                decl.property.name(),
            );
        }
    }
    out
}
