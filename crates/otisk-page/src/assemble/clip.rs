//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 229 — convert a CSS `clip-path` `BasicShape` into the
/// pending-emit shape against a reference border-box of dimensions
/// (`w`, `h`). Returns `None` for variants the v1 emit pass doesn't
/// wire (`Circle`, `Ellipse`, `Path`) so the cascade-only path
/// stays byte-identical.
pub(crate) fn build_clip_path_pending_shape(
    shape: &otisk_style::css::property::BasicShape,
    w: f32,
    h: f32,
) -> Option<PendingClipShapeBuilt> {
    use otisk_style::css::property::BasicShape;
    match shape {
        BasicShape::Inset {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            // Inset offsets resolve against the matching axis.
            let t = top.resolve(h).max(0.0);
            let r = right.resolve(w).max(0.0);
            let b = bottom.resolve(h).max(0.0);
            let l = left.resolve(w).max(0.0);
            let inset_w = (w - l - r).max(0.0);
            let inset_h = (h - t - b).max(0.0);
            // Convert per-corner `(lp, lp)` → BorderRadii by resolving
            // x against `inset_w` and y against `inset_h`. Then clamp.
            let radii = radius.as_ref().map(|cpr| {
                // Issue 394 — `clip-path: inset()` resolves its own
                // `<length-percentage>` radii against the inset box here
                // (not via the `rx_pct`/`ry_pct` carrier), so the percent
                // fields stay `None`.
                let tl = CornerRadius {
                    rx: cpr.top_left.0.resolve(inset_w).max(0.0),
                    ry: cpr.top_left.1.resolve(inset_h).max(0.0),
                    ..CornerRadius::default()
                };
                let tr = CornerRadius {
                    rx: cpr.top_right.0.resolve(inset_w).max(0.0),
                    ry: cpr.top_right.1.resolve(inset_h).max(0.0),
                    ..CornerRadius::default()
                };
                let br = CornerRadius {
                    rx: cpr.bottom_right.0.resolve(inset_w).max(0.0),
                    ry: cpr.bottom_right.1.resolve(inset_h).max(0.0),
                    ..CornerRadius::default()
                };
                let bl = CornerRadius {
                    rx: cpr.bottom_left.0.resolve(inset_w).max(0.0),
                    ry: cpr.bottom_left.1.resolve(inset_h).max(0.0),
                    ..CornerRadius::default()
                };
                clamp_radii_to_box(
                    BorderRadii {
                        top_left: tl,
                        top_right: tr,
                        bottom_right: br,
                        bottom_left: bl,
                    },
                    inset_w,
                    inset_h,
                )
            });
            Some(PendingClipShapeBuilt::Inset {
                // Box-local left edge after applying the `left` inset.
                local_x_offset: l,
                local_y_offset: t,
                w: inset_w,
                h: inset_h,
                radii,
            })
        }
        BasicShape::Polygon { fill_rule, points } => {
            if points.len() < 3 {
                return None;
            }
            let resolved: Vec<(f32, f32)> = points
                .iter()
                .map(|(px, py)| (px.resolve(w), py.resolve(h)))
                .collect();
            Some(PendingClipShapeBuilt::Polygon {
                local_points: resolved,
                fill_rule: *fill_rule,
            })
        }
        BasicShape::Circle { .. } | BasicShape::Ellipse { .. } | BasicShape::Path { .. } => None,
    }
}

