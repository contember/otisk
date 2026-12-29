//! Issue 313 — the baseline grid.
//!
//! `line-height-step` has two halves. The *rhythm* half lives in
//! `otisk-layout`: every line box in a grid-bearing block is rounded up
//! to an integer multiple of the step (see
//! [`otisk_layout::inline::snap_line_box_to_step`]), so consecutive
//! baselines inside a block are always exactly `k · step` apart. That
//! alone does not put them on a *grid* — it only fixes their spacing.
//!
//! The *phase* half lives here. A grid needs an **origin**, and the
//! origin must be a property of the page, not of the first line that
//! happens to be typeset: if the grid started at the first baseline,
//! page 2 would start its grid wherever page 1's text happened to end
//! and the two pages would not register.
//!
//! # The origin decision
//!
//! **The grid origin is the block-start edge of the page's content box**
//! — the same y the page assembler treats as `page_idx ·
//! content_height` in the flat content strip. Grid lines are at
//! `origin + k · step` for integer `k ≥ 1`, so the first baseline on a
//! page sits one full step below the content-box top (the InDesign
//! "grid starts at the top of the frame, first baseline = start +
//! increment" model). Every page therefore carries an identical grid
//! regardless of what came before it, which is exactly the invariant
//! facing-page register needs.
//!
//! # Issue 314 — the spread ladder
//!
//! Issue 314 (facing-page / recto-verso register) needs **one ladder per
//! spread** rather than per page. It arrives as the second constructor
//! [`BaselineGrid::for_spread`] beside [`BaselineGrid::for_page_content_top`],
//! exactly as 313 predicted — but *not* at 313's three call sites, and
//! the reason is worth writing down because it is the whole shape of
//! 314.
//!
//! [`BaselineGrid::for_page_content_top`] already puts every page's
//! grid at that page's own content-box top, and the assembler maps
//! content-strip y onto page y with the **base** top margin on every
//! page (`breaks::locate`). So the emitted baselines of *every* page
//! already sit at `base_margin_top + k · step` measured from the page's
//! top edge: register across a spread is a corollary of 313's per-page
//! origin, not something 314 has to construct. What breaks it is the
//! one place that moves a page's content *after* pagination:
//! `at_page::apply_per_page_geometry` translates every fragment on a
//! page by `(per_page.left − base.left, per_page.top − base.top)` when
//! an `@page :left` / `:right` / `:first` rule resolves different
//! margins. The horizontal half is harmless (mirrored inner/outer
//! margins never touch the vertical rhythm); the vertical half slides
//! that one page off the shared ladder by an arbitrary amount.
//!
//! [`BaselineGrid::for_spread`] is therefore expressed in **page**
//! coordinates — the ladder as it exists on the physical sheet, with
//! `origin_pt = 0` at the base content-box top — and its consumer is
//! [`BaselineGrid::register_shift`], which quantises that per-page
//! translation onto the ladder. Origin arithmetic still lives only
//! here; `at_page` never computes a multiple of the step itself.

/// A baseline grid: an origin (in flat-content-strip points) and a step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BaselineGrid {
    /// The grid origin in content-strip coordinates. Grid lines sit at
    /// `origin_pt + k · step_pt`.
    pub(crate) origin_pt: f32,
    /// The grid step in points. Always `> 0.0` — a zero / negative step
    /// never produces a `BaselineGrid` at all (see the constructors), so
    /// consumers cannot accidentally divide by it.
    pub(crate) step_pt: f32,
}

impl BaselineGrid {
    /// The grid whose origin is the **content-box top of the page that
    /// `strip_y` falls on**.
    ///
    /// `strip_y` is a y in the flat content strip the assembler
    /// paginates; the strip is partitioned into `content_height`-tall
    /// slabs, so slab `p` begins at `p · content_height` and *is* page
    /// `p`'s content-box top.
    ///
    /// Returns `None` — meaning "no grid, change nothing" — when the
    /// step is not a usable positive length or the page partition is
    /// degenerate. Callers must treat `None` as a strict no-op: that is
    /// what keeps `line-height-step: 0` byte-identical.
    pub(crate) fn for_page_content_top(
        strip_y: f32,
        content_height: f32,
        step_pt: f32,
    ) -> Option<Self> {
        if !step_pt.is_finite() || step_pt <= 0.0 {
            return None;
        }
        if !content_height.is_finite() || content_height <= 0.0 {
            return None;
        }
        if !strip_y.is_finite() {
            return None;
        }
        let page = (strip_y / content_height).floor().max(0.0);
        Some(Self {
            origin_pt: page * content_height,
            step_pt,
        })
    }

