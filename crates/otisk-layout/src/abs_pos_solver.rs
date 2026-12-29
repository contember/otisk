//! CSS 2.1 §10.3.7 — used-value resolution for the inline axis of an
//! absolutely-positioned non-replaced element.
//!
//! Solves the §10.3.7 constraint
//!
//! ```text
//! left + margin-left + border-left + padding-left
//!      + width
//!      + padding-right + border-right + margin-right + right
//! = containing-block-width
//! ```
//!
//! case by case across the eight `auto`/non-`auto` combinations of
//! `(left, width, right)`, with auto-margin distribution and the
//! over-constrained LTR/RTL tie-break that the spec documents.
//!
//! ## What is and isn't modelled
//!
//! In:
//! * the eight `(left, width, right)` × `(margin-left, margin-right)`
//!   combinations from §10.3.7
//! * percentage resolution of any field against the containing-block
//!   size (CSS 2.1 §10.1)
//! * shrink-to-fit width (the caller supplies the pre-computed value;
//!   the solver doesn't run the min-content / max-content pass itself)
//! * over-constrained tie-break: LTR ignores `right`, RTL ignores `left`
//!
//! Out (deferred until those CSS surfaces ship in otisk):
//! * §10.3.8 replaced-element rules (intrinsic-aware sizing)
//! * CSS Box Alignment 3 self-alignment (Servo's
//!   `AbsoluteAxisSolver::origin_for_margin_box` covers `align-self` /
//!   `justify-self` / safe/unsafe overflow)
//! * writing-mode logical-axis flip (otisk's style is currently
//!   physical-axis-first; the inline axis here is "left/right" not
//!   "inline-start/inline-end")
//! * the block axis (§10.6.4) — the per-axis algorithm differs (no
//!   shrink-to-fit on the block axis; height auto means
//!   "content-height", not "shrink-to-fit")
//!
//! ## Integration status
//!
//! **Not yet wired** — taffy currently handles abs-pos resolution in
//! the production layout pipeline (see [`crate::taffy_bridge`]).
//! This module exists as a spec-faithful reference implementation
//! that the next abs-pos sizing fix can call instead of re-deriving
//! the §10.3.7 cases inline. The unit tests below lock in the
//! case-by-case contract so the next bug becomes "this case returned
//! the wrong arm" rather than "where in taffy_bridge does this
//! resolve".
//!
//! Cross-reference: Servo's `components/layout/positioned.rs::
//! AbsoluteAxisSolver` (lines 725-948 as of 2026-05) is the canonical
//! shape this port follows, minus the Au / AuOrAuto / WritingMode /
//! AlignFlags / Sizes::FitContent infrastructure that otisk
//! doesn't have. The §10.3.7 algorithm proper is the same.

use otisk_style::computed::style::SizeValue;

/// Margin value with an explicit `auto` carrier. CSS computed-margins
/// preserve `auto` until §10.3.7 resolves them; otisk's
/// `ComputedStyle::margin` is `Edges<f32>` and resolves `auto` to `0`
/// earlier in the pipeline, so callers that want spec-faithful
/// resolution must reconstruct the `auto` flag from the original
/// cascaded value (or pass it through from the parser).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AutoOr {
    /// Cascaded value was `auto`.
    Auto,
    /// Cascaded value was a length (already resolved from any
    /// percentage by the caller, since margin percentages resolve
    /// against the containing block width per CSS 2.1 §8.3 — caller
    /// has the CB width).
    Resolved(f32),
}

