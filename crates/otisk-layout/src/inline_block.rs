//! Sub-layout pass for `display: inline-block` (CSS 2.1 §9.2.4).
//!
//! An inline-block element is an atomic inline-level box on its parent
//! line: K-P treats it as one non-breakable item of width equal to the
//! inline-block's *outer* width (content + padding + border). The
//! interior is laid out as a block in its own formatting context, with
//! `style.width` defining the content-box width.
//!
//! This module is the pre-measurement step the inline collector runs
//! when it encounters a [`otisk_box_tree::Box::InlineBlock`]. The
//! collector caches the resulting [`InlineBlockFragment`] in the
//! [`crate::EngineInlineMeasurer`] so the page assembler can
//! recover the sub-glyphs at placement time without re-shaping.
//!
//! ## Width sizing (Issue 173 → Issue 391)
//!
//! - **Explicit `width: <length>` / `<percent>`** is honoured
//!   `box-sizing`-aware: under the `content-box` default the declared
//!   width is the content-box width; under `border-box` it is the
//!   outer (border-box) width and the interior shrinks.
//! - **`width: auto`** is sized **shrink-to-fit** (CSS 2.1 §10.3.9):
//!   `min(max(min-content, available), max-content)`, where
//!   max-content / min-content are measured on the interior via
//!   [`crate::inline::inline_intrinsic_widths`] (the Issue 272 /
//!   Issue 361 probe machinery) and `available` is the line's
//!   remaining content width. An auto-width inline-block therefore
//!   ALWAYS keeps its atomic box — the pre-Issue-391 "dissolve into
//!   inline flow" fallback (which returned `None` here and lost the
//!   box + its decoration) is gone.
//! - **`min-width` / `max-width`** clamp the resolved content width on
//!   BOTH the auto-width and the explicit-width path (CSS 2.1 §10.4;
//!   `max-width` first, then `min-width` wins on conflict).
//! - **Inline-only children.** Block-level children inside an inline-
//!   block (`<span style="display:inline-block"><div>…</div></span>`)
//!   route through the same `measure_inline_root` path as
//!   the parent's inline content — `Box::Block` reaching that walk
//!   triggers the existing "transparent block in inline flow" branch.
//!   A real block-formatting context for inline-block children is
//!   deferred.
//! - **Baseline = first line baseline.** CSS 2.1 §10.8 specifies
//!   *last* line baseline; v1 uses the first as a single-line proxy.
//!   The fixture's `.label` is always a single line, so this is
//!   spec-exact for the target case. Multi-line inline-block will
//!   land in a follow-up.
//! - **`overflow: visible` only.** No clipping / `bottom margin edge`
//!   baseline rule.
//! - **No height override.** `height: <length>` is honoured if set
//!   (clamps `outer_height`), but contents may overflow.
//! - **`vertical-align`: `baseline` (default) plus the Issue 338
//!   parent-relative keywords (`middle` / `text-top` / `text-bottom`,
//!   applied as a whole-box shift by the inline collector). `sub` /
//!   `super` / lengths on the inline-block itself are not box-shifted.**
//! - **`text-align` inside the inline-block** is the interior's own
//!   (CSS 2.1 §16.2, resolved by the shared inline emit loop like any
//!   other paragraph). GH issue #47 — until then the interior WAS laid
//!   out aligned, but the outer splice re-based every sub-glyph on the
//!   first one and normalised the offset away again, so an aligned
//!   inline-block set flush-start.
//! - **Replaced children (GH issue #47).** An in-flow, inline-level
//!   `<img>` / `<svg>` inside the inline-block is an atomic inline in
//!   THIS interior's formatting context (the Issue 265 path), because
//!   the interior never reaches the taffy bridge and so has no leaf of
//!   its own to be emitted from — pre-#47 such an element was dropped
//!   from the output entirely. A *block-level* replaced child
//!   (`img { display: block; margin: 0 auto }`) still has no placement
//!   mechanism here: CSS 2.1 §10.3.3 is `crate::auto_margin`'s business
//!   and needs the real block formatting context this list defers.
//!
//! ## Issue 339 — padding / border insets + decoration
//!
//! The outer width is the **border-box** width (`box-sizing`-aware:
//! `width + padding + border` under the `content-box` default), the
//! interior is laid out at the true content-box width with glyph
//! positions relative to the content-box origin, and the line builder
//! offsets the spliced sub-glyphs by `border.left + padding.left`. The
//! placed outer box is recorded per line as an
//! [`crate::inline::AtomicBlockPlacement`] so the page assembler can
//! paint the inline-block's `background-color` / `border` at the
//! placed position. All of it degrades to the pre-339 arithmetic when
//! the inline-block declares no padding and no border.

