//! GH issue #31 — `text-align` over **inline-level replaced elements**.
//!
//! ## The gap
//!
//! CSS 2.1 §16.2 defines `text-align` over inline-level content, and a
//! replaced element (`<img>`, an `inline-block` `<svg>`) is inline-level.
//! An `<img>` in a `text-align: center` block belongs in the middle of
//! the line box, exactly like a glyph run.
//!
//! The inline pipeline already honours that: the per-line re-alignment
//! at the tail of [`crate::inline`]'s emit loop shifts the line's
//! glyphs **and** its atomic-inline placements (`atomic_svg`,
//! `atomic_block`) by the leftover space. Replaced elements never reach
//! that code, though. Per the Issue 42.1 deviation (see
//! `.plans/pdfx4-engine/DEVIATIONS.md`) a [`Box::Image`] — and a
//! non-`display: inline` [`Box::Svg`] — is *block-shaped for the taffy
//! bridge*: it gets its own taffy leaf and lands flush against the
//! containing block's content-left edge, whatever the block's
//! `text-align` says. The reporter's pixel hashes for `left` / `center`
//! / `right` were byte-identical for that reason.
//!
//! ## The fix
//!
//! A post-pass, in the same shape as [`crate::auto_margin`] (CSS 2.1
//! §10.3.3): after the rects are final, walk every block and re-place
//! its **inline-level replaced** children inside its content box
//! according to the block's resolved `text-align`. The replaced box
//! occupies a line of its own under the Issue 42.1 reduction, so the
//! leftover space on that line is simply `content_width − outer_width`
//! and the whole (margin-)box slides by the alignment share.
//!
//! Deliberately *not* touched:
//!
//! * **Block-level replaced elements** (`img { display: block }`).
//!   `text-align` does not apply to a block-level box; its horizontal
//!   placement is §10.3.4's (`margin: auto`, via §10.3.3) business,
//!   which [`crate::auto_margin`] owns — since GH issue #46 it really
//!   does place them.
//! * **Floats and out-of-flow boxes.** CSS 2.1 §9.5 / §10.3.7 place
//!   them; they are not in the line box `text-align` distributes.
//! * **`display: inline` `<svg>`** — an atomic inline that already
//!   flows through the IFC (Issue 265) and is already shifted by the
//!   line-box re-alignment.
//! * **Overflowing boxes.** When the replaced box is wider than the
//!   content box there is no leftover to distribute; the pass leaves it
//!   flush at the start edge, mirroring the `leftover > 0.0` guard the
//!   inline emit loop uses.
//!
//! Because this operates on the shared [`LayoutTree`], the fix reaches
//! **both** output backends: the PDF emitter and the raster preview
//! consume the same fragments, which are positioned from these rects.

use crate::block::{LayoutTree, Rect};
use crate::inline::{resolve_text_align, resolve_text_align_last, PhysicalTextAlign};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_style::computed::style::{ComputedStyle, Display, DisplayOutside};
use otisk_style::css::property::{FloatValue, PositionValue, TextAlignValue};

/// Apply CSS 2.1 §16.2 `text-align` to every in-flow, **inline-level**
/// replaced child of a block box (GH issue #31).
///
/// Runs after [`crate::auto_margin::resolve_auto_margins`]: both passes
/// only ever move boxes on the x axis and their child sets are
/// disjoint — since GH issue #46 `auto_margin` *does* place replaced
/// boxes (§10.3.4), but only the **block-level** ones, while this pass
/// takes only the **inline-level** ones, and the two `display` outside
/// axes cannot both hold. That makes the two order-independent — the
/// ordering below is chosen only so the
/// containing blocks' own x positions are final before we measure
/// their content boxes.
pub(crate) fn align_inline_replaced(arena: &BoxArena, layout_tree: &mut LayoutTree) {
    let ids: Vec<BoxId> = layout_tree.boxes.keys().copied().collect();
    for parent_id in ids {
        align_children_of(arena, parent_id, layout_tree);
    }
}

