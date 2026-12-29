//! Issue 334 — band-based float placement (CSS 2.1 §9.5.1), shared by
//! the page-assembly placement pass
//! (`otisk-page::assemble::compute_float_placements`) and the
//! margin-collapse float-cover computation
//! (`margin_collapse::float_cover_bottom_rel`), so the painted float
//! positions and the BFC container heights derive from one algorithm.
//!
//! ## Supported subset of CSS 2.1 §9.5.1 (pinned)
//!
//! The engine's float model implements these positioning rules:
//!
//! * **Rules 1/2** — a left float's margin-box left edge starts at the
//!   containing band's left edge (`anchor_left`), shifted right past
//!   earlier left floats on the same band; symmetric for right floats
//!   against `anchor_right`.
//! * **Rule 3** — floats on one band never overlap: when the new
//!   float's margin box does not fit between the band's left and right
//!   cursors, it drops to the next band level (the lowest bottom edge
//!   among the floats blocking the current band) and retries.
//! * **Rule 5** — a float's top may not be higher than the top of any
//!   earlier float in the same anchoring span (placed tops are
//!   monotonically non-decreasing in document order).
//! * **Rule 6** — a float's top may not be higher than the preceding
//!   in-flow content (the caller folds this into `candidate_y`, the
//!   "non-float baseline" / containing-block content top).
//! * **Rule 7 (degenerate)** — a float wider than the whole anchoring
//!   span places at the anchor edge once no earlier float blocks it
//!   (the drop-down loop terminates; the float simply overflows).
//! * **§9.5.2 `clear` on the float itself** — clearance lowers the
//!   candidate band below the bottom of every earlier float on the
//!   cleared side(s) before the band scan starts.
//!
//! NOT modelled: rules 4/8/9 beyond the greedy top-down scan (the
//! caller's `candidate_y` already encodes "as high as possible" for
//! the engine's lift model), negative float margins (clamped by the
//! callers), and sub-band pixel rounding (placement is pure `f32`,
//! identical native/WASM).
//!
//! ## Coordinate frame
//!
//! The helper is frame-agnostic: callers pass band edges, the
//! anchoring span and the candidate y in ONE consistent frame (the
//! page content strip for the placement pass, the container-local
//! content box for the cover computation). `FloatBand` edges are
//! **margin-box** edges horizontally (so the inter-float gutter is
//! preserved) and **border-box** edges vertically (same-side stacking
//! lands the next float's border top on the previous border bottom —
//! the pre-Issue-334 behaviour for the single-column stack).

/// One already-placed float's occupied band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatBand {
    /// `true` for `float: left`, `false` for `float: right`.
    pub is_left: bool,
    /// Margin-box left edge.
    pub left: f32,
    /// Margin-box right edge.
    pub right: f32,
    /// Border-box top edge.
    pub y_top: f32,
    /// Border-box bottom edge.
    pub y_bot: f32,
}

/// The float being placed (margin-box geometry + its own `clear`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingFloat {
    /// `true` for `float: left`, `false` for `float: right`.
    pub is_left: bool,
    /// Border-box width.
    pub width: f32,
    /// Border-box height.
    pub height: f32,
    /// Non-negative horizontal margins (callers clamp negatives to 0,
    /// mirroring the exclusion-zone clamp).
    pub margin_left: f32,
    pub margin_right: f32,
    /// §9.5.2 clearance demanded by the float's own `clear` value.
    pub clear_left: bool,
    pub clear_right: bool,
}

/// Resolved border-box position for a [`PendingFloat`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BandPlacement {
    /// Border-box left edge.
    pub x: f32,
    /// Border-box top edge.
    pub y: f32,
}

/// Geometric tolerance for the fit / overlap comparisons. Sub-visual
/// (1/100 pt) — wide enough to absorb f32 accumulation over summed
/// widths, far below any meaningful layout distance.
const EPS: f32 = 1e-2;