use crate::abs_pos_solver::{solve_inline_axis, AutoOr, InlineAxisInput};
use crate::inline::{measure_inline_root, FontProvider, FontStyle, InlineLayout};
use crate::measure_scope::MeasureScope;
use otisk_box_tree::{Box, BoxArena, BoxId};
use otisk_style::computed::style::{ComputedStyle, SizeValue};
use otisk_style::css::property::BoxSizingValue;
use otisk_style::css::property::DirectionValue;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The measured inline-blocks on the lines of one inline layout. Shared,
/// because the same fragment serves every measurement at its width.
pub type InlineBlockFragments = BTreeMap<BoxId, Arc<InlineBlockFragment>>;

/// Result of the inline-block sub-layout. Cached by `BoxId` on the
/// inline measurer; the inline collector reads it once (to learn the
/// outer width for K-P) and the page assembler reads it again (to
/// emit the sub-glyphs at the placed origin).
#[derive(Clone, Debug)]
pub struct InlineBlockFragment {
    /// Outer (border-box) width in pt. Issue 339 — under the
    /// `box-sizing: content-box` default this is `style.width` +
    /// `padding.left + .right` + `border.left.width + .right.width`;
    /// under `border-box` it is `style.width` verbatim. This is the
    /// advance the K-P line builder reserves for the atomic box.
    pub outer_width_pt: f32,
    /// Outer height in pt — `inline_layout.total_height_pt` +
    /// `padding.top + .bottom` + `border.top.width + .bottom.width`,
    /// optionally clamped by `style.height` if explicit.
    pub outer_height_pt: f32,
    /// Distance from the top of the inline-block's *outer* box to the
    /// baseline of the first line of inline content. Used by the page
    /// assembler to align the inline-block's baseline with the
    /// surrounding line per CSS 2.1 §10.8. v1 uses the first line's
    /// baseline as a single-line proxy for the "last line baseline"
    /// rule.
    pub baseline_offset_pt: f32,
    /// Pre-shaped inline layout of the inline-block's interior, laid
    /// out at `content_width_pt = outer_width - paddings - borders`.
    /// Glyph positions are relative to the *content-box* origin
    /// (`(padding.left + border.left.width, padding.top + border.top.width)`
    /// inside the outer box). Issue 339 — the K-P line builder applies
    /// that left inset when it splices the sub-glyphs into the outer
    /// line (see `AtomicBlockMarker::content_inset_left_pt`).
    pub inline_layout: InlineLayout,
    /// Issue 352 — absolutely positioned descendants of this
    /// inline-block, resolved against the inline-block's **padding
    /// box** (CSS 2.1 §10.1: a positioned block-level ancestor forms
    /// the containing block at its padding edge; the engine applies
    /// the same rule whether or not the inline-block is itself
    /// positioned — a documented residual "CB = direct parent"
    /// approximation: Issue 353's nearest-positioned-ancestor
    /// re-parenting covers the block taffy tree, but the inline-block
    /// interior is laid out by this dedicated pipeline, outside that
    /// walk). The page assembler emits each
    /// child's background / border / glyphs offset by the
    /// inline-block's placed outer-box origin
    /// (`AtomicBlockPlacement`), AFTER the host line's in-flow glyphs
    /// (positioned content paints above the in-flow text per CSS 2.1
    /// Appendix E).
    ///
    /// Empty for every inline-block without an abs descendant — the
    /// WASM-parity baseline keys off this default.
    pub abs_children: Vec<AbsInlineBlockChild>,
}

