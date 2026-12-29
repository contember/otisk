//! Servo `selectors` crate adapter over [`crate::dom`].
//!
//! Layout mirrors `spike-selectors` (Phase 0, commit `300fefa`,
//! `docs/spikes/04-selectors.md`) — `GsSelectorImpl`, `NonTSPseudoClass`,
//! `PseudoElement`, `GsParser`, `ElementRef`. The differences from the
//! spike, all driven by the real DOM ([`crate::dom`]) using
//! `markup5ever` atoms instead of `String`:
//!
//! * `ElementRef` wraps `(NodeId, &Document)` instead of `(NodeId, &Dom)`.
//! * `id` is `Option<LocalName>` (engine) vs `Option<String>` (spike) — we
//!   compare via `&str` (`LocalName` derefs to `str`), no re-intern.
//! * `classes` is `Vec<LocalName>` (engine) vs `Vec<String>` (spike) —
//!   same `&str` story.
//! * `attrs` is `BTreeMap<QualName, String>` (engine) vs
//!   `BTreeMap<String, String>` (spike). `attr_matches` looks up by
//!   `QualName.local` (the unqualified local name) — selectors only
//!   address attributes by local name when no namespace is given.
//! * The engine arena has a synthetic [`NodeKind::Document`] root (slot
//!   0); the spike's arena does not. `is_root` therefore checks "first
//!   element child of `doc.root`" rather than `doc.root == self.id`.
//! * Extra node kinds ([`NodeKind::Doctype`], [`NodeKind::Comment`],
//!   [`NodeKind::ProcessingInstruction`]) exist in the engine DOM; the
//!   `Element` impl treats them like text nodes for skipping purposes —
//!   they aren't elements, so `parent_element` / `first_element_child` /
//!   sibling walks step over them.

use std::borrow::Cow;
use std::fmt::{self, Debug};

use cssparser::{CowRcStr, Parser as CssParser, ParserInput, SourceLocation, ToCss};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::{matches_selector_list, ElementSelectorFlags};
use selectors::parser::{
    NonTSPseudoClass as NonTSPseudoClassTrait, ParseRelative, Parser as SelectorParser,
    PseudoElement as PseudoElementTrait, SelectorList, SelectorParseErrorKind,
};
use selectors::{Element, OpaqueElement, SelectorImpl};

use crate::atom::{fx_hash, AtomString};
use otisk_dom::{Document, Node, NodeId, NodeKind};

// -----------------------------------------------------------------------------
// SelectorImpl
// -----------------------------------------------------------------------------

/// Marker carrying the associated types `selectors` needs. Unit struct: it
/// only exists as a generic parameter on `SelectorList<GsSelectorImpl>`,
/// `MatchingContext<GsSelectorImpl>`, etc.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GsSelectorImpl;

impl SelectorImpl for GsSelectorImpl {
    type ExtraMatchingData<'a> = ();
    type AttrValue = AtomString;
    type Identifier = AtomString;
    type LocalName = AtomString;
    type NamespaceUrl = AtomString;
    type NamespacePrefix = AtomString;
    type BorrowedNamespaceUrl = str;
    type BorrowedLocalName = str;
    type NonTSPseudoClass = NonTSPseudoClass;
    type PseudoElement = PseudoElement;
}

// -----------------------------------------------------------------------------
// Pseudo-classes
// -----------------------------------------------------------------------------

/// Non–tree-structural pseudo-classes recognised by `GsParser`.
///
/// SPECIFICATION.md §3.2 excludes stateful pseudo-classes (`:hover`,
/// `:focus`, `:active`, `:visited`) — there is no UA, no user. The enum is
/// therefore uninhabited; the parser returns an `UnsupportedPseudoClassOrElement`
/// error for any `:non-ts-pc`. Tree-structural pseudos (`:not`, `:is`,
/// `:where`, `:first-child`, `:last-child`, `:nth-child`, `:root`,
/// `:empty`, …) are handled by the crate itself and do not reach this enum.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NonTSPseudoClass {}