/// Input for [`solve_inline_axis`].
#[derive(Clone, Copy, Debug)]
pub struct InlineAxisInput {
    /// Containing-block content-width on the inline axis. Percentages
    /// in [`Self::width`] / [`Self::left`] / [`Self::right`] resolve
    /// against this value.
    pub containing_size: f32,
    /// Cascaded `width` (or `height` if you reuse this for the block
    /// axis — though that path isn't covered by the unit tests; the
    /// spec algorithm diverges).
    pub width: SizeValue,
    /// Cascaded `left` inset.
    pub left: SizeValue,
    /// Cascaded `right` inset.
    pub right: SizeValue,
    /// Cascaded `margin-left` with `auto` flag.
    pub margin_left: AutoOr,
    /// Cascaded `margin-right` with `auto` flag.
    pub margin_right: AutoOr,
    /// Sum of padding-left + border-left + padding-right + border-right
    /// for the box. Already resolved to f32 by the caller (padding
    /// percentages resolve against CB width; borders are length-only).
    pub padding_border_sum: f32,
    /// "Static position" — where the box's left edge would sit if it
    /// weren't absolutely positioned. The spec uses this when all of
    /// `left`, `width`, `right` are `auto`. Caller is responsible for
    /// computing it (typically by running a normal-flow pre-pass).
    pub static_position_left: f32,
    /// Pre-computed shrink-to-fit width — the result of the
    /// `min(max(min-content, min(max-content, available-width)))`
    /// algorithm (CSS 2.1 §10.3.7 step "shrink-to-fit"). Required by
    /// the spec for case (left=auto, width=auto, right=*) and
    /// (left=*, width=auto, right=auto). Callers that don't have
    /// content-measure access can pass `0.0`; the solver still returns
    /// a coherent layout, just with a zero-width box.
    pub shrink_to_fit_width: f32,
    /// `true` if the containing block's `direction` is `ltr`. Drives
    /// the over-constrained tie-break (§10.3.7: "if none of the three
    /// is auto and the values are over-constrained, ignore the value
    /// for `left` (in case `direction` is `rtl`) or `right` (in case
    /// `direction` is `ltr`)").
    pub direction_ltr: bool,
}

/// Output of [`solve_inline_axis`]. All values are in the same f32 pt
/// units as the input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineAxisOutput {
    /// Used-value content-box width (does NOT include
    /// padding/border/margin).
    pub width: f32,
    /// Used-value `margin-left`.
    pub margin_left: f32,
    /// Used-value `margin-right`.
    pub margin_right: f32,
    /// Distance from the containing block's content-left edge to the
    /// box's margin-box left edge (so margin-box origin = CB origin +
    /// `origin_left`).
    pub origin_left: f32,
}

/// Resolve a [`SizeValue`] against the containing-block size.
/// Returns `None` for `Auto`.
fn resolve(sv: SizeValue, cb: f32) -> Option<f32> {
    match sv {
        SizeValue::Auto => None,
        SizeValue::Length(v) => Some(v),
        SizeValue::Percent(p) => Some(cb * p / 100.0),
        // Issue 368 — calc(p% + offset) against the containing block;
        // result clamps to >= 0 per CSS Values 3 §10.4.
        SizeValue::Calc { percent, length } => Some((cb * percent / 100.0 + length).max(0.0)),
    }
}

fn auto_or_zero(m: AutoOr) -> f32 {
    match m {
        AutoOr::Auto => 0.0,
        AutoOr::Resolved(v) => v,
    }
}

