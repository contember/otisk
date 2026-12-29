//! Anonymous-block wrapping (CSS Visual Formatting Model §9.2.1.1).
//!
//! Quoting the spec: *"When an inline box contains an in-flow block-level
//! box, the inline box (and its inline ancestors within the same line box)
//! are broken around the block-level box"* — and conversely, *"if a block
//! container box has a block-level box inside it, then we force it to have
//! only block-level boxes inside it"*.
//!
//! Concretely: when a block parent's children are a mix of block-level
//! boxes and inline-level / text boxes, each consecutive run of
//! inline/text siblings must be wrapped in an *anonymous block box*. The
//! anonymous block inherits styling from the parent for the four CSS
//! inheriting properties (`color`, `font-*`); non-inheriting properties
//! take their initial values (CSS Cascade Level 4 §6.5 + CSS Visual
//! Formatting Model §9.4.1).
//!
//! ## Whitespace handling
//!
//! Pure-whitespace text between block siblings never reaches this
//! module: the box-tree builder drops such text nodes at construction
//! time (CSS Text Module Level 3 §4.1.1 — see the `NodeKind::Text` arm
//! in [`crate::build`] and Issue 401's
//! `should_strip_inter_block_whitespace`, which strips only when the
//! parent has a block-level sibling AND the governing `white-space`
//! mode actually collapses the characters). That node-level drop is
//! what keeps an HTML source like `<div> <p>x</p> </div>` from leaving
//! ghost anonymous blocks around single spaces. This module itself
//! performs **no** whitespace trimming: [`wrap_inline_runs`] wraps the
//! surviving boxes verbatim, and leading/trailing spaces *inside* a
//! surviving text fragment are collapsed later by the inline layout
//! pipeline. The flex variant ([`push_anon_block_for_flex`]) does drop
//! whole runs that consist only of collapsible white space (CSS
//! Flexbox 1 §4, Issue 421).
//!
//! ## Out-of-flow children (Issue 351)
//!
//! Only *in-flow* block-level boxes break an inline run. An absolutely
//! positioned (`position: absolute | fixed`) `Box::Block` — e.g. an abs
//! `<span>` blockified per Issue 248, or an abs `<div>` mid-paragraph —
//! is removed from flow and must NOT split the surrounding text into
//! two anonymous blocks. [`wrap_inline_runs`] hoists such boxes as
//! out-of-flow siblings of the anonymous block wrapping the run they
//! interrupt, mirroring the direct-child placement Issue 277
//! established for out-of-flow replaced elements (`Box::Image` /
//! `Box::Svg`).
//!
//! ## Out-of-flow descendants nested in inline children (Issue 352)
//!
//! Issue 351 only saw abs boxes that were *direct* children of the
//! block parent. An abs element nested inside an inline ancestor —
//! `<p>… <span class="rel">anchor<span class="abs">A</span></span>
//! …</p>` — stayed a child of the `Box::Inline` and reached the inline
//! glyph walker, which treated the blockified `Box::Block` as
//! transparent: the abs content rendered as in-flow inline TEXT at its
//! source position, with `left` / `top` insets ignored and its
//! background dropped. [`wrap_inline_runs`] now runs a pre-pass
//! ([`hoist_abs_from_inline_descendants`]) that digs through
//! `Box::Inline` children (recursively, but never into a
//! `Box::InlineBlock`, whose interior forms its own context and gets
//! the Issue 352 inline-pipeline treatment instead) and re-parents
//! every abs/fixed `Box::Block` descendant as a direct out-of-flow
//! sibling spliced right after its host inline. From there the Issue
//! 351 hoist machinery applies unchanged: the surrounding text stays
//! ONE inline formatting context and taffy resolves the abs box's
//! `inset_*` against the block parent.
//!
//! Containing-block fidelity: per CSS 2.1 §10.1 the true CB of an abs
//! descendant of a *relatively positioned inline* is formed from the
//! span's line-box fragments (first fragment's padding edge). The
//! engine approximates that CB with the host block the box is hoisted
//! into; Issue 353 (nearest-positioned-ancestor selection in the taffy
//! bridge) records such boxes in
//! [`BoxArena::abs_anchored_to_host_block`] so its re-parenting walk
//! leaves them pinned to the host block — a farther positioned *block*
//! ancestor would be a strictly worse stand-in for the inline's line
//! boxes. The true line-box CB stays the documented follow-up; the abs
//! element is at least out of flow and positioned.
//!
//! ## Why a dedicated module
//!
//! The anonymous-block rule is "the place most browser engines bug"
//! (Issue 15 brief). Keeping it in its own file with documented
//! invariants makes the rule auditable. The actual wrapping function
//! [`wrap_inline_runs`] is the only public entry point and is called
//! exactly once per block parent at build time.

use std::sync::Arc;

use crate::tree::{Box, BoxArena, BoxId, TableKind};
use otisk_style::computed::style::{ComputedStyle, Display};
use otisk_style::css::property::PositionValue;