impl ToCss for NonTSPseudoClass {
    fn to_css<W: fmt::Write>(&self, _dest: &mut W) -> fmt::Result {
        match *self {}
    }
}

impl NonTSPseudoClassTrait for NonTSPseudoClass {
    type Impl = GsSelectorImpl;

    fn is_active_or_hover(&self) -> bool {
        match *self {}
    }

    fn is_user_action_state(&self) -> bool {
        match *self {}
    }
}

// -----------------------------------------------------------------------------
// Pseudo-elements (SPECIFICATION.md §3.2)
// -----------------------------------------------------------------------------

/// Pseudo-elements recognised by `GsParser`.
///
/// `::before` / `::after` are generated content (Phase 3 work — see
/// SPECIFICATION.md §7); `::first-letter` / `::first-line` / `::marker`
/// are box-tree decorators handled later in the pipeline. Issue 12 only
/// proves the *matching* surface: the cascade (Issue 13) is what will
/// actually collect rules keyed on these and decide whether to emit a
/// pseudo-element box.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PseudoElement {
    Before,
    After,
    FirstLetter,
    FirstLine,
    Marker,
    /// Issue 56 — `::footnote-call` (CSS GCPM 3 §3). The auto-generated
    /// marker (typically a superscript counter) inserted in-flow at the
    /// source position of an element with `float: footnote`.
    FootnoteCall,
    /// Issue 56 — `::footnote-marker` (CSS GCPM 3 §3). The auto-
    /// generated marker at the start of the footnote body rendered at
    /// the bottom of the page.
    FootnoteMarker,
}

impl ToCss for PseudoElement {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        let s = match self {
            PseudoElement::Before => "::before",
            PseudoElement::After => "::after",
            PseudoElement::FirstLetter => "::first-letter",
            PseudoElement::FirstLine => "::first-line",
            PseudoElement::Marker => "::marker",
            PseudoElement::FootnoteCall => "::footnote-call",
            PseudoElement::FootnoteMarker => "::footnote-marker",
        };
        dest.write_str(s)
    }
}

impl PseudoElementTrait for PseudoElement {
    type Impl = GsSelectorImpl;

    fn is_before_or_after(&self) -> bool {
        matches!(self, PseudoElement::Before | PseudoElement::After)
    }
}

// -----------------------------------------------------------------------------
// Parser
// -----------------------------------------------------------------------------

/// `cssparser`/`selectors` callback that recognises our pseudo-elements
/// (and rejects every non-TS pseudo-class).
pub struct GsParser;

impl<'i> SelectorParser<'i> for GsParser {
    type Impl = GsSelectorImpl;
    type Error = SelectorParseErrorKind<'i>;

    fn parse_is_and_where(&self) -> bool {
        true
    }

    // We do NOT enable `:has()` — out of scope for v1 per SPECIFICATION.md
    // §3.2. The crate supports it; we just don't commit to it yet.

    fn parse_non_ts_pseudo_class(
        &self,
        location: SourceLocation,
        name: CowRcStr<'i>,
    ) -> Result<NonTSPseudoClass, cssparser::ParseError<'i, Self::Error>> {
        // SPECIFICATION.md §3.2 — stateful pseudo-classes are unsupported.
        Err(
            location.new_custom_error(SelectorParseErrorKind::UnsupportedPseudoClassOrElement(
                name,
            )),
        )
    }

    fn parse_pseudo_element(
        &self,
        location: SourceLocation,
        name: CowRcStr<'i>,
    ) -> Result<PseudoElement, cssparser::ParseError<'i, Self::Error>> {
        let pe = match_lower(&name, |n| match n {
            "before" => Some(PseudoElement::Before),
            "after" => Some(PseudoElement::After),
            "first-letter" => Some(PseudoElement::FirstLetter),
            "first-line" => Some(PseudoElement::FirstLine),
            "marker" => Some(PseudoElement::Marker),
            // Issue 56 — CSS GCPM 3 §3 footnote pseudos.
            "footnote-call" => Some(PseudoElement::FootnoteCall),
            "footnote-marker" => Some(PseudoElement::FootnoteMarker),
            _ => None,
        });
        pe.ok_or_else(|| {
            location.new_custom_error(SelectorParseErrorKind::UnsupportedPseudoClassOrElement(
                name,
            ))
        })
    }
}

