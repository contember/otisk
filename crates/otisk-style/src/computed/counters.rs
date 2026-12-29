//! Issue 48 — CSS counter resolution (CSS Lists 3 §3).
//!
//! Walks the DOM in document order maintaining a per-counter
//! environment stack. At every element we apply that element's
//! `counter-reset` declarations (which create a new counter at the
//! parent's scope per CSS 2.1 §12.4.1) and then the element's
//! `counter-increment` declarations. Once the counter values are
//! settled for an element, any [`ContentItem::Counter`] inside that
//! element's `::before` / `::after` pseudo-element resolves to a
//! formatted string and replaces the variant in-place.
//!
//! The resolver runs **after**
//! [`crate::computed::tree::compute_tree`] and
//! **before** the box-tree builder so the synthetic-text emission
//! pipeline (Issue 47) can read a `ContentItem::String` directly
//! without re-running counter math at paint time.
//!
//! ## Scoping (CSS 2.1 §12.4.1)
//!
//! > "The scope of a counter starts at the first element in the
//! > document that has a 'counter-reset' for that counter and includes
//! > the element's descendants and its following siblings with their
//! > descendants. However, it does not include any elements in the
//! > scope of a counter with the same name created by another
//! > 'counter-reset' on a later sibling of the element or on the
//! > element itself."
//!
//! In practice: a counter created by `counter-reset` on element `E` is
//! visible to `E`, all of `E`'s descendants, and to `E`'s following
//! siblings (and their descendants). It is **not** visible to `E`'s
//! preceding siblings or to its parent's preceding siblings.
//!
//! The resolver implements this by maintaining a stack of frames
//! (one per ancestor element, root → leaf). Each frame records the
//! counters this element introduced via `counter-reset`. When we
//! finish an element, the topmost frame is popped — descendants of
//! the previous siblings remain unaffected because they were never
//! pushed.
//!
//! ## `counter-increment` with no prior reset
//!
//! Per the spec: if `counter-increment` references a counter that
//! does not exist in scope, "the user agent must implicitly perform a
//! counter-reset of 0 on the root element". Implemented here as a
//! root-frame fallback: if the lookup walking up the stack finds no
//! frame, we seed the counter in the bottom frame at zero and apply
//! the increment.

use std::sync::Arc;

use crate::computed::style::ComputedStyle;
use crate::computed::tree::{PseudoStyleMap, StyleMap};
use crate::css::cascade::PseudoKind;
use crate::css::property::{ContentItem, ContentValue, CounterStyle, PageCounterKind};
use otisk_dom::{Document, NodeId, NodeKind};

/// A single counter scope frame.
///
/// Each frame records the counters *introduced* by one element (via
/// `counter-reset`). Counters that flow through from an outer frame are
/// looked up by walking the stack from top to bottom; we mutate the
/// frame that actually defined the counter.
#[derive(Debug, Default)]
struct Frame {
    /// Name → current value. One entry per counter declared by this
    /// element's `counter-reset` (or, for the root fallback, by an
    /// implicit-create from a stray `counter-increment`).
    counters: Vec<(String, i32)>,
}

impl Frame {
    fn get_mut(&mut self, name: &str) -> Option<&mut i32> {
        self.counters
            .iter_mut()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
    }

    fn get(&self, name: &str) -> Option<i32> {
        self.counters
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| *v)
    }

    fn set(&mut self, name: &str, value: i32) {
        if let Some((_, v)) = self.counters.iter_mut().find(|(n, _)| n == name) {
            *v = value;
        } else {
            self.counters.push((name.to_owned(), value));
        }
    }
}

/// A counter environment stack — one frame per active ancestor.
///
/// The bottom frame is the implicit "root" used as the fallback target
/// for a stray `counter-increment` (CSS 2.1 §12.4.1 last paragraph).
#[derive(Debug, Default)]
struct CounterStack {
    frames: Vec<Frame>,
}

impl CounterStack {
    fn new() -> Self {
        // Root frame is always present so a stray `counter-increment`
        // on the root element has somewhere to land.
        Self {
            frames: vec![Frame::default()],
        }
    }

    /// Push a new scope. Called when descending into an element.
    fn push(&mut self) {
        self.frames.push(Frame::default());
    }

    /// Pop the top scope. Called when leaving an element.
    fn pop(&mut self) {
        // Never pop the root frame.
        if self.frames.len() > 1 {
            self.frames.pop();
        }
    }

    /// Seed a new counter on the top frame at `value`. Implements
    /// `counter-reset`'s "creates a new counter at element scope"
    /// behaviour.
    fn reset_on_top(&mut self, name: &str, value: i32) {
        // CSS 2.1 §12.4.1: `counter-reset` creates a *new* counter in
        // the scope of the element that bears the declaration. If the
        // element already declared the same counter we overwrite.
        self.frames
            .last_mut()
            .expect("at least the root frame is always present")
            .set(name, value);
    }