/// Classification of a child box for the anonymous-block algorithm.
///
/// `Block` is the trigger: as soon as we see one of these mixed in with
/// inline / text, *every* run of inline/text in the same parent must be
/// wrapped. `InlineOrText` is what gets wrapped.
fn is_block(arena: &BoxArena, id: BoxId) -> bool {
    // Issue 351 — an out-of-flow (`position: absolute | fixed`)
    // `Box::Block` is NOT a run-terminating block sibling: CSS 2.1
    // §9.2.1.1 only breaks an inline formatting context around *in-flow*
    // block-level boxes. The wrap loop hoists these as out-of-flow
    // siblings of the anonymous block instead (see
    // [`is_out_of_flow_block`] + the hoist branch in
    // [`wrap_inline_runs`]).
    if is_out_of_flow_block(arena, id) {
        return false;
    }
    // Flex containers are block-level boxes for the purposes of the
    // anonymous-block rule — a `<div><p>x</p><div display:flex>…</div></div>`
    // is a pure-block parent for §9.2.1.1 purposes, NOT mixed.
    //
    // Issue 38: `Box::Table` (every table-related display variant) is
    // also block-level for the wrapping algorithm — a `<div><p>x</p>
    // <table>…</table></div>` parent is pure-block, not mixed.
    let b = arena.get(id);
    if matches!(b, Box::Block { .. } | Box::Flex { .. } | Box::Table { .. }) {
        return true;
    }
    // Issue 277 — CSS Display 3 §3.3 "Display Property Blockification":
    // `position: absolute | fixed` forces the element's used `display` to
    // be block-level. For non-replaced inlines this is handled by the
    // `box_tree::build` `<span>` / `<div display:inline>` branch (Issue
    // 248) which re-routes them through `Box::Block`. Replaced elements
    // (`<img>` / `<svg>`) take a dedicated `Box::Image` / `Box::Svg`
    // path that pre-dates that fix, so an abs `<img>` mixed with in-flow
    // block siblings was being treated as inline by the anon-wrap rule
    // and got swept into an anonymous block at the in-flow position.
    // Taffy then resolved the `bottom` inset against the zero-height
    // wrapper, sending the image into negative space (a 1in × 1in img
    // with `bottom:0.5in` landed at `wrapper.y − 1in − 0.5in`, i.e. mid-
    // page). The catalogue backcover QR (`.qrcode { position: absolute;
    // right: 0.5in; bottom: 0.5in }`) was the canonical real-world
    // reproduction. See `.plans/pdfx4-engine/issues/277-…`.
    //
    // Treat out-of-flow replaced elements as block-level for the wrap
    // rule so they stay direct children of the parent block and taffy
    // resolves their insets against the correct containing block.
    if matches!(b, Box::Image { .. } | Box::Svg { .. })
        && matches!(
            b.style().position,
            PositionValue::Absolute | PositionValue::Fixed
        )
    {
        return true;
    }
    false
}

/// Issue 351 — `true` iff `id` is an out-of-flow non-replaced block:
/// a [`Box::Block`] with `position: absolute | fixed`.
///
/// CSS 2.1 §9.2.1.1 breaks an inline formatting context only around
/// *in-flow* block-level boxes; an absolutely positioned element is
/// removed from flow entirely and must NOT interrupt the inline run it
/// sits in (Prince parity: "incorrect paragraph breaks caused by
/// absolutely positioned blocks inside inline content"). The Issue 248
/// blockification turns an abs `<span>` (or any abs inline) into a
/// `Box::Block`, and an abs `<div>` arrives here as `Box::Block`
/// naturally — pre-fix both were classified as run-terminating block
/// siblings, splitting `<p>text <span class=abs>X</span> more</p>`
/// into two anonymous blocks → two IFCs → a visible paragraph break.
///
/// [`wrap_inline_runs`] hoists these boxes as out-of-flow siblings of
/// the anonymous block wrapping the run they interrupt (the same
/// direct-child placement Issue 277 established for out-of-flow
/// replaced elements), so taffy still resolves their `inset_*` against
/// the correct containing block while the surrounding text stays one
/// IFC.
///
/// Replaced out-of-flow elements (`Box::Image` / `Box::Svg`, Issue
/// 277) keep their existing run-terminating classification in
/// [`is_block`] — changing them is out of scope for Issue 351 and
/// would shift the Issue 277 baseline.
fn is_out_of_flow_block(arena: &BoxArena, id: BoxId) -> bool {
    let b = arena.get(id);
    matches!(b, Box::Block { .. })
        && matches!(
            b.style().position,
            PositionValue::Absolute | PositionValue::Fixed
        )
}

/// GH issue #45 — `true` iff `id` is an **in-flow replaced box that the
/// layout side classifies as block-shaped while [`is_block`] classifies
/// it as inline**: a bare [`Box::Image`], or a [`Box::Svg`] whose
/// computed `display` is not `inline`.
///
/// This is the exact set the two classifiers disagreed about. Per the
/// Issue 42.1 deviation (`.plans/pdfx4-engine/DEVIATIONS.md`) a replaced
/// element is laid out as a fixed-size *block* leaf — `layout::block`'s
/// `classify_block_children` and the taffy bridge's
/// `classify_block_children_with_tables` both count it on the block
/// side, and the `ChildClass::Blocks` arm they select recurses into
/// block-shaped children only. [`is_block`] said "inline", so a mixed
/// run like `<p>text <img> more</p>` was left un-wrapped: the image got
/// its taffy leaf, and *neither* text segment got a taffy node nor an
/// inline measure. The copy was silently dropped.
///
/// The repair is to hand the layout side a child list both classifiers
/// read the same way: [`wrap_inline_runs`] wraps every box in this set
/// in its own anonymous block, so the parent sees uniformly block-level
/// children and each surrounding inline run becomes its own anonymous
/// block with a real inline formatting context.
///
/// This generalises what [`crate::build::try_pseudo_image_box`] has
/// done since Issue 134 for the one narrow spelling it could see
/// (`content: url(...)`), where the same hazard was documented in
/// place.
///
/// Deliberately **not** in the set:
///
///   * Out-of-flow (`position: absolute | fixed`) replaced elements —
///     Issue 277 already classifies those as block in [`is_block`], so
///     the two sides agree and they stay *direct* children of the block
///     parent (an anonymous wrapper would become their containing block
///     and break `inset_*` resolution).
///   * `display: inline` `<svg>` (Issue 265) — a genuine atomic inline
///     that the inline pipeline collects as a segment and emits through
///     the line fragment's `atomic_svg_placements`. Both classifiers
///     already agree it is inline; wrapping it would give it a second,
///     duplicate taffy leaf.
fn is_replaced_block_leaf(arena: &BoxArena, id: BoxId) -> bool {
    let b = arena.get(id);
    if matches!(
        b.style().position,
        PositionValue::Absolute | PositionValue::Fixed
    ) {
        return false;
    }
    match b {
        Box::Image { .. } => true,
        Box::Svg { style, .. } => !matches!(style.display, Display::Inline),
        _ => false,
    }
}