fn align_children_of(arena: &BoxArena, parent_id: BoxId, layout_tree: &mut LayoutTree) {
    let Box::Block { children, .. } = arena.get(parent_id) else {
        // Flex / grid / table containers distribute their items with
        // their own algorithm; `text-align` governs the *inline* content
        // of a block container only (CSS 2.1 §16.2).
        return;
    };
    let children = children.clone();
    if children.is_empty() {
        return;
    }
    let Some(parent_rect) = layout_tree.boxes.get(&parent_id).copied() else {
        return;
    };
    let parent_style = arena.get(parent_id).style();
    let Some(align) = line_alignment(parent_style) else {
        // `left` (LTR `start`) is the flush-at-content-edge default the
        // bridge already produces — nothing to move. Bailing here keeps
        // every start-aligned document byte-identical.
        return;
    };

    // Containing-block content box (CSS 2.1 §10.1) — the same derivation
    // `auto_margin` uses, reading percent padding through the used
    // (taffy-resolved) values (Issue 357).
    let parent_padding = layout_tree.used_padding(parent_id, parent_style);
    let content_left = parent_rect.x + parent_style.border.left.width + parent_padding.left;
    let content_width = (parent_rect.w
        - parent_style.border.left.width
        - parent_style.border.right.width
        - parent_padding.left
        - parent_padding.right)
        .max(0.0);

    for child_id in children {
        if !is_inline_level_replaced(arena, child_id) {
            continue;
        }
        let Some(child_rect) = layout_tree.boxes.get(&child_id).copied() else {
            continue;
        };
        let style = arena.get(child_id).style();
        let margin = layout_tree.used_margin(child_id, style);
        // The margin box is what participates in the line box
        // (CSS 2.1 §10.8): an inline-level replaced element's horizontal
        // margins are part of its inline extent.
        let outer_w = margin.left + child_rect.w + margin.right;
        let leftover = content_width - outer_w;
        if leftover <= 0.0 {
            continue;
        }
        let share = match align {
            PhysicalTextAlign::Right => leftover,
            PhysicalTextAlign::Center => leftover * 0.5,
            // `line_alignment` never returns these.
            PhysicalTextAlign::Left | PhysicalTextAlign::Justify => continue,
        };
        let new_x = content_left + share + margin.left;
        let dx = new_x - child_rect.x;
        if dx.abs() > 1e-6 {
            shift_rect_x(layout_tree, child_id, dx);
        }
    }
}

/// Resolve the block's `text-align` to the physical alignment its
/// replaced children take, or `None` when that is the flush-start
/// default (nothing to do).
///
/// `justify` has no glue to stretch on a line holding a lone replaced
/// element, so it degrades exactly the way CSS Text 3 §7.2 degrades the
/// last line of a justified paragraph: through `text-align-last`, which
/// under the initial `auto` collapses to `start`. That keeps a replaced
/// element consistent with the text the engine sets around it — the
/// inline emit loop applies the very same fallback per line.
fn line_alignment(style: &ComputedStyle) -> Option<PhysicalTextAlign> {
    let mut align = resolve_text_align(style.text_align, style.direction);
    if matches!(align, PhysicalTextAlign::Justify) {
        align = resolve_text_align_last(style.text_align_last, style.text_align, style.direction);
    }
    if matches!(align, PhysicalTextAlign::Justify) {
        // `text-align-last: justify` on a line with nothing to stretch
        // — CSS Text 3 §7.2's start-edge fallback.
        align = resolve_text_align(TextAlignValue::Start, style.direction);
    }
    match align {
        // Physically-left is where the bridge already put the box.
        PhysicalTextAlign::Left | PhysicalTextAlign::Justify => None,
        other => Some(other),
    }
}

