//! Issue 52 — running-element + `string-set` capture infrastructure.
//!
//! CSS GCPM 3 §3.2 (`position: running(<name>)`) and §6.1
//! (`string-set: <name> content()`) let a body element feed live text
//! into a margin box on every page. The two surfaces share the same
//! "extract the element's text content" pre-layout step; this module
//! owns that step and the data carriers it produces.
//!
//! ## Data flow
//!
//! 1. The box-tree builder walks the DOM in document order. For every
//!    element with a non-empty `style.string_set`, the builder
//!    extracts the element's plain-text descendant content and appends
//!    a [`StringSetCapture`] entry to the ordered captures list. For
//!    every element with `style.position == PositionValue::Running(...)`,
//!    the builder records the text content into the
//!    [`RunningElements`] map (keyed by name) and **skips** body-box
//!    emission for the element's subtree.
//! 2. The page-flow loop ([`otisk_geom::layout_document`]) records a
//!    `NodeId → page_index` map for every node whose style declares
//!    `string-set`. The mapping is built deterministically by reading
//!    the originating element's box-tree dom_node back-pointer when
//!    each fragment is dispatched to a page.
//! 3. [`compute_per_page_strings`] folds (captures, node_to_page) into
//!    a per-page rolling string map: page `i`'s value for name `n` is
//!    the latest captured value on any page `j ≤ i`. Pages with no
//!    new capture inherit the previous page's value verbatim
//!    (the CSS GCPM "latest-seen at-or-before" semantics).
//! 4. The margin-box emit pass consults the per-page map (and the
//!    document-scoped [`RunningElements`]) to resolve `string(<name>)`
//!    / `element(<name>)` references at margin-box content-resolution
//!    time — no two-pass substitution needed (in contrast to
//!    `counter(page)` / `counter(pages)`, where the total page count
//!    isn't known until after layout has placed every fragment).
//!
//! ## Determinism
//!
//! The captures vec preserves document order (the box-tree builder is
//! a depth-first walk in DOM order). The node-to-page map is built by
//! reading deterministically-placed fragments; the rolling map is a
//! left fold. Identical input → identical
//! `Vec<BTreeMap<String, String>>` output.

use std::collections::BTreeMap;

use otisk_dom::NodeId;

/// One captured string-set declaration (Issue 52).
///
/// Recorded by the box-tree builder for each body element whose
/// resolved style declares `string-set: <name> content()`. The text
/// is the concatenated plain-text descendant content of the
/// originating element (the same text the inline pipeline would shape
/// if the element rendered in body flow — and it still does, because
/// `string-set` is additive: the element renders normally **and**
/// writes to the strings map).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StringSetCapture {
    /// The originating element's DOM node id. Used by the page-flow
    /// loop to look up which page this capture lands on.
    pub node: NodeId,
    /// The author-chosen string identifier.
    pub name: String,
    /// The element's plain-text content at capture time.
    pub value: String,
}

/// Document-scoped map of running elements (Issue 52).
///
/// Each entry maps a `position: running(<name>)` element's name to its
/// extracted plain-text content. CSS GCPM 3 §3.2 specifies that
/// duplicate `running(<name>)` declarations (two elements claiming the
/// same name) make the later-cascaded value win; the box-tree builder
/// walks in document order and inserts on capture, so the last-seen
/// value naturally wins.
pub type RunningElements = BTreeMap<String, String>;

/// Per-page rolling string map (Issue 52).
///
/// `vec[i]` is the resolved map of `string-set` values at the end of
/// (1-based) page `i + 1`. CSS GCPM 3 §6.2: a margin box's
/// `string(<name>)` reference resolves against the entry that applies
/// to the page the margin box is being rendered on — i.e. the latest
/// captured value at-or-before that page.
pub type PerPageStrings = Vec<BTreeMap<String, String>>;

/// Convenience: this type also doubles as the engine-internal alias
/// the margin-box resolver consumes. The two share a representation so
/// callers can pass a borrowed slice without re-wrapping.
pub type RunningStrings = PerPageStrings;