    /// Issue 232 — apply a `counter-set` entry. Per CSS Counters 3 §3,
    /// `counter-set` SETS an existing counter on the innermost ancestor
    /// frame that defines it. If no frame defines the counter, CSS
    /// Lists 3 §3.4 says the UA must create one "just as if it had
    /// also been specified in the counter-reset property" — i.e. with
    /// `counter-reset` scoping — and then assign the value.
    ///
    /// Distinction from `counter-reset` (Issue 48 — see
    /// [`Self::reset_on_top`]): `counter-reset` always *creates* a new
    /// counter on the current frame; `counter-set` only creates when no
    /// matching frame exists. In a nested `<section>` hierarchy, `set`
    /// updates the outer counter that drives the numbering while
    /// `reset` would start a fresh inner counter and break the parent
    /// chain.
    ///
    /// ## Create-fallback scoping (Issue 411)
    ///
    /// `walk` applies `counter-reset` to the PARENT frame (before
    /// `push()`) precisely so the new counter is visible to the
    /// element's following siblings. The create-fallback here must
    /// mirror that: `walk` calls `set` AFTER `push()`, so the parent
    /// frame is one below the top. Creating on the element's OWN
    /// (top) frame instead would make the counter vanish at `pop()`,
    /// leaving `<div style="counter-set: c 5"></div>` invisible to the
    /// `<div>`'s following siblings. When only the root frame exists
    /// the fallback lands there.
    fn set(&mut self, name: &str, value: i32) {
        // Walk from the top down — same lookup order as `increment`.
        for frame in self.frames.iter_mut().rev() {
            if let Some(v) = frame.get_mut(name) {
                *v = value;
                return;
            }
        }
        // No frame defines the counter — create it where
        // `counter-reset` would have: on the parent frame (one below
        // the element's own frame pushed by `walk`), so the counter
        // outlives the element's `pop()` and following siblings see
        // it.
        let idx = self.frames.len().saturating_sub(2);
        self.frames[idx].set(name, value);
    }

    /// Apply an increment to the innermost frame that has a counter of
    /// this name. If no frame defines the counter, the spec says the
    /// UA must implicitly perform a `counter-reset` of 0 on the root —
    /// we do that on the bottom frame and apply the increment there.
    fn increment(&mut self, name: &str, delta: i32) {
        // Walk from the top down — the *innermost* matching scope wins
        // (CSS 2.1 §12.4.1 "the closest ancestor or previous sibling
        // that has a counter-reset for the same counter name").
        for frame in self.frames.iter_mut().rev() {
            if let Some(v) = frame.get_mut(name) {
                *v = v.saturating_add(delta);
                return;
            }
        }
        // No frame defines the counter — implicit root reset at 0,
        // then apply the increment.
        let root = self.frames.first_mut().expect("root frame always present");
        root.set(name, 0i32.saturating_add(delta));
    }

    /// Read the current value of a counter. Walks the stack top-down
    /// and returns the innermost matching value. Returns `0` for an
    /// undefined counter (CSS 2.1 §12.4 — `counter()` on an undefined
    /// counter yields the implicit root counter, which has value 0).
    fn read(&self, name: &str) -> i32 {
        for frame in self.frames.iter().rev() {
            if let Some(v) = frame.get(name) {
                return v;
            }
        }
        0
    }

    /// Issue 85 — read **every** active value of a counter, from the
    /// outermost (oldest) frame to the innermost (newest). Implements
    /// the [`ContentItem::Counters`] resolution by collecting one
    /// value per frame that defines `name`.
    ///
    /// Per CSS Lists 3 §3.3 the multi-level form returns "the values
    /// of all the named counters in scope, in the order in which they
    /// were nested" — i.e. outermost-first. Frames in our stack are
    /// pushed in document order (root → leaf), so a bottom-to-top
    /// scan reproduces the spec order.
    ///
    /// Returns an empty vec if the counter is never in scope. Per the
    /// spec, in that case `counters()` yields the implicit root
    /// counter at value 0 — the caller materialises a single "0"
    /// item so the synthesised text matches the bare `counter()`
    /// fallback.
    fn read_all(&self, name: &str) -> Vec<i32> {
        let mut out = Vec::new();
        for frame in self.frames.iter() {
            if let Some(v) = frame.get(name) {
                out.push(v);
            }
        }
        out
    }
}

/// Walk the DOM in document order, resolve counter values, and rewrite
/// every `ContentItem::Counter` inside the [`PseudoStyleMap`] to a
/// `ContentItem::String` carrying the formatted number.
///
/// `pseudo_styles` is rewritten in place (well — replaced with cloned
/// `Arc`s where the inner `content` value needed editing). Pseudo-
/// element entries whose `content` has no counter functions are left
/// untouched so the byte-identical no-counter path stays cheap.
///
/// Pseudo ordering (CSS 2.1 §12.4.3, Issue 411): `::before` acts as
/// the element's FIRST child — it resolves against the counter
/// environment after the element's own `counter-reset` /
/// `counter-set` / `counter-increment` have applied but before any
/// real child is walked. `::after` acts as the element's LAST child —
/// it resolves after the child recursion completes, so it sees every
/// descendant's counter mutations. Counter properties declared ON a
/// pseudo apply with the same first/last-child scoping (see
/// [`process_pseudo`]).
pub fn resolve_counters(doc: &Document, styles: &StyleMap, pseudo_styles: &mut PseudoStyleMap) {
    let mut stack = CounterStack::new();
    walk(doc, doc.root, styles, pseudo_styles, &mut stack);
}