/// The rounded clip a replaced element (`<img>`, `<svg>`) paints its
/// content through. CSS Backgrounds 3 §5.3: `border-radius` clips the
/// content of a replaced element to the content-edge curve, whose radii
/// are the outer radii reduced by the border width plus padding on each
/// side (§5.2, floored at zero). `(x, y, w, h)` is the border box in
/// page coordinates; the result is the content box and its radii, or
/// `None` when no corner of the content edge is rounded (the image then
/// paints unclipped, byte-identical to before).
pub(crate) fn replaced_content_clip(
    style: &otisk_style::computed::style::ComputedStyle,
    padding: otisk_style::computed::style::Edges,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<(f32, f32, f32, f32, BorderRadii)> {
    inset_rounded_clip(style, padding, x, y, w, h).filter(|(_, _, _, _, radii)| radii.any_rounded())
}

/// Inset the outer corner curves by the borders and the supplied padding.
/// Keep a rectangular clip when the insets consume all corner radii.
pub(crate) fn inset_rounded_clip(
    style: &otisk_style::computed::style::ComputedStyle,
    padding: otisk_style::computed::style::Edges,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<(f32, f32, f32, f32, BorderRadii)> {
    let outer = clamp_radii_to_box(style.border_radii, w, h);
    if !outer.any_rounded() {
        return None;
    }
    let left = style.border.left.width + padding.left;
    let top = style.border.top.width + padding.top;
    let right = style.border.right.width + padding.right;
    let bottom = style.border.bottom.width + padding.bottom;
    let inner = |c: CornerRadius, dx: f32, dy: f32| CornerRadius {
        rx: (c.rx - dx).max(0.0),
        ry: (c.ry - dy).max(0.0),
        ..c
    };
    let radii = BorderRadii {
        top_left: inner(outer.top_left, left, top),
        top_right: inner(outer.top_right, right, top),
        bottom_right: inner(outer.bottom_right, right, bottom),
        bottom_left: inner(outer.bottom_left, left, bottom),
    };
    let cw = (w - left - right).max(0.0);
    let ch = (h - top - bottom).max(0.0);
    let radii = clamp_radii_to_box(radii, cw, ch);
    Some((x + left, y + top, cw, ch, radii))
}

/// Issue 229 — intermediate type returned by `build_clip_path_pending_shape`
/// that the caller maps onto `PendingClipShape` once page-anchoring
/// data is in scope.
pub(crate) enum PendingClipShapeBuilt {
    Inset {
        local_x_offset: f32,
        local_y_offset: f32,
        w: f32,
        h: f32,
        radii: Option<BorderRadii>,
    },
    Polygon {
        local_points: Vec<(f32, f32)>,
        fill_rule: otisk_style::css::property::FillRule,
    },
}

/// Clamp each corner's `(rx, ry)` so the rounded path stays inside the
/// box (CSS Backgrounds 3 §5.5 — "Corner curves must not overlap"). The
/// CSS algorithm pairs adjacent corners on each side and computes a
/// shrink factor `f = min(side_length / (r_a + r_b))` for every side; if
/// the smallest `f` across the four sides is `< 1`, every radius is
/// scaled by it.
pub(crate) fn clamp_radii_to_box(mut r: BorderRadii, w: f32, h: f32) -> BorderRadii {
    // Negative width/height (degenerate boxes) — zero everything to
    // keep the emitter safe. A percent radius on a zero box therefore
    // correctly stays `0` (Issue 394).
    if w <= 0.0 || h <= 0.0 {
        return BorderRadii::default();
    }
    // Issue 394 — fold any unresolved `<percentage>` radius into pt
    // against the border-box dimensions BEFORE the clamp/shrink runs
    // (CSS Backgrounds 3 §5.5: horizontal % resolves against the box
    // width, vertical % against the height). Clearing the percent fields
    // afterwards means every downstream reader (`pdf::content` emit,
    // `raster.rs`, fragments) sees resolved pt radii only. On a
    // non-percent corner this is a no-op, so existing geometry — and the
    // emitted bytes — are byte-identical.
    let resolve_pct = |mut c: CornerRadius| -> CornerRadius {
        if let Some(p) = c.rx_pct.take() {
            c.rx = (p / 100.0 * w).max(0.0);
        }
        if let Some(p) = c.ry_pct.take() {
            c.ry = (p / 100.0 * h).max(0.0);
        }
        c
    };
    r.top_left = resolve_pct(r.top_left);
    r.top_right = resolve_pct(r.top_right);
    r.bottom_right = resolve_pct(r.bottom_right);
    r.bottom_left = resolve_pct(r.bottom_left);
    // Clamp each axis to half the box on its own first; an `8px` radius
    // on a 10pt-wide box still renders without overlapping the opposite
    // edge after the per-side shrink below.
    // `resolve_pct` above has already cleared `rx_pct`/`ry_pct`, so
    // spreading `..c` carries through the `None` percent fields.
    let clamp = |c: CornerRadius, max_w: f32, max_h: f32| CornerRadius {
        rx: c.rx.min(max_w).max(0.0),
        ry: c.ry.min(max_h).max(0.0),
        ..c
    };
    r.top_left = clamp(r.top_left, w, h);
    r.top_right = clamp(r.top_right, w, h);
    r.bottom_right = clamp(r.bottom_right, w, h);
    r.bottom_left = clamp(r.bottom_left, w, h);
    // Per-side shrink factor — only applied if the sum exceeds the
    // side length (CSS Backgrounds 3 §5.5 example). Mirror the spec
    // text verbatim so the visual regression behaviour is stable.
    let mut f = 1.0_f32;
    let top = r.top_left.rx + r.top_right.rx;
    if top > w && top > 0.0 {
        f = f.min(w / top);
    }
    let bottom = r.bottom_left.rx + r.bottom_right.rx;
    if bottom > w && bottom > 0.0 {
        f = f.min(w / bottom);
    }
    let left = r.top_left.ry + r.bottom_left.ry;
    if left > h && left > 0.0 {
        f = f.min(h / left);
    }
    let right = r.top_right.ry + r.bottom_right.ry;
    if right > h && right > 0.0 {
        f = f.min(h / right);
    }
    if f < 1.0 {
        let scale = |c: CornerRadius| CornerRadius {
            rx: c.rx * f,
            ry: c.ry * f,
            ..c
        };
        r.top_left = scale(r.top_left);
        r.top_right = scale(r.top_right);
        r.bottom_right = scale(r.bottom_right);
        r.bottom_left = scale(r.bottom_left);
    }
    r
}

/// Result of [`resolve_object_fit`]: the destination rect for the
/// image's pixels plus an optional clip rectangle.
///
/// `(dst_x, dst_y, dst_w, dst_h)` is the rect in page-relative
/// coordinates the image bits should land in. `clip` is `None` for
/// `Fill` / `Contain` (the image always fits) and `Some((bx, by, bw,
/// bh))` for `Cover` / `None` (PDF emit installs a clip path).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ObjectFitResult {
    pub dst_x: f32,
    pub dst_y: f32,
    pub dst_w: f32,
    pub dst_h: f32,
    pub clip: Option<(f32, f32, f32, f32)>,
}

/// Issue 367 — resolve the effective image placement orientation from
/// the source's EXIF Orientation tag and the element's CSS
/// `image-orientation`.
///
/// Per CSS Images 3 §6:
/// * `from-image` (the initial value) honours the source's EXIF
///   Orientation tag.
/// * `none` ignores EXIF entirely → identity.
/// * `<angle> [flip]?` applies the author transform *instead of* EXIF
///   (browsers dropped arbitrary angles, but our grammar already snaps
///   to quarter-turns at parse time — see DEVIATIONS).
#[must_use]
pub(crate) fn resolve_image_orientation(
    decoded: &otisk_image::DecodedImage,
    image_orientation: otisk_style::css::property::ImageOrientationValue,
) -> crate::fragment::ImagePlacementOrientation {
    use otisk_style::css::property::ImageOrientationValue;
    match image_orientation {
        ImageOrientationValue::FromImage => {
            crate::fragment::ImagePlacementOrientation::from_exif(decoded.exif_orientation())
        }
        ImageOrientationValue::None_ => crate::fragment::ImagePlacementOrientation::default(),
        ImageOrientationValue::Rotation(rot) => crate::fragment::ImagePlacementOrientation {
            quarter_turns: rot.quarter_turns % 4,
            flip_horizontal: rot.flip,
        },
    }
}

/// The destination of an `<svg>` element laid out at
/// `(box_x, box_y, box_w, box_h)` whose `viewBox` must map into that box
/// per `preserveAspectRatio`, or `None` when drawing the decoded SVG
/// stretched onto the box is already right (that draw then stays byte
/// for byte what it is).
///
/// The decoded render viewport holds the whole viewBox (the box-tree
/// builder fits the root with `otisk_svg::fit_root_to_view_box`), but its
/// proportions are the viewBox's, not the box's. The returned rect draws
/// it larger (for `slice`) or smaller (for `meet`) than the box, with a
/// clip to the box when it overshoots: the UA `overflow: hidden` of an
/// `<svg>` element. PDF and raster preview both consume the resulting
/// `Fragment::Image`, so they agree.
#[must_use]
pub(crate) fn svg_viewport_fit(
    arena: &BoxArena,
    box_id: BoxId,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
) -> Option<ObjectFitResult> {
    let Box::Svg {
        viewport,
        image_idx,
        ..
    } = arena.get(box_id)
    else {
        return None;
    };
    let otisk_image::DecodedImage::Svg(doc) = &arena.images[image_idx.idx()].decoded else {
        return None;
    };
    let size = doc.tree.size();
    let (dx, dy, dw, dh) = viewport.draw_rect_in((size.width(), size.height()), box_w, box_h)?;
    const EPS: f32 = 1e-3;
    let overshoots = dx < -EPS || dy < -EPS || dx + dw > box_w + EPS || dy + dh > box_h + EPS;
    Some(ObjectFitResult {
        dst_x: box_x + dx,
        dst_y: box_y + dy,
        dst_w: dw,
        dst_h: dh,
        clip: overshoots.then_some((box_x, box_y, box_w, box_h)),
    })
}

/// Resolve `object-fit` (Issue 42 — CSS Images 3 §5.4) + `object-
/// position` (Issue 224 — CSS Images 3 §5.6) into a concrete
/// destination rect inside the image's content box.
///
/// Returns an [`ObjectFitResult`] carrying the destination rectangle
/// in page coordinates plus an optional clip rect when the fit mode
/// would paint outside the content box. `clip` is `None` for `Fill` /
/// `Contain` (the image always fits) and `Some((bx, by, bw, bh))` for
/// `Cover` / `None` (PDF emit installs a clip path).
///
/// Algorithm (CSS Images 3 §5.4):
///
/// * `Fill` — stretch to the full box. Destination = box; no clip.
/// * `Contain` — uniform scale so the image fits inside the box;
///   positioned per `object-position` (centre when at initial 50% 50%).
/// * `Cover` — uniform scale so the image fully covers the box;
///   positioned per `object-position`; clip to box.
/// * `None` — render at intrinsic size (1 px = 1 pt); positioned per
///   `object-position`; clip to box.
///
/// `object-position` translates the painted rect inside the
/// `(box_w - dw, box_h - dh)` slack on each axis. For `Fill` the slack
/// is zero on both axes so the position has no visible effect (matches
/// browsers). The same shape `(p * (box - dst))` is shared with
/// `background-position` via [`resolve_bg_offset`] — see Issue 43.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_object_fit(
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    intrinsic_w: f32,
    intrinsic_h: f32,
    fit: otisk_style::css::property::ObjectFitValue,
    position: otisk_style::computed::style::BackgroundPosition,
) -> ObjectFitResult {
    use otisk_style::css::property::ObjectFitValue;
    if box_w <= 0.0 || box_h <= 0.0 || intrinsic_w <= 0.0 || intrinsic_h <= 0.0 {
        return ObjectFitResult {
            dst_x: box_x,
            dst_y: box_y,
            dst_w: box_w.max(0.0),
            dst_h: box_h.max(0.0),
            clip: None,
        };
    }
    let aspect_img = intrinsic_w / intrinsic_h;
    let aspect_box = box_w / box_h;
    // Inline the per-axis offset helper so the call site stays close
    // to the slack computation. `resolve_bg_offset` would do the same
    // job but lives below; pulling it here would create a fwd-ref.
    let place = |slack_w: f32, slack_h: f32| -> (f32, f32) {
        (
            box_x + resolve_bg_offset(position.x, slack_w),
            box_y + resolve_bg_offset(position.y, slack_h),
        )
    };
    match fit {
        ObjectFitValue::Fill => {
            // Slack is zero so `object-position` has no visible effect
            // for Fill — consistent with browsers. Keep the call so the
            // pipeline is shape-uniform across the four fit modes.
            let (dx, dy) = place(0.0, 0.0);
            ObjectFitResult {
                dst_x: dx,
                dst_y: dy,
                dst_w: box_w,
                dst_h: box_h,
                clip: None,
            }
        }
        ObjectFitValue::Contain => {
            // Pick the smaller scale so the image fits inside.
            let (dw, dh) = if aspect_img > aspect_box {
                // Image wider than box — scale by width, letterbox vertically.
                (box_w, box_w / aspect_img)
            } else {
                // Image taller than box — scale by height, pillarbox.
                (box_h * aspect_img, box_h)
            };
            let (dx, dy) = place(box_w - dw, box_h - dh);
            ObjectFitResult {
                dst_x: dx,
                dst_y: dy,
                dst_w: dw,
                dst_h: dh,
                clip: None,
            }
        }
        ObjectFitValue::Cover => {
            // Pick the larger scale so the image fully covers the box.
            // The overflow is clipped at the box edges. Slack is
            // negative on at least one axis — `resolve_bg_offset`
            // happily multiplies through, which is the CSS Images 3
            // §5.6 semantics for cover (positive percentages crop more
            // from the opposite edge).
            let (dw, dh) = if aspect_img > aspect_box {
                // Image wider than box — scale to box height, overflow
                // horizontally.
                (box_h * aspect_img, box_h)
            } else {
                (box_w, box_w / aspect_img)
            };
            let (dx, dy) = place(box_w - dw, box_h - dh);
            ObjectFitResult {
                dst_x: dx,
                dst_y: dy,
                dst_w: dw,
                dst_h: dh,
                clip: Some((box_x, box_y, box_w, box_h)),
            }
        }
        ObjectFitValue::None => {
            // Intrinsic size, positioned per `object-position`, clipped
            // to the box.
            let (dx, dy) = place(box_w - intrinsic_w, box_h - intrinsic_h);
            ObjectFitResult {
                dst_x: dx,
                dst_y: dy,
                dst_w: intrinsic_w,
                dst_h: intrinsic_h,
                clip: Some((box_x, box_y, box_w, box_h)),
            }
        }
    }
}