/// Issue 352 — one absolutely positioned descendant of an
/// inline-block, laid out against the inline-block's padding box.
///
/// Geometry is recorded relative to the inline-block's **outer
/// (border-box) origin** so the page assembler can apply the placed
/// [`crate::inline::AtomicBlockPlacement`] verbatim:
/// `page_x = placement_x + x`, `page_y = placement_top + y`.
///
/// ## Resolution model (v1 scope, documented degradations)
///
/// * **Inline axis** — the spec-faithful CSS 2.1 §10.3.7 solver
///   ([`crate::abs_pos_solver::solve_inline_axis`]): all eight
///   `(left, width, right)` combinations, percentages against the
///   padding-box width, shrink-to-fit measured as the interior's
///   max line extent at the padding-box width (`min(max-content,
///   available)`; the min-content floor is not modelled). The static
///   position is approximated as the padding-box origin (`0.0`) —
///   the hypothetical in-flow inline position is not tracked.
/// * **Block axis** — §10.6.4 subset: explicit `top` wins; else
///   `bottom` positions the box's outer bottom edge `bottom` above the
///   padding-box bottom; both `auto` → padding-box top (static
///   position approximation). `height: auto` is the content height;
///   an explicit `height` is honoured `box-sizing`-aware (Issue 189).
/// * **Margins** — `ComputedStyle::margin` carries pre-resolved
///   lengths (`auto` → `0.0` earlier in the pipeline), so auto-margin
///   centring inside the abs context is out of scope.
/// * The interior is laid out by the inline pipeline
///   (`measure_inline_root`); block-level descendants
///   inside it degrade to the transparent walk that pipeline already
///   documents.
#[derive(Clone, Debug)]
pub struct AbsInlineBlockChild {
    /// Originating abs/fixed [`Box::Block`] — the page assembler's key
    /// into the arena for the box's `ComputedStyle` (background /
    /// border / overprint / text-shadow).
    pub box_id: BoxId,
    /// Border-box X relative to the inline-block's outer-box origin.
    pub x: f32,
    /// Border-box Y relative to the inline-block's outer-box origin.
    pub y: f32,
    /// Border-box width in pt.
    pub w: f32,
    /// Border-box height in pt.
    pub h: f32,
    /// Interior inline layout at the resolved content width. Glyph
    /// positions are relative to the abs child's content-box origin
    /// (`(x + border.left + padding.left, y + border.top +
    /// padding.top)` in inline-block outer-box coordinates).
    pub layout: InlineLayout,
}

/// Resolve a `min-width` / `max-width` [`SizeValue`] to a content-box
/// length in pt, or `None` when the property imposes no constraint.
///
/// `Auto` is the CSS initial value of both properties and means "no
/// constraint" (CSS 2.1 §10.4: `min-width` initial `0` behaves the same
/// as the engine's `Auto` carrier, `max-width` initial `none`).
/// Percentages and `calc(p% + len)` resolve against the inline-block's
/// containing block width — the line's available width (CSS 2.1
/// §10.4). A `border-box`-sized inline-block declares the BORDER-box
/// clamp, so the padding+border sum is subtracted to reach the
/// content-box clamp the shrink-to-fit arithmetic works in.
fn resolve_size_clamp(
    sv: SizeValue,
    available_width_pt: f32,
    box_sizing: BoxSizingValue,
    h_insets: f32,
) -> Option<f32> {
    let border_box_len = match sv {
        SizeValue::Auto => return None,
        SizeValue::Length(v) => v,
        SizeValue::Percent(p) => available_width_pt * p / 100.0,
        SizeValue::Calc { percent, length } => available_width_pt * percent / 100.0 + length,
    };
    let content_box_len = match box_sizing {
        BoxSizingValue::ContentBox => border_box_len,
        BoxSizingValue::BorderBox => border_box_len - h_insets,
    };
    Some(content_box_len.max(0.0))
}