/// GH issue #45 — `true` iff `id` is a genuinely inline-level child:
/// neither a block-level box (in-flow or out-of-flow) nor one of the
/// replaced block leaves [`is_replaced_block_leaf`] picks out.
///
/// This is the "is there anything for an anonymous block to wrap?"
/// side of the [`needs_wrapping`] trigger.
fn is_true_inline(arena: &BoxArena, id: BoxId) -> bool {
    !is_block(arena, id) && !is_out_of_flow_block(arena, id) && !is_replaced_block_leaf(arena, id)
}

/// Issue 352 — `true` iff `id` is a `Box::Inline` whose descendant
/// closure (through nested `Box::Inline` boxes only) contains at least
/// one out-of-flow `Box::Block`. Read-only gate for the
/// [`hoist_abs_from_inline_descendants`] pre-pass: when no inline
/// child of the block parent carries one, the pre-pass returns the
/// child list untouched (no arena mutation, no re-allocation) — the
/// byte-identical fast path the WASM-parity corpus keys off.
fn inline_contains_abs_block(arena: &BoxArena, id: BoxId) -> bool {
    let Box::Inline { children, .. } = arena.get(id) else {
        return false;
    };
    children
        .iter()
        .any(|c| is_out_of_flow_block(arena, *c) || inline_contains_abs_block(arena, *c))
}

/// Issue 352 — remove every out-of-flow `Box::Block` descendant from
/// the `Box::Inline` rooted at `id` (digging through nested
/// `Box::Inline` boxes in document order) and collect the removed ids
/// into `hoisted`.
///
/// Deliberately does NOT descend into:
///
///   * `Box::InlineBlock` — its interior is an independent formatting
///     context; abs descendants there resolve against the
///     inline-block's padding box via the Issue 352 inline-pipeline
///     path (`otisk-layout::inline_block`), not against the outer
///     block parent.
///   * `Box::Block` (an in-flow block in inline context) — the inline
///     walker treats it transparently today; re-parenting its interior
///     would change an unrelated (already degraded) code path.
///
/// Issue 353 — `host_positioned` carries whether any `Box::Inline` on
/// the extraction path (from the block parent's direct inline child
/// down to the abs box, inclusive) is itself positioned (`position !=
/// static`). When it is, the abs box's true CB per CSS 2.1 §10.1 is
/// that inline's line boxes; the engine approximates it with the host
/// block the box is hoisted into. Such boxes are recorded in
/// [`BoxArena::abs_anchored_to_host_block`] so the Issue 353
/// nearest-positioned-ancestor re-parenting in the taffy bridge leaves
/// them attached to the host block instead of walking further up.
fn extract_abs_from_inline(
    arena: &mut BoxArena,
    id: BoxId,
    host_positioned: bool,
    hoisted: &mut Vec<BoxId>,
) {
    let Box::Inline { children, .. } = arena.get(id) else {
        return;
    };
    let host_positioned = host_positioned
        || !matches!(
            arena.get(id).style().position,
            PositionValue::Static | PositionValue::Running(_)
        );
    let original = children.clone();
    let mut retained: Vec<BoxId> = Vec::with_capacity(original.len());
    for c in original {
        if is_out_of_flow_block(arena, c) {
            if host_positioned {
                arena.abs_anchored_to_host_block.insert(c);
            }
            hoisted.push(c);
        } else {
            extract_abs_from_inline(arena, c, host_positioned, hoisted);
            retained.push(c);
        }
    }
    if let Box::Inline { children, .. } = arena.get_mut(id) {
        *children = retained;
    }
}

/// Issue 352 — pre-pass over a block parent's child list: every
/// abs/fixed `Box::Block` nested inside a `Box::Inline` child is
/// re-parented as a direct out-of-flow sibling spliced immediately
/// after its host inline (preserving document order among multiple
/// extracted boxes). The downstream Issue 351 hoist then keeps the
/// surrounding text one inline formatting context while taffy resolves
/// the abs box's `inset_*` against its containing block — the nearest
/// positioned block ancestor (or ICB) via the Issue 353 taffy-bridge
/// re-parenting, EXCEPT when the extraction path crossed a positioned
/// inline: those boxes are recorded in
/// [`BoxArena::abs_anchored_to_host_block`] and stay pinned to the
/// host block as the closest available stand-in for the inline's
/// line-box CB (the true line-box CB of a relative-inline host is the
/// documented Issue 352 follow-up).
fn hoist_abs_from_inline_descendants(arena: &mut BoxArena, children: Vec<BoxId>) -> Vec<BoxId> {
    if !children
        .iter()
        .any(|c| inline_contains_abs_block(arena, *c))
    {
        return children;
    }
    let mut out: Vec<BoxId> = Vec::with_capacity(children.len() + 1);
    for c in children {
        out.push(c);
        let mut hoisted: Vec<BoxId> = Vec::new();
        extract_abs_from_inline(arena, c, false, &mut hoisted);
        out.append(&mut hoisted);
    }
    out
}