/// `true` when `id` is an **inline-level replaced** box that the taffy
/// bridge laid out as its own block-shaped leaf — i.e. exactly the set
/// of replaced boxes that `text-align` must move but that never reach
/// the inline pipeline's per-line re-alignment.
fn is_inline_level_replaced(arena: &BoxArena, id: BoxId) -> bool {
    let b = arena.get(id);
    let style = b.style();
    match b {
        Box::Image { .. } => {}
        // An inline-flow `<svg>` is an atomic inline (Issue 265): it has
        // no taffy leaf and its `AtomicSvgPlacement` is already shifted
        // by the line-box re-alignment. Only the Issue 256 MVP path
        // (`inline-block` / `block` `<svg>`, a taffy leaf) reaches here.
        Box::Svg { .. } if !matches!(style.display, Display::Inline) => {}
        _ => return false,
    }
    // `text-align` distributes the *inline-level* content of a line box.
    // A blockified replaced element (`img { display: block }`) is placed
    // by §10.3.3 instead — `auto_margin`'s business, not ours.
    if style.display.outside() != Some(DisplayOutside::Inline) {
        return false;
    }
    // Floats (CSS 2.1 §9.5) and out-of-flow boxes (§10.3.7 / §10.3.8)
    // are not part of the line box `text-align` distributes.
    if matches!(style.float, FloatValue::Left | FloatValue::Right) {
        return false;
    }
    if matches!(
        style.position,
        PositionValue::Absolute | PositionValue::Fixed
    ) {
        return false;
    }
    true
}

/// Shift one replaced box's rect on the x axis. Replaced boxes are arena
/// leaves ([`otisk_box_tree::tree::Box::children`] is empty for both
/// `Image` and `Svg`), so there is no sub-tree to carry along — unlike
/// [`crate::auto_margin::resolve_auto_margins`], which moves whole block
/// sub-trees.
fn shift_rect_x(layout_tree: &mut LayoutTree, id: BoxId, dx: f32) {
    if let Some(rect) = layout_tree.boxes.get_mut(&id) {
        *rect = Rect {
            x: rect.x + dx,
            ..*rect
        };
    }
}

#[cfg(test)]
mod tests {
    use crate::block::layout;
    use otisk_box_tree::build;
    use otisk_box_tree::tree::{Box as TreeBox, BoxArena, BoxId};
    use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk_style::css::parse::parse_stylesheet;

