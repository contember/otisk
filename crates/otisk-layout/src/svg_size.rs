//! GH issue #32 — used size of an `<svg>` **element** (as opposed to an
//! `<img src="*.svg">`).
//!
//! `<img>` is sized from the image's *intrinsic* size, which
//! `otisk_svg::resolve_intrinsic_size` answers on its own. An `<svg>`
//! element in the document is a replaced element that CSS sizes against
//! its containing block, so the answer additionally depends on the
//! cascade and on the surrounding layout:
//!
//! 1. CSS `width` / `height` on the element win. The SVG `width` /
//!    `height` attributes are *presentation attributes* — the weakest
//!    author-origin declaration (CSS Cascade 4 §6.4.4), so any author
//!    rule overrides them.
//! 2. Otherwise the attributes apply: an absolute length verbatim, a
//!    percentage resolved against the containing block.
//! 3. Otherwise (`viewBox` only — the form nearly every icon set ships)
//!    the SVG has an intrinsic *ratio* but no intrinsic *size*, and CSS
//!    2.1 §10.3.2's last clause fills the containing block on the
//!    inline axis, deriving the block axis from the ratio.
//! 4. With no ratio and nothing to resolve against, the CSS 2.1 §10.3.2
//!    default object size (300 × 150) applies.
//!
//! Before #32 the inline path used [`SvgViewport::intrinsic_size`]
//! alone: cases 1 and 2 were ignored outright and case 3 produced the
//! 300 px default object width. On the reporter's 100 pt page a
//! `viewBox`-only icon therefore laid out 225 pt tall; its line box did
//! not fit in what the containing block's 30 pt margin left of the
//! page, so the line broke to page 2 and the page the reporter
//! rasterised came back pixel-identical to an empty `<svg>`.
//!
//! The non-inline (`display: block | inline-block | …`) half of the same
//! fix lives in [`crate::taffy_bridge`], which cannot call into here:
//! its containing block is resolved by taffy, not by the engine, so it
//! forwards the attribute-declared size to taffy as a `Dimension`
//! instead of resolving it eagerly. See
//! `taffy_bridge::svg_attr_size_values`.

use otisk_box_tree::tree::SvgViewport;
use otisk_style::computed::style::{ComputedStyle, SizeValue};

/// PDF point → CSS pixel — the inverse of [`crate::px_to_pt`], kept
/// private so the two constants can never drift apart in a caller.
#[inline]
fn pt_to_px(pt: f32) -> f32 {
    pt * (96.0 / 72.0)
}

/// A containing-block extent in points, as CSS pixels, or `None` when
/// it is indefinite / degenerate (zero, negative, NaN, infinite) and so
/// cannot serve as a percentage base.
#[inline]
fn cb_px(pt: Option<f32>) -> Option<f32> {
    pt.filter(|v| v.is_finite() && *v > 0.0).map(pt_to_px)
}

/// The CSS-specified extent of one axis in CSS pixels, or `None` when
/// the property is `auto` (or is a percentage / `calc()` with no
/// definite base, which CSS 2.1 §10.5 also computes to `auto`).
fn css_axis_px(value: SizeValue, cb: Option<f32>) -> Option<f32> {
    match value {
        SizeValue::Length(pt) => Some(pt_to_px(pt.max(0.0))),
        SizeValue::Percent(p) => cb.map(|c| (c * p / 100.0).max(0.0)),
        SizeValue::Calc { percent, length } => {
            cb.map(|c| (c * percent / 100.0 + pt_to_px(length)).max(0.0))
        }
        SizeValue::Auto => None,
    }
}