/// Place `float_` per the pinned CSS 2.1 §9.5.1 subset (module doc).
///
/// `candidate_y` is the highest border-box top the caller's model
/// allows (rule 6: the non-float baseline / containing-block content
/// top). `anchor_left`/`anchor_right` bound the anchoring span (the
/// page content strip, the declaring column, or the container content
/// box). `bands` holds every previously placed float in the same
/// frame; bands outside the anchoring span (e.g. floats in another
/// column) are ignored.
///
/// The first float on a band keeps the legacy edge snap (border box
/// flush at the anchor edge, its own facing margin NOT offsetting the
/// position) so every pre-Issue-334 single-float-per-side layout is
/// byte-identical; only subsequent same-band floats add the gutter
/// margins between margin boxes.
#[must_use]
pub fn place_float(
    float_: &PendingFloat,
    candidate_y: f32,
    anchor_left: f32,
    anchor_right: f32,
    bands: &[FloatBand],
) -> BandPlacement {
    // Only floats whose margin box horizontally overlaps the anchoring
    // span interact (scopes multi-column declaring-column anchors).
    let relevant: Vec<&FloatBand> = bands
        .iter()
        .filter(|b| b.right > anchor_left + EPS && b.left < anchor_right - EPS)
        .collect();

    // Rule 5 — never higher than an earlier float's top.
    let mut y = candidate_y;
    for b in &relevant {
        if b.y_top > y {
            y = b.y_top;
        }
    }
    // §9.5.2 — clearance on the float itself: below every earlier
    // float on the cleared side(s).
    for b in &relevant {
        let cleared = (float_.clear_left && b.is_left) || (float_.clear_right && !b.is_left);
        if cleared && b.y_bot > y {
            y = b.y_bot;
        }
    }

    // Band scan: drop below the lowest blocking float until the margin
    // box fits between the band cursors (rule 3). Each iteration
    // strictly lowers `y` past at least one band bottom, so the loop
    // terminates after at most `relevant.len()` drops.
    for _ in 0..=relevant.len() {
        let overlapping: Vec<&&FloatBand> = relevant
            .iter()
            .filter(|b| b.y_top < y + float_.height - EPS && y < b.y_bot - EPS)
            .collect();
        // Band cursors at this level: past earlier left floats / before
        // earlier right floats.
        let mut left_cursor = anchor_left;
        let mut right_cursor = anchor_right;
        for b in &overlapping {
            if b.is_left {
                if b.right > left_cursor {
                    left_cursor = b.right;
                }
            } else if b.left < right_cursor {
                right_cursor = b.left;
            }
        }
        let (x, fits) = if float_.is_left {
            let x = if left_cursor > anchor_left + EPS {
                left_cursor + float_.margin_left
            } else {
                anchor_left
            };
            (
                x,
                x + float_.width + float_.margin_right <= right_cursor + EPS,
            )
        } else {
            let x = if right_cursor < anchor_right - EPS {
                right_cursor - float_.margin_right - float_.width
            } else {
                anchor_right - float_.width
            };
            (x, x - float_.margin_left >= left_cursor - EPS)
        };
        if fits || overlapping.is_empty() {
            return BandPlacement { x, y };
        }
        // Drop below the shortest blocking float (the lowest bottom
        // that actually advances `y`).
        let mut next_y = f32::INFINITY;
        for b in &overlapping {
            if b.y_bot > y + EPS && b.y_bot < next_y {
                next_y = b.y_bot;
            }
        }
        if !next_y.is_finite() {
            return BandPlacement { x, y };
        }
        y = next_y;
    }
    // Unreachable in practice (the loop always returns); defensive
    // fallback keeps the function total.
    BandPlacement {
        x: if float_.is_left {
            anchor_left
        } else {
            anchor_right - float_.width
        },
        y,
    }
}