fn match_lower<T>(name: &str, f: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let lowered: Cow<'_, str> = if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    };
    f(lowered.as_ref())
}

/// Parse a CSS selector list (`"a, b > c"`).
///
/// # Errors
///
/// Returns a formatted [`cssparser`] error if the input is malformed or
/// uses unsupported syntax (e.g. `:hover` — see SPECIFICATION.md §3.2), or
/// if it nests deeper than [`crate::css::nesting::MAX_CSS_NESTING`] or has
/// more combinators than [`crate::css::nesting::MAX_SELECTOR_COMBINATORS`].
pub fn parse_selector_list(input: &str) -> Result<SelectorList<GsSelectorImpl>, String> {
    if crate::css::nesting::nests_too_deep(input) {
        return Err("the selector nests too deep".to_owned());
    }
    let mut parser_input = ParserInput::new(input);
    let mut css_parser = CssParser::new(&mut parser_input);
    let selectors = SelectorList::parse(&GsParser, &mut css_parser, ParseRelative::No)
        .map_err(|e| format!("parse error at {:?}: {:?}", e.location, e.kind))?;
    if crate::css::nesting::has_too_many_combinators(&selectors) {
        return Err("the selector has too many combinators".to_owned());
    }
    Ok(selectors)
}

// -----------------------------------------------------------------------------
// Element implementation
// -----------------------------------------------------------------------------

/// Cheap-to-clone element handle (12 bytes on 64-bit: `u32` id + 8-byte
/// reference). Implements [`selectors::Element`].
///
/// `ElementRef::new` does *not* validate that the wrapped `NodeId` points
/// at a `NodeKind::Element`; the [`Element`] impl just returns false from
/// every "is an element" check if it doesn't. Tests use [`all_elements`]
/// to enumerate the valid handles.
#[derive(Clone, Copy)]
pub struct ElementRef<'a> {
    id: NodeId,
    doc: &'a Document,
}

impl Debug for ElementRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Enough to debug a failing match.
        let n = self.doc.node(self.id);
        match &n.kind {
            NodeKind::Element {
                local_name,
                id,
                classes,
                ..
            } => f
                .debug_struct("ElementRef")
                .field("node", &self.id.0)
                .field("tag", &&**local_name)
                .field("id", &id.as_ref().map(|a| &**a))
                .field("classes", &classes.iter().map(|c| &**c).collect::<Vec<_>>())
                .finish(),
            other => f
                .debug_struct("ElementRef")
                .field("node", &self.id.0)
                .field("non_element_kind", &std::mem::discriminant(other))
                .finish(),
        }
    }
}

impl<'a> ElementRef<'a> {
    #[must_use]
    pub fn new(doc: &'a Document, id: NodeId) -> Self {
        Self { id, doc }
    }

    #[must_use]
    pub fn id(&self) -> NodeId {
        self.id
    }

    #[must_use]
    pub fn document(&self) -> &'a Document {
        self.doc
    }

    /// Project onto element fields. Returns `None` for any non-element
    /// node, so every `Element` method that consults element data can use
    /// `is_some_and(...)`.
    fn element_data(&self) -> Option<ElementData<'a>> {
        match &self.doc.node(self.id).kind {
            NodeKind::Element {
                local_name,
                namespace,
                id,
                classes,
                attrs,
            } => Some(ElementData {
                local_name,
                namespace,
                id: id.as_deref(),
                classes,
                attrs,
            }),
            _ => None,
        }
    }

    /// Walk sibling/ancestor links via `step`, skipping non-element nodes
    /// (text, comments, doctypes, PIs). Used by prev/next sibling.
    fn nearest_element<F>(&self, mut step: F) -> Option<ElementRef<'a>>
    where
        F: FnMut(&Node) -> Option<NodeId>,
    {
        let mut cur = step(self.doc.node(self.id));
        while let Some(id) = cur {
            let node = self.doc.node(id);
            if matches!(node.kind, NodeKind::Element { .. }) {
                return Some(ElementRef { id, doc: self.doc });
            }
            cur = step(node);
        }
        None
    }
}