/// CSS 2.1 §10.3.7 inline-axis solver.
#[must_use]
pub fn solve_inline_axis(input: InlineAxisInput) -> InlineAxisOutput {
    let cb = input.containing_size;
    let pb = input.padding_border_sum;
    let left = resolve(input.left, cb);
    let right = resolve(input.right, cb);
    let width = resolve(input.width, cb);
    let ml_auto = matches!(input.margin_left, AutoOr::Auto);
    let mr_auto = matches!(input.margin_right, AutoOr::Auto);
    let ml = auto_or_zero(input.margin_left);
    let mr = auto_or_zero(input.margin_right);

    match (left, width, right) {
        // §10.3.7 step "If all three of left, width, and right are auto":
        // first set any auto margins to 0, then resolve width as
        // shrink-to-fit, and anchor `left` to the static position.
        (None, None, None) => {
            let used_w = input.shrink_to_fit_width;
            InlineAxisOutput {
                width: used_w,
                margin_left: ml,
                margin_right: mr,
                origin_left: input.static_position_left,
            }
        }

        // §10.3.7 step "If none of the three is auto":
        // over-constrained. LTR ignores `right`; RTL ignores `left`.
        // Auto margins split free space; if both auto, equal split.
        (Some(l), Some(w), Some(r)) => {
            let free = cb - l - r - pb - w;
            let (used_ml, used_mr) = match (ml_auto, mr_auto) {
                (true, true) => {
                    let half = free / 2.0;
                    (half, free - half)
                }
                (true, false) => (free - mr, mr),
                (false, true) => (ml, free - ml),
                (false, false) => {
                    // Over-constrained. LTR: keep left + width +
                    // margins, recompute (ignore) right. RTL: keep
                    // right + width + margins, recompute (ignore) left.
                    // Either way, the explicit margins win.
                    (ml, mr)
                }
            };
            // Origin is `left`; the over-constrained tie-break only
            // affects whether `right` is honoured, not the left-edge
            // placement (which is determined by `l` directly in LTR
            // and indirectly via `cb - r - margins - pb - w` in RTL).
            let origin = if input.direction_ltr {
                l
            } else {
                // RTL: solve for `left` from the constraint, ignoring
                // the cascaded `left`.
                cb - r - used_mr - pb - w - used_ml
            };
            InlineAxisOutput {
                width: w,
                margin_left: used_ml,
                margin_right: used_mr,
                origin_left: origin,
            }
        }

        // §10.3.7 rule 1 — "'left' and 'width' are 'auto' and 'right'
        // is not 'auto', then the width is shrink-to-fit. Then solve
        // for 'left'." (Issue 352 — the pre-wiring draft anchored
        // `left` to the static position here, which §10.3.7 only
        // prescribes for the all-three-auto case above; fixed when the
        // inline-block abs-child path became the first consumer.)
        // Auto margins → 0.
        (None, None, Some(r)) => {
            let used_w = input.shrink_to_fit_width;
            InlineAxisOutput {
                width: used_w,
                margin_left: ml,
                margin_right: mr,
                origin_left: cb - r - mr - pb - used_w - ml,
            }
        }

        // "If left and right are auto and width is non-auto":
        // static-position for left, solve right from constraint.
        // Auto margins → 0.
        (None, Some(w), None) => InlineAxisOutput {
            width: w,
            margin_left: ml,
            margin_right: mr,
            origin_left: input.static_position_left,
        },

        // "If width and right are auto and left is non-auto":
        // shrink-to-fit width, right takes the slack. Auto margins → 0.
        (Some(l), None, None) => InlineAxisOutput {
            width: input.shrink_to_fit_width,
            margin_left: ml,
            margin_right: mr,
            origin_left: l,
        },

        // "If left is auto, width and right are non-auto":
        // solve `left` from the constraint. Auto margins split slack
        // (typically zero here since the constraint is already tight).
        (None, Some(w), Some(r)) => {
            let used_left = cb - r - mr - pb - w - ml;
            InlineAxisOutput {
                width: w,
                margin_left: ml,
                margin_right: mr,
                origin_left: used_left,
            }
        }

        // "If width is auto, left and right are non-auto":
        // solve `width` from the constraint. Auto margins split slack
        // when both are auto; if width comes out negative, the spec
        // says set it to zero and the box overflows.
        (Some(l), None, Some(r)) => {
            let slack = cb - l - r - pb - ml - mr;
            let used_w = slack.max(0.0);
            let used_ml = match (ml_auto, mr_auto) {
                (true, true) => (cb - l - r - pb - used_w) / 2.0,
                _ => ml,
            };
            let used_mr = match (ml_auto, mr_auto) {
                (true, true) => cb - l - r - pb - used_w - used_ml,
                _ => mr,
            };
            InlineAxisOutput {
                width: used_w,
                margin_left: used_ml,
                margin_right: used_mr,
                origin_left: l,
            }
        }

        // "If right is auto, left and width are non-auto":
        // solve `right` from the constraint. Caller doesn't need
        // `right`'s value but the origin is `left` directly.
        (Some(l), Some(w), None) => InlineAxisOutput {
            width: w,
            margin_left: ml,
            margin_right: mr,
            origin_left: l,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: the most common case — explicit left, explicit width,
    /// `right: auto`, no auto margins.
    fn ltr() -> InlineAxisInput {
        InlineAxisInput {
            containing_size: 400.0,
            width: SizeValue::Length(100.0),
            left: SizeValue::Length(20.0),
            right: SizeValue::Auto,
            margin_left: AutoOr::Resolved(0.0),
            margin_right: AutoOr::Resolved(0.0),
            padding_border_sum: 0.0,
            static_position_left: 0.0,
            shrink_to_fit_width: 0.0,
            direction_ltr: true,
        }
    }

    #[test]
    fn case_all_auto_uses_static_position_and_shrink_to_fit() {
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Auto,
            width: SizeValue::Auto,
            right: SizeValue::Auto,
            static_position_left: 50.0,
            shrink_to_fit_width: 80.0,
            ..ltr()
        });
        assert_eq!(out.origin_left, 50.0);
        assert_eq!(out.width, 80.0);
        assert_eq!(out.margin_left, 0.0);
        assert_eq!(out.margin_right, 0.0);
    }

    #[test]
    fn case_left_and_width_set_right_auto() {
        let out = solve_inline_axis(ltr());
        assert_eq!(out.origin_left, 20.0);
        assert_eq!(out.width, 100.0);
    }

    #[test]
    fn case_left_set_width_auto_right_set_stretches() {
        // CB=400, left=20, right=80, padding+border=10 → width = 290.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Length(20.0),
            width: SizeValue::Auto,
            right: SizeValue::Length(80.0),
            padding_border_sum: 10.0,
            ..ltr()
        });
        assert_eq!(out.origin_left, 20.0);
        assert_eq!(out.width, 290.0);
    }

    #[test]
    fn case_all_set_auto_margins_center() {
        // CB=400, left=20, width=100, right=80 → free = 200.
        // Both margins auto → each gets 100.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Length(20.0),
            width: SizeValue::Length(100.0),
            right: SizeValue::Length(80.0),
            margin_left: AutoOr::Auto,
            margin_right: AutoOr::Auto,
            ..ltr()
        });
        assert_eq!(out.margin_left, 100.0);
        assert_eq!(out.margin_right, 100.0);
    }

    #[test]
    fn case_over_constrained_ltr_ignores_right() {
        // CB=400, left=20, width=100, right=20 ⇒ constraint sum =
        // 140 ≠ 400, so over-constrained. LTR: keep left, width,
        // margins; the box's right edge sits at left+width=120,
        // honouring `left` and `width` and silently ignoring the
        // cascaded `right`.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Length(20.0),
            width: SizeValue::Length(100.0),
            right: SizeValue::Length(20.0),
            ..ltr()
        });
        assert_eq!(out.origin_left, 20.0);
        assert_eq!(out.width, 100.0);
        assert_eq!(out.margin_left, 0.0);
        assert_eq!(out.margin_right, 0.0);
    }

    #[test]
    fn case_over_constrained_rtl_ignores_left() {
        // CB=400, left=20, width=100, right=20, RTL. Solve for `left`
        // from constraint, ignoring cascaded `left`: used_left =
        // 400 - 20 - 100 - 0 - 0 = 280.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Length(20.0),
            width: SizeValue::Length(100.0),
            right: SizeValue::Length(20.0),
            direction_ltr: false,
            ..ltr()
        });
        assert_eq!(out.origin_left, 280.0);
        assert_eq!(out.width, 100.0);
    }

    #[test]
    fn case_left_auto_solves_left_from_constraint() {
        // CB=400, width=100, right=80, padding+border=0 →
        // used_left = 400 - 80 - 0 - 0 - 100 - 0 = 220.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Auto,
            width: SizeValue::Length(100.0),
            right: SizeValue::Length(80.0),
            ..ltr()
        });
        assert_eq!(out.origin_left, 220.0);
        assert_eq!(out.width, 100.0);
    }

    #[test]
    fn percentage_width_resolves_against_containing_block() {
        // 25% of CB=400 → width=100.
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Length(0.0),
            width: SizeValue::Percent(25.0),
            ..ltr()
        });
        assert_eq!(out.width, 100.0);
    }

    #[test]
    fn shrink_to_fit_when_left_and_width_both_auto_with_right_set() {
        // §10.3.7 rule 1: width = shrink-to-fit, then SOLVE for left
        // (the static position only applies when all three are auto):
        // left = 400 − 20 − 0 − 0 − 75 − 0 = 305. Issue 352 fixed the
        // draft's static-position anchoring when this case got its
        // first production consumer (inline-block abs descendants with
        // `right` insets).
        let out = solve_inline_axis(InlineAxisInput {
            left: SizeValue::Auto,
            width: SizeValue::Auto,
            right: SizeValue::Length(20.0),
            static_position_left: 30.0,
            shrink_to_fit_width: 75.0,
            ..ltr()
        });
        assert_eq!(out.origin_left, 305.0);
        assert_eq!(out.width, 75.0);
    }

    #[test]
    fn width_auto_both_insets_set_uses_negative_overflow_fallback() {
        // CB=100, left=80, right=80, width=auto. Constraint:
        // 100 - 80 - 80 - 0 - 0 - 0 = -60 → clamped to 0.
        let out = solve_inline_axis(InlineAxisInput {
            containing_size: 100.0,
            left: SizeValue::Length(80.0),
            width: SizeValue::Auto,
            right: SizeValue::Length(80.0),
            ..ltr()
        });
        assert_eq!(out.width, 0.0);
        assert_eq!(out.origin_left, 80.0);
    }
}