/// Convenience — the margin-box band a placed float occupies, for
/// appending to the caller's band list.
#[must_use]
pub fn band_for_placement(float_: &PendingFloat, placement: BandPlacement) -> FloatBand {
    FloatBand {
        is_left: float_.is_left,
        left: placement.x - float_.margin_left,
        right: placement.x + float_.width + float_.margin_right,
        y_top: placement.y,
        y_bot: placement.y + float_.height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(width: f32, height: f32) -> PendingFloat {
        PendingFloat {
            is_left: true,
            width,
            height,
            margin_left: 0.0,
            margin_right: 0.0,
            clear_left: false,
            clear_right: false,
        }
    }

    fn right(width: f32, height: f32) -> PendingFloat {
        PendingFloat {
            is_left: false,
            ..left(width, height)
        }
    }

    #[test]
    fn two_left_floats_fit_side_by_side() {
        let a = left(100.0, 80.0);
        let pa = place_float(&a, 0.0, 0.0, 454.0, &[]);
        assert_eq!((pa.x, pa.y), (0.0, 0.0));
        let bands = vec![band_for_placement(&a, pa)];
        let b = left(100.0, 50.0);
        let pb = place_float(&b, 0.0, 0.0, 454.0, &bands);
        assert_eq!((pb.x, pb.y), (100.0, 0.0));
    }

    #[test]
    fn third_left_float_wraps_below_shortest() {
        let mut bands = Vec::new();
        let f1 = left(180.0, 80.0);
        let p1 = place_float(&f1, 0.0, 0.0, 454.0, &bands);
        bands.push(band_for_placement(&f1, p1));
        let f2 = left(180.0, 50.0);
        let p2 = place_float(&f2, 0.0, 0.0, 454.0, &bands);
        bands.push(band_for_placement(&f2, p2));
        assert_eq!((p2.x, p2.y), (180.0, 0.0));
        // 180*3 = 540 > 454 — the third drops below the SHORTEST
        // blocking float (f2's 50pt bottom), then fits beside f1.
        let f3 = left(180.0, 40.0);
        let p3 = place_float(&f3, 0.0, 0.0, 454.0, &bands);
        assert!((p3.y - 50.0).abs() < 1e-3, "y = {}", p3.y);
        assert!((p3.x - 180.0).abs() < 1e-3, "x = {}", p3.x);
    }

    #[test]
    fn left_right_pair_share_band_when_fitting() {
        let l = left(100.0, 60.0);
        let pl = place_float(&l, 0.0, 0.0, 454.0, &[]);
        let bands = vec![band_for_placement(&l, pl)];
        let r = right(100.0, 60.0);
        let pr = place_float(&r, 0.0, 0.0, 454.0, &bands);
        assert_eq!((pr.x, pr.y), (354.0, 0.0));
    }

    #[test]
    fn right_float_drops_when_left_blocks() {
        let l = left(300.0, 60.0);
        let pl = place_float(&l, 0.0, 0.0, 454.0, &[]);
        let bands = vec![band_for_placement(&l, pl)];
        let r = right(300.0, 40.0);
        let pr = place_float(&r, 0.0, 0.0, 454.0, &bands);
        assert!((pr.y - 60.0).abs() < 1e-3, "y = {}", pr.y);
        assert!((pr.x - 154.0).abs() < 1e-3, "x = {}", pr.x);
    }

    #[test]
    fn margins_open_gutters_between_same_band_floats() {
        let mut a = left(80.0, 60.0);
        a.margin_right = 10.0;
        let pa = place_float(&a, 0.0, 0.0, 454.0, &[]);
        // First on the band: legacy edge snap (border box at anchor).
        assert_eq!((pa.x, pa.y), (0.0, 0.0));
        let bands = vec![band_for_placement(&a, pa)];
        let mut b = left(80.0, 40.0);
        b.margin_left = 6.0;
        let pb = place_float(&b, 0.0, 0.0, 454.0, &bands);
        // a's margin box ends at 90; b adds its own margin-left.
        assert!((pb.x - 96.0).abs() < 1e-3, "x = {}", pb.x);
        assert!(pb.y.abs() < 1e-3, "y = {}", pb.y);
    }

    #[test]
    fn clear_left_forces_next_band() {
        let a = left(100.0, 80.0);
        let pa = place_float(&a, 0.0, 0.0, 454.0, &[]);
        let bands = vec![band_for_placement(&a, pa)];
        let mut c = left(100.0, 50.0);
        c.clear_left = true;
        let pc = place_float(&c, 0.0, 0.0, 454.0, &bands);
        assert!((pc.y - 80.0).abs() < 1e-3, "y = {}", pc.y);
        assert!(pc.x.abs() < 1e-3, "x = {}", pc.x);
    }

    #[test]
    fn rule5_top_never_above_earlier_float() {
        // Earlier float was pushed to y = 30 (e.g. by clearance); the
        // next float may not rise above it even though its own
        // candidate is 0.
        let bands = vec![FloatBand {
            is_left: true,
            left: 0.0,
            right: 400.0,
            y_top: 30.0,
            y_bot: 70.0,
        }];
        let b = left(100.0, 20.0);
        let pb = place_float(&b, 0.0, 0.0, 454.0, &bands);
        assert!((pb.y - 70.0).abs() < 1e-3, "y = {}", pb.y);
    }

    #[test]
    fn wider_than_span_overflows_at_anchor_edge() {
        let a = left(600.0, 40.0);
        let pa = place_float(&a, 0.0, 0.0, 454.0, &[]);
        assert_eq!((pa.x, pa.y), (0.0, 0.0));
        // Next one stacks below (can't share the band).
        let bands = vec![band_for_placement(&a, pa)];
        let b = left(600.0, 40.0);
        let pb = place_float(&b, 0.0, 0.0, 454.0, &bands);
        assert!((pb.y - 40.0).abs() < 1e-3, "y = {}", pb.y);
        assert_eq!(pb.x, 0.0);
    }

    #[test]
    fn bands_outside_anchoring_span_are_ignored() {
        // A float placed in another column (x 300..400) must not block
        // a span anchored at 0..250.
        let bands = vec![FloatBand {
            is_left: true,
            left: 300.0,
            right: 400.0,
            y_top: 0.0,
            y_bot: 80.0,
        }];
        let b = left(100.0, 50.0);
        let pb = place_float(&b, 0.0, 0.0, 250.0, &bands);
        assert_eq!((pb.x, pb.y), (0.0, 0.0));
    }
}