/// `true` iff `children` mixes block-level and inline-level boxes.
///
/// Pure-block runs and pure-inline runs both pass through unchanged;
/// only the mixed case needs wrapping per CSS §9.2.1.1.
///
/// GH issue #45 — a second trigger: a run that mixes a *replaced block
/// leaf* ([`is_replaced_block_leaf`] — a bare `<img>`, a non-`inline`
/// `<svg>`) with genuinely inline content needs wrapping too, even when
/// no `Box::Block` sibling is present. `<p>text <img> more</p>` has no
/// block child at all under the pre-fix classification, so the pass
/// bailed here and the layout side then dropped both text runs (see
/// [`is_replaced_block_leaf`] for the full mechanism).
///
/// The trigger is deliberately *narrow*: a replaced leaf with no inline
/// sibling (`<figure><img></figure>`, `<div><img><img></div>`) still
/// needs no wrapping — the layout side classifies such a parent as
/// `ChildClass::Blocks` and recurses into every child, which is correct
/// and byte-identical to the pre-fix output.
fn needs_wrapping(arena: &BoxArena, children: &[BoxId]) -> bool {
    if children.iter().any(|c| is_replaced_block_leaf(arena, *c))
        && children.iter().any(|c| is_true_inline(arena, *c))
    {
        return true;
    }
    let mut has_block = false;
    let mut has_inline = false;
    for c in children {
        // Issue 351 — out-of-flow blocks count on the block side here:
        // mixing one with inline content still requires the wrap pass
        // to run (the abs box must be hoisted out of the inline run so
        // the parent's children stay uniformly block-level), and a
        // pure-block sibling list containing one still needs NO
        // wrapping. This keeps the trigger condition identical to the
        // pre-Issue-351 classification.
        if is_block(arena, *c) || is_out_of_flow_block(arena, *c) {
            has_block = true;
        } else {
            has_inline = true;
        }
        if has_block && has_inline {
            return true;
        }
    }
    false
}

/// Wrap consecutive inline/text runs in anonymous block boxes when
/// `children` mixes block and inline children of a block parent.
///
/// Returns a new child-id list that the caller can store on the parent
/// `Box::Block`. The input `children` is consumed; the returned list
/// has the same in-order semantics with the inline runs replaced by
/// freshly-allocated anonymous-block ids.
///
/// The `parent_style` is the parent block's computed style; anonymous
/// children inherit `color` / `font-*` from it and use initial values
/// for everything else (CSS §9.4.1).
pub fn wrap_inline_runs(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    // Issue 352 — re-parent abs/fixed `Box::Block` descendants nested
    // inside `Box::Inline` children as direct out-of-flow siblings
    // BEFORE classifying the child list, so the Issue 351 hoist (and
    // `needs_wrapping`, which counts out-of-flow blocks on the block
    // side) sees them. The pre-pass returns the input `Vec` unchanged
    // (no arena mutation) when no inline child carries an abs-block
    // descendant — the byte-identical fast path every existing fixture
    // takes.
    let children = hoist_abs_from_inline_descendants(arena, children);
    if !needs_wrapping(arena, &children) {
        return children;
    }

    let anon_style = anonymous_inherited_style(parent_style);
    let mut out: Vec<BoxId> = Vec::with_capacity(children.len());
    let mut run: Vec<BoxId> = Vec::new();
    // Issue 351 — out-of-flow blocks that interrupted a still-open
    // inline run. They are emitted immediately after the anonymous
    // block wrapping that run flushes, so the text on both sides of
    // the abs element stays ONE inline formatting context while the
    // abs box remains a direct child of the parent block (taffy then
    // resolves its `inset_*` against the correct containing block —
    // the Issue 277 placement contract).
    //
    // Static-position approximation (CSS 2.1 §10.3.7 / §10.6.4): when
    // the abs element declares no insets, its spec static position is
    // the hypothetical inline position mid-line. The engine
    // approximates it via taffy's block-child static position, i.e.
    // "after the anonymous block containing the run it interrupted".
    // Pre-Issue-351 the approximation was "between the two split
    // anonymous blocks" — equally inexact, so this is not a placement
    // regression; documents that set insets (the overwhelmingly common
    // abs idiom, and everything Issues 248/269/272/277 pin) are
    // unaffected because insets override the static position entirely.
    let mut pending_out_of_flow: Vec<BoxId> = Vec::new();
    for c in children {
        if is_out_of_flow_block(arena, c) {
            if run.is_empty() {
                // No inline run open — the abs box sits between block
                // siblings (or leads the child list); keep it at its
                // document position exactly as pre-Issue-351.
                out.push(c);
            } else {
                pending_out_of_flow.push(c);
            }
        } else if is_block(arena, c) || is_replaced_block_leaf(arena, c) {
            if !run.is_empty() {
                let drained = std::mem::take(&mut run);
                let anon_id = push_anon_block(arena, drained, &anon_style);
                out.push(anon_id);
            }
            out.append(&mut pending_out_of_flow);
            // GH issue #45 — a replaced block leaf is emitted *inside*
            // its own anonymous block rather than bare. That is what
            // makes the two classifiers agree: the parent's child list
            // becomes uniformly `Box::Block`, and the layout side's
            // `ChildClass::Blocks` recursion reaches the wrapper of
            // every run — including the inline runs on either side,
            // which now own a real inline formatting context.
            //
            // The wrapper also keeps the pre-fix margin-collapse
            // topology intact: `margin_collapse::in_flow_block`
            // excludes `Box::Image` / `Box::Svg`, so a *bare* replaced
            // child would have been invisible to the collapse walk and
            // the reflow would drop it from the stack, collapsing the
            // container's height. The anonymous `Box::Block` is
            // in-flow, is not self-collapsing (the Issue 302 replaced-
            // child guard), and carries no margins of its own — so the
            // replaced element's own margins stay inside it exactly as
            // they already do for the `<div><p>x</p><img></div>` shape
            // this pass has always wrapped.
            if is_replaced_block_leaf(arena, c) {
                let anon_id = push_anon_block(arena, vec![c], &anon_style);
                out.push(anon_id);
            } else {
                out.push(c);
            }
        } else {
            run.push(c);
        }
    }
    if !run.is_empty() {
        let anon_id = push_anon_block(arena, run, &anon_style);
        out.push(anon_id);
    }
    out.append(&mut pending_out_of_flow);
    out
}

