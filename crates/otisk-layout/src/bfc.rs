//! Issue 333 — the block-formatting-context predicate, shared by the
//! layout post-passes (and, from Issue 334 on, by the page-assembly
//! float-placement pass).
//!
//! CSS 2.1 §9.4.1: a box establishes a new block formatting context
//! when it is a float, an absolutely-positioned box, an inline-block,
//! a table cell / caption / wrapper, a flex container, or a block box
//! with `overflow` other than `visible`. CSS Flexbox 1 §3 and CSS Grid
//! 1 §6 add the mirror-image case the box's own `display` cannot
//! express (Issue 453): every **item** of a flex or grid container
//! establishes an independent formatting context for its contents. The
//! predicate matters in two places the engine implements as post-passes
//! over taffy's additive layout:
//!
//! * **margin collapse** (CSS 2.1 §8.3.1) — margins never collapse
//!   across a BFC boundary: a BFC root's own margins do not collapse
//!   with its in-flow children's (Prince 12 release-note parity:
//!   "Don't collapse margins across block formatting context
//!   boundaries");
//! * **auto-height float containment** (CSS 2.1 §10.6.7) — only a BFC
//!   root extends its auto height to cover the bottom edge of its
//!   floats; a non-BFC auto-height block lets floats overflow.
//!
//! The **root** box also behaves as a BFC root (the initial containing
//! block), but the synthetic `arena.root` is special-cased by callers
//! (`id == arena.root`) rather than folded in here — the root has zero
//! margins by construction and its height feeds pagination, so callers
//! decide per-pass whether the root participates.

use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_style::css::property::{FloatValue, OverflowValue, PositionValue};

/// `true` if `id` establishes a new block formatting context (CSS 2.1
/// §9.4.1): `overflow != visible`, a float, an absolutely-positioned
/// box, a flex container, an inline-block, a table cell / wrapper — or
/// (Issue 453) a **flex / grid item**, whatever its own `display`.
#[must_use]
pub fn establishes_bfc(arena: &BoxArena, id: BoxId) -> bool {
    // Flex containers, table boxes and inline-blocks are their own
    // formatting contexts by box kind.
    if matches!(
        arena.get(id),
        Box::Flex { .. } | Box::Table { .. } | Box::InlineBlock { .. }
    ) {
        return true;
    }
    // Issue 453 — a flex ITEM (CSS Flexbox 1 §3: "a flex item
    // establishes an independent formatting context for its contents")
    // and a grid item (CSS Grid 1 §6, same wording) are BFC roots too,
    // and that is a fact about the box's PARENT, not about its own
    // `display`: an ordinary `display: block` child of a flex container
    // is a flex item. Consequently CSS Flexbox 1 §6 — "the margins of a
    // flex item do not collapse with anything" — so the item never
    // absorbs its first child's `margin-top` (which the engine would
    // then discard outright, since taffy, not block flow, positions the
    // item), never lets its last child's `margin-bottom` escape, and
    // does contain its own floats in its auto height (CSS 2.1 §10.6.7).
    //
    // Both flex and grid containers are `Box::Flex` carriers in this
    // engine (the taffy bridge promotes the carrier to
    // `taffy::Display::Grid` by reading `style.display` — Issue 438),
    // so one parent-kind test covers both. Anonymous item wrappers
    // (`wrap_flex_items`) are children of the carrier like any other
    // item, so they are covered as well. `display: contents` is not
    // implemented (no box is generated / skipped), so there is no
    // parent-skipping case to handle here yet.
    //
    // Out-of-flow children of a flex container (`position: absolute`)
    // are NOT flex items per §4, but they are already BFC roots via the
    // `position` test below, so the coarse parent test is harmless.
    if let Some(parent) = arena.parent(id) {
        if matches!(arena.get(parent), Box::Flex { .. }) {
            return true;
        }
    }
    let style = arena.get(id).style();
    if style.overflow != OverflowValue::Visible {
        return true;
    }
    if matches!(style.float, FloatValue::Left | FloatValue::Right) {
        return true;
    }
    if matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    ) {
        return true;
    }
    use otisk_style::computed::style::Display;
    matches!(
        style.display,
        Display::InlineBlock
            | Display::Flex
            | Display::InlineFlex
            | Display::Grid
            | Display::InlineGrid
            | Display::Table
    )
}
