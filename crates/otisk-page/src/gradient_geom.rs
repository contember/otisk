//! Issue 439 / 440 — CSS gradient geometry, shared by every backend that
//! has to place one.
//!
//! These two functions used to live in `crate::raster`, which is gated
//! behind the `raster-preview` feature. Issue 234 (M5) needs the identical
//! arithmetic on the **print** path: a `mask-image: <gradient>` is
//! collapsed into one coverage plane by `crate::assemble::mask`, which
//! runs whether or not a preview was asked for, and that plane is what the
//! PDF emitter embeds. Moving them here rather than copying them is the
//! point — a mask whose gradient line ran at a different angle from the
//! preview's would be a divergence nothing in CI could see.
//!
//! Coordinates are whatever space the caller passes in (points for the
//! mask assembler, device pixels for the preview); the arithmetic is
//! scale-free and **y-down** in both.

/// Issue 440 — resolve a radial gradient's centre + ending-shape radii
/// in the caller's own space (engine y-down), mirroring the PDF emit pass's
/// `gradient_radial_geometry` so the preview matches the emitted shading.
/// Returns `(cx, cy, rx, ry)`.
pub(crate) fn gradient_radial_extent(
    shape: otisk_style::computed::style::RadialShape,
    center: otisk_style::computed::style::RadialPosition,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    use otisk_style::computed::style::{RadialExtent, RadialShape};
    use otisk_style::css::value::{LengthUnit, LengthValue};
    // A computed length is in points; a percentage is of `extent`.
    let resolve_axis = |len: LengthValue, extent: f32| -> f32 {
        match len.unit {
            LengthUnit::Percent => extent * len.value / 100.0,
            _ => len.value,
        }
    };
    // The box rect (`x`/`y`/`w`/`h`) is already in the caller's space.
    // Percentage centre/size resolve against `w`/`h` directly; explicit
    // `at <length>` / `<length>`-radius forms are best-effort in the
    // preview (the visual-regression goldens render the real PDF via
    // pdfium, where the points→device mapping is exact). The fixtures
    // exercise keyword sizes + percentage/keyword positions.
    let cx = x + resolve_axis(center.x, w);
    let cy = y + resolve_axis(center.y, h);
    let dl = (cx - x).max(0.0);
    let dr = (x + w - cx).max(0.0);
    let dt = (cy - y).max(0.0);
    let db = (y + h - cy).max(0.0);
    let (rx, ry) = match shape {
        RadialShape::CircleLength(r) => (r.value, r.value),
        RadialShape::EllipseLengths { x: ex, y: ey } => (resolve_axis(ex, w), resolve_axis(ey, h)),
        RadialShape::Extent { circular, keyword } => {
            let closest_x = dl.min(dr);
            let farthest_x = dl.max(dr);
            let closest_y = dt.min(db);
            let farthest_y = dt.max(db);
            if circular {
                let r = match keyword {
                    RadialExtent::ClosestSide => closest_x.min(closest_y),
                    RadialExtent::FarthestSide => farthest_x.max(farthest_y),
                    RadialExtent::ClosestCorner => {
                        (closest_x * closest_x + closest_y * closest_y).sqrt()
                    }
                    RadialExtent::FarthestCorner => {
                        (farthest_x * farthest_x + farthest_y * farthest_y).sqrt()
                    }
                };
                (r, r)
            } else {
                let k = std::f32::consts::SQRT_2;
                match keyword {
                    RadialExtent::ClosestSide => (closest_x, closest_y),
                    RadialExtent::FarthestSide => (farthest_x, farthest_y),
                    RadialExtent::ClosestCorner => (closest_x * k, closest_y * k),
                    RadialExtent::FarthestCorner => (farthest_x * k, farthest_y * k),
                }
            }
        }
    };
    let rx = if rx.is_finite() && rx > 0.0 { rx } else { 1.0 };
    let ry = if ry.is_finite() && ry > 0.0 { ry } else { rx };
    (cx, cy, rx, ry)
}

/// Issue 439 — compute the axial gradient-line endpoints from a CSS
/// gradient angle (radians, `0` = to top, clockwise) and a box rect.
///
/// CSS Images 3 §3.4: the gradient line passes through the box centre
/// at the given angle; its endpoints are the projections of the two box
/// corners furthest along the line, so a `0%` stop sits at the
/// "starting" corner and a `100%` stop at the opposite one. Shared in
/// spirit with the PDF emit pass's identical computation (the PDF side
/// re-derives it in `otisk-pdf` to avoid a cross-crate dependency on
/// raster-only geometry).
pub(crate) fn gradient_line_endpoints(
    angle: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> ((f32, f32), (f32, f32)) {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    // Direction the gradient progresses (towards the end colour). In
    // engine y-down space, `to top` (angle 0) points up = -y; clockwise.
    let dir_x = angle.sin();
    let dir_y = -angle.cos();
    // Half-length of the gradient line = projection of the box half-
    // diagonal onto the gradient direction (CSS §3.4 endpoint rule).
    let half = (w * 0.5 * dir_x.abs()) + (h * 0.5 * dir_y.abs());
    (
        (cx - dir_x * half, cy - dir_y * half),
        (cx + dir_x * half, cy + dir_y * half),
    )
}
