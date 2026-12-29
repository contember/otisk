//! GH issues #30 / #36 — the one rounded-rectangle silhouette, shared
//! by every paint backend: [`trace_rounded_rect`] outlines it,
//! [`inside_rounded_rect`] tests points against it.
//!
//! A `border-radius` silhouette is traced in four places: the PDF
//! emitter fills it (`background-color` on a rounded box), clips to it
//! (`clip-path: inset(… round …)`) and fills it again for a zero-blur
//! `box-shadow`, and the raster preview fills it. Those were four
//! hand-copied traversals of the same 60 lines, and the copies drifted
//! in the way copies do — the preview's was missing entirely, so a
//! rounded box previewed square while the print artifact came out
//! correct. That divergence is exactly what the preview backend exists
//! to make impossible, so the geometry lives here instead, below every
//! backend, and each one supplies only a sink.
//!
//! The *stroke* traversal is deliberately not among them:
//! `emit_rounded_border` walks different geometry — open subpaths and
//! per-side splits — so folding it in here would mean generalising the
//! tracer until it stopped being one thing.
//!
//! The shadow seeds do not need a path at all: they ask, per bitmap
//! pixel, whether a point lies under the silhouette. GH issue #36 gives
//! that question its own answer here — [`inside_rounded_rect`] — rather
//! than a second shape. Before it, the preview's shadow carried a
//! single-radius approximation of the PDF's per-corner test, which is
//! the same class of drift the tracer was written to end.
//!
//! ## Coordinate conventions
//!
//! The two backends disagree about which way `y` runs — PDF user space
//! is y-up, the raster device is y-down — so the caller names its own
//! **visual** top and bottom edges and passes the [`YAxis`] its space
//! uses. Every inward offset is then applied as `top + s·t` /
//! `bottom − s·t` with `s = ±1`.
//!
//! That sign-multiply form is deliberate and load-bearing: `s` is
//! exactly `±1.0`, so multiplying by it is a sign flip with no rounding,
//! and the term order matches what the PDF emitter wrote before this
//! module existed (`top − ry + ky`, never `top − (ry − ky)`). Float
//! addition is not associative, and a single re-grouped ULP here would
//! move a printed coordinate, break the `wasm_parity` SHA-256 baselines
//! and silently redefine "deterministic". The tests at the bottom of
//! this file pin the emitted coordinates against the pre-existing
//! sequence for both axes.

use otisk_style::computed::style::BorderRadii;

/// Quarter-arc Bézier control-point ratio — `4/3 · (√2 − 1)`, the
/// classic circle approximation.
///
/// One definition for every backend: a preview whose corners bulge
/// differently from the print artifact's would be a fidelity bug that
/// no test could see, because each backend would be self-consistent.
pub const BEZIER_CIRCLE_K: f32 = 0.552_284_8;

/// Which way `y` grows in the caller's coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YAxis {
    /// `y` grows downwards — the raster device space, and the engine's
    /// own page-relative fragment space.
    Down,
    /// `y` grows upwards — PDF user space, post-flip.
    Up,
}

impl YAxis {
    /// The sign an inward-from-the-top offset carries. Exactly `±1.0`,
    /// so multiplying by it never rounds.
    const fn sign(self) -> f32 {
        match self {
            Self::Down => 1.0,
            Self::Up => -1.0,
        }
    }
}

/// A path-construction sink — the minimal operator set a rounded rect
/// needs, which both `pdf_writer::Content` and `tiny_skia::PathBuilder`
/// already speak.
pub trait PathSink {
    /// Begin a new subpath at `(x, y)`.
    fn move_to(&mut self, x: f32, y: f32);
    /// Straight segment to `(x, y)`.
    fn line_to(&mut self, x: f32, y: f32);
    /// Cubic Bézier to `(x3, y3)` with controls `(x1, y1)` / `(x2, y2)`.
    fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32);
    /// Close the subpath back to its start.
    fn close(&mut self);
}