/// Borrowed view of an element node's fields, produced by
/// [`ElementRef::element_data`].
struct ElementData<'a> {
    local_name: &'a markup5ever::LocalName,
    namespace: &'a markup5ever::Namespace,
    id: Option<&'a str>,
    classes: &'a [markup5ever::LocalName],
    attrs: &'a std::collections::BTreeMap<markup5ever::QualName, String>,
}

impl<'a> Element for ElementRef<'a> {
    type Impl = GsSelectorImpl;

    fn opaque(&self) -> OpaqueElement {
        // Per `selectors::tree::OpaqueElement::new` the requirement is a
        // stable non-null pointer per element. The arena `Vec<Node>` is
        // never reallocated while a `Document` is shared (it's read-only
        // after `parse_html`), so `&Node` is a stable unique pointer keyed
        // by node id.
        OpaqueElement::new(self.doc.node(self.id))
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.doc.node(self.id).parent?;
        // The synthetic Document node is parent of the root <html>; we
        // don't expose it as a parent_element. Anything else that isn't
        // an Element variant (Doctype, Comment, PI) is also rejected.
        if matches!(self.doc.node(parent).kind, NodeKind::Element { .. }) {
            Some(ElementRef {
                id: parent,
                doc: self.doc,
            })
        } else {
            None
        }
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        // No shadow DOM in print rendering.
        false
    }

    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }

    fn is_pseudo_element(&self) -> bool {
        // We don't materialise pseudo-elements as DOM nodes; cascade
        // (Issue 13) uses `ForStatelessPseudoElement` matching instead.
        false
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.nearest_element(|n| n.prev_sibling)
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.nearest_element(|n| n.next_sibling)
    }

    fn first_element_child(&self) -> Option<Self> {
        let mut cur = self.doc.node(self.id).first_child;
        while let Some(id) = cur {
            let node = self.doc.node(id);
            if matches!(node.kind, NodeKind::Element { .. }) {
                return Some(ElementRef { id, doc: self.doc });
            }
            cur = node.next_sibling;
        }
        None
    }

    fn is_html_element_in_html_document(&self) -> bool {
        // SPECIFICATION.md §3.1: HTML5 parsing only. We treat every
        // element as living in an HTML document for selector purposes
        // (tag-name case-insensitivity). Foreign-content namespaces
        // (`svg`, `mathml`) coexist but match the same way for the
        // selectors we care about.
        true
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.element_data().is_some_and(|d| {
            d.local_name
                .as_bytes()
                .eq_ignore_ascii_case(local_name.as_bytes())
        })
    }

    fn has_namespace(&self, ns: &str) -> bool {
        self.element_data().is_some_and(|d| &**d.namespace == ns)
    }

    fn is_same_type(&self, other: &Self) -> bool {
        match (self.element_data(), other.element_data()) {
            (Some(a), Some(b)) => {
                // Both are `&LocalName` (`Atom<LocalNameStaticSet>`); use the
                // atom-native `eq_ignore_ascii_case` for identical-atom fast
                // path. Namespaces are also atoms, so plain `==` is fine.
                a.local_name.eq_ignore_ascii_case(b.local_name) && a.namespace == b.namespace
            }
            _ => false,
        }
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&AtomString>,
        local_name: &AtomString,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        let Some(d) = self.element_data() else {
            return false;
        };
        // Namespace handling: SPECIFICATION.md §3.2 doesn't model XML
        // namespaces on attributes. We accept `Any` and the empty
        // namespace; everything else fails.
        match ns {
            NamespaceConstraint::Any => {}
            NamespaceConstraint::Specific(s) => {
                if !s.as_str().is_empty() {
                    return false;
                }
            }
        }
        // `id` and `class` were lifted out of `attrs` at parse time
        // (Issue 11) for O(1) selector access. Synthesise their values
        // when the selector addresses them by name.
        let key = local_name.as_str();
        let value: Option<Cow<'_, str>> = match key {
            "id" => d.id.map(Cow::Borrowed),
            "class" => {
                if d.classes.is_empty() {
                    None
                } else {
                    let joined = d
                        .classes
                        .iter()
                        .map(|c| &**c)
                        .collect::<Vec<&str>>()
                        .join(" ");
                    Some(Cow::Owned(joined))
                }
            }
            other => {
                // Look up by *local* name in the empty namespace. The
                // BTreeMap is keyed by QualName; iterate to find a match
                // whose local part equals `other` and prefix is None.
                d.attrs.iter().find_map(|(k, v)| {
                    if k.prefix.is_none() && &*k.local == other {
                        Some(Cow::Borrowed(v.as_str()))
                    } else {
                        None
                    }
                })
            }
        };
        let Some(value) = value else {
            return false;
        };
        match operation {
            AttrSelectorOperation::Exists => true,
            AttrSelectorOperation::WithValue { .. } => operation.eval_str(value.as_ref()),
        }
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &NonTSPseudoClass,
        _context: &mut MatchingContext<'_, GsSelectorImpl>,
    ) -> bool {
        // Uninhabited — reaching this is a parser bug.
        match *pc {}
    }

    fn match_pseudo_element(
        &self,
        _pe: &PseudoElement,
        _context: &mut MatchingContext<'_, GsSelectorImpl>,
    ) -> bool {
        // Cascade collects pseudo-element rules via
        // `MatchingMode::ForStatelessPseudoElement` plus
        // `pseudo_element_matching_fn` (see `matches_for_pseudo_element`
        // below); that path short-circuits before reaching this method.
        // No real DOM node *is* a pseudo-element, so the honest answer
        // here is false.
        false
    }

    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {
        // We re-match on every cascade pass — no invalidation system.
    }

    fn is_link(&self) -> bool {
        // SPECIFICATION.md §3.2 excludes `:link` / `:visited`. This
        // method only feeds `:any-link`, also out of scope. The honest
        // answer for `<a href>` is true; keep it correct in case Issue
        // 13+ ever enables `:any-link`.
        let Some(d) = self.element_data() else {
            return false;
        };
        if !d.local_name.as_bytes().eq_ignore_ascii_case(b"a") {
            return false;
        }
        d.attrs
            .iter()
            .any(|(k, _)| k.prefix.is_none() && &*k.local == "href")
    }

    fn is_html_slot_element(&self) -> bool {
        false
    }

    fn has_id(&self, id: &AtomString, case_sensitivity: CaseSensitivity) -> bool {
        self.element_data().is_some_and(|d| {
            d.id.is_some_and(|elem_id| {
                case_sensitivity.eq(elem_id.as_bytes(), id.as_str().as_bytes())
            })
        })
    }

    fn has_class(&self, name: &AtomString, case_sensitivity: CaseSensitivity) -> bool {
        let Some(d) = self.element_data() else {
            return false;
        };
        d.classes.iter().any(|c| {
            let bytes: &[u8] = c.as_bytes();
            case_sensitivity.eq(bytes, name.as_str().as_bytes())
        })
    }

    fn has_custom_state(&self, _name: &AtomString) -> bool {
        // CSS custom states live on web components; out of scope.
        false
    }

    fn imported_part(&self, _name: &AtomString) -> Option<AtomString> {
        // Shadow DOM `::part()` / `exportparts`; out of scope.
        None
    }

    fn is_part(&self, _name: &AtomString) -> bool {
        false
    }

    fn is_empty(&self) -> bool {
        // True iff there is no element child and no non-zero-length
        // text. Other node kinds (comments, PIs, doctypes) don't make
        // an element non-empty for CSS purposes — only text and
        // elements do.
        let mut cur = self.doc.node(self.id).first_child;
        while let Some(id) = cur {
            let n = self.doc.node(id);
            match &n.kind {
                NodeKind::Element { .. } => return false,
                NodeKind::Text(t) if !t.is_empty() => return false,
                _ => {}
            }
            cur = n.next_sibling;
        }
        true
    }

    fn is_root(&self) -> bool {
        // The engine arena has a synthetic Document node at slot 0; the
        // *root element* is its first element child (typically `<html>`).
        // Equality on raw NodeId would incorrectly say node 0 (Document)
        // is `:root`, which selector matching never reaches anyway, but
        // we want `<html>` to satisfy `:root`.
        if !matches!(self.doc.node(self.id).kind, NodeKind::Element { .. }) {
            return false;
        }
        let mut cur = self.doc.node(self.doc.root).first_child;
        while let Some(id) = cur {
            if matches!(self.doc.node(id).kind, NodeKind::Element { .. }) {
                return id == self.id;
            }
            cur = self.doc.node(id).next_sibling;
        }
        false
    }

    fn add_element_unique_hashes(&self, filter: &mut selectors::bloom::BloomFilter) -> bool {
        let Some(d) = self.element_data() else {
            return false;
        };
        // Tag name first — we always have one, so we always insert and
        // return true.
        filter.insert_hash(fx_hash(d.local_name.as_bytes()) & selectors::bloom::BLOOM_HASH_MASK);
        if let Some(eid) = d.id {
            filter.insert_hash(fx_hash(eid.as_bytes()) & selectors::bloom::BLOOM_HASH_MASK);
        }
        for c in d.classes {
            filter.insert_hash(fx_hash(c.as_bytes()) & selectors::bloom::BLOOM_HASH_MASK);
        }
        true
    }
}