/// Used content size, in CSS pixels, of an atomic inline `<svg>`
/// (`display: inline` — the CSS initial value, and what the reporter's
/// icons were).
///
/// `available_width_pt` is the inline formatting context's line-box
/// width, which is the `<svg>`'s containing block content width.
///
/// `cb_height_pt` is that containing block's content height when it is
/// *definite* (an explicit `height`, a percentage chained to one, or a
/// definite flex item main size per CSS Flexbox 1 §9.8) and `None`
/// otherwise. GH issue #101: a percentage `height` (CSS or attribute)
/// resolves against it per CSS 2.1 §10.5. With `None` the percentage
/// computes to `auto`, so the `viewBox` ratio derives the height from
/// the width (the #32 behaviour).
pub(crate) fn inline_svg_used_size_px(
    viewport: &SvgViewport,
    style: &ComputedStyle,
    available_width_pt: f32,
    cb_height_pt: Option<f32>,
) -> (f32, f32) {
    let has_percentage_width = match style.width {
        SizeValue::Percent(_) | SizeValue::Calc { .. } => true,
        SizeValue::Auto => viewport.width.is_none() && viewport.width_percent.is_some(),
        SizeValue::Length(_) => false,
    };
    // While the line's max-content width is measured there is no containing
    // block yet. A percentage is `auto` then, which gives the natural size.
    // Without a declared width the element takes the width it is given, so
    // it must not ask for any.
    let cb_w = match crate::inline::percentage_base_width_pt(available_width_pt) {
        None if !has_percentage_width => cb_px(Some(crate::inline::NARROW_WIDTH_PT)),
        base => cb_px(base),
    };
    // Unlike the line width, a definite height of 0 is a real basis: a
    // `height: 100%` element in a `height: 0` block is 0 tall.
    let cb_h = cb_height_pt.filter(|v| v.is_finite()).map(pt_to_px);
    // CSS `width` / `height` beat the presentation attributes, so they
    // are folded in by overwriting the attribute-declared axis on a
    // throwaway copy of the viewport. Everything downstream (viewBox
    // ratio derivation, containing-block fill, the 300 × 150 default)
    // then applies unchanged to the winning values.
    let mut effective = viewport.clone();
    if let Some(w) = css_axis_px(style.width, cb_w) {
        effective.width = Some(w);
        effective.width_percent = None;
    }
    if let Some(h) = css_axis_px(style.height, cb_h) {
        effective.height = Some(h);
        effective.height_percent = None;
    }
    effective.used_size_px(cb_w, cb_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.001
    }

    /// A `viewBox`-only `<svg>` — the icon-set form — has a ratio but no
    /// intrinsic size, so it fills its containing block and derives the
    /// block axis from the ratio (CSS 2.1 §10.3.2). This is the exact
    /// shape GH #32 reported as rendering nothing.
    #[test]
    fn viewbox_only_fills_the_containing_block() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 40.0, 40.0)),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        // 40 pt containing block → 53.33 px; square ratio → same height.
        let (w, h) = inline_svg_used_size_px(&vp, &style, 40.0, None);
        assert!(near(w, pt_to_px(40.0)), "expected CB width; got {w}");
        assert!(near(h, pt_to_px(40.0)), "expected CB height; got {h}");
    }

    /// `width="100%" height="100%"` — the other form GH #32 reported —
    /// must land on the same size as `viewBox`-only.
    #[test]
    fn percentage_attrs_resolve_against_the_containing_block() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 40.0, 40.0)),
            width_percent: Some(100.0),
            height_percent: Some(100.0),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 40.0, None);
        assert!(near(w, pt_to_px(40.0)), "expected CB width; got {w}");
        // The height percentage has no definite base → `auto` → the
        // viewBox ratio derives it from the resolved width.
        assert!(near(h, pt_to_px(40.0)), "expected ratio height; got {h}");
    }

    /// GH #101: with a definite containing block height the percentage
    /// height resolves against it instead of following the ratio.
    #[test]
    fn percentage_height_resolves_against_a_definite_cb_height() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 10.0, 10.0)),
            width_percent: Some(100.0),
            height_percent: Some(100.0),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 90.0, Some(120.0));
        assert!(near(w, pt_to_px(90.0)), "expected CB width; got {w}");
        assert!(near(h, pt_to_px(120.0)), "expected CB height; got {h}");
        // CSS `height: 50%` beats the attribute and resolves too.
        let style = ComputedStyle {
            height: SizeValue::Percent(50.0),
            ..ComputedStyle::default()
        };
        let (_, h) = inline_svg_used_size_px(&vp, &style, 90.0, Some(120.0));
        assert!(near(h, pt_to_px(60.0)), "expected 50% of CB; got {h}");
    }

    /// A partial percentage still resolves proportionally.
    #[test]
    fn half_percentage_width_halves_the_box() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 40.0, 20.0)),
            width_percent: Some(50.0),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 80.0, None);
        assert!(near(w, pt_to_px(40.0)), "expected 50% of 80pt; got {w}");
        assert!(near(h, pt_to_px(20.0)), "expected 2:1 ratio; got {h}");
    }

    /// Absolute attributes are unchanged by #32 — they already worked
    /// and must keep winning over the containing block.
    #[test]
    fn absolute_attrs_are_untouched() {
        let vp = SvgViewport {
            width: Some(40.0),
            height: Some(40.0),
            view_box: Some((0.0, 0.0, 40.0, 40.0)),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 500.0, None);
        assert!(near(w, 40.0), "expected the declared 40 px; got {w}");
        assert!(near(h, 40.0), "expected the declared 40 px; got {h}");
    }

    /// CSS beats the presentation attributes (CSS Cascade 4 §6.4.4).
    #[test]
    fn css_width_overrides_the_width_attribute() {
        let vp = SvgViewport {
            width: Some(40.0),
            height: Some(40.0),
            view_box: Some((0.0, 0.0, 40.0, 40.0)),
            ..SvgViewport::default()
        };
        let style = ComputedStyle {
            width: SizeValue::Length(12.0),
            ..ComputedStyle::default()
        };
        let (w, h) = inline_svg_used_size_px(&vp, &style, 500.0, None);
        assert!(near(w, pt_to_px(12.0)), "expected the CSS 12 pt; got {w}");
        // `height` stays `auto`, so the attribute-declared 40 px applies.
        assert!(near(h, 40.0), "expected the attribute height; got {h}");
    }

    /// A CSS percentage width resolves against the containing block.
    #[test]
    fn css_percentage_width_resolves_against_the_containing_block() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 40.0, 40.0)),
            ..SvgViewport::default()
        };
        let style = ComputedStyle {
            width: SizeValue::Percent(25.0),
            ..ComputedStyle::default()
        };
        let (w, h) = inline_svg_used_size_px(&vp, &style, 80.0, None);
        assert!(near(w, pt_to_px(20.0)), "expected 25% of 80pt; got {w}");
        assert!(near(h, pt_to_px(20.0)), "expected ratio height; got {h}");
    }

    /// Nothing declared at all — no attributes, no `viewBox` — is the
    /// one case with neither a size nor a ratio, and lands on the CSS
    /// 2.1 §10.3.2 default object size regardless of the containing
    /// block.
    #[test]
    fn no_viewbox_and_no_attrs_uses_the_default_object_size() {
        let vp = SvgViewport::default();
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 400.0, None);
        assert!(near(w, 300.0), "expected the 300 px default; got {w}");
        assert!(near(h, 150.0), "expected the 150 px default; got {h}");
    }

    /// A degenerate containing block cannot serve as a percentage base;
    /// the default object size takes over rather than collapsing the box
    /// to nothing.
    #[test]
    fn degenerate_containing_block_falls_back_to_the_default_size() {
        let vp = SvgViewport {
            view_box: Some((0.0, 0.0, 40.0, 20.0)),
            ..SvgViewport::default()
        };
        let style = ComputedStyle::default();
        let (w, h) = inline_svg_used_size_px(&vp, &style, 0.0, None);
        assert!(near(w, 300.0), "expected the 300 px default; got {w}");
        assert!(near(h, 150.0), "expected the ratio-derived 150; got {h}");
    }
}