fn walk(
    doc: &Document,
    node: NodeId,
    styles: &StyleMap,
    pseudo_styles: &mut PseudoStyleMap,
    stack: &mut CounterStack,
) {
    let is_element = matches!(doc.node(node).kind, NodeKind::Element { .. });

    // Synthetic document root — recurse without pushing a scope.
    if !is_element {
        let mut child = doc.node(node).first_child;
        while let Some(c) = child {
            walk(doc, c, styles, pseudo_styles, stack);
            child = doc.node(c).next_sibling;
        }
        return;
    }

    // CSS 2.1 §12.4.1: counter-reset creates a counter "in the scope of
    // the element's parent". The cleanest way to implement that is to
    // place the new counter on the *current* (parent's) frame BEFORE
    // we push a frame for the element about to descend. We achieve
    // that here by applying the reset on the top frame (which, at this
    // point in the walk, is the element's parent's frame because we
    // haven't pushed yet) before we push this element's own frame.
    //
    // …but a simpler equivalent: push first, then place the reset on
    // the new top frame. The functional difference shows up only in
    // the case where a sibling references the counter — but siblings
    // get reached AFTER we pop this element's frame, by which point a
    // counter on the parent's frame is what they would see. Crucially,
    // a counter-reset on element E should make the counter visible to
    // E's siblings, which is precisely what placing it on the parent
    // frame achieves. We therefore use the "parent frame" route.
    if let Some(style) = styles.get(&node) {
        for entry in &style.counter_reset {
            stack.reset_on_top(&entry.name, entry.value);
        }
    }
    // Push the element's own scope frame.
    stack.push();
    // Order on the element after the parent-frame `counter-reset` has
    // landed: `counter-set` then `counter-increment`. CSS Counters 3
    // §3 specifies this sequence (set before increment) so that
    // `counter-set: x 5; counter-increment: x 1;` resolves to 6, not
    // 5. Both walk the stack innermost-first; `counter-set`'s create-
    // fallback mirrors `counter-reset` scoping and targets the parent
    // frame (Issue 411 — see [`CounterStack::set`]).
    if let Some(style) = styles.get(&node) {
        for entry in &style.counter_set {
            stack.set(&entry.name, entry.value);
        }
        for entry in &style.counter_increment {
            stack.increment(&entry.name, entry.value);
        }
    }

    // Rewrite pseudo-element `content` values for this element.
    //
    // Issue 411 — CSS 2.1 §12.4.3 treats `::before` as the element's
    // FIRST child and `::after` as its LAST child for counter
    // purposes. So `::before` (and the other pre-content pseudos)
    // resolves here, against the element's snapshot after the
    // element's own `counter-increment` has applied; `::after`
    // resolves below, AFTER the child recursion, so it sees every
    // descendant's resets/increments.
    for kind in PseudoKind::all() {
        if *kind == PseudoKind::After {
            continue;
        }
        process_pseudo(node, *kind, pseudo_styles, stack);
    }

    // Recurse into the element's children.
    let mut child = doc.node(node).first_child;
    while let Some(c) = child {
        walk(doc, c, styles, pseudo_styles, stack);
        child = doc.node(c).next_sibling;
    }

    // `::after` acts as the element's last child: resolve it against
    // the counter environment left behind by the descendants, before
    // the element's own frame is popped (Issue 411).
    process_pseudo(node, PseudoKind::After, pseudo_styles, stack);

    // Leaving the element: pop the element's own frame so siblings
    // don't see its descendants' counters. The counter the element
    // itself reset on its *parent's* frame stays — that's what makes
    // it visible to following siblings.
    stack.pop();
}

/// Resolve one pseudo-element of `node`: apply the pseudo's own
/// counter properties (if any) and rewrite counter functions in its
/// `content`.
///
/// Issue 411 — pseudo-elements participate in counter scoping as
/// children of their originating element (CSS 2.1 §12.4). A pseudo's
/// counter properties therefore follow the same shape as `walk`'s
/// handling of a real child:
///
/// * `counter-reset` lands on the current top frame — the ELEMENT's
///   own frame, which is the pseudo's parent scope. That makes the
///   counter visible to the pseudo's `content` and (for `::before`)
///   to the element's real descendants, per the following-sibling
///   rule.
/// * A scope frame is pushed for the pseudo itself, then
///   `counter-set` / `counter-increment` apply innermost-first.
///   `counter-set`'s create-fallback thus lands on the element's
///   frame, exactly like `counter-reset` would.
/// * The frame is popped after the `content` rewrite.
///
/// Pseudos WITHOUT counter properties skip the push/pop entirely and
/// take the original element-snapshot path, keeping the no-counter
/// case byte-identical.
fn process_pseudo(
    node: NodeId,
    kind: PseudoKind,
    pseudo_styles: &mut PseudoStyleMap,
    stack: &mut CounterStack,
) {
    let key = (node, kind);
    let Some(style) = pseudo_styles.get(&key) else {
        return;
    };
    let has_counter_props = !style.counter_reset.is_empty()
        || !style.counter_set.is_empty()
        || !style.counter_increment.is_empty();
    if !has_counter_props {
        if let Some(rewritten) = rewrite_content(&style.content, stack) {
            let mut new_style: ComputedStyle = (**style).clone();
            new_style.content = rewritten;
            pseudo_styles.insert(key, Arc::new(new_style));
        }
        return;
    }
    // Clone the `Arc` so the map borrow ends before we mutate it.
    let style = Arc::clone(style);
    // `counter-reset` scopes to the pseudo's parent — the element's
    // own frame, currently on top of the stack.
    for entry in &style.counter_reset {
        stack.reset_on_top(&entry.name, entry.value);
    }
    // Push the pseudo's own scope; set-then-increment, like `walk`.
    stack.push();
    for entry in &style.counter_set {
        stack.set(&entry.name, entry.value);
    }
    for entry in &style.counter_increment {
        stack.increment(&entry.name, entry.value);
    }
    if let Some(rewritten) = rewrite_content(&style.content, stack) {
        let mut new_style: ComputedStyle = (*style).clone();
        new_style.content = rewritten;
        pseudo_styles.insert(key, Arc::new(new_style));
    }
    stack.pop();
}