/// Measure an inline-block sub-tree.
///
/// Always returns a fragment for a [`Box::InlineBlock`] — the
/// inline-block keeps its atomic box unconditionally (Issue 391). An
/// explicit `width: <length>` is honoured `box-sizing`-aware; a
/// `width: auto` inline-block is sized shrink-to-fit per CSS 2.1
/// §10.3.9. The resolved content width is clamped to the
/// `min-width` / `max-width` window on BOTH paths.
///
/// Returns `None` only when `box_id` does NOT point at a
/// [`Box::InlineBlock`] (a box-type guard for the caller); a
/// well-formed inline-block never yields `None`, so the collector's
/// transparent-walk fallback is unreachable for it.
#[must_use]
pub fn measure_inline_block_box(
    arena: &BoxArena,
    box_id: BoxId,
    // Issue 391 — the line's available (containing-block) width in pt.
    // An auto-width inline-block shrink-to-fits against it; percentage
    // `min-width` / `max-width` resolve against it.
    available_width_pt: f32,
    font_provider: &dyn FontProvider,
) -> Option<InlineBlockFragment> {
    measure_inline_block_in(
        arena,
        box_id,
        available_width_pt,
        font_provider,
        &MeasureScope::default(),
    )
    .map(Arc::unwrap_or_clone)
}