/// Fold (captures, node→page map, page count) into a per-page rolling
/// string map.
///
/// Walks the captures in document order. For each capture, the
/// `node_to_page` lookup tells us which page the originating element
/// landed on. The rolling map is rebuilt by carrying the previous
/// page's map forward and overwriting any names captured on the
/// current page in document order — within a page the latest-seen
/// capture wins, matching CSS GCPM 3 §6.2's "latest-seen at-or-before"
/// rule.
///
/// `total_pages` is the document's final page count (after layout +
/// truncation); the returned vec always has this length so the
/// margin-box emitter can index by page without bounds-check noise.
///
/// Determinism: the input vec is in document order; the
/// `node_to_page` lookup is a single read per entry; the rolling map
/// is a left fold. Two identical (captures, map) inputs produce
/// byte-identical output.
#[must_use]
pub fn compute_per_page_strings(
    captures: &[StringSetCapture],
    node_to_page: &BTreeMap<NodeId, usize>,
    total_pages: usize,
) -> PerPageStrings {
    // Per-page captures bucketed in document order.
    let mut per_page_captures: Vec<Vec<(String, String)>> =
        (0..total_pages).map(|_| Vec::new()).collect();
    for capture in captures {
        let Some(&page_idx) = node_to_page.get(&capture.node) else {
            // Element was dropped from the body flow (e.g. `display:
            // none` ancestor) or its fragments never reached a page
            // (truncated past `max_pages`). Skip — there's no page
            // index to attach it to.
            continue;
        };
        if page_idx >= total_pages {
            continue;
        }
        per_page_captures[page_idx].push((capture.name.clone(), capture.value.clone()));
    }

    // Roll forward.
    let mut out: PerPageStrings = Vec::with_capacity(total_pages);
    let mut current: BTreeMap<String, String> = BTreeMap::new();
    for captures_on_page in &per_page_captures {
        // Apply this page's captures in document order — within a
        // page the latest write wins (the spec's "latest-seen" rule).
        for (name, value) in captures_on_page {
            current.insert(name.clone(), value.clone());
        }
        out.push(current.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(node_id: u32, name: &str, value: &str) -> StringSetCapture {
        StringSetCapture {
            node: NodeId(node_id),
            name: name.into(),
            value: value.into(),
        }
    }

    #[test]
    fn empty_input_yields_empty_pages() {
        let out = compute_per_page_strings(&[], &BTreeMap::new(), 3);
        assert_eq!(out.len(), 3);
        for m in &out {
            assert!(m.is_empty());
        }
    }

    #[test]
    fn latest_seen_at_or_before_per_page() {
        // 3 pages. Page 1 captures "chapter" = "One".
        // Page 2 captures "chapter" = "Two".
        // Page 3 captures nothing → inherits "Two".
        let captures = vec![cap(1, "chapter", "One"), cap(2, "chapter", "Two")];
        let mut node_to_page = BTreeMap::new();
        node_to_page.insert(NodeId(1), 0);
        node_to_page.insert(NodeId(2), 1);
        let out = compute_per_page_strings(&captures, &node_to_page, 3);
        assert_eq!(out[0].get("chapter").map(String::as_str), Some("One"));
        assert_eq!(out[1].get("chapter").map(String::as_str), Some("Two"));
        // Page 3 inherits page 2's value — the spec's "latest-seen
        // at-or-before" rule.
        assert_eq!(out[2].get("chapter").map(String::as_str), Some("Two"));
    }

    #[test]
    fn within_a_page_latest_capture_wins() {
        // Two captures on the same page; the later one wins.
        let captures = vec![cap(1, "chapter", "Early"), cap(2, "chapter", "Late")];
        let mut node_to_page = BTreeMap::new();
        node_to_page.insert(NodeId(1), 0);
        node_to_page.insert(NodeId(2), 0);
        let out = compute_per_page_strings(&captures, &node_to_page, 1);
        assert_eq!(out[0].get("chapter").map(String::as_str), Some("Late"));
    }

    #[test]
    fn nodes_without_page_assignment_are_skipped() {
        // The element's DOM node id never appears in the
        // node_to_page map (e.g. its subtree was `display: none`).
        let captures = vec![cap(1, "chapter", "Stranded")];
        let out = compute_per_page_strings(&captures, &BTreeMap::new(), 2);
        for m in &out {
            assert!(m.is_empty());
        }
    }

    #[test]
    fn multiple_named_strings_track_independently() {
        // Two different names roll forward independently.
        let captures = vec![
            cap(1, "chapter", "Ch1"),
            cap(2, "section", "S1"),
            cap(3, "chapter", "Ch2"),
        ];
        let mut node_to_page = BTreeMap::new();
        node_to_page.insert(NodeId(1), 0);
        node_to_page.insert(NodeId(2), 0);
        node_to_page.insert(NodeId(3), 1);
        let out = compute_per_page_strings(&captures, &node_to_page, 2);
        assert_eq!(out[0].get("chapter").map(String::as_str), Some("Ch1"));
        assert_eq!(out[0].get("section").map(String::as_str), Some("S1"));
        assert_eq!(out[1].get("chapter").map(String::as_str), Some("Ch2"));
        // section inherits unchanged.
        assert_eq!(out[1].get("section").map(String::as_str), Some("S1"));
    }
}