    /// Minimal RFC 4648 base64 encoder (the engine ships a decoder
    /// only) — mirrors the `issue_372_b64` helper in `otisk-box-tree`'s
    /// tests so the fixtures below can inline their payload as a
    /// `data:` URL and stay resolver-free.
    fn b64(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(A[((n >> 18) & 63) as usize] as char);
            out.push(A[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                A[((n >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                A[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    /// A 40×40 SVG — the reporter's payload from GH issue #31. `<img>`
    /// presentational width/height attributes are not part of the
    /// cascade, so the box takes the intrinsic 40 px → 30 pt size
    /// unless CSS says otherwise.
    const SVG: &str = concat!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" "#,
        r##"width="40" height="40"><circle cx="20" cy="20" r="18" fill="#c00"/></svg>"##,
    );

    fn img_data_url() -> String {
        format!("data:image/svg+xml;base64,{}", b64(SVG.as_bytes()))
    }

    fn arena_for(html: &str, css: &str) -> BoxArena {
        let doc = otisk_dom::parse_html(html);
        let author = parse_stylesheet(css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        build(&doc, &styles)
    }

    /// The single `Box::Image` in the arena.
    fn image_box(arena: &BoxArena) -> BoxId {
        let mut found = None;
        for (idx, b) in arena.boxes.iter().enumerate() {
            if matches!(b, TreeBox::Image { .. }) {
                assert!(found.is_none(), "fixture must contain exactly one <img>");
                found = Some(BoxId(idx as u32));
            }
        }
        found.expect("fixture must contain an <img>")
    }

    /// Lay out `html` + `css` and report the image's border-box left
    /// edge.
    ///
    /// The page content width matches the fixture block's `width: 100pt`
    /// on purpose: a narrower-than-containing-block child under
    /// `direction: rtl` is itself re-placed by the §10.3.3
    /// over-constrained rule (`auto_margin`), which would shift the
    /// whole block and obscure what this pass does inside it.
    fn image_x(html: &str, css: &str) -> f32 {
        let arena = arena_for(html, css);
        let tree = layout(&arena, 100.0);
        tree.boxes
            .get(&image_box(&arena))
            .expect("image must have a rect")
            .x
    }

    fn img_in_block(extra_decl: &str) -> (String, String) {
        let html = format!(r#"<div class="d"><img src="{}"></div>"#, img_data_url());
        let css = format!("body {{ margin: 0 }} .d {{ width: 100pt; {extra_decl} }}");
        (html, css)
    }

    /// GH #31 — the reporter's case. A 30 pt image inside a 100 pt
    /// block: `left` keeps it flush, `center` puts it at 35 pt,
    /// `right` at 70 pt. Pre-fix all three produced `0`.
    #[test]
    fn gh31_text_align_moves_a_replaced_element() {
        let (html, css) = img_in_block("text-align: left");
        assert_eq!(image_x(&html, &css), 0.0, "left keeps the image flush");

        let (html, css) = img_in_block("text-align: center");
        assert_eq!(image_x(&html, &css), 35.0, "center halves the leftover");

        let (html, css) = img_in_block("text-align: right");
        assert_eq!(
            image_x(&html, &css),
            70.0,
            "right gives it all the leftover"
        );
    }

    /// `start` / `end` are the logical pair (CSS Text 3 §7.1); in LTR
    /// they collapse to left / right.
    #[test]
    fn gh31_logical_keywords_follow_direction_ltr() {
        let (html, css) = img_in_block("text-align: start");
        assert_eq!(image_x(&html, &css), 0.0);

        let (html, css) = img_in_block("text-align: end");
        assert_eq!(image_x(&html, &css), 70.0);
    }

    /// …and mirror under `direction: rtl`. The physical keywords
    /// (`left` / `right`) stay physical, so RTL must not regress them.
    #[test]
    fn gh31_logical_keywords_follow_direction_rtl() {
        let (html, css) = img_in_block("direction: rtl; text-align: start");
        assert_eq!(image_x(&html, &css), 70.0, "rtl start is the right edge");

        let (html, css) = img_in_block("direction: rtl; text-align: end");
        assert_eq!(image_x(&html, &css), 0.0, "rtl end is the left edge");

        let (html, css) = img_in_block("direction: rtl; text-align: left");
        assert_eq!(image_x(&html, &css), 0.0, "physical left stays physical");

        let (html, css) = img_in_block("direction: rtl; text-align: right");
        assert_eq!(image_x(&html, &css), 70.0, "physical right stays physical");

        // The initial `text-align` under `direction: rtl` is `start`,
        // i.e. the right edge — no explicit keyword needed.
        let (html, css) = img_in_block("direction: rtl");
        assert_eq!(image_x(&html, &css), 70.0);
    }

    /// `justify` has no glue to stretch on a line holding a lone
    /// replaced element, so it degrades through `text-align-last` — the
    /// same CSS Text 3 §7.2 rule the inline emit loop applies to the
    /// last line of a justified paragraph.
    #[test]
    fn gh31_justify_falls_back_to_start_like_text() {
        let (html, css) = img_in_block("text-align: justify");
        assert_eq!(image_x(&html, &css), 0.0, "justify → start (ltr: left)");

        let (html, css) = img_in_block("direction: rtl; text-align: justify");
        assert_eq!(image_x(&html, &css), 70.0, "justify → start (rtl: right)");

        // An explicit `text-align-last` overrides the fallback.
        let (html, css) = img_in_block("text-align: justify; text-align-last: center");
        assert_eq!(image_x(&html, &css), 35.0);

        // `text-align-last: justify` still has nothing to stretch.
        let (html, css) = img_in_block("text-align: justify; text-align-last: justify");
        assert_eq!(image_x(&html, &css), 0.0);
    }

    /// Margins are part of the inline extent (CSS 2.1 §10.8): the
    /// *margin* box is what the leftover is measured against.
    #[test]
    fn gh31_margins_count_toward_the_line_extent() {
        // 100pt block, 30pt image, 10pt + 30pt margins → 30pt leftover.
        let (html, css) = img_in_block("text-align: center");
        let css = format!("{css} img {{ margin-left: 10pt; margin-right: 30pt }}");
        // centre: content_left + leftover/2 + margin-left = 0 + 15 + 10.
        assert_eq!(image_x(&html, &css), 25.0);

        let (html, css) = img_in_block("text-align: right");
        let css = format!("{css} img {{ margin-left: 10pt; margin-right: 30pt }}");
        // right: content_left + leftover + margin-left = 0 + 30 + 10.
        assert_eq!(image_x(&html, &css), 40.0);
    }

    /// The block's own border + padding define the content box the
    /// image is aligned inside.
    #[test]
    fn gh31_aligns_inside_the_content_box() {
        let (html, css) = img_in_block(
            "text-align: right; padding-left: 8pt; padding-right: 12pt; \
             border-left: 2pt solid #000; border-right: 4pt solid #000",
        );
        // `box-sizing` is `content-box`, so the border box is
        // 2 + 8 + 100 + 12 + 4 = 126pt and the content box is [10, 110];
        // a 30pt image right-aligned starts at 110 − 30 = 80.
        assert_eq!(image_x(&html, &css), 80.0);
    }

    /// `text-align` applies to inline-level content only. A blockified
    /// `<img>` keeps §10.3.3 placement (`margin: auto`), so the pass
    /// must leave it alone.
    #[test]
    fn gh31_block_level_image_is_not_aligned() {
        let (html, css) = img_in_block("text-align: center");
        let css = format!("{css} img {{ display: block }}");
        assert_eq!(image_x(&html, &css), 0.0);

        // Same for `display: inline` on a block whose `text-align` this
        // pass ignores — the guard is the *outside* axis of `display`,
        // not the box kind.
        let (html, css) = img_in_block("text-align: center");
        let css = format!("{css} img {{ display: table }}");
        assert_eq!(image_x(&html, &css), 0.0);
    }

    /// Floats are placed by CSS 2.1 §9.5 and are not part of the line
    /// box `text-align` distributes.
    #[test]
    fn gh31_floated_image_is_not_aligned() {
        let (html, css) = img_in_block("text-align: center");
        let css = format!("{css} img {{ float: left }}");
        assert_eq!(image_x(&html, &css), 0.0);
    }

    /// An image wider than the content box has no leftover to
    /// distribute; it stays flush at the start edge rather than being
    /// pushed into negative space.
    #[test]
    fn gh31_overflowing_image_stays_flush() {
        let (html, css) = img_in_block("text-align: center");
        let css = format!("{css} img {{ width: 160pt }}");
        assert_eq!(image_x(&html, &css), 0.0);
    }

    /// Mixed content: an image between two text blocks inside one
    /// `text-align: center` container. The image centres on its own
    /// line; its block siblings are untouched and the document order of
    /// the stack is preserved (this pass only ever moves boxes on the x
    /// axis, and only replaced ones).
    #[test]
    fn gh31_mixed_text_and_image_keep_document_order() {
        let html = format!(
            r#"<div class="d"><p>AB</p><img src="{}"><p>CD</p></div>"#,
            img_data_url()
        );
        let css = "body { margin: 0 } p { margin: 0 } \
                   .d { width: 100pt; text-align: center }";
        let arena = arena_for(&html, css);
        let tree = layout(&arena, 100.0);

        let img_rect = *tree
            .boxes
            .get(&image_box(&arena))
            .expect("image must have a rect");
        assert_eq!(img_rect.x, 35.0, "the image centres on its own line");

        // The `<p>` siblings span the full content box and stay flush —
        // the glyphs inside them are centred by the inline pipeline's
        // own per-line re-alignment, which this pass must not disturb.
        // `layout` runs the `NoopInlineMeasurer`, so they measure 0pt
        // tall; only their x extent and stacking order are asserted.
        let paras: Vec<_> = arena
            .boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                matches!(
                    b,
                    TreeBox::Block {
                        dom_node: Some(_),
                        ..
                    }
                )
            })
            .filter_map(|(i, _)| tree.boxes.get(&BoxId(i as u32)).copied())
            .filter(|r| r.w == 100.0 && r.h == 0.0)
            .collect();
        assert_eq!(paras.len(), 2, "both <p> blocks must survive: {paras:?}");
        for r in &paras {
            assert_eq!(r.x, 0.0, "a block sibling must not be re-aligned");
        }
        let (first, second) = (paras[0], paras[1]);
        assert!(first.y <= img_rect.y, "{first:?} stacks above {img_rect:?}");
        assert!(
            second.y >= img_rect.y + img_rect.h,
            "{second:?} stacks below {img_rect:?}"
        );
    }

    /// The image still centres when its containing block also holds raw
    /// inline text — and, since GH issue #45, that text is no longer
    /// dropped on the floor.
    ///
    /// `AB<img>CD` lays out as three stacked boxes under the Issue 42.1
    /// reduction (`.plans/pdfx4-engine/DEVIATIONS.md` — a replaced
    /// element is a block-shaped leaf that takes a line of its own):
    /// the anonymous block wrapping `AB`, the anonymous block wrapping
    /// the image, and the anonymous block wrapping `CD`.
    ///
    /// Before GH #45 the box tree classified a bare `Box::Image` as
    /// inline for the §9.2.1.1 anonymous-block fixup while the taffy
    /// bridge classified it as block-shaped, so the run was never
    /// wrapped and *neither* text segment got a taffy node nor an
    /// inline measure — this test was written to pass under that broken
    /// behaviour and only checked the image's own x. It now pins the
    /// text as well: two anonymous text blocks, spanning the content
    /// box, stacked around the image in document order.
    #[test]
    fn gh31_image_centres_alongside_sibling_inline_text() {
        for (align, expected) in [("left", 0.0), ("center", 35.0), ("right", 70.0)] {
            let html = format!(r#"<div class="d">AB<img src="{}">CD</div>"#, img_data_url());
            let css = format!("body {{ margin: 0 }} .d {{ width: 100pt; text-align: {align} }}");
            let arena = arena_for(&html, &css);
            let tree = layout(&arena, 100.0);
            let img_rect = *tree
                .boxes
                .get(&image_box(&arena))
                .expect("image must have a rect");
            assert_eq!(img_rect.x, expected, "text-align: {align}");

            // GH #45 — every anonymous block (`dom_node: None`) whose
            // children are text, in arena order, which is document
            // order for the wrap pass.
            let text_rects: Vec<_> = arena
                .boxes
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    matches!(b, TreeBox::Block { dom_node: None, children, .. }
                        if children
                            .iter()
                            .any(|c| matches!(arena.get(*c), TreeBox::Text { .. })))
                })
                .filter_map(|(i, _)| tree.boxes.get(&BoxId(i as u32)).copied())
                .collect();
            assert_eq!(
                text_rects.len(),
                2,
                "both `AB` and `CD` must get an anonymous block with a \
                 taffy node (text-align: {align}): {text_rects:?}"
            );
            for r in &text_rects {
                assert_eq!(r.x, 0.0, "a text run spans the content box: {r:?}");
                assert_eq!(r.w, 100.0, "a text run spans the content box: {r:?}");
            }
            // `layout` runs the `NoopInlineMeasurer`, so the text blocks
            // measure 0pt tall; only their stacking order against the
            // 30pt image carries signal here.
            assert!(
                text_rects[0].y <= img_rect.y,
                "`AB` stacks above the image: {:?} vs {img_rect:?}",
                text_rects[0]
            );
            assert_eq!(
                text_rects[1].y,
                img_rect.y + img_rect.h,
                "`CD` stacks directly below the image"
            );
        }
    }
}