/// [`measure_inline_block_box`] within a layout pass: `scope` remembers the
/// box's intrinsic widths and its fragment at each used width, so the
/// repeated measurements an enclosing inline-block makes cost a lookup.
pub(crate) fn measure_inline_block_in(
    arena: &BoxArena,
    box_id: BoxId,
    available_width_pt: f32,
    font_provider: &dyn FontProvider,
    scope: &MeasureScope,
) -> Option<Arc<InlineBlockFragment>> {
    let style = match arena.get(box_id) {
        Box::InlineBlock { style, .. } => style,
        _ => return None,
    };

    // Issue 339 — honour `box-sizing` (Issue 189) when mapping the
    // width onto the content-box / border-box pair. Under the CSS 2.1
    // default (`content-box`) `width: 60pt` IS the content-box width,
    // so the border-box ("outer") width the line reserves is
    // `60 + padding + border` (90pt for the audit probe's
    // `padding:12pt; border:3pt`). Under `border-box` the declared
    // width is the outer width and the interior shrinks. With zero
    // padding + border the two models agree and both expressions
    // collapse to the declared width — keeping every undecorated
    // explicit-width inline-block byte-identical.
    let h_padding = style.padding.left + style.padding.right;
    let h_border = style.border.left.width + style.border.right.width;
    let h_insets = h_padding + h_border;
    let v_padding = style.padding.top + style.padding.bottom;
    let v_border = style.border.top.width + style.border.bottom.width;

    // The inline-block is the containing block of its interior, so an
    // explicit height is the percentage-height basis of the replaced
    // elements on its lines (CSS 2.1 §10.5), both for the shrink-to-fit
    // probes and for the final layout. Mirrors the `outer_height` rule
    // below.
    let own_content_height = match style.height {
        SizeValue::Length(h) if h > 0.0 => Some(match style.box_sizing {
            BoxSizingValue::ContentBox => h,
            BoxSizingValue::BorderBox => (h - v_padding - v_border).max(0.0),
        }),
        _ => None,
    };

    // A percentage has nothing to resolve against while the line's own
    // intrinsic width is being measured: it behaves as `auto` there (CSS
    // Sizing 3 §5.2.1). Resolved against the probe width it would make
    // the box, and with it the line, up to 1e6 pt wide.
    let is_probe = crate::inline::is_intrinsic_probe_width(available_width_pt);
    let used = |sv: SizeValue| match sv {
        SizeValue::Percent(_) | SizeValue::Calc { .. } if is_probe => SizeValue::Auto,
        other => other,
    };

    // Issue 391 — resolve the content-box width.
    //
    // * Explicit `width: <length>` → that length (the pre-391 path),
    //   mapped onto the content box `box-sizing`-aware.
    // * `width: auto` → CSS 2.1 §10.3.9 shrink-to-fit:
    //   `min(max(min-content, available), max-content)`, measured on
    //   the interior. `available` is the line width minus this
    //   inline-block's own horizontal insets (the interior's usable
    //   content width).
    //
    // The resolved content width is then clamped to the `min-width` /
    // `max-width` window (CSS 2.1 §10.4) on BOTH paths — the audit
    // probe showed `max-width` ignored even with an explicit `width`.
    let mut content_width = match used(style.width) {
        SizeValue::Length(w) if w > 0.0 => match style.box_sizing {
            BoxSizingValue::ContentBox => w,
            BoxSizingValue::BorderBox => (w - h_insets).max(0.0),
        },
        SizeValue::Percent(p) => {
            // A percentage `width` resolves against the containing
            // block (CSS 2.1 §10.3.9 treats a resolvable `width` as
            // non-auto). Map onto the content box `box-sizing`-aware.
            let border_box = available_width_pt * p / 100.0;
            match style.box_sizing {
                BoxSizingValue::ContentBox => border_box.max(0.0),
                BoxSizingValue::BorderBox => (border_box - h_insets).max(0.0),
            }
        }
        SizeValue::Calc { percent, length } => {
            let border_box = available_width_pt * percent / 100.0 + length;
            match style.box_sizing {
                BoxSizingValue::ContentBox => border_box.max(0.0),
                BoxSizingValue::BorderBox => (border_box - h_insets).max(0.0),
            }
        }
        // `width: auto` (incl. the `Length(0)` degenerate) — §10.3.9
        // shrink-to-fit.
        _ => {
            let (min_content, max_content) = match scope.intrinsic_widths(box_id) {
                Some(widths) => widths,
                None => {
                    let widths = crate::inline::inline_intrinsic_widths(
                        arena,
                        box_id,
                        own_content_height,
                        font_provider,
                        scope,
                    );
                    scope.remember_intrinsic_widths(box_id, widths);
                    widths
                }
            };
            let (margin_l, margin_r) = crate::inline::line_margins_pt(style);
            let available = (available_width_pt - margin_l - margin_r - h_insets).max(0.0);
            // §10.3.9: `min(max(preferred-minimum, available),
            // preferred)`.
            min_content.max(available).min(max_content)
        }
    };

    // CSS 2.1 §10.4 — clamp to `[min-width, max-width]`. `max-width`
    // applies first, then `min-width` wins on conflict (a `min` larger
    // than `max` clamps up). Both resolve to content-box lengths.
    if let Some(max_w) = resolve_size_clamp(
        used(style.max_width),
        available_width_pt,
        style.box_sizing,
        h_insets,
    ) {
        content_width = content_width.min(max_w);
    }
    if let Some(min_w) = resolve_size_clamp(
        used(style.min_width),
        available_width_pt,
        style.box_sizing,
        h_insets,
    ) {
        content_width = content_width.max(min_w);
    }
    content_width = content_width.max(0.0);

    // From here on nothing but the box itself and `content_width` decides
    // the result, which is what lets the scope key on the two.
    if let Some(fragment) = scope.fragment(box_id, content_width) {
        return Some(fragment);
    }
    let outer_width = content_width + h_insets;

    // Lay out the inline-block's interior through the canonical inline
    // shaping pipeline; we feed it the inline-block's own BoxId so its
    // `walk` enters the children through the existing
    // `Box::InlineBlock` transparent arm.
    //
    // No link targets preserves the WASM-parity invariant for the link
    // path; inline-block doesn't introduce links of its own (anchors
    // are still flagged on `Box::Inline` ancestors).
    let inline_layout = measure_inline_root(
        arena,
        box_id,
        content_width,
        own_content_height,
        font_provider,
        scope,
    );

    let content_height = inline_layout.total_height_pt;
    let mut outer_height = content_height + v_padding + v_border;
    if let SizeValue::Length(h) = style.height {
        if h > 0.0 {
            // Issue 339 — `box-sizing` applies to `height` too: under
            // the `content-box` default the declared height is the
            // content-box height (outer = h + insets, the pre-339
            // expression); under `border-box` it is the outer height,
            // floored at the vertical insets so the content box never
            // goes negative.
            outer_height = match style.box_sizing {
                BoxSizingValue::ContentBox => h + v_padding + v_border,
                BoxSizingValue::BorderBox => h.max(v_padding + v_border),
            };
        }
    }

    let baseline_offset = first_line_baseline_offset(
        style.as_ref(),
        font_provider,
        style.padding.top + style.border.top.width,
    );

    // Issue 352 — absolutely positioned descendants captured by the
    // interior segment walker are taken OUT of the interior flow
    // (`inline_layout` above carries no glyphs for them — pre-352 they
    // rendered as inline text) and resolved here against the
    // inline-block's padding box, now that the outer height is known.
    let abs_children = resolve_abs_children(
        arena,
        &inline_layout.out_of_flow_abs,
        style.as_ref(),
        outer_width,
        outer_height,
        font_provider,
        scope,
    );

    let fragment = InlineBlockFragment {
        outer_width_pt: outer_width,
        outer_height_pt: outer_height,
        baseline_offset_pt: baseline_offset,
        inline_layout,
        abs_children,
    };
    Some(scope.remember_fragment(box_id, content_width, fragment))
}