/// Materialise every author-counter [`ContentItem::Counter`] in
/// `content` into a [`ContentItem::String`] using the current
/// [`CounterStack`].
///
/// Returns `Some(...)` if any item was rewritten, `None` if `content`
/// had no author-counter functions (the caller then leaves the original
/// `Arc` untouched — that's the byte-identical no-counter path the
/// WASM-parity baseline keys off).
///
/// ## Reserved page-flow counters (Issue 49)
///
/// `counter(page)` / `counter(pages)` are CSS-Paged-Media implicit
/// counters whose value depends on the page-flow loop and is NOT
/// known at this stage of the pipeline. They are deliberately left as
/// [`ContentItem::Counter`] entries with `name == "page"` / `"pages"`;
/// the box-tree builder substitutes a placeholder glyph and the
/// post-layout pass in [`crate::pipeline`] re-resolves them after
/// [`otisk_geom::layout_document`] has determined the page each
/// fragment lives on.
fn rewrite_content(content: &ContentValue, stack: &CounterStack) -> Option<ContentValue> {
    let items = match content {
        ContentValue::Items(items) => items,
        ContentValue::Normal | ContentValue::None_ => return None,
    };
    let has_author_counter = items.iter().any(|i| match i {
        ContentItem::Counter { name, .. } => {
            PageCounterKind::from_counter_name(name).is_none() && name != "footnote"
        }
        // Issue 85 — `counters()` always resolves at this stage; there
        // is no page-flow / footnote analogue.
        ContentItem::Counters { .. } => true,
        _ => false,
    });
    if !has_author_counter {
        return None;
    }
    let resolved: Vec<ContentItem> = items
        .iter()
        .map(|it| match it {
            ContentItem::Counter { name, style } => {
                // Issue 49: leave `page` / `pages` references as
                // typed `Counter` items; the box-tree builder and
                // pipeline second pass will substitute them with the
                // resolved page-flow values.
                if PageCounterKind::from_counter_name(name).is_some() {
                    return it.clone();
                }
                // Issue 56: `counter(footnote)` is auto-managed by
                // the box-tree builder's float-footnote arm — it's
                // not bound by `counter-reset` / `counter-increment`
                // declarations. Leave the reference as a typed
                // `Counter` item; the builder substitutes it with
                // the resolved 1-based counter value when emitting
                // the `::footnote-call` / `::footnote-marker`
                // synthetic text boxes. (Behaviour shared with
                // `page` / `pages`: implicit counters whose value
                // isn't known at resolve time.)
                if name == "footnote" {
                    return it.clone();
                }
                ContentItem::String(format_counter(stack.read(name), *style))
            }
            // Issue 85 — `counters(<name>, <separator>, <style>?)`
            // (CSS Lists 3 §3.3): collect every active value of
            // `name` along the ancestor chain, format each one
            // through `style`, and join with `separator`. Walk order
            // is outermost-first (oldest-to-newest) per the spec.
            ContentItem::Counters {
                name,
                separator,
                style,
            } => {
                let values = stack.read_all(name);
                let rendered = if values.is_empty() {
                    // Per the spec, an undefined counter resolves to
                    // a single value of 0 — same fallback the bare
                    // `counter()` form takes.
                    format_counter(0, *style)
                } else {
                    let mut buf = String::new();
                    for (i, v) in values.iter().enumerate() {
                        if i > 0 {
                            buf.push_str(separator);
                        }
                        buf.push_str(&format_counter(*v, *style));
                    }
                    buf
                };
                ContentItem::String(rendered)
            }
            other => other.clone(),
        })
        .collect();
    Some(ContentValue::Items(resolved))
}

/// Format an integer counter value using `style`. Public so the page-
/// counter resolver (Issue 49) and snapshot tests can reuse the same
/// rounding rules.
#[must_use]
pub fn format_counter(value: i32, style: CounterStyle) -> String {
    match style {
        CounterStyle::Decimal => value.to_string(),
        CounterStyle::LowerRoman => {
            roman(value).map_or_else(|| value.to_string(), |s| s.to_lowercase())
        }
        CounterStyle::UpperRoman => roman(value).unwrap_or_else(|| value.to_string()),
        CounterStyle::LowerAlpha => alpha(value, false).unwrap_or_else(|| value.to_string()),
        CounterStyle::UpperAlpha => alpha(value, true).unwrap_or_else(|| value.to_string()),
    }
}