/// Construct the [`ComputedStyle`] that an anonymous block carries.
///
/// CSS §9.4.1 specifies: the anonymous box inherits properties that
/// would normally inherit (the full CSS Cascade §6.5 inherited set —
/// `text-align`, `text-indent`, `line-height`, `direction`,
/// `letter-spacing`, `hanging-punctuation`, the `font-*` family, …),
/// everything else takes its initial value.
///
/// Issue 312 — the pre-Issue-312 builder only copied four inherited
/// fields (`color` / `font-size` / `font-family` / `font-weight`) and
/// left every other inherited property at its initial value. That
/// dropped `text-align` on the floor: a justified paragraph whose
/// inline content gets wrapped in an anonymous block (e.g. a
/// `::first-letter` drop-cap float beside the body run) fell back to
/// the initial `text-align: start`, so its lines emitted **left-
/// aligned / ragged** instead of justified — the visible defect on
/// `examples/book`'s drop-cap paragraphs (plain-word line-ends fell
/// short of the content edge; only hanging hyphens reached it).
///
/// Fix: seed the *whole* inherited set from the parent by running the
/// cascade with an empty declaration list. `compute`
/// already overlays every CSS Cascade §6.5 inherited property from the
/// parent before applying declarations; with no declarations the
/// result is exactly "inherit everything inheritable, initial for the
/// rest" — which is the §9.4.1 anonymous-box style. We then force
/// `display: Block` (an anonymous block is block-level by
/// construction). For the common case where the parent's inherited
/// properties are all at their initial values (plain left-aligned body
/// text) the result is byte-identical to the pre-Issue-312 style, so
/// the WASM-parity baseline is preserved.
fn anonymous_inherited_style(parent: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    let mut style =
        otisk_style::computed::compute::compute(&[], parent, parent.font_size, None, None);
    style.display = Display::Block;
    Arc::new(style)
}

fn push_anon_block(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    style: &Arc<ComputedStyle>,
) -> BoxId {
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Block {
        children,
        style: style.clone(),
        dom_node: None,
    });
    id
}

/// Issue 86 / 60.2 — CSS 2.1 §17.2.1 anonymous-table HTML fixup.
///
/// Walk a table-container's children list and normalise it into the
/// shape Issue 39's layout pass expects. Three patterns are repaired:
///
/// * **Wrapper (`display: table`) children that are not table-internal
///   roles** — stray text / block / inline — get wrapped in an anonymous
///   `Cell` → `Row` → `RowGroup` chain (CSS 2.1 §17.2.1 step "If a
///   child C of a 'table' or 'inline-table' box is not a proper
///   table child, then …").
/// * **Bare `Row` children of a wrapper** (e.g. an HTML5
///   foster-parented `<tr>` with no `<tbody>`, or a CSS-only
///   `display: table` with `display: table-row` grandchildren) are
///   grouped into an anonymous `RowGroup` (CSS 2.1 §17.2.1 step "If a
///   child C of a 'table' / 'inline-table' is a 'table-row' …").
/// * **RowGroup / HeaderGroup / FooterGroup children that contain
///   stray non-`Row` boxes** get those boxes wrapped in an anonymous
///   `Cell` → `Row` pair.
/// * **Row children that contain stray non-`Cell` boxes** get those
///   boxes wrapped in an anonymous `Cell`.
///
/// The fixup is a single forward pass — each box's container `kind`
/// determines which fixup applies; the helper recurses into row-groups
/// to also catch stray non-row children one level deeper. The walk is
/// deterministic (left-to-right; anonymous boxes are pushed in
/// traversal order) so byte-equal input ⇒ byte-equal arena.
///
/// `parent_kind` describes the surrounding box's `TableKind`. The
/// caller passes:
///
/// * `TableKind::Wrapper` when normalising a `display: table` box.
/// * `TableKind::RowGroup` / `HeaderGroup` / `FooterGroup` for the
///   three row-group variants.
/// * `TableKind::Row` for a `<tr>`-equivalent.
///
/// `parent_style` is used to derive inherited fields for the anonymous
/// boxes (CSS Cascade §6.5).
pub fn normalize_table_children(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_kind: TableKind,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    match parent_kind {
        TableKind::Wrapper => normalize_wrapper_children(arena, children, parent_style),
        TableKind::RowGroup | TableKind::HeaderGroup | TableKind::FooterGroup => {
            normalize_row_group_children(arena, children, parent_style)
        }
        TableKind::Row => normalize_row_children(arena, children, parent_style),
        // Cell / Caption / Column / ColumnGroup — no internal table
        // structure to enforce. Cells already use `wrap_inline_runs` for
        // block-anonymous handling; the others are leaves for fixup
        // purposes.
        _ => children,
    }
}

