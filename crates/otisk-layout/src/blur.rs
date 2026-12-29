//! The one Gaussian blur and the one `box-shadow` coverage plane, shared
//! by the PDF emitter (which embeds the plane as an image soft mask) and
//! the raster preview (which composites it), so both draw the same
//! shadow.
//!
//! CSS Backgrounds 3 §7.1: a shadow is its shape (the border box moved by
//! the offset and grown by the spread, with matching radii) blurred by a
//! Gaussian with σ = blur / 2. An outer shadow is drawn only outside the
//! border box; an inset shadow only inside the padding box, as the blurred
//! complement of its shape. CSS Filter Effects 1 `blur(<length>)` takes σ
//! directly.
//!
//! Everything here works in one pixel grid chosen by the caller (device
//! pixels for the preview, a fixed density for the PDF). The kernel runs
//! out to 3σ, where the tail is below 0.2 % of the peak: the plane is
//! padded by that much, so no shadow ends at a visible edge.

use otisk_style::computed::style::BorderRadii;

use crate::path::inside_rounded_rect;

/// σ of the Gaussian a `box-shadow` / `text-shadow` blur radius stands
/// for (CSS Backgrounds 3 §7.1: half the blur radius).
#[must_use]
pub fn shadow_sigma(blur_radius: f32) -> f32 {
    (blur_radius / 2.0).max(0.0)
}

/// How far, in pixels, a Gaussian of `sigma` reaches: `ceil(3σ)`, `0`
/// for no blur.
#[must_use]
pub fn gaussian_extent(sigma: f32) -> usize {
    if sigma.is_finite() && sigma > 0.0 {
        (3.0 * sigma).ceil() as usize
    } else {
        0
    }
}

/// The normalised 1-D kernel of `2 * gaussian_extent(sigma) + 1` taps.
fn kernel(sigma: f32) -> Vec<f32> {
    let radius = gaussian_extent(sigma);
    let two_sigma_sq = 2.0 * sigma * sigma;
    let mut k: Vec<f32> = (0..=2 * radius)
        .map(|i| {
            let x = i as f32 - radius as f32;
            (-(x * x) / two_sigma_sq).exp()
        })
        .collect();
    let sum: f32 = k.iter().sum();
    if sum > 0.0 {
        for v in &mut k {
            *v /= sum;
        }
    }
    k
}

/// Above this σ (in pixels) the blur runs as three box passes instead of
/// the exact kernel: the cost stops growing with σ, and the error of the
/// three-box approximation is well under one 8-bit step there.
const BOX_SIGMA: f32 = 4.0;

/// Separable Gaussian blur of a single-channel `w × h` plane in place.
/// Samples outside the plane count as `0` (a shadow on nothing). A
/// non-positive σ leaves the plane as it is. Deterministic: fixed
/// kernel or box widths, row-major order, `f32` accumulation.
pub fn gaussian_blur(plane: &mut [f32], w: usize, h: usize, sigma: f32) {
    let radius = gaussian_extent(sigma) as isize;
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    if sigma > BOX_SIGMA {
        three_box_blur(plane, w, h, sigma);
        return;
    }
    let k = kernel(sigma);
    let mut scratch = vec![0.0_f32; w * h];
    for row in 0..h {
        let line = &plane[row * w..(row + 1) * w];
        for col in 0..w {
            let mut acc = 0.0_f32;
            for (t, kv) in k.iter().enumerate() {
                let c = col as isize + t as isize - radius;
                if c >= 0 && (c as usize) < w {
                    acc += kv * line[c as usize];
                }
            }
            scratch[row * w + col] = acc;
        }
    }
    for col in 0..w {
        for row in 0..h {
            let mut acc = 0.0_f32;
            for (t, kv) in k.iter().enumerate() {
                let r = row as isize + t as isize - radius;
                if r >= 0 && (r as usize) < h {
                    acc += kv * scratch[r as usize * w + col];
                }
            }
            plane[row * w + col] = acc;
        }
    }
}