/// Issue 352 — lay each captured abs/fixed descendant of an
/// inline-block out against the inline-block's **padding box** and
/// return the resolved [`AbsInlineBlockChild`] placements (outer-box
/// relative coordinates). See the struct docs for the v1 resolution
/// model and its documented degradations.
fn resolve_abs_children(
    arena: &BoxArena,
    captured: &[BoxId],
    ib_style: &ComputedStyle,
    outer_width: f32,
    outer_height: f32,
    font_provider: &dyn FontProvider,
    scope: &MeasureScope,
) -> Vec<AbsInlineBlockChild> {
    if captured.is_empty() {
        return Vec::new();
    }
    // CSS 2.1 §10.1 — the containing block of an abs descendant of a
    // positioned block-level box is the ancestor's PADDING box.
    let cb_w = (outer_width - ib_style.border.left.width - ib_style.border.right.width).max(0.0);
    let cb_h = (outer_height - ib_style.border.top.width - ib_style.border.bottom.width).max(0.0);
    let mut out: Vec<AbsInlineBlockChild> = Vec::with_capacity(captured.len());
    for &abs_id in captured {
        let style = arena.get(abs_id).style();
        let pb_h = style.padding.left
            + style.padding.right
            + style.border.left.width
            + style.border.right.width;
        let pb_v = style.padding.top
            + style.padding.bottom
            + style.border.top.width
            + style.border.bottom.width;

        // Shrink-to-fit probe: lay the interior at the full available
        // width and take the widest line's glyph extent —
        // `min(max-content, available)` (the §10.3.7 min-content floor
        // is not modelled; see `AbsInlineBlockChild` docs).
        let avail = (cb_w - pb_h).max(0.0);
        let probe = measure_inline_root(arena, abs_id, avail, None, font_provider, scope);
        let shrink_to_fit_width = probe
            .line_fragments
            .iter()
            .flat_map(|l| l.glyphs.iter())
            .map(|g| g.x + g.advance)
            .fold(0.0_f32, f32::max);

        // `box-sizing: border-box` declares the BORDER-box width; the
        // §10.3.7 solver works in content-box widths (Issue 189).
        let solver_width = match (style.box_sizing, style.width) {
            (BoxSizingValue::BorderBox, SizeValue::Length(w)) => {
                SizeValue::Length((w - pb_h).max(0.0))
            }
            (BoxSizingValue::BorderBox, SizeValue::Percent(p)) => {
                SizeValue::Length((cb_w * p / 100.0 - pb_h).max(0.0))
            }
            (_, other) => other,
        };
        let solved = solve_inline_axis(InlineAxisInput {
            containing_size: cb_w,
            width: solver_width,
            left: style.inset_left,
            right: style.inset_right,
            // `ComputedStyle::margin` resolves `auto` to `0.0` earlier
            // in the pipeline (see `crate::abs_pos_solver::AutoOr`), so
            // the resolved carrier is always correct here.
            margin_left: AutoOr::Resolved(style.margin.left),
            margin_right: AutoOr::Resolved(style.margin.right),
            padding_border_sum: pb_h,
            // Static-position approximation: the padding-box origin.
            static_position_left: 0.0,
            shrink_to_fit_width,
            direction_ltr: matches!(style.direction, DirectionValue::Ltr),
        });

        // Final interior layout at the used content width. Re-measured
        // (rather than reusing the probe) so a constraint-derived width
        // — e.g. `left` + `right` both set — re-breaks lines correctly.
        let layout = measure_inline_root(
            arena,
            abs_id,
            solved.width.max(0.0),
            None,
            font_provider,
            scope,
        );

        // Block axis (§10.6.4 subset — see `AbsInlineBlockChild` docs).
        let mut outer_h = layout.total_height_pt + pb_v;
        let explicit_h = match style.height {
            SizeValue::Length(h) if h > 0.0 => Some(h),
            SizeValue::Percent(p) if p > 0.0 => Some(cb_h * p / 100.0),
            _ => None,
        };
        if let Some(h) = explicit_h {
            outer_h = match style.box_sizing {
                BoxSizingValue::ContentBox => h + pb_v,
                BoxSizingValue::BorderBox => h.max(pb_v),
            };
        }
        let resolve_v = |sv: SizeValue| match sv {
            SizeValue::Auto => None,
            SizeValue::Length(v) => Some(v),
            SizeValue::Percent(p) => Some(cb_h * p / 100.0),
            // Issue 368 — calc(p% + offset) inset against the CB.
            SizeValue::Calc { percent, length } => Some(cb_h * percent / 100.0 + length),
        };
        let y_pad = match (resolve_v(style.inset_top), resolve_v(style.inset_bottom)) {
            (Some(t), _) => t + style.margin.top,
            (None, Some(b)) => cb_h - b - outer_h - style.margin.bottom,
            // Static-position approximation: the padding-box top.
            (None, None) => 0.0,
        };

        out.push(AbsInlineBlockChild {
            box_id: abs_id,
            // Padding-box-relative → outer-(border-)box-relative.
            x: ib_style.border.left.width + solved.origin_left + solved.margin_left,
            y: ib_style.border.top.width + y_pad,
            w: solved.width + pb_h,
            h: outer_h,
            layout,
        });
    }
    out
}