    /// Issue 314 — the **shared spread ladder**, in *page* coordinates.
    ///
    /// Unlike [`Self::for_page_content_top`] this grid is not tied to
    /// any position in the flat content strip: its origin is `0`, the
    /// base content-box top, which is where the assembler's
    /// [`super::breaks::locate`] lands the top of every page's content
    /// regardless of what the `@page` cascade later resolves for that
    /// page. A recto and its facing verso resolve against this one
    /// ladder, so "hold the spread up to the light" is an identity, not
    /// a coincidence.
    ///
    /// Returns `None` — "no grid, change nothing" — for a step that is
    /// not a usable positive length. `line-height-step: 0` (the initial
    /// value) is exactly that case, which is what keeps the whole issue
    /// byte-identical by default.
    pub(crate) fn for_spread(step_pt: f32) -> Option<Self> {
        if !step_pt.is_finite() || step_pt <= 0.0 {
            return None;
        }
        Some(Self {
            origin_pt: 0.0,
            step_pt,
        })
    }

    /// Issue 314 — quantise a per-page vertical content translation
    /// onto this ladder.
    ///
    /// `raw_shift_pt` is `per_page_margin_top − base_margin_top`: the
    /// distance `at_page::apply_per_page_geometry` would otherwise move
    /// this page's whole fragment list by. Returned is the smallest
    /// whole number of steps that is **at least** `raw_shift_pt`, so:
    ///
    /// * a delta that already is a whole number of steps passes through
    ///   untouched (no rounding, no drift — the author who sizes the
    ///   `:first` sink in steps gets exactly what they asked for);
    /// * every other delta rounds **up**, never down, so the page's
    ///   content can only ever sink *further below* the top margin the
    ///   author declared — it can never climb into it and collide with
    ///   a running head. Same downward-only reasoning as
    ///   [`Self::phase_delta`], one level up.
    ///
    /// Quantising the *translation* rather than re-phasing each block
    /// is what makes the register free of layout side effects: the page
    /// moves rigidly, so nothing inside it changes shape, no fit /
    /// no-fit decision flips, and an image or a table on the page keeps
    /// its exact relationship to the text around it.
    pub(crate) fn register_shift(&self, raw_shift_pt: f32) -> f32 {
        if !raw_shift_pt.is_finite() {
            return raw_shift_pt;
        }
        raw_shift_pt + self.phase_delta(raw_shift_pt)
    }

    /// How far **down** `baseline_strip_y` must move to land on the next
    /// grid line at or below it. Always in `[0, step_pt)`.
    ///
    /// The shift is downward-only on purpose: pulling a baseline *up*
    /// onto the previous grid line would let the block's first line
    /// climb above the page's content box (or above the previous
    /// block's last line), which no amount of rhythm is worth.
    pub(crate) fn phase_delta(&self, baseline_strip_y: f32) -> f32 {
        if !baseline_strip_y.is_finite() {
            return 0.0;
        }
        // `rem_euclid` keeps the result in `[0, step)` for a baseline on
        // either side of the origin, so a block the page-boundary
        // overshoot landed a hair *above* the content top is handled by
        // the same expression.
        let rem = (baseline_strip_y - self.origin_pt).rem_euclid(self.step_pt);
        let delta = self.step_pt - rem;
        // `rem ≈ 0` means "already on a grid line": the raw `delta` is a
        // whole step, which must NOT be applied.
        if delta >= self.step_pt - GRID_EPSILON_PT {
            0.0
        } else {
            delta
        }
    }
}