// -----------------------------------------------------------------------------
// Matching entry points
// -----------------------------------------------------------------------------

/// Return `true` iff `element` matches any selector in `selector_list`.
///
/// Wraps the boilerplate of [`SelectorCaches`] + [`MatchingContext`] so
/// callers (Issue 13 cascade, tests) stay readable.
#[must_use]
pub fn matches(selector_list: &SelectorList<GsSelectorImpl>, element: ElementRef<'_>) -> bool {
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    matches_selector_list(selector_list, &element, &mut ctx)
}

/// Return `true` iff `element` matches `selector_list`, treating the
/// rightmost stateless pseudo-element (e.g. `::before`) as if it matched.
///
/// This is the path a cascade engine uses when collecting rules for a
/// real element that *might* generate a pseudo-element box. The cascade
/// (Issue 13) calls this; Issue 12 only exposes the entry point so the
/// surface stays testable.
#[must_use]
pub fn matches_for_pseudo_element(
    selector_list: &SelectorList<GsSelectorImpl>,
    element: ElementRef<'_>,
    pseudo: &PseudoElement,
) -> bool {
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::ForStatelessPseudoElement,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    let target = pseudo.clone();
    let cb: &dyn Fn(&PseudoElement) -> bool = &|pe: &PseudoElement| pe == &target;
    ctx.pseudo_element_matching_fn = Some(cb);
    matches_selector_list(selector_list, &element, &mut ctx)
}

// -----------------------------------------------------------------------------
// Test helper: enumerate every element in document order.
// -----------------------------------------------------------------------------

/// Iterate every element in `doc` in document order. Useful for
/// `querySelectorAll`-style use in tests and (later) for cascade rule
/// collection.
///
/// Skips the synthetic `NodeKind::Document` root and any non-element
/// nodes (text, comments, doctypes, PIs).
#[must_use]
pub fn all_elements(doc: &Document) -> Vec<ElementRef<'_>> {
    let mut out = Vec::new();
    walk(doc, doc.root, &mut out);
    out
}

fn walk<'a>(doc: &'a Document, id: NodeId, out: &mut Vec<ElementRef<'a>>) {
    if matches!(doc.node(id).kind, NodeKind::Element { .. }) {
        out.push(ElementRef::new(doc, id));
    }
    let mut child = doc.node(id).first_child;
    while let Some(c) = child {
        walk(doc, c, out);
        child = doc.node(c).next_sibling;
    }
}