/// Widths of the three boxes whose convolution has variance σ² (W. Jarosz
/// / P. Kovesi): odd widths `wl` and `wl + 2`, `m` of the smaller.
fn box_widths(sigma: f32) -> [usize; 3] {
    let n = 3.0_f32;
    let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = ideal.floor() as i64;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let wlf = wl as f32;
    let m = ((12.0 * sigma * sigma - n * wlf * wlf - 4.0 * n * wlf - 3.0 * n) / (-4.0 * wlf - 4.0))
        .round() as i64;
    let pick = |i: i64| if i < m { wl as usize } else { wu as usize };
    [pick(0), pick(1), pick(2)]
}

/// Three cascaded box passes of odd `widths` along one strided line, the
/// line being zero outside, exactly: what one pass pushes past an end is
/// still there for the next (running each pass on the line alone would
/// drop it, and an edge would fade linearly instead of as a Gaussian).
///
/// A box of width `2r + 1` is a difference of the running sum,
/// `S(i + r) − S(i − r − 1)`, so the cascade is a third difference of the
/// triple running sum `S³`. Past the line's end `S³` is a quadratic in
/// the distance, so it is evaluated anywhere in O(1) and the cost is
/// O(len) whatever the widths. `f64` keeps the differences exact to far
/// under an 8-bit step at every size the shadow cap allows.
fn three_box_line(
    plane: &mut [f32],
    len: usize,
    stride: usize,
    start: usize,
    widths: [usize; 3],
    sums: &mut [f64],
) {
    if len == 0 {
        return;
    }
    let (s1, rest) = sums[..3 * len].split_at_mut(len);
    let (s2, s3) = rest.split_at_mut(len);
    let (mut a1, mut a2, mut a3) = (0.0_f64, 0.0_f64, 0.0_f64);
    for i in 0..len {
        a1 += f64::from(plane[start + i * stride]);
        a2 += a1;
        a3 += a2;
        s1[i] = a1;
        s2[i] = a2;
        s3[i] = a3;
    }
    let last = len - 1;
    let (t1, t2, t3) = (s1[last], s2[last], s3[last]);
    // S³(n): 0 before the line; past it S¹ stays t1, so
    // S³(last + m) = t3 + m·t2 + t1·m(m + 1)/2.
    let s3_at = |n: i64| -> f64 {
        if n < 0 {
            0.0
        } else if (n as usize) <= last {
            s3[n as usize]
        } else {
            let m = (n - last as i64) as f64;
            t3 + m * t2 + t1 * m * (m + 1.0) / 2.0
        }
    };
    let r = widths.map(|w| (w / 2) as i64);
    let norm = 1.0 / (widths[0] as f64 * widths[1] as f64 * widths[2] as f64);
    for i in 0..len {
        let mut acc = 0.0_f64;
        // The 8 corners of the third difference: per box, `+S(· + r)` or
        // `−S(· − r − 1)`.
        for corner in 0..8_u32 {
            let (mut off, mut sign) = (0_i64, 1.0_f64);
            for (k, rk) in r.iter().enumerate() {
                if corner >> k & 1 == 0 {
                    off += rk;
                } else {
                    off -= rk + 1;
                    sign = -sign;
                }
            }
            acc += sign * s3_at(i as i64 + off);
        }
        plane[start + i * stride] = (acc * norm) as f32;
    }
}

fn three_box_blur(plane: &mut [f32], w: usize, h: usize, sigma: f32) {
    let widths = box_widths(sigma);
    let mut sums = vec![0.0_f64; 3 * w.max(h)];
    for row in 0..h {
        three_box_line(plane, w, 1, row * w, widths, &mut sums);
    }
    for col in 0..w {
        three_box_line(plane, h, w, col, widths, &mut sums);
    }
}

/// A rounded rectangle in the caller's pixel grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedBox {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width (non-negative).
    pub w: f32,
    /// Height (non-negative).
    pub h: f32,
    /// Per-corner radii, already clamped to the box.
    pub radii: BorderRadii,
}