/// The rectangle a [`trace_rounded_rect`] call traces.
///
/// `top` / `bottom` are the **visual** edges — the top one is the edge
/// the reader sees at the top of the page, whichever way `axis` runs.
/// `radii` is in the same units as the edges (a raster caller scales
/// point radii to device pixels before calling).
#[derive(Clone, Copy, Debug)]
pub struct RoundedRect {
    /// Left edge.
    pub left: f32,
    /// Right edge.
    pub right: f32,
    /// Visual top edge.
    pub top: f32,
    /// Visual bottom edge.
    pub bottom: f32,
    /// Per-corner radii, in the edges' units.
    pub radii: BorderRadii,
    /// Which way `y` grows in the caller's space.
    pub axis: YAxis,
}

/// Trace the rounded-rect silhouette of `rect` into `sink`, closing the
/// subpath. The caller decides what happens next — fill it, or install
/// it as a clip.
///
/// Radii are assumed **pre-clamped** to the border box by the
/// assembly-time `clamp_radii_to_box` chokepoint (percentages folded,
/// the CSS Backgrounds 3 §5.5 overlap shrink applied); this function
/// trusts that and never re-clamps. That single clamp seam is what keeps
/// the backends' geometry identical — clamping here as well would invite
/// a second, differently-rounded answer.
///
/// A corner whose `is_rounded()` is false degenerates to a straight
/// `line_to`, so a partially-rounded box (`border-top-left-radius: 8pt`
/// alone) traces correctly.
pub fn trace_rounded_rect<S: PathSink + ?Sized>(sink: &mut S, rect: RoundedRect) {
    let RoundedRect {
        left,
        right,
        top,
        bottom,
        radii,
        axis,
    } = rect;
    let s = axis.sign();
    let k = BEZIER_CIRCLE_K;
    let (tl, tr, br, bl) = (
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    );

    sink.move_to(left + tl.rx, top);
    sink.line_to(right - tr.rx, top);
    if tr.is_rounded() {
        let kx = k * tr.rx;
        let ky = k * tr.ry;
        sink.cubic_to(
            right - tr.rx + kx,
            top,
            right,
            top + s * tr.ry - s * ky,
            right,
            top + s * tr.ry,
        );
    } else {
        sink.line_to(right, top);
    }
    sink.line_to(right, bottom - s * br.ry);
    if br.is_rounded() {
        let kx = k * br.rx;
        let ky = k * br.ry;
        sink.cubic_to(
            right,
            bottom - s * br.ry + s * ky,
            right - br.rx + kx,
            bottom,
            right - br.rx,
            bottom,
        );
    } else {
        sink.line_to(right, bottom);
    }
    sink.line_to(left + bl.rx, bottom);
    if bl.is_rounded() {
        let kx = k * bl.rx;
        let ky = k * bl.ry;
        sink.cubic_to(
            left + bl.rx - kx,
            bottom,
            left,
            bottom - s * bl.ry + s * ky,
            left,
            bottom - s * bl.ry,
        );
    } else {
        sink.line_to(left, bottom);
    }
    sink.line_to(left, top + s * tl.ry);
    if tl.is_rounded() {
        let kx = k * tl.rx;
        let ky = k * tl.ry;
        sink.cubic_to(
            left,
            top + s * tl.ry - s * ky,
            left + tl.rx - kx,
            top,
            left + tl.rx,
            top,
        );
    } else {
        sink.line_to(left, top);
    }
    sink.close();
}