/// Classify a child of a `display: table` box for the §17.2.1 fixup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WrapperSlot {
    /// A proper child for a table wrapper: `RowGroup`, `HeaderGroup`,
    /// `FooterGroup`, `Caption`, `ColumnGroup`, `Column`.
    Proper,
    /// A bare `Row` — must be lifted into an anonymous `RowGroup`.
    BareRow,
    /// A bare `Cell` — must be lifted into anonymous `Row` →
    /// `RowGroup`.
    BareCell,
    /// Stray text / inline / block / image / flex / nested-table —
    /// must be lifted into anonymous `Cell` → `Row` → `RowGroup`.
    Stray,
}

fn classify_wrapper_child(arena: &BoxArena, id: BoxId) -> WrapperSlot {
    match arena.get(id) {
        Box::Table { kind, .. } => match kind {
            TableKind::RowGroup
            | TableKind::HeaderGroup
            | TableKind::FooterGroup
            | TableKind::Caption
            | TableKind::ColumnGroup
            | TableKind::Column => WrapperSlot::Proper,
            TableKind::Row => WrapperSlot::BareRow,
            TableKind::Cell => WrapperSlot::BareCell,
            TableKind::Wrapper => WrapperSlot::Stray,
        },
        _ => WrapperSlot::Stray,
    }
}

fn normalize_wrapper_children(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    // Quick check: any wrapping needed at all?
    let needs_any = children
        .iter()
        .any(|c| !matches!(classify_wrapper_child(arena, *c), WrapperSlot::Proper));
    if !needs_any {
        return children;
    }

    let mut out: Vec<BoxId> = Vec::with_capacity(children.len());
    // Buffers for runs that need wrapping. A `bare_rows` run becomes a
    // single anonymous RowGroup. A `cell_run` becomes a single
    // anonymous Row inside an anonymous RowGroup. A `stray_run`
    // becomes a single anonymous Cell inside an anonymous Row inside
    // an anonymous RowGroup. Mixed bare-cells + stray content within
    // one logical row collapse into the SAME anonymous Row (one row
    // with multiple cells, the stray content first wrapped in an
    // anon-cell).
    let mut bare_row_run: Vec<BoxId> = Vec::new();
    // Pending cells (mix of stray-wrapped-in-anon-cell + real bare
    // cells) accumulating into one anonymous row, which itself will
    // accumulate into the anonymous row-group below.
    let mut pending_row_cells: Vec<BoxId> = Vec::new();
    let mut pending_stray: Vec<BoxId> = Vec::new();

    let flush_pending_stray =
        |arena: &mut BoxArena, stray: &mut Vec<BoxId>, row_cells: &mut Vec<BoxId>| {
            if stray.is_empty() {
                return;
            }
            let drained = std::mem::take(stray);
            let cell_id = push_anon_table_cell(arena, drained, parent_style);
            row_cells.push(cell_id);
        };

    let flush_pending_row_group = |arena: &mut BoxArena,
                                   row_cells: &mut Vec<BoxId>,
                                   bare_rows: &mut Vec<BoxId>,
                                   out: &mut Vec<BoxId>| {
        // First close any open anon-row in `row_cells` into the
        // anon-row that joins the bare-row run.
        if !row_cells.is_empty() {
            let drained = std::mem::take(row_cells);
            let row_id = push_anon_table_row(arena, drained, parent_style);
            bare_rows.push(row_id);
        }
        if !bare_rows.is_empty() {
            let drained = std::mem::take(bare_rows);
            let rg_id = push_anon_table_row_group(arena, drained, parent_style);
            out.push(rg_id);
        }
    };

    for child in children {
        match classify_wrapper_child(arena, child) {
            WrapperSlot::Proper => {
                flush_pending_stray(arena, &mut pending_stray, &mut pending_row_cells);
                flush_pending_row_group(arena, &mut pending_row_cells, &mut bare_row_run, &mut out);
                out.push(child);
            }
            WrapperSlot::BareRow => {
                flush_pending_stray(arena, &mut pending_stray, &mut pending_row_cells);
                // Close the in-progress anonymous row (from pending
                // cells) FIRST so it joins the anonymous row-group
                // that wraps this bare row too.
                if !pending_row_cells.is_empty() {
                    let drained = std::mem::take(&mut pending_row_cells);
                    let row_id = push_anon_table_row(arena, drained, parent_style);
                    bare_row_run.push(row_id);
                }
                bare_row_run.push(child);
            }
            WrapperSlot::BareCell => {
                flush_pending_stray(arena, &mut pending_stray, &mut pending_row_cells);
                pending_row_cells.push(child);
            }
            WrapperSlot::Stray => {
                pending_stray.push(child);
            }
        }
    }
    // Final flush.
    flush_pending_stray(arena, &mut pending_stray, &mut pending_row_cells);
    flush_pending_row_group(arena, &mut pending_row_cells, &mut bare_row_run, &mut out);

    out
}