/// Issue 43 — resolve a [`otisk_style::computed::style::Background`]
/// into a paint-ready tile rectangle.
///
/// Returns `(tile_x, tile_y, tile_w, tile_h)` in page coordinates
/// (engine y-down). Algorithm:
///
/// 1. **Resolve `background-size`** against the box's painting area:
///    * `Auto` → tile = intrinsic pixel dimensions (1 px = 1 pt).
///    * `Cover` → uniform scale to cover the box; one axis matches
///      the box, the other overshoots.
///    * `Contain` → uniform scale to fit inside the box.
///    * `Lengths { w, h }` → resolved width / height; `auto` on one
///      axis preserves the image's intrinsic aspect ratio against
///      the resolved other axis.
/// 2. **Resolve `background-position`** against the *remaining* space
///    (box dimension - tile dimension). A `<length>` token applies
///    the resolved point value as the offset; a `<percent>` applies
///    that fraction of the remaining space (CSS Backgrounds 3 §3.7).
///
/// The returned rectangle is in page-relative coordinates so the
/// caller can hand it straight to the fragment.
#[must_use]
/// Issue 219 — resolve the painting-area rectangle for a background-color
/// fill given the layer's `background-clip` keyword (CSS Backgrounds 4
/// §3.4). Receives the box's border-box origin + extent (`x`, `y_strip`,
/// `w`, `h`) in the assembler's content-strip coordinate space and
/// returns the same tuple shrunk by border-only / border+padding insets
/// for `padding-box` / `content-box` respectively. `border-box` is the
/// initial value and returns the input verbatim — the WASM-parity
/// baseline depends on this no-op identity.
///
/// Per CSS Backgrounds 4 §3.4 the `text` keyword clips the layer to the
/// glyph silhouettes of the box's text. v1 ships parse + cascade only;
/// the emit path here treats `text` as `border-box` so the value flows
/// through the cascade without changing the painted pixels (glyph-shape
/// clipping is a deferred follow-up).
/// Issue 357 — `padding` carries the box's **used** padding
/// (`LayoutTree::used_padding`) so percent padding shrinks the
/// content-box painting area by its resolved value.
pub(crate) fn background_clip_rect(
    clip: otisk_style::css::property::BackgroundClipValue,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: otisk_style::computed::style::Edges,
    x: f32,
    y_strip: f32,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    use otisk_style::css::property::BackgroundClipValue;
    match clip {
        BackgroundClipValue::BorderBox | BackgroundClipValue::Text => (x, y_strip, w, h),
        BackgroundClipValue::PaddingBox => {
            let left = style.border.left.width;
            let top = style.border.top.width;
            let right = style.border.right.width;
            let bottom = style.border.bottom.width;
            (
                x + left,
                y_strip + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
        BackgroundClipValue::ContentBox => {
            let left = style.border.left.width + padding.left;
            let top = style.border.top.width + padding.top;
            let right = style.border.right.width + padding.right;
            let bottom = style.border.bottom.width + padding.bottom;
            (
                x + left,
                y_strip + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
    }
}

/// Issue 219 — same shape as [`background_clip_rect`] but consumes the
/// page-y coordinate the background-image fragment uses (`box_y` is
/// already a per-page offset). Returned as the clip rectangle the
/// emitted `BackgroundImageFragment` carries; the PDF emitter intersects
/// its tile fill with this rectangle (CSS Backgrounds 4 §3.4).
/// Issue 357 — `padding` carries the box's **used** padding, see
/// [`background_clip_rect`].
pub(crate) fn background_image_clip_rect(
    clip: otisk_style::css::property::BackgroundClipValue,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: otisk_style::computed::style::Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    use otisk_style::css::property::BackgroundClipValue;
    match clip {
        BackgroundClipValue::BorderBox | BackgroundClipValue::Text => (box_x, box_y, w, h),
        BackgroundClipValue::PaddingBox => {
            let left = style.border.left.width;
            let top = style.border.top.width;
            let right = style.border.right.width;
            let bottom = style.border.bottom.width;
            (
                box_x + left,
                box_y + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
        BackgroundClipValue::ContentBox => {
            let left = style.border.left.width + padding.left;
            let top = style.border.top.width + padding.top;
            let right = style.border.right.width + padding.right;
            let bottom = style.border.bottom.width + padding.bottom;
            (
                box_x + left,
                box_y + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
    }
}

/// Issue 219 — resolve the `background-origin` reference rectangle for a
/// background-image layer (CSS Backgrounds 4 §3.3). `padding-box` is the
/// initial value; `border-box` extends the reference rectangle out to
/// the border edge (so `background-position: 0% 0%` pins the image to
/// the corner *under* the border), and `content-box` shrinks it inwards
/// to the content edge.
/// Issue 357 — `padding` carries the box's **used** padding, see
/// [`background_clip_rect`].
pub(crate) fn background_origin_rect(
    origin: otisk_style::css::property::BackgroundBoxValue,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: otisk_style::computed::style::Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    use otisk_style::css::property::BackgroundBoxValue;
    match origin {
        BackgroundBoxValue::BorderBox => (box_x, box_y, w, h),
        BackgroundBoxValue::PaddingBox => {
            let left = style.border.left.width;
            let top = style.border.top.width;
            let right = style.border.right.width;
            let bottom = style.border.bottom.width;
            (
                box_x + left,
                box_y + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
        BackgroundBoxValue::ContentBox => {
            let left = style.border.left.width + padding.left;
            let top = style.border.top.width + padding.top;
            let right = style.border.right.width + padding.right;
            let bottom = style.border.bottom.width + padding.bottom;
            (
                box_x + left,
                box_y + top,
                (w - left - right).max(0.0),
                (h - top - bottom).max(0.0),
            )
        }
    }
}

/// Resolve the top background layer's tile geometry.
///
/// A thin adapter over [`resolve_layer_tile_geometry`]: the arithmetic
/// is shared with the mask layer resolver
/// (`super::mask::resolve_mask_geometry`) because CSS Masking 1 §4.4 /
/// §4.8 / §4.9 define `mask-position` / `mask-repeat` / `mask-size` as
/// the *same productions* as their `background` counterparts. Two
/// implementations of one production is how two backends start
/// disagreeing.
pub(crate) fn resolve_background_geometry(
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    intrinsic_w: f32,
    intrinsic_h: f32,
    bg: &otisk_style::computed::style::Background,
) -> (f32, f32, f32, f32, BackgroundTile) {
    resolve_layer_tile_geometry(
        box_x,
        box_y,
        box_w,
        box_h,
        intrinsic_w,
        intrinsic_h,
        bg.size,
        bg.position,
        bg.repeat,
    )
}

/// The `<bg-size>` / `<position>` / `<repeat-style>` tiling arithmetic,
/// independent of which property family declared the values.
///
/// Returns `(tile_x, tile_y, tile_w, tile_h, tile_mode)` in the same
/// coordinate space as the positioning area passed in.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_layer_tile_geometry(
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    intrinsic_w: f32,
    intrinsic_h: f32,
    layer_size: otisk_style::computed::style::BackgroundSize,
    layer_position: otisk_style::computed::style::BackgroundPosition,
    layer_repeat: otisk_style::computed::style::BackgroundRepeat,
) -> (f32, f32, f32, f32, BackgroundTile) {
    use otisk_style::computed::style::BackgroundSize;

    if intrinsic_w <= 0.0 || intrinsic_h <= 0.0 || box_w <= 0.0 || box_h <= 0.0 {
        return (box_x, box_y, 0.0, 0.0, BackgroundTile::NoRepeat);
    }
    let aspect_img = intrinsic_w / intrinsic_h;
    let aspect_box = box_w / box_h;
    let (base_w, base_h) = match layer_size {
        BackgroundSize::Auto => (intrinsic_w, intrinsic_h),
        BackgroundSize::Cover => {
            if aspect_img > aspect_box {
                (box_h * aspect_img, box_h)
            } else {
                (box_w, box_w / aspect_img)
            }
        }
        BackgroundSize::Contain => {
            if aspect_img > aspect_box {
                (box_w, box_w / aspect_img)
            } else {
                (box_h * aspect_img, box_h)
            }
        }
        BackgroundSize::Lengths { width, height } => {
            let w = resolve_bg_length(width, box_w);
            let h = resolve_bg_length(height, box_h);
            match (w, h) {
                (Some(wv), Some(hv)) => (wv, hv),
                (Some(wv), None) => (wv, wv / aspect_img),
                (None, Some(hv)) => (hv * aspect_img, hv),
                (None, None) => (intrinsic_w, intrinsic_h),
            }
        }
    };
    // Issue 387 — resolve per-axis tiling. `round` rescales the tile so
    // a whole number fits; `space` keeps whole tiles and distributes the
    // slack as gaps; `repeat` / `no-repeat` keep the base tile dims. The
    // legacy variants flow through `axis_kind` mapped to plain
    // repeat / no-repeat so every pre-Issue-387 declaration keeps its
    // exact `(tile_w, tile_h)` and lands on a legacy `BackgroundTile`.
    let (kind_x, kind_y) = repeat_axis_kinds(layer_repeat);
    let TilingAxis {
        tile: tile_w,
        step: step_x,
        repeats: repeats_x,
    } = resolve_tiling_axis(kind_x, base_w, box_w);
    let TilingAxis {
        tile: tile_h,
        step: step_y,
        repeats: repeats_y,
    } = resolve_tiling_axis(kind_y, base_h, box_h);

    // Position resolution. Remaining-space offsets use the standard
    // CSS Backgrounds 3 formula: `pos = (box - tile) * percent` for
    // percentages, `pos = length` for absolute lengths. Issue 387 —
    // far-edge offsets resolve against the per-axis slack here, where
    // the tile size is known.
    let remaining_w = box_w - tile_w;
    let remaining_h = box_h - tile_h;
    // A `space` axis with ≥2 tiles ignores `background-position` on that
    // axis (CSS Backgrounds 3 §3.6 — the tiles are pinned flush to the
    // edges); with 0/1 tiles it falls back to the position offset.
    let pos_x = if matches!(kind_x, RepeatAxisKind::Space) && step_x.is_some() {
        0.0
    } else {
        resolve_bg_offset(layer_position.x, remaining_w)
    };
    let pos_y = if matches!(kind_y, RepeatAxisKind::Space) && step_y.is_some() {
        0.0
    } else {
        resolve_bg_offset(layer_position.y, remaining_h)
    };

    // Pick the `BackgroundTile` mode. Pure-legacy axis pairs collapse to
    // the legacy variants so the PDF emit is byte-identical; anything
    // touched by `round` / `space` (or a mixed pair) uses the explicit
    // per-axis `Axes` step form.
    let tile = if kind_x.is_legacy() && kind_y.is_legacy() {
        match (repeats_x, repeats_y) {
            (true, true) => BackgroundTile::Repeat,
            (true, false) => BackgroundTile::RepeatX,
            (false, true) => BackgroundTile::RepeatY,
            (false, false) => BackgroundTile::NoRepeat,
        }
    } else if step_x.is_none() && step_y.is_none() {
        // Both axes degraded to non-repeating (e.g. `space` that fit a
        // single tile on each axis) — paint once, no tiling pattern.
        BackgroundTile::NoRepeat
    } else {
        BackgroundTile::Axes {
            step_x: step_x.unwrap_or(NO_REPEAT_STEP),
            step_y: step_y.unwrap_or(NO_REPEAT_STEP),
        }
    };
    (box_x + pos_x, box_y + pos_y, tile_w, tile_h, tile)
}

/// `XStep` / `YStep` sentinel mirroring the PDF emit's
/// `PATTERN_NO_REPEAT_STEP` — a step large enough to push the second
/// tile outside any printable surface, used for a non-repeating axis of
/// an `Axes` tiling. Kept in sync with `otisk-pdf`'s constant so the
/// `Axes`-with-no-repeat case is byte-compatible with the legacy
/// `RepeatX` / `RepeatY` lattice.
pub(crate) const NO_REPEAT_STEP: f32 = 1_000_000.0;

/// Per-axis repeat behaviour, decoupled from the legacy single-keyword
/// variants so the tiling resolver can treat each axis uniformly
/// (Issue 387).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatAxisKind {
    Repeat,
    NoRepeat,
    Round,
    Space,
}

impl RepeatAxisKind {
    /// `true` for the two axis kinds that existed before Issue 387; a
    /// pair of legacy kinds collapses to a legacy `BackgroundTile`.
    fn is_legacy(self) -> bool {
        matches!(self, RepeatAxisKind::Repeat | RepeatAxisKind::NoRepeat)
    }
}

/// Split a computed [`BackgroundRepeat`] into its per-axis kinds.
pub(crate) fn repeat_axis_kinds(
    r: otisk_style::computed::style::BackgroundRepeat,
) -> (RepeatAxisKind, RepeatAxisKind) {
    use otisk_style::computed::style::{BackgroundRepeat as R, BackgroundRepeatAxis as A};
    let from_axis = |a: A| match a {
        A::Repeat => RepeatAxisKind::Repeat,
        A::NoRepeat => RepeatAxisKind::NoRepeat,
        A::Round => RepeatAxisKind::Round,
        A::Space => RepeatAxisKind::Space,
    };
    match r {
        R::Repeat => (RepeatAxisKind::Repeat, RepeatAxisKind::Repeat),
        R::NoRepeat => (RepeatAxisKind::NoRepeat, RepeatAxisKind::NoRepeat),
        R::RepeatX => (RepeatAxisKind::Repeat, RepeatAxisKind::NoRepeat),
        R::RepeatY => (RepeatAxisKind::NoRepeat, RepeatAxisKind::Repeat),
        R::Round => (RepeatAxisKind::Round, RepeatAxisKind::Round),
        R::Space => (RepeatAxisKind::Space, RepeatAxisKind::Space),
        R::Axes { x, y } => (from_axis(x), from_axis(y)),
    }
}

/// Resolved tiling for one axis (Issue 387).
pub(crate) struct TilingAxis {
    /// Final tile extent on this axis (rescaled for `round`).
    tile: f32,
    /// Pattern step on this axis. `None` means the axis does not repeat
    /// (the caller substitutes the `NO_REPEAT_STEP` sentinel / picks a
    /// legacy variant); `Some(step)` is the lattice pitch.
    step: Option<f32>,
    /// `true` when the axis tiles (drives the legacy variant pick).
    repeats: bool,
}

/// Resolve one axis of `background-repeat` against the box extent and the
/// base tile extent (CSS Backgrounds 3 §3.6 — Issue 387).
pub(crate) fn resolve_tiling_axis(
    kind: RepeatAxisKind,
    base_tile: f32,
    box_extent: f32,
) -> TilingAxis {
    match kind {
        RepeatAxisKind::NoRepeat => TilingAxis {
            tile: base_tile,
            step: None,
            repeats: false,
        },
        RepeatAxisKind::Repeat => TilingAxis {
            tile: base_tile,
            step: Some(base_tile),
            repeats: true,
        },
        RepeatAxisKind::Round => {
            // Rescale the tile so a whole number fits. `round(box/tile)`
            // with a floor of 1; the tile is then `box / count`.
            if base_tile <= 0.0 || box_extent <= 0.0 {
                return TilingAxis {
                    tile: base_tile,
                    step: Some(base_tile.max(1.0)),
                    repeats: true,
                };
            }
            let count = (box_extent / base_tile).round().max(1.0);
            let tile = box_extent / count;
            TilingAxis {
                tile,
                step: Some(tile),
                repeats: true,
            }
        }
        RepeatAxisKind::Space => {
            // Whole tiles with the slack distributed as equal gaps. When
            // fewer than two whole tiles fit, `space` degrades to
            // `no-repeat` (CSS Backgrounds 3 §3.6).
            if base_tile <= 0.0 || box_extent < base_tile {
                return TilingAxis {
                    tile: base_tile,
                    step: None,
                    repeats: false,
                };
            }
            let count = (box_extent / base_tile).floor().max(1.0);
            if count < 2.0 {
                return TilingAxis {
                    tile: base_tile,
                    step: None,
                    repeats: false,
                };
            }
            let gap = (box_extent - count * base_tile) / (count - 1.0);
            TilingAxis {
                tile: base_tile,
                step: Some(base_tile + gap),
                repeats: true,
            }
        }
    }
}

/// Resolve a [`BackgroundLength`] against the box's dimension on that
/// axis. `Auto` returns `None` (the caller picks an aspect-preserving
/// fallback); `Length` is already in points; `Percent` resolves
/// against the painting-area extent (e.g. `50% of 200pt = 100pt`).
pub(crate) fn resolve_bg_length(
    l: otisk_style::computed::style::BackgroundLength,
    extent: f32,
) -> Option<f32> {
    use otisk_style::computed::style::BackgroundLength;
    match l {
        BackgroundLength::Auto => None,
        BackgroundLength::Length(v) => Some(v.max(0.0)),
        BackgroundLength::Percent(p) => Some((p * 0.01 * extent).max(0.0)),
        // Issue 387 — far-edge offsets are a `background-position`-only
        // representation; `background-size` never produces them. Treat
        // them defensively as the absolute / relative magnitude.
        BackgroundLength::FarLength(v) => Some(v.max(0.0)),
        BackgroundLength::FarPercent(p) => Some((p * 0.01 * extent).max(0.0)),
    }
}

/// Resolve a [`BackgroundLength`] used as a *position* offset against
/// the remaining space (box - tile). A length is the absolute offset;
/// a percentage is the fraction of `remaining`; `auto` falls back to
/// `0` (the spec's "no offset" interpretation for an out-of-place
/// keyword).
pub(crate) fn resolve_bg_offset(
    l: otisk_style::computed::style::BackgroundLength,
    remaining: f32,
) -> f32 {
    use otisk_style::computed::style::BackgroundLength;
    match l {
        BackgroundLength::Auto => 0.0,
        BackgroundLength::Length(v) => v,
        BackgroundLength::Percent(p) => p * 0.01 * remaining,
        // Issue 387 — far-edge offset (`right 10pt` / `bottom 5pt`):
        // the tile is inset by `offset` from the far edge, i.e. its
        // top-left lands at `slack − offset` (a length) or
        // `slack − pct·slack` (a percentage of the slack).
        BackgroundLength::FarLength(v) => remaining - v,
        BackgroundLength::FarPercent(p) => remaining - p * 0.01 * remaining,
    }
}

/// Expand every corner radius of `r` by `spread`. Used by the box-shadow
/// path (Issue 41): a `spread_radius` > 0 inflates the shadow rect, and
/// the corner radii must inflate by the same amount so the shadow's
/// curves stay concentric with the box's border-radius curves. Negative
/// spread (contracting shadow) shrinks the radii symmetrically; a
/// corner whose original radius is smaller than `|spread|` collapses
/// to zero (square corner) rather than producing a negative radius.
pub(crate) fn expand_radii_for_shadow(r: BorderRadii, spread: f32) -> BorderRadii {
    let bump = |c: CornerRadius| {
        if c.rx <= 0.0 && c.ry <= 0.0 {
            // Square corner on the box stays square on the shadow —
            // matches every UA we tested.
            CornerRadius::default()
        } else {
            CornerRadius {
                rx: (c.rx + spread).max(0.0),
                ry: (c.ry + spread).max(0.0),
                // Issue 394 — shadow spread runs on resolved pt radii.
                ..CornerRadius::default()
            }
        }
    };
    BorderRadii {
        top_left: bump(r.top_left),
        top_right: bump(r.top_right),
        bottom_right: bump(r.bottom_right),
        bottom_left: bump(r.bottom_left),
    }
}

// The block crate only uses `Rect` indirectly via `LayoutTree`; the
// alias keeps the original docs aligned with this module's surface.
#[allow(dead_code)]
type _Rect = Rect;