/// Tolerance for "already on the grid", in points.
///
/// Sized against the assembler's own noise floor: the flow-offset
/// machinery moves blocks additively (`flow_offset_y += …`) and
/// deliberately overshoots page boundaries by
/// [`super::breaks::PAGE_BOUNDARY_OVERSHOOT`] (1e-2 pt). A tolerance
/// below that would read an already-snapped, already-bounced block as
/// off-grid and shift it a further whole step. 2e-2 pt is a fifth of a
/// typographic hairline — invisible — while comfortably bracketing both
/// error sources.
const GRID_EPSILON_PT: f32 = 2.0 * super::breaks::PAGE_BOUNDARY_OVERSHOOT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_and_negative_steps_produce_no_grid() {
        assert!(BaselineGrid::for_page_content_top(100.0, 500.0, 0.0).is_none());
        assert!(BaselineGrid::for_page_content_top(100.0, 500.0, -12.0).is_none());
        assert!(BaselineGrid::for_page_content_top(100.0, 500.0, f32::NAN).is_none());
        assert!(BaselineGrid::for_page_content_top(100.0, 0.0, 12.0).is_none());
    }

    #[test]
    fn origin_is_the_page_content_top_not_the_first_baseline() {
        let ch = 500.0;
        // Page 0.
        let g0 = BaselineGrid::for_page_content_top(37.0, ch, 12.0).unwrap();
        assert!((g0.origin_pt - 0.0).abs() < 1e-6);
        // Page 3 — origin restarts at that page's content-box top, so
        // the grid is identical on every page.
        let g3 = BaselineGrid::for_page_content_top(3.0 * ch + 37.0, ch, 12.0).unwrap();
        assert!((g3.origin_pt - 3.0 * ch).abs() < 1e-6);
        assert!((g0.phase_delta(37.0) - g3.phase_delta(3.0 * ch + 37.0)).abs() < 1e-4);
    }

    #[test]
    fn phase_delta_moves_down_only_and_stays_under_one_step() {
        let g = BaselineGrid::for_page_content_top(0.0, 500.0, 12.0).unwrap();
        for i in 0..400u16 {
            let y = f32::from(i) * 0.37;
            let d = g.phase_delta(y);
            assert!(
                (0.0..12.0).contains(&d),
                "phase_delta({y}) = {d} outside [0, step)"
            );
            let landed = y + d;
            let rel = landed / 12.0;
            assert!(
                (rel - rel.round()).abs() < 1e-3,
                "phase_delta({y}) landed at {landed}, not on the grid"
            );
        }
    }

    #[test]
    fn already_on_grid_is_a_no_op() {
        let g = BaselineGrid::for_page_content_top(0.0, 500.0, 12.0).unwrap();
        for k in 1..40u16 {
            assert_eq!(g.phase_delta(f32::from(k) * 12.0), 0.0);
        }
        // Within the overshoot noise floor — still a no-op, never a
        // whole-step lurch.
        assert_eq!(g.phase_delta(24.0 + 0.005), 0.0);
    }

    // -----------------------------------------------------------------
    // Issue 314 — the spread ladder.
    // -----------------------------------------------------------------

    #[test]
    fn spread_ladder_needs_a_usable_step() {
        assert!(BaselineGrid::for_spread(0.0).is_none());
        assert!(BaselineGrid::for_spread(-12.0).is_none());
        assert!(BaselineGrid::for_spread(f32::NAN).is_none());
        assert!(BaselineGrid::for_spread(f32::INFINITY).is_none());
        let g = BaselineGrid::for_spread(12.0).expect("positive step");
        assert_eq!(g.origin_pt, 0.0);
        assert_eq!(g.step_pt, 12.0);
    }

    /// A per-page shift that already is a whole number of steps must
    /// pass through **bit-identically**: an author who sizes the sink
    /// in steps gets exactly the margin they declared, and a document
    /// whose `@page :left` / `:right` differ only horizontally (`dy ==
    /// 0`) is untouched.
    #[test]
    fn register_shift_passes_whole_step_deltas_through_unchanged() {
        let g = BaselineGrid::for_spread(12.0).expect("positive step");
        for k in -4..=8i16 {
            let dy = f32::from(k) * 12.0;
            assert_eq!(g.register_shift(dy), dy, "dy = {dy} must not move");
        }
    }

    /// Every other delta rounds **up** to the next whole step — the
    /// page sinks further below its declared top margin, never above
    /// it.
    #[test]
    fn register_shift_rounds_up_never_down() {
        let g = BaselineGrid::for_spread(12.0).expect("positive step");
        assert!((g.register_shift(7.0) - 12.0).abs() < 1e-4);
        assert!((g.register_shift(0.5) - 12.0).abs() < 1e-4);
        assert!((g.register_shift(41.0) - 48.0).abs() < 1e-4);
        // Negative deltas (a page with a SMALLER top margin than the
        // base) round up too — towards zero, i.e. downwards on the
        // page, for the same reason.
        assert!((g.register_shift(-5.0) - 0.0).abs() < 1e-4);
        assert!((g.register_shift(-13.0) + 12.0).abs() < 1e-4);
    }

    /// The defining property: whatever the requested shift, the
    /// registered one is a whole number of steps, so two pages that
    /// started in register stay in register.
    #[test]
    fn register_shift_always_lands_on_the_ladder() {
        let g = BaselineGrid::for_spread(12.0).expect("positive step");
        for i in -200..400i16 {
            let dy = f32::from(i) * 0.37;
            let out = g.register_shift(dy);
            let k = out / 12.0;
            assert!(
                (k - k.round()).abs() * 12.0 < 1e-2,
                "register_shift({dy}) = {out} is not a whole number of steps"
            );
            assert!(
                out >= dy - 1e-3 && out < dy + 12.0 + 1e-3,
                "register_shift({dy}) = {out} left the [dy, dy+step) window"
            );
        }
    }
}