fn normalize_row_group_children(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    // Within a row-group, every direct child should be a `Row`. Stray
    // content gets wrapped in anonymous `Cell` → `Row`; bare cells get
    // wrapped in anonymous `Row`.
    let needs_any = children.iter().any(|c| {
        !matches!(
            arena.get(*c),
            Box::Table {
                kind: TableKind::Row,
                ..
            }
        )
    });
    if !needs_any {
        return children;
    }

    let mut out: Vec<BoxId> = Vec::with_capacity(children.len());
    let mut pending_row_cells: Vec<BoxId> = Vec::new();
    let mut pending_stray: Vec<BoxId> = Vec::new();

    let flush_stray = |arena: &mut BoxArena, stray: &mut Vec<BoxId>, row: &mut Vec<BoxId>| {
        if stray.is_empty() {
            return;
        }
        let drained = std::mem::take(stray);
        let cell_id = push_anon_table_cell(arena, drained, parent_style);
        row.push(cell_id);
    };

    let flush_row = |arena: &mut BoxArena, row: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
        if row.is_empty() {
            return;
        }
        let drained = std::mem::take(row);
        let row_id = push_anon_table_row(arena, drained, parent_style);
        out.push(row_id);
    };

    for child in children {
        match arena.get(child) {
            Box::Table {
                kind: TableKind::Row,
                ..
            } => {
                flush_stray(arena, &mut pending_stray, &mut pending_row_cells);
                flush_row(arena, &mut pending_row_cells, &mut out);
                out.push(child);
            }
            Box::Table {
                kind: TableKind::Cell,
                ..
            } => {
                flush_stray(arena, &mut pending_stray, &mut pending_row_cells);
                pending_row_cells.push(child);
            }
            _ => pending_stray.push(child),
        }
    }
    flush_stray(arena, &mut pending_stray, &mut pending_row_cells);
    flush_row(arena, &mut pending_row_cells, &mut out);
    out
}

fn normalize_row_children(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    // Within a row, every direct child should be a `Cell`. Stray
    // content gets wrapped in anonymous `Cell`.
    let needs_any = children.iter().any(|c| {
        !matches!(
            arena.get(*c),
            Box::Table {
                kind: TableKind::Cell,
                ..
            }
        )
    });
    if !needs_any {
        return children;
    }

    let mut out: Vec<BoxId> = Vec::with_capacity(children.len());
    let mut pending_stray: Vec<BoxId> = Vec::new();

    let flush_stray = |arena: &mut BoxArena, stray: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
        if stray.is_empty() {
            return;
        }
        let drained = std::mem::take(stray);
        let cell_id = push_anon_table_cell(arena, drained, parent_style);
        out.push(cell_id);
    };

    for child in children {
        match arena.get(child) {
            Box::Table {
                kind: TableKind::Cell,
                ..
            } => {
                flush_stray(arena, &mut pending_stray, &mut out);
                out.push(child);
            }
            _ => pending_stray.push(child),
        }
    }
    flush_stray(arena, &mut pending_stray, &mut out);
    out
}

fn push_anon_table_cell(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> BoxId {
    // Anonymous-cell children that mix block + inline still need the
    // §9.2.1.1 anonymous-block wrap.
    let style = anonymous_table_style(parent_style, Display::TableCell);
    let children = wrap_inline_runs(arena, children, &style);
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Table {
        kind: TableKind::Cell,
        children,
        style,
        dom_node: None,
    });
    id
}

fn push_anon_table_row(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> BoxId {
    let style = anonymous_table_style(parent_style, Display::TableRow);
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Table {
        kind: TableKind::Row,
        children,
        style,
        dom_node: None,
    });
    id
}