impl RoundedBox {
    /// Coverage of the pixel whose top-left corner is `(px, py)`, from
    /// 4 × 4 sample points, so edges and corners are anti-aliased the
    /// same way in every backend.
    fn coverage(&self, px: f32, py: f32) -> f32 {
        if self.w <= 0.0 || self.h <= 0.0 {
            return 0.0;
        }
        // Whole pixel well inside the straight part, or well outside.
        let (lx, ly) = (px - self.x, py - self.y);
        if lx + 1.0 <= 0.0 || ly + 1.0 <= 0.0 || lx >= self.w || ly >= self.h {
            return 0.0;
        }
        // Whole pixel inside and clear of every corner's ellipse.
        let r = [
            self.radii.top_left,
            self.radii.top_right,
            self.radii.bottom_right,
            self.radii.bottom_left,
        ]
        .iter()
        .fold(0.0_f32, |m, c| m.max(c.rx).max(c.ry));
        let inside = lx >= 0.0 && ly >= 0.0 && lx + 1.0 <= self.w && ly + 1.0 <= self.h;
        let clear_x = lx >= r && lx + 1.0 <= self.w - r;
        let clear_y = ly >= r && ly + 1.0 <= self.h - r;
        if inside && (clear_x || clear_y) {
            return 1.0;
        }
        let mut hits = 0_u32;
        for sy in 0..4 {
            for sx in 0..4 {
                let fx = lx + (sx as f32 + 0.5) / 4.0;
                let fy = ly + (sy as f32 + 0.5) / 4.0;
                if inside_rounded_rect(fx, fy, self.w, self.h, self.radii) {
                    hits += 1;
                }
            }
        }
        hits as f32 / 16.0
    }
}

/// One shadow to rasterise, in the caller's pixel grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowShape {
    /// The shape that casts: the border box moved by the offset and grown
    /// by the spread (outer), or the padding box moved and shrunk (inset,
    /// the hole the shadow surrounds).
    pub shape: RoundedBox,
    /// Outer: the border box, which the shadow is not drawn inside.
    /// Inset: the padding box, which the shadow is drawn only inside.
    /// `None` skips the cut (a caller that clips by itself).
    pub clip: Option<RoundedBox>,
    /// `inset` keyword.
    pub inset: bool,
    /// Gaussian σ in pixels (`shadow_sigma(blur) × density`).
    pub sigma: f32,
}

/// Integer pixel rect `(x0, y0, x1, y1)`, half-open, in `f64` so no
/// geometry overflows before it is checked.
type PixRect = (f64, f64, f64, f64);

fn pix_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> PixRect {
    (
        f64::from(x0).floor(),
        f64::from(y0).floor(),
        f64::from(x1).ceil(),
        f64::from(y1).ceil(),
    )
}

/// The plane and the working seed the blur runs over. An outer shadow's
/// seed is its plane: the shape padded by the blur's reach. An inset
/// shadow's plane is its padding box, and its seed that plus the part of
/// the hole within the blur's reach of it (outside the hole the seed is
/// `0`, the blur's own padding), so the cost follows the box and the
/// hole, not σ.
fn shadow_rects(s: &ShadowShape) -> (PixRect, PixRect) {
    let reach = gaussian_extent(s.sigma) as f32;
    let sh = s.shape;
    match (s.inset, s.clip) {
        (true, Some(c)) => {
            let plane = pix_rect(c.x, c.y, c.x + c.w, c.y + c.h);
            let hole = pix_rect(
                sh.x.max(c.x - reach),
                sh.y.max(c.y - reach),
                (sh.x + sh.w).min(c.x + c.w + reach),
                (sh.y + sh.h).min(c.y + c.h + reach),
            );
            let seed = if hole.2 > hole.0 && hole.3 > hole.1 {
                (
                    plane.0.min(hole.0),
                    plane.1.min(hole.1),
                    plane.2.max(hole.2),
                    plane.3.max(hole.3),
                )
            } else {
                plane
            };
            (plane, seed)
        }
        _ => {
            let plane = pix_rect(
                sh.x - reach,
                sh.y - reach,
                sh.x + sh.w + reach,
                sh.y + sh.h + reach,
            );
            (plane, plane)
        }
    }
}

fn rect_dims(r: PixRect) -> (f64, f64) {
    let d = |a: f64, b: f64| {
        if (b - a).is_nan() {
            f64::INFINITY
        } else {
            (b - a).max(0.0)
        }
    };
    (d(r.0, r.2), d(r.1, r.3))
}