/// Format `n` as upper-case Roman numerals. Returns `None` for values
/// outside 1..=3999 (CSS Lists 3 §6.2 — `lower-roman` / `upper-roman`
/// are defined for that range only; outside it the spec falls back to
/// decimal).
fn roman(n: i32) -> Option<String> {
    if !(1..=3999).contains(&n) {
        return None;
    }
    // Standard subtractive notation table — descending by value.
    const TABLE: &[(i32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut remaining = n;
    let mut out = String::new();
    for (val, sym) in TABLE {
        while remaining >= *val {
            out.push_str(sym);
            remaining -= *val;
        }
    }
    Some(out)
}

/// Format `n` as a base-26 alphabetic sequence (`a`, `b`, …, `z`, `aa`,
/// `ab`, …) — bijective base-26, not zero-indexed. Returns `None` for
/// `n < 1`; the caller falls back to decimal.
fn alpha(n: i32, upper: bool) -> Option<String> {
    if n < 1 {
        return None;
    }
    let mut remaining = n;
    let mut out = String::new();
    while remaining > 0 {
        // Bijective base-26: we want `1 -> a`, `26 -> z`, `27 -> aa`.
        remaining -= 1;
        let digit = (remaining % 26) as u8;
        let ch = if upper {
            (b'A' + digit) as char
        } else {
            (b'a' + digit) as char
        };
        out.insert(0, ch);
        remaining /= 26;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roman_canonical_examples() {
        assert_eq!(roman(1).unwrap(), "I");
        assert_eq!(roman(4).unwrap(), "IV");
        assert_eq!(roman(9).unwrap(), "IX");
        assert_eq!(roman(40).unwrap(), "XL");
        assert_eq!(roman(90).unwrap(), "XC");
        assert_eq!(roman(400).unwrap(), "CD");
        assert_eq!(roman(900).unwrap(), "CM");
        assert_eq!(roman(1994).unwrap(), "MCMXCIV");
        assert_eq!(roman(3999).unwrap(), "MMMCMXCIX");
    }

    #[test]
    fn roman_out_of_range_returns_none() {
        assert!(roman(0).is_none());
        assert!(roman(-1).is_none());
        assert!(roman(4000).is_none());
    }

    #[test]
    fn alpha_canonical_examples() {
        assert_eq!(alpha(1, false).unwrap(), "a");
        assert_eq!(alpha(2, false).unwrap(), "b");
        assert_eq!(alpha(26, false).unwrap(), "z");
        assert_eq!(alpha(27, false).unwrap(), "aa");
        assert_eq!(alpha(28, false).unwrap(), "ab");
        assert_eq!(alpha(52, false).unwrap(), "az");
        assert_eq!(alpha(53, false).unwrap(), "ba");
        assert_eq!(alpha(702, false).unwrap(), "zz");
        assert_eq!(alpha(703, false).unwrap(), "aaa");
        assert_eq!(alpha(1, true).unwrap(), "A");
        assert_eq!(alpha(27, true).unwrap(), "AA");
    }

    #[test]
    fn alpha_below_range_returns_none() {
        assert!(alpha(0, false).is_none());
        assert!(alpha(-1, true).is_none());
    }

    #[test]
    fn format_counter_decimal_and_fallback() {
        assert_eq!(format_counter(5, CounterStyle::Decimal), "5");
        // Roman fallback to decimal when out of range.
        assert_eq!(format_counter(0, CounterStyle::LowerRoman), "0");
        assert_eq!(format_counter(4000, CounterStyle::UpperRoman), "4000");
        // Alpha fallback to decimal for zero/negative.
        assert_eq!(format_counter(0, CounterStyle::LowerAlpha), "0");
    }

    #[test]
    fn stack_reset_and_increment_basic() {
        let mut s = CounterStack::new();
        s.reset_on_top("c", 0);
        s.increment("c", 1);
        assert_eq!(s.read("c"), 1);
        s.increment("c", 1);
        assert_eq!(s.read("c"), 2);
    }

    #[test]
    fn stack_increment_without_reset_implicitly_creates_at_root() {
        let mut s = CounterStack::new();
        s.increment("missing", 3);
        assert_eq!(s.read("missing"), 3);
    }

    // -------------------------------------------------------------
    // Issue 85 — `counters()` multi-level form (CSS Lists 3 §3.3)
    // -------------------------------------------------------------

    /// `read_all` on an empty stack returns the empty vec — the
    /// caller materialises the implicit-root "0" fallback.
    #[test]
    fn stack_read_all_on_missing_counter_returns_empty() {
        let s = CounterStack::new();
        assert!(s.read_all("missing").is_empty());
    }

    /// `read_all` walks frames outermost-to-innermost (oldest-to-
    /// newest) and returns one value per frame that defines the
    /// counter. Mirrors the CSS Lists 3 §3.3 "in the order in which
    /// they were nested" rule.
    #[test]
    fn stack_read_all_outermost_first() {
        let mut s = CounterStack::new();
        // Three nested frames: root → mid → inner. Each defines a
        // separate "list-item" counter (different reset values to
        // make the order visible).
        s.reset_on_top("list-item", 1);
        s.push();
        s.reset_on_top("list-item", 2);
        s.push();
        s.reset_on_top("list-item", 3);
        // Bottom-to-top scan must yield [1, 2, 3]. The bare `read`
        // function returns the innermost only.
        assert_eq!(s.read_all("list-item"), vec![1, 2, 3]);
        assert_eq!(s.read("list-item"), 3);
    }

    // -------------------------------------------------------------
    // End-to-end resolver tests for `counters()` (Issue 85)
    // -------------------------------------------------------------

    use crate::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
    use crate::css::cascade::PseudoKind;
    use crate::css::parse::parse_stylesheet;
    use crate::css::property::{ContentItem, ContentValue};
    use otisk_dom::parse_html;

    /// Drive the cascade + computed-tree + Issue-48 resolver end-to-end
    /// for an HTML+CSS pair, then return every `::before` pseudo's
    /// resolved content string concatenated in document order. Used by
    /// the Issue 85 behavioural tests below.
    fn resolve_before_strings(html: &str, css: &str) -> Vec<String> {
        resolve_pseudo_strings(html, css, PseudoKind::Before)
    }

    /// Generalised form of [`resolve_before_strings`]: collect the
    /// resolved content strings of an arbitrary pseudo kind in
    /// document order (Issue 411 needs `::after`).
    fn resolve_pseudo_strings(html: &str, css: &str, kind: PseudoKind) -> Vec<String> {
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
        let (styles, mut pseudos) = compute_tree(
            &doc,
            &matched,
            &ComputeOptions {
                pseudo_matched: Some(&pseudo_matched),
                ..ComputeOptions::default()
            },
        );
        resolve_counters(&doc, &styles, &mut pseudos);
        // Walk the DOM in document order so the returned vec is
        // deterministic regardless of pseudo-map key ordering.
        let mut out = Vec::new();
        let mut stack = vec![doc.root];
        let mut order = Vec::new();
        // Iterative DFS preserving first-child / next-sibling order.
        while let Some(n) = stack.pop() {
            order.push(n);
            let mut child = doc.node(n).first_child;
            // Collect children into a vec then push reversed so we
            // process them in source order (LIFO stack).
            let mut kids = Vec::new();
            while let Some(c) = child {
                kids.push(c);
                child = doc.node(c).next_sibling;
            }
            for c in kids.into_iter().rev() {
                stack.push(c);
            }
        }
        for n in order {
            if let Some(style) = pseudos.get(&(n, kind)) {
                if let ContentValue::Items(items) = &style.content {
                    let mut buf = String::new();
                    for it in items {
                        if let ContentItem::String(s) = it {
                            buf.push_str(s);
                        }
                    }
                    if !buf.is_empty() {
                        out.push(buf);
                    }
                }
            }
        }
        out
    }

    /// `counters(section, ".")` on a 3-level nested document produces
    /// `1`, `1.1`, `1.1.1`. Pins the outermost-to-innermost join order
    /// and the per-level decimal formatting.
    #[test]
    fn counters_multilevel_dot_join_produces_nested_hierarchy() {
        let html = "\
<section>\
  <p></p>\
  <section>\
    <p></p>\
    <section>\
      <p></p>\
    </section>\
  </section>\
</section>";
        let css = "\
section { counter-reset: section; counter-increment: section; } \
p::before { content: counters(section, \".\"); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["1".to_owned(), "1.1".to_owned(), "1.1.1".to_owned()],
            "expected outermost-to-innermost dot join",
        );
    }

    /// `counters(section, ".", decimal-leading-zero)` formats every
    /// level via the third-arg style. Issue 85 ships the same five
    /// styles as `counter()`; we pick `decimal-leading-zero` here
    /// because the Phase 4 style set adds it via Issue 87 — but the
    /// resolver code path is style-agnostic, so we use the supported
    /// `upper-roman` to make the per-level formatting visible while
    /// still exercising the third-argument code path.
    #[test]
    fn counters_multilevel_honours_explicit_style_argument() {
        let html = "\
<section>\
  <p></p>\
  <section>\
    <p></p>\
    <section>\
      <p></p>\
    </section>\
  </section>\
</section>";
        let css = "\
section { counter-reset: section; counter-increment: section; } \
p::before { content: counters(section, \".\", upper-roman); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["I".to_owned(), "I.I".to_owned(), "I.I.I".to_owned()],
            "every level must be formatted via the explicit style arg",
        );
    }

    /// `counters(section, " / ")` with a multi-character separator
    /// joins every active level with the literal separator string.
    /// Pins separator preservation (no whitespace collapse).
    #[test]
    fn counters_multilevel_preserves_separator_string_verbatim() {
        let html = "\
<section>\
  <p></p>\
  <section>\
    <p></p>\
    <section>\
      <p></p>\
    </section>\
  </section>\
</section>";
        let css = "\
section { counter-reset: section; counter-increment: section; } \
p::before { content: counters(section, \" / \"); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["1".to_owned(), "1 / 1".to_owned(), "1 / 1 / 1".to_owned(),],
            "separator must be inserted between adjacent levels verbatim",
        );
    }

    /// `counters(<undefined>, ".")` resolves to a single `"0"` value —
    /// CSS Lists 3 §3.3 says an absent counter is treated as if a
    /// `counter-reset` introduced it at 0 on the root.
    #[test]
    fn counters_multilevel_undefined_counter_yields_implicit_root_zero() {
        let html = "<p></p>";
        let css = "p::before { content: counters(nope, \".\"); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["0".to_owned()],
            "undefined counter must collapse to a single \"0\"",
        );
    }

    // -------------------------------------------------------------
    // Issue 232 — counter-set resolver (CSS Counters 3 §3)
    // -------------------------------------------------------------

    /// `counter-set` on a counter that an ancestor already reset must
    /// update the ANCESTOR's value, not create a new inner scope. This
    /// is the defining difference between `counter-set` (assign to
    /// existing) and `counter-reset` (create a new scope).
    ///
    /// Layout: `<section>` resets `n` to 0, then increments to 1; a
    /// child `<div>` sets `n` to 10; the sibling `<p>` reads it back via
    /// `counter(n)`. With correct `counter-set` semantics the sibling
    /// must see `10`. A naive "set = reset" implementation would leave
    /// the section's `n` at 1 (because reset would land on a new child
    /// frame) and the test would fail with `1` instead of `10`.
    #[test]
    fn counter_set_updates_existing_ancestor_counter() {
        let html = "\
<section>\
  <div></div>\
  <p></p>\
</section>";
        let css = "\
section { counter-reset: n; counter-increment: n; } \
div { counter-set: n 10; } \
p::before { content: counter(n); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["10".to_owned()],
            "counter-set must mutate the ancestor's counter, not start a new scope",
        );
    }

    /// `counter-set` on an undefined counter creates one on the element's
    /// own scope at the given value. CSS Counters 3 §3: "If there is not
    /// currently a counter of the given name on the element, [it] will
    /// create a new counter of the given name with a starting value of 0
    /// (just as if it had also been specified in the counter-reset
    /// property)" — followed by the assignment.
    ///
    /// Here we set `chapter` to 7 on `<section>` without any prior reset
    /// and read it back from a descendant `<p>::before`.
    #[test]
    fn counter_set_creates_when_no_ancestor_defines_counter() {
        let html = "<section><p></p></section>";
        let css = "\
section { counter-set: chapter 7; } \
p::before { content: counter(chapter); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(strings, vec!["7".to_owned()]);
    }

    /// CSS Counters 3 §3: `counter-set` applies before
    /// `counter-increment`. `counter-set: x 5; counter-increment: x 1;`
    /// must resolve to `6` (set first, then increment), not `5`.
    #[test]
    fn counter_set_applies_before_counter_increment() {
        let html = "<section><p></p></section>";
        let css = "\
section { counter-set: x 5; counter-increment: x 1; } \
p::before { content: counter(x); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(strings, vec!["6".to_owned()]);
    }

    /// Non-inheritance: `counter-set` declared on a parent must NOT
    /// affect a child's resolved `counter_set` field. Mirrors the CSS
    /// Counters 3 §3 "not inherited" rule.
    #[test]
    fn counter_set_is_not_inherited() {
        let html = "<section><p></p></section>";
        let css = "section { counter-set: chapter 3; }";
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
        let (styles, _) = compute_tree(
            &doc,
            &matched,
            &ComputeOptions {
                pseudo_matched: Some(&pseudo_matched),
                ..ComputeOptions::default()
            },
        );

        // Find the <p> element by walking the tree (DFS).
        fn find_p(doc: &otisk_dom::Document, node: NodeId) -> Option<NodeId> {
            if let NodeKind::Element { local_name, .. } = &doc.node(node).kind {
                if local_name.as_ref() == "p" {
                    return Some(node);
                }
            }
            let mut child = doc.node(node).first_child;
            while let Some(c) = child {
                if let Some(found) = find_p(doc, c) {
                    return Some(found);
                }
                child = doc.node(c).next_sibling;
            }
            None
        }
        let p = find_p(&doc, doc.root).expect("<p> element must exist");
        let style = styles.get(&p).expect("<p> must have a computed style");
        assert!(
            style.counter_set.is_empty(),
            "counter-set must not inherit; got {:?}",
            style.counter_set,
        );
    }

    // -------------------------------------------------------------
    // Issue 411 — `::after` last-child semantics, `counter-set`
    // create-fallback scoping, counter properties on pseudos
    // -------------------------------------------------------------

    /// (a) The probe: `div::after { content: counter(items) }` over
    /// three children each doing `counter-increment: items` must
    /// render "3" — `::after` is the element's LAST child (CSS 2.1
    /// §12.4.3) and sees every descendant's increments. The pre-411
    /// resolver rewrote `::after` before recursing and rendered "0".
    #[test]
    fn after_sees_descendant_increments() {
        let html = "<div><span></span><span></span><span></span></div>";
        let css = "\
span { counter-increment: items; } \
div::after { content: counter(items); }";
        let strings = resolve_pseudo_strings(html, css, PseudoKind::After);
        assert_eq!(
            strings,
            vec!["3".to_owned()],
            "::after must reflect all descendant increments",
        );
    }

    /// (b) Regression pin: `::before` still snapshots the
    /// pre-children counter state — it is the element's FIRST child,
    /// so the three `counter-increment` children below it must NOT be
    /// visible to it.
    #[test]
    fn before_still_snapshots_pre_children_state() {
        let html = "<div><span></span><span></span><span></span></div>";
        let css = "\
span { counter-increment: items; } \
div::before { content: counter(items); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["0".to_owned()],
            "::before must see the counter state before any child",
        );
    }

    /// (c) `counter-set` on an undeclared counter must create it with
    /// `counter-reset` scoping (CSS Lists 3 §3.4 "just as if it had
    /// also been specified in the counter-reset property") — i.e. on
    /// the PARENT frame, visible to following siblings. The pre-411
    /// fallback created it on the element's own frame, which was
    /// popped before the sibling was reached, rendering "0".
    #[test]
    fn counter_set_fallback_visible_to_following_sibling() {
        let html = "<section><div></div><p></p></section>";
        let css = "\
div { counter-set: c 5; } \
p::before { content: counter(c); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["5".to_owned()],
            "counter-set create-fallback must scope like counter-reset",
        );
    }

    /// (d) Classic list idiom: `li::before { counter-increment: x;
    /// content: counter(x) }` over three items renders 1, 2, 3. The
    /// pre-411 resolver ignored counter properties on pseudo styles
    /// and rendered 0, 0, 0.
    #[test]
    fn before_counter_increment_advances_per_item() {
        let html = "<ul><li></li><li></li><li></li></ul>";
        let css = "\
ul { counter-reset: x; } \
li::before { counter-increment: x; content: counter(x); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["1".to_owned(), "2".to_owned(), "3".to_owned()],
            "counter-increment on ::before must advance the list counter",
        );
    }

    /// (d') Same idiom without any explicit `counter-reset` — the
    /// increment's implicit root creation must persist across the
    /// items.
    #[test]
    fn before_counter_increment_without_reset_advances_per_item() {
        let html = "<ul><li></li><li></li><li></li></ul>";
        let css = "li::before { counter-increment: x; content: counter(x); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["1".to_owned(), "2".to_owned(), "3".to_owned()]
        );
    }

    /// (d'') Counter properties on `::after` apply too, with
    /// last-child ordering: the increment fires after the children's
    /// increments, so over three incrementing children the `::after`
    /// itself reads 4.
    #[test]
    fn after_counter_increment_applies_as_last_child() {
        let html = "<div><span></span><span></span><span></span></div>";
        let css = "\
div { counter-reset: items; } \
span { counter-increment: items; } \
div::after { counter-increment: items; content: counter(items); }";
        let strings = resolve_pseudo_strings(html, css, PseudoKind::After);
        assert_eq!(
            strings,
            vec!["4".to_owned()],
            "::after's own increment must apply after the descendants'",
        );
    }

    /// (d''') `counter-reset` declared on a `::before` scopes like a
    /// first child's reset: visible to the pseudo's own content and to
    /// the element's real descendants (following-sibling rule), but
    /// NOT to the element's following siblings.
    #[test]
    fn before_counter_reset_scopes_to_element_subtree() {
        let html = "<section><div><p></p></div><aside></aside></section>";
        let css = "\
div::before { counter-reset: local 40; content: counter(local); } \
p { counter-increment: local 2; } \
p::before { content: counter(local); } \
aside::before { content: counter(local); }";
        let strings = resolve_before_strings(html, css);
        assert_eq!(
            strings,
            vec!["40".to_owned(), "42".to_owned(), "0".to_owned()],
            "::before's counter-reset must be visible inside the element only",
        );
    }

    /// (e) Nested-scope pin: a grandchild's `counter-reset` lives on
    /// its parent's frame, which is popped before the outer element's
    /// `::after` resolves — so the inner reset must NOT leak into the
    /// outer `::after`, while the outer element's own counter still
    /// reads through.
    #[test]
    fn inner_reset_does_not_leak_to_outer_after() {
        let html = "<section><div><span></span></div></section>";
        let css = "\
section { counter-reset: n; counter-increment: n; } \
span { counter-reset: n 100; counter-increment: n 5; } \
section::after { content: counter(n); }";
        let strings = resolve_pseudo_strings(html, css, PseudoKind::After);
        assert_eq!(
            strings,
            vec!["1".to_owned()],
            "the grandchild's nested reset must not leak to the outer ::after",
        );
    }

    /// Regression pin alongside (c): `counter-set` on a counter an
    /// ancestor DID declare still updates that ancestor's value in
    /// place when read back by `::after` after the children ran.
    #[test]
    fn after_reads_counter_set_applied_by_child() {
        let html = "<section><div></div></section>";
        let css = "\
section { counter-reset: n; counter-increment: n; } \
div { counter-set: n 10; } \
section::after { content: counter(n); }";
        let strings = resolve_pseudo_strings(html, css, PseudoKind::After);
        assert_eq!(strings, vec!["10".to_owned()]);
    }
}