/// Distance from the inline-block's outer top to the first line's
/// baseline. CSS 2.1 §10.8: baseline of an inline-block is the baseline
/// of its last line box; v1 uses the first line as a proxy.
///
/// Formula: `top-edge inset (padding-top + border-top.width) + face
/// ascender × font-size / upem`. Mirrors the cluster-baseline formula
/// in [`crate::inline::LineFragment`]'s docstring.
fn first_line_baseline_offset(
    style: &ComputedStyle,
    font_provider: &dyn FontProvider,
    top_inset_pt: f32,
) -> f32 {
    // Probe the primary face the inline pass uses for this style. The
    // chain is empty only on a hand-rolled stub provider; in that case
    // fall back to a conservative `0.8 × font-size` ascender estimate
    // — the layout still places SOMETHING and visual_regression's
    // pHash flags the fallback.
    let handle =
        match font_provider.lookup(&style.font_family, style.font_weight, FontStyle::Normal) {
            Some(h) => h,
            None => return top_inset_pt + style.font_size * 0.8,
        };
    let face_wrapper = font_provider.face(handle);
    // `ascender × font-size ÷ upem` via the shared otisk-text helper
    // (`FontFace::ascender_pt`), instead of reaching into the raw
    // `ttf_parser::Face`. A degenerate face (`upem <= 0`) keeps THIS site's
    // own local fallback — the conservative `0.8 × font-size` ascender
    // estimate, NOT the `0.0` the glyph-metric sites use; the two policies
    // are deliberately not harmonised.
    let Some(ascender_pt) = face_wrapper.ascender_pt(style.font_size) else {
        return top_inset_pt + style.font_size * 0.8;
    };
    top_inset_pt + ascender_pt
}