/// The largest buffer a [`ShadowShape`] needs, `(w, h)` in pixels: its
/// plane, or for an inset shadow the working seed around it. This is what
/// a size cap is held against; [`shadow_bounds`] and [`shadow_plane`] use
/// it, so a caller that predicts whether a shadow rasterises (Issue 424
/// slots, `W0031`) agrees with them. Saturates at `u64::MAX` (non-finite
/// geometry); `None` for an empty plane.
#[must_use]
pub fn shadow_extent(s: &ShadowShape) -> Option<(u64, u64)> {
    // An unbounded blur has no finite plane (`gaussian_extent` reads it
    // as no blur, which would draw a sharp shadow instead).
    if s.sigma.is_nan() || s.sigma == f32::INFINITY {
        return Some((u64::MAX, u64::MAX));
    }
    let (plane, seed) = shadow_rects(s);
    let (pw, ph) = rect_dims(plane);
    if pw < 1.0 || ph < 1.0 {
        return None;
    }
    let (sw, sh) = rect_dims(seed);
    // `as` saturates: infinity and anything past `u64::MAX` land there.
    Some((sw.max(pw) as u64, sh.max(ph) as u64))
}

/// Integer pixel bounds of a [`ShadowShape`]'s plane: `(x, y, w, h)`.
/// An outer shadow covers its shape padded by the blur's reach; an inset
/// one its padding box. `None` for an empty plane, or when
/// [`shadow_extent`] is over `max_dim` on either axis.
#[must_use]
pub fn shadow_bounds(s: &ShadowShape, max_dim: usize) -> Option<(i64, i64, usize, usize)> {
    let (ew, eh) = shadow_extent(s)?;
    let max = max_dim as u64;
    // `u64::MAX` is the saturated "unbounded", refused even by an
    // uncapped caller.
    if ew > max || eh > max || ew == u64::MAX || eh == u64::MAX {
        return None;
    }
    let (plane, seed) = shadow_rects(s);
    let finite =
        |r: PixRect| r.0.is_finite() && r.1.is_finite() && r.2.is_finite() && r.3.is_finite();
    if !(finite(plane) && finite(seed)) {
        return None;
    }
    let (w, h) = rect_dims(plane);
    Some((plane.0 as i64, plane.1 as i64, w as usize, h as usize))
}