fn push_anon_table_row_group(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> BoxId {
    let style = anonymous_table_style(parent_style, Display::TableRowGroup);
    let id = BoxId(arena.boxes.len() as u32);
    arena.boxes.push(Box::Table {
        kind: TableKind::RowGroup,
        children,
        style,
        dom_node: None,
    });
    id
}

/// Construct the [`ComputedStyle`] for an anonymous table-* box.
/// Inherits `color` / `font-*` from the parent and sets `display` to
/// the synthesised role. Everything else takes its initial value
/// (CSS §17.5 + §9.4.1).
fn anonymous_table_style(parent: &Arc<ComputedStyle>, display: Display) -> Arc<ComputedStyle> {
    Arc::new(ComputedStyle {
        // Issue 96 — `Color` is `Clone` not `Copy` (the typed variants
        // include `Named { String, Vec<f32>, … }`).
        color: parent.color.clone(),
        font_size: parent.font_size,
        font_family: parent.font_family.clone(),
        font_weight: parent.font_weight,
        display,
        ..ComputedStyle::default()
    })
}

/// Issue 36 / Phase 2 — flex-container variant of [`wrap_inline_runs`].
///
/// CSS Flexbox 1 §4 "Flex Items":
///
/// > Each in-flow child of a flex container becomes a **flex item**, and
/// > each contiguous sequence of child text runs is wrapped in an
/// > **anonymous block container flex item**.
///
/// The rule is two-fold:
///
/// 1. **Each in-flow element child** of a flex container is its own flex
///    item — no merging with siblings, regardless of whether the
///    element's `display` is block-level or inline-level. Block-natural
///    children ([`Box::Block`], [`Box::Flex`], [`Box::Table`],
///    [`Box::Image`], [`Box::Svg`]) pass through unchanged — they are
///    already valid flex items. Inline-natural children
///    ([`Box::Inline`], [`Box::InlineBlock`]) each get wrapped in their
///    OWN single-child anonymous block ("blockified" per CSS Display 3
///    §3.3) so the downstream taffy bridge can emit one flex node per
///    child without a special inline-item code path.
/// 2. **Each contiguous run of [`Box::Text`] siblings** is collapsed
///    into ONE anonymous block flex item. Element children — block or
///    inline — break the text run; an `<span>` between two text nodes
///    produces three flex items (text-run, span, text-run), not one.
///
/// Issue 288 — the pre-fix implementation merged every non-Block / non-
/// Flex / non-Table child into one contiguous "non-item run" and emitted
/// ONE anonymous block per run. That collapsed every `<flex><span>A</span>
/// <span>B</span></flex>` to a single flex item carrying both spans'
/// content concatenated together, so `justify-content: space-between`
/// had nothing to distribute. The fix walks the children in source order
/// and emits per-element-child anon wrappers separately from the per-
/// text-run anon wrapper.
///
/// Issue 421 — the second half of the §4 sentence:
///
/// > However, if the entire sequence of child text runs contains only
/// > white space (i.e. characters that can be affected by the
/// > `white-space` property) it is instead not rendered (just as if its
/// > text nodes were `display: none`).
///
/// A text-run sequence consisting solely of *collapsible* white space
/// (the CSS Text 3 §4.1 document-white-space set — space / tab / CR /
/// LF / FF, explicitly NOT U+00A0 NBSP) under a collapsing `white-space`
/// mode therefore produces **no** anonymous flex item. Without this
/// guard, pretty-printed source (`<span>A</span>\n  <span>B</span>`) or
/// even a single inter-tag space creates a phantom flex item between
/// every pair of element children — consuming a `justify-content:
/// space-between` / `gap` slot and shifting every real item. The check
/// honours the run's inherited `white-space`: under `pre` / `pre-wrap`
/// the spaces are preserved (not "only white space" in the collapsible
/// sense) and the run still renders; under `pre-line` a newline is a
/// forced break and the run survives, while a space-only run still
/// drops. NBSP-bearing runs always render (Issue 401 lesson).
pub fn push_anon_block_for_flex(
    arena: &mut BoxArena,
    children: Vec<BoxId>,
    parent_style: &Arc<ComputedStyle>,
) -> Vec<BoxId> {
    let anon_style = anonymous_inherited_style(parent_style);
    let mut out: Vec<BoxId> = Vec::with_capacity(children.len());
    // Accumulator for the current contiguous text-run sequence. Element
    // children flush this accumulator before they are emitted; the final
    // flush after the loop catches a trailing text run.
    let mut text_run: Vec<BoxId> = Vec::new();

    /// Block-natural children pass through verbatim — they already
    /// satisfy the "is a flex item" precondition.
    fn is_block_natural(arena: &BoxArena, id: BoxId) -> bool {
        matches!(
            arena.get(id),
            Box::Block { .. }
                | Box::Flex { .. }
                | Box::Table { .. }
                | Box::Image { .. }
                | Box::Svg { .. }
        )
    }

    /// Inline-natural element children get wrapped in their OWN single-
    /// child anonymous block — one anon block per element child, NOT
    /// merged with siblings. The single child is the inline element
    /// itself; its descendants keep their inline-formatting context
    /// inside the anon block.
    fn is_inline_element(arena: &BoxArena, id: BoxId) -> bool {
        matches!(arena.get(id), Box::Inline { .. } | Box::InlineBlock { .. })
    }

    /// Text nodes (siblings of element children, or stand-alone text
    /// runs) — these collapse into the surrounding contiguous text-run
    /// sequence per CSS Flexbox 1 §4.
    fn is_text(arena: &BoxArena, id: BoxId) -> bool {
        matches!(arena.get(id), Box::Text { .. })
    }

    /// Issue 421 — CSS Flexbox 1 §4: "if the entire sequence of child
    /// text runs contains only white space it is instead not rendered".
    /// `true` when every [`Box::Text`] in the run consists solely of
    /// collapsible white space under that run's own `white-space` mode
    /// (each text box inherits its DOM parent's style, so a
    /// `white-space: pre` container keeps its space runs). Delegates to
    /// the Issue-401 classifier — the CSS collapsible set, NOT
    /// [`char::is_whitespace`]: an `&nbsp;`-only run is real content
    /// and still becomes a flex item.
    fn run_is_unrendered_whitespace(arena: &BoxArena, run: &[BoxId]) -> bool {
        run.iter().all(|id| match arena.get(*id) {
            Box::Text { text, style, .. } => {
                crate::build::should_strip_inter_block_whitespace(text, style.white_space)
            }
            // Non-text boxes never enter the accumulator; treat any
            // defensively as real content so nothing is dropped.
            _ => false,
        })
    }

    for c in children {
        if is_text(arena, c) {
            // Accumulate into the pending text run; it will flush
            // either when an element child appears or after the loop.
            text_run.push(c);
            continue;
        }
        // Element child — flush any pending text run as ONE anon block
        // flex item first, then emit this element as its own flex item.
        // Issue 421 — a whitespace-only sequence is not rendered: drop
        // it instead of emitting a phantom flex item.
        if !text_run.is_empty() {
            let drained = std::mem::take(&mut text_run);
            if !run_is_unrendered_whitespace(arena, &drained) {
                let anon_id = push_anon_block(arena, drained, &anon_style);
                out.push(anon_id);
            }
        }
        if is_block_natural(arena, c) {
            // Block / Flex / Table / Image / Svg — pass through.
            out.push(c);
        } else if is_inline_element(arena, c) {
            // Inline / InlineBlock — wrap THIS single element in its
            // own anon block (CSS Flexbox 1 §4 "blockification").
            let anon_id = push_anon_block(arena, vec![c], &anon_style);
            out.push(anon_id);
        } else {
            // Defensive — every Box variant should be handled above.
            // Fall through to a per-child anon wrap rather than dropping
            // the box silently.
            let anon_id = push_anon_block(arena, vec![c], &anon_style);
            out.push(anon_id);
        }
    }
    // Trailing text run, if any, becomes one final anon block flex item
    // — unless it is whitespace-only (Issue 421, same §4 rule as the
    // mid-loop flush).
    if !text_run.is_empty() && !run_is_unrendered_whitespace(arena, &text_run) {
        let anon_id = push_anon_block(arena, text_run, &anon_style);
        out.push(anon_id);
    }
    out
}