/// `true` if `(fx, fy)` (in rect-relative space, top-left origin) is
/// inside the rounded rectangle of size `(w, h)` with per-corner radii.
///
/// The area test that goes with [`trace_rounded_rect`]'s outline: the
/// tracer answers "where does the silhouette run", this answers "is
/// this point under it". Both shadow backends seed a bitmap with it —
/// the PDF emitter before its separable Gaussian, the raster preview
/// before its box blur — so a shadow's shape is decided once, here,
/// rather than once per backend.
///
/// GH issue #36 — the preview used to carry a single-radius
/// approximation of this instead, seeded from `top_left` alone, which
/// squared off the whole shadow when that one corner was `0` and
/// rounded corners the artifact left square when it was not.
///
/// Radii of zero on every corner produce an ordinary axis-aligned
/// rectangle test (the corner clamps are no-ops). Radii are expected
/// **pre-clamped** to the border box by `clamp_radii_to_box`, and in
/// the same units as `w` / `h` — a raster caller scales point radii to
/// device pixels before calling, exactly as it does for the tracer.
///
/// The expression forms here are load-bearing in the same way the
/// tracer's are: the PDF seed feeds a rasterised bitmap embedded in the
/// artifact, so a re-associated float would move an alpha byte and
/// shift the emitted file's SHA-256.
#[must_use]
pub fn inside_rounded_rect(fx: f32, fy: f32, w: f32, h: f32, radii: BorderRadii) -> bool {
    if fx < 0.0 || fy < 0.0 || fx > w || fy > h {
        return false;
    }
    // Per-corner quarter-ellipse tests. CSS Backgrounds 3 §5.5 — a
    // point in the top-left "corner zone" is inside iff it's inside
    // the quarter-ellipse centred at `(rx, ry)` with radii `(rx, ry)`.
    let tl = radii.top_left;
    if tl.is_rounded() && fx < tl.rx && fy < tl.ry {
        let dx = (tl.rx - fx) / tl.rx;
        let dy = (tl.ry - fy) / tl.ry;
        return dx * dx + dy * dy <= 1.0;
    }
    let tr = radii.top_right;
    if tr.is_rounded() && fx > w - tr.rx && fy < tr.ry {
        let dx = (fx - (w - tr.rx)) / tr.rx;
        let dy = (tr.ry - fy) / tr.ry;
        return dx * dx + dy * dy <= 1.0;
    }
    let br = radii.bottom_right;
    if br.is_rounded() && fx > w - br.rx && fy > h - br.ry {
        let dx = (fx - (w - br.rx)) / br.rx;
        let dy = (fy - (h - br.ry)) / br.ry;
        return dx * dx + dy * dy <= 1.0;
    }
    let bl = radii.bottom_left;
    if bl.is_rounded() && fx < bl.rx && fy > h - bl.ry {
        let dx = (bl.rx - fx) / bl.rx;
        let dy = (fy - (h - bl.ry)) / bl.ry;
        return dx * dx + dy * dy <= 1.0;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_style::computed::style::CornerRadius;

    /// Records the operators a trace emits, so a test can compare
    /// coordinates bit-for-bit.
    #[derive(Default)]
    struct Recorder(Vec<Op>);

    #[derive(Debug, PartialEq)]
    enum Op {
        Move(f32, f32),
        Line(f32, f32),
        Cubic(f32, f32, f32, f32, f32, f32),
        Close,
    }

    impl PathSink for Recorder {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push(Op::Move(x, y));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.push(Op::Line(x, y));
        }
        fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) {
            self.0.push(Op::Cubic(x1, y1, x2, y2, x3, y3));
        }
        fn close(&mut self) {
            self.0.push(Op::Close);
        }
    }

    fn uniform(r: f32) -> BorderRadii {
        BorderRadii {
            top_left: CornerRadius::circular(r),
            top_right: CornerRadius::circular(r),
            bottom_right: CornerRadius::circular(r),
            bottom_left: CornerRadius::circular(r),
        }
    }

    fn trace(rect: RoundedRect) -> Vec<Op> {
        let mut rec = Recorder::default();
        trace_rounded_rect(&mut rec, rect);
        rec.0
    }

    /// The y-up traversal must reproduce, bit-for-bit, the coordinate
    /// sequence the PDF emitter wrote before this module existed. A
    /// re-grouped float expression here would move an emitted
    /// coordinate and break the byte-identity baselines.
    #[test]
    fn y_up_matches_the_pdf_emitters_original_arithmetic() {
        // The emitter's own frame: `(x, pdf_y, w, h)` = (10, 20, 60, 40).
        let (x, pdf_y, w, h) = (10.0_f32, 20.0_f32, 60.0_f32, 40.0_f32);
        let (top_y, bot_y) = (pdf_y + h, pdf_y);
        let (left_x, right_x) = (x, x + w);
        let radii = uniform(8.0);
        let (tl, tr, br, bl) = (
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        );
        let k = BEZIER_CIRCLE_K;

        // Written exactly as `trace_rounded_rect_fill` wrote it.
        let expected = vec![
            Op::Move(left_x + tl.rx, top_y),
            Op::Line(right_x - tr.rx, top_y),
            Op::Cubic(
                right_x - tr.rx + k * tr.rx,
                top_y,
                right_x,
                top_y - tr.ry + k * tr.ry,
                right_x,
                top_y - tr.ry,
            ),
            Op::Line(right_x, bot_y + br.ry),
            Op::Cubic(
                right_x,
                bot_y + br.ry - k * br.ry,
                right_x - br.rx + k * br.rx,
                bot_y,
                right_x - br.rx,
                bot_y,
            ),
            Op::Line(left_x + bl.rx, bot_y),
            Op::Cubic(
                left_x + bl.rx - k * bl.rx,
                bot_y,
                left_x,
                bot_y + bl.ry - k * bl.ry,
                left_x,
                bot_y + bl.ry,
            ),
            Op::Line(left_x, top_y - tl.ry),
            Op::Cubic(
                left_x,
                top_y - tl.ry + k * tl.ry,
                left_x + tl.rx - k * tl.rx,
                top_y,
                left_x + tl.rx,
                top_y,
            ),
            Op::Close,
        ];

        assert_eq!(
            trace(RoundedRect {
                left: left_x,
                right: right_x,
                top: top_y,
                bottom: bot_y,
                radii,
                axis: YAxis::Up,
            }),
            expected,
            "the y-up trace must be bit-identical to the emitter's original expressions"
        );
    }

    /// The y-down traversal is the same silhouette mirrored: each
    /// corner's arc turns inward from the same visual edge.
    #[test]
    fn y_down_mirrors_the_same_silhouette() {
        let radii = uniform(8.0);
        let down = trace(RoundedRect {
            left: 10.0,
            right: 70.0,
            top: 20.0,
            bottom: 60.0,
            radii,
            axis: YAxis::Down,
        });
        let up = trace(RoundedRect {
            left: 10.0,
            right: 70.0,
            top: 60.0,
            bottom: 20.0,
            radii,
            axis: YAxis::Up,
        });
        // Same op kinds and same x values; y values reflect about the
        // box's own mid-line (20 + 60 = 80).
        assert_eq!(down.len(), up.len());
        for (d, u) in down.iter().zip(up.iter()) {
            match (d, u) {
                (Op::Move(dx, dy), Op::Move(ux, uy)) | (Op::Line(dx, dy), Op::Line(ux, uy)) => {
                    assert_eq!(dx, ux);
                    assert!((dy + uy - 80.0).abs() < 1e-4, "y mirrors: {dy} vs {uy}");
                }
                (Op::Cubic(a1, b1, c1, d1, e1, f1), Op::Cubic(a2, b2, c2, d2, e2, f2)) => {
                    assert_eq!((a1, c1, e1), (a2, c2, e2), "x coordinates match");
                    for (dy, uy) in [(b1, b2), (d1, d2), (f1, f2)] {
                        assert!((dy + uy - 80.0).abs() < 1e-4, "y mirrors: {dy} vs {uy}");
                    }
                }
                (Op::Close, Op::Close) => {}
                (a, b) => panic!("operator sequence diverged: {a:?} vs {b:?}"),
            }
        }
    }

    /// A corner with no radius degenerates to the sharp `line_to`, so a
    /// partially-rounded box keeps its square corners.
    #[test]
    fn zero_corners_degenerate_to_lines() {
        let radii = BorderRadii {
            top_left: CornerRadius::circular(8.0),
            ..BorderRadii::default()
        };
        let ops = trace(RoundedRect {
            left: 0.0,
            right: 40.0,
            top: 0.0,
            bottom: 40.0,
            radii,
            axis: YAxis::Down,
        });
        let cubics = ops.iter().filter(|o| matches!(o, Op::Cubic(..))).count();
        assert_eq!(cubics, 1, "only the one rounded corner emits an arc");
    }
    /// GH issue #36 — a rounded rectangle has its corners chipped off:
    /// the exact corner pixel is outside, the inscribed-rect midpoint
    /// is inside.
    #[test]
    fn inside_rounded_rect_chips_a_rounded_corner() {
        let radii = uniform(4.0);
        // (0, 0) is the box top-left corner; with a 4pt circular
        // radius the corner is chipped — (0, 0) is *outside*.
        assert!(!inside_rounded_rect(0.0, 0.0, 20.0, 20.0, radii));
        // The centre of the box is comfortably inside.
        assert!(inside_rounded_rect(10.0, 10.0, 20.0, 20.0, radii));
        // A point just inside the chip should remain inside.
        assert!(inside_rounded_rect(4.0, 4.0, 20.0, 20.0, radii));
    }

    /// GH issue #36 — each corner answers for itself. One zero corner
    /// must not square the other three, and one rounded corner must
    /// not round the other three: that conflation is exactly what the
    /// preview's own single-radius predicate did before this function
    /// replaced it.
    #[test]
    fn inside_rounded_rect_answers_per_corner() {
        let r = CornerRadius::circular(4.0);
        let zero = CornerRadius::default();
        let corner = |tl, tr, br, bl| BorderRadii {
            top_left: tl,
            top_right: tr,
            bottom_right: br,
            bottom_left: bl,
        };
        // `border-radius: 0 4pt 4pt 4pt` — square top-left only.
        let square_tl = corner(zero, r, r, r);
        assert!(
            inside_rounded_rect(0.0, 0.0, 20.0, 20.0, square_tl),
            "the 0 corner keeps its square"
        );
        for (fx, fy) in [(20.0, 0.0), (20.0, 20.0), (0.0, 20.0)] {
            assert!(
                !inside_rounded_rect(fx, fy, 20.0, 20.0, square_tl),
                "one 0 corner must not square off ({fx}, {fy})"
            );
        }
        // `border-radius: 4pt 4pt 0 0` — rounded on top, square below.
        let card = corner(r, r, zero, zero);
        assert!(!inside_rounded_rect(0.0, 0.0, 20.0, 20.0, card));
        assert!(!inside_rounded_rect(20.0, 0.0, 20.0, 20.0, card));
        assert!(inside_rounded_rect(20.0, 20.0, 20.0, 20.0, card));
        assert!(inside_rounded_rect(0.0, 20.0, 20.0, 20.0, card));
    }

    /// GH issue #36 — an all-zero `radii` degenerates to the plain
    /// axis-aligned rectangle test, corners included.
    #[test]
    fn inside_rounded_rect_square_box_keeps_its_corners() {
        let square = BorderRadii::default();
        for (fx, fy) in [(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)] {
            assert!(inside_rounded_rect(fx, fy, 20.0, 20.0, square));
        }
        assert!(!inside_rounded_rect(-0.5, 10.0, 20.0, 20.0, square));
        assert!(!inside_rounded_rect(20.5, 10.0, 20.0, 20.0, square));
    }

    /// GH issue #36 — elliptical corners are tested against the
    /// quarter-*ellipse*, not a circle of either axis.
    #[test]
    fn inside_rounded_rect_handles_elliptical_corners() {
        let wide = CornerRadius {
            rx: 12.0,
            ry: 4.0,
            rx_pct: None,
            ry_pct: None,
        };
        let radii = BorderRadii {
            top_left: wide,
            ..BorderRadii::default()
        };
        // On the ellipse's own axes: (0, 4) and (12, 0) sit on it.
        assert!(inside_rounded_rect(0.0, 4.0, 40.0, 40.0, radii));
        assert!(inside_rounded_rect(12.0, 0.0, 40.0, 40.0, radii));
        // The corner itself is chipped away.
        assert!(!inside_rounded_rect(0.0, 0.0, 40.0, 40.0, radii));
        // And the two axes are genuinely independent: (3, 2) is inside
        // a 12 × 4 chip and outside the circular 12 × 12 one, so a test
        // that collapsed `ry` onto `rx` would answer differently here.
        assert!(inside_rounded_rect(3.0, 2.0, 40.0, 40.0, radii));
        let circular = BorderRadii {
            top_left: CornerRadius::circular(12.0),
            ..BorderRadii::default()
        };
        assert!(!inside_rounded_rect(3.0, 2.0, 40.0, 40.0, circular));
    }
}