/// The coverage plane of a shadow: values in `0..=1` over
/// [`shadow_bounds`], row-major. Multiply by the colour's alpha to paint.
/// No buffer is larger than [`shadow_extent`], which is held to `max_dim`.
#[must_use]
pub fn shadow_plane(s: &ShadowShape, max_dim: usize) -> Option<(i64, i64, usize, usize, Vec<f32>)> {
    let (bx, by, w, h) = shadow_bounds(s, max_dim)?;
    let (_, seed_rect) = shadow_rects(s);
    let (sw, sh) = rect_dims(seed_rect);
    let (sw, sh) = (sw as usize, sh as usize);
    let (sx, sy) = (seed_rect.0 as i64, seed_rect.1 as i64);
    // Plane origin inside the seed (outer: the same rect).
    let (mx, my) = ((bx - sx) as usize, (by - sy) as usize);
    // Outer: the shape's coverage. Inset: the hole's coverage, whose blur
    // is subtracted from 1 below (the blurred complement of the hole).
    let mut seed = vec![0.0_f32; sw * sh];
    for row in 0..sh {
        for col in 0..sw {
            seed[row * sw + col] = s
                .shape
                .coverage((sx + col as i64) as f32, (sy + row as i64) as f32);
        }
    }
    gaussian_blur(&mut seed, sw, sh, s.sigma);
    let mut plane = vec![0.0_f32; w * h];
    for row in 0..h {
        for col in 0..w {
            let v = seed[(row + my) * sw + col + mx];
            let mut a = if s.inset { 1.0 - v } else { v }.clamp(0.0, 1.0);
            if let Some(c) = s.clip {
                let cov = c.coverage(bx as f32 + col as f32, by as f32 + row as f32);
                a *= if s.inset { cov } else { 1.0 - cov };
            }
            plane[row * w + col] = a;
        }
    }
    Some((bx, by, w, h, plane))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f32, y: f32, w: f32, h: f32) -> RoundedBox {
        RoundedBox {
            x,
            y,
            w,
            h,
            radii: BorderRadii::default(),
        }
    }

    #[test]
    fn kernel_is_normalised_and_reaches_three_sigma() {
        let k = kernel(4.0);
        assert_eq!(k.len(), 2 * 12 + 1);
        assert!((k.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }

    /// An inset hole flush with the padding box, σ = 10 px (the three-box
    /// path): the seed ends at the edge, so the ring is the closed form
    /// 1 − Φ(d/σ) only if what a box pass pushes past the seed's end comes
    /// back in the next.
    #[test]
    fn inset_edge_at_the_seed_end_follows_the_normal_cdf() {
        let pad = square(0.0, 0.0, 200.0, 200.0);
        let s = ShadowShape {
            shape: pad,
            clip: Some(pad),
            inset: true,
            sigma: 10.0,
        };
        let (_, _, w, _, p) = shadow_plane(&s, 4096).unwrap();
        // Pixel c is centred at d = c + 0.5 inside the edge.
        for (c, want) in [(0, 0.480), (4, 0.326), (9, 0.171), (19, 0.026)] {
            let got = p[100 * w + c];
            assert!((got - want).abs() < 0.01, "col {c}: {got} vs {want}");
        }
    }

    /// A straight edge blurred by σ: coverage 0.5 at the edge, Φ(-d/σ)
    /// at distance d outside it.
    #[test]
    fn outer_shadow_falls_off_like_the_normal_cdf() {
        let s = ShadowShape {
            shape: square(100.0, 100.0, 200.0, 200.0),
            clip: None,
            inset: false,
            sigma: 10.0,
        };
        let (bx, by, w, _, p) = shadow_plane(&s, 4096).unwrap();
        let at = |x: i64, y: i64| p[((y - by) as usize) * w + (x - bx) as usize];
        // Pixel 99 is centred 0.5 px outside the edge at 100.
        for (x, want) in [(99, 0.48), (89, 0.15), (79, 0.02), (71, 0.0)] {
            assert!((at(x, 200) - want).abs() < 0.02, "x {x}: {}", at(x, 200));
        }
        assert!((at(200, 200) - 1.0).abs() < 1e-3);
        // The plane reaches 3σ = 30 px past the shape.
        assert_eq!(bx, 70);
    }

    #[test]
    fn outer_shadow_is_cut_out_of_the_border_box() {
        let s = ShadowShape {
            shape: square(10.0, 20.0, 50.0, 50.0),
            clip: Some(square(10.0, 10.0, 50.0, 50.0)),
            inset: false,
            sigma: 0.0,
        };
        let (bx, by, w, _, p) = shadow_plane(&s, 4096).unwrap();
        let at = |x: i64, y: i64| p[((y - by) as usize) * w + (x - bx) as usize];
        assert_eq!(at(30, 30), 0.0, "under the box");
        assert_eq!(at(30, 65), 1.0, "below the box");
    }

    #[test]
    fn inset_shadow_is_the_blurred_complement_inside_the_padding_box() {
        let pad = square(0.0, 0.0, 100.0, 100.0);
        let s = ShadowShape {
            shape: square(10.0, 10.0, 80.0, 80.0),
            clip: Some(pad),
            inset: true,
            sigma: 0.0,
        };
        let (bx, by, w, h, p) = shadow_plane(&s, 4096).unwrap();
        assert_eq!((bx, by, w, h), (0, 0, 100, 100));
        assert_eq!(p[5 * w + 50], 1.0, "in the ring");
        assert_eq!(p[50 * w + 50], 0.0, "in the hole");
        // Blurred, the ring stays solid against the padding edge (the
        // seed continues outside it) and fades into the hole.
        let s = ShadowShape { sigma: 4.0, ..s };
        let (_, _, w, _, p) = shadow_plane(&s, 4096).unwrap();
        // Row 1 is 8.5 px = 2.1σ from the hole: Φ(2.1) ≈ 0.98.
        assert!(p[w + 50] > 0.97, "{}", p[w + 50]);
        assert!(p[50 * w + 50] < 0.01);
    }

    /// The three-box path stays within an 8-bit step of the exact kernel.
    #[test]
    fn three_boxes_match_the_exact_kernel() {
        // A vertical band, uniform down the rows: the middle row's
        // vertical passes average ones, so it shows the horizontal blur.
        let (w, h) = (120, 120);
        let mut plane = vec![0.0_f32; w * h];
        for row in 0..h {
            for v in &mut plane[row * w + 40..row * w + 80] {
                *v = 1.0;
            }
        }
        let seed: Vec<f32> = plane[..w].to_vec();
        let sigma = 6.0;
        three_box_blur(&mut plane, w, h, sigma);
        let boxed = &plane[60 * w..61 * w];
        let k = kernel(sigma);
        let r = gaussian_extent(sigma) as isize;
        for (i, b) in boxed.iter().enumerate() {
            let exact: f32 = k
                .iter()
                .enumerate()
                .map(|(t, kv)| {
                    let c = i as isize + t as isize - r;
                    if (0..w as isize).contains(&c) {
                        kv * seed[c as usize]
                    } else {
                        0.0
                    }
                })
                .sum();
            assert!(
                (b - exact).abs() < 1.0 / 255.0 + 0.004,
                "{i}: {b} vs {exact}"
            );
        }
    }

    #[test]
    fn too_large_a_plane_is_refused() {
        let s = ShadowShape {
            shape: square(0.0, 0.0, 5000.0, 10.0),
            clip: None,
            inset: false,
            sigma: 1.0,
        };
        assert!(shadow_bounds(&s, 4096).is_none());
    }

    /// An inset blur far wider than its box: the working seed is the
    /// padding box (plus the hole within reach), not the box padded by
    /// 3σ, so it stays small and fast; the hole is blurred so thin the
    /// ring is nearly uniform.
    #[test]
    fn huge_inset_blur_works_over_the_box_only() {
        let pad = square(0.0, 0.0, 200.0, 200.0);
        let s = ShadowShape {
            shape: pad,
            clip: Some(pad),
            inset: true,
            sigma: 3000.0,
        };
        assert_eq!(shadow_extent(&s), Some((200, 200)));
        let (_, _, w, h, p) = shadow_plane(&s, 4096).unwrap();
        assert_eq!((w, h), (200, 200));
        // Hole 200 px under σ = 3000 px: its blur is ~0.027 at the
        // centre, so the inset shadow covers ~0.97 everywhere.
        assert!(
            p.iter().all(|v| (0.9..=1.0).contains(v)),
            "{}",
            p[100 * w + 100]
        );
        // Non-finite σ: the extent saturates (so W0031 fires) and no
        // plane is built, inset or outer, whatever the cap.
        let s = ShadowShape {
            sigma: f32::INFINITY,
            ..s
        };
        assert_eq!(shadow_extent(&s), Some((u64::MAX, u64::MAX)));
        assert!(shadow_plane(&s, 4096).is_none());
        let s = ShadowShape {
            inset: false,
            clip: None,
            ..s
        };
        assert_eq!(shadow_extent(&s), Some((u64::MAX, u64::MAX)));
        assert!(shadow_plane(&s, usize::MAX).is_none());
    }

    /// An inset hole moved far off its box and blurred: the part of it
    /// within reach joins the seed, and the seed is what the cap holds.
    #[test]
    fn inset_seed_counts_against_the_cap() {
        let pad = square(0.0, 0.0, 100.0, 100.0);
        let s = ShadowShape {
            shape: square(-5000.0, 0.0, 5000.0, 100.0),
            clip: Some(pad),
            inset: true,
            sigma: 2000.0,
        };
        // Reach 6000 px: the hole's 5000 px to the left all count.
        assert_eq!(shadow_extent(&s), Some((5100, 100)));
        assert!(shadow_bounds(&s, 4096).is_none());
        assert!(shadow_plane(&s, 4096).is_none());
        assert!(shadow_bounds(&s, 5100).is_some());
    }
}
