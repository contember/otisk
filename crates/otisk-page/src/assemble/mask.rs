//! Issue 234 (M2) — mask layer geometry (CSS Masking 1 §4.4 / §4.6 /
//! §4.7 / §4.8 / §4.9).
//!
//! The sibling of the `background` geometry helpers in [`super::clip`],
//! and deliberately a *thin* one. CSS Masking 1 defines `mask-position`,
//! `mask-size` and `mask-repeat` as the same productions as their
//! `background` counterparts, and `mask-origin` / `mask-clip` as the
//! `background` boxes plus three SVG-only keywords and `no-clip`. So the
//! shared part delegates — [`super::clip::resolve_layer_tile_geometry`],
//! [`super::clip::background_origin_rect`],
//! [`super::clip::background_image_clip_rect`] — and only the two
//! genuinely mask-only cases (`margin-box`, `no-clip`) have code of
//! their own here.
//!
//! The three SVG-only `<geometry-box>` keywords never reach this module:
//! `otisk_style`'s used-value tier already collapses `fill-box` →
//! `content-box` and `stroke-box` / `view-box` → `border-box` per CSS
//! Masking 1 §4.6 / §4.7 (see
//! [`otisk_style::computed::style::MaskBox`]). One decision, made once,
//! documented where the enum lives.
//!
//! Issue 234 (M3) is the first consumer: [`resolve_soft_mask`] below
//! composes the three helpers into the descriptor both backends paint
//! from (`otisk_layout::fragment::SoftMask`). The geometry stayed a thin
//! delegation to the `background` functions precisely so this step is an
//! assembly job rather than a second implementation of `mask-position`.

use super::clip::{
    background_image_clip_rect, background_origin_rect, resolve_layer_tile_geometry,
};
use super::BackgroundTile;
use crate::gradient_geom::{gradient_line_endpoints, gradient_radial_extent};
use otisk_image::{coverage_of, GrayPlane, MaskCoverage};
use otisk_layout::fragment::MaskCoverageSource;
use otisk_style::computed::style::{Edges, Gradient, MaskBox, MaskClip, MaskLayer};
use resvg::tiny_skia;
use resvg::usvg;
use std::sync::Arc;

/// The mask **positioning area** for one layer — `mask-origin`
/// (CSS Masking 1 §4.6), in the same coordinate space
/// [`super::clip::background_origin_rect`] uses.
///
/// `margin`, like `padding`, must be the box's **used** edges
/// (`LayoutTree::used_margin` / `used_padding`), so a percentage margin
/// widens the `margin-box` positioning area by its resolved value.
///
/// A negative used margin shrinks the area; the result is clamped
/// non-negative on both axes exactly as the padding-inset boxes are.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mask_origin_rect(
    origin: MaskBox,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: Edges,
    margin: Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    match origin.as_background_origin() {
        // `border-box` / `padding-box` / `content-box`, and the used
        // values of `stroke-box` / `view-box` / `fill-box` — the
        // background machinery already computes every one of them.
        Some(background_origin) => {
            background_origin_rect(background_origin, style, padding, box_x, box_y, w, h)
        }
        // `margin-box` — the one box `background-origin` cannot name.
        None => margin_box_rect(margin, box_x, box_y, w, h),
    }
}

/// The mask **painting area** for one layer — `mask-clip`
/// (CSS Masking 1 §4.7).
///
/// `None` means `mask-clip: no-clip`: the mask is not clipped to any box
/// at all, so there is no rectangle to return. This is the pure §4.7
/// resolver — callers that need a concrete painting area go through
/// [`mask_painting_area`], which substitutes the page for `no-clip`
/// (Issue 234 M6). Every other value returns a rectangle in the same
/// space [`super::clip::background_image_clip_rect`] uses.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mask_image_clip_rect(
    clip: MaskClip,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: Edges,
    margin: Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
) -> Option<(f32, f32, f32, f32)> {
    match clip {
        MaskClip::NoClip => None,
        MaskClip::Box(MaskBox::MarginBox) => Some(margin_box_rect(margin, box_x, box_y, w, h)),
        MaskClip::Box(other) => {
            let background_clip = other
                .as_background_clip()
                .expect("only MaskBox::MarginBox has no background-clip counterpart");
            Some(background_image_clip_rect(
                background_clip,
                style,
                padding,
                box_x,
                box_y,
                w,
                h,
            ))
        }
    }
}

/// Issue 234 (M6) — the **concrete** painting area both backends bound
/// the mask with: [`mask_image_clip_rect`] for every box keyword, and the
/// page box for `mask-clip: no-clip`.
///
/// `no-clip` (CSS Masking 1 §4.7) means the mask is clipped to nothing at
/// all, so there is no CSS box to hand a backend. The page is the
/// smallest rectangle that is *observably* the same as unbounded: the
/// mask only ever multiplies paint, nothing paints off the page, and the
/// mask group is emitted in page user space, so widening the bound past
/// the page edge could not change one output sample. Naming the page
/// here rather than leaving `None` to travel is what keeps the PDF
/// `/BBox`, the PDF group's clip rect and the preview's blit bound the
/// **same** rectangle — the three would otherwise each need their own
/// `no-clip` special case, which is exactly how a backend pair drifts.
///
/// Two consequences worth stating, because both are load-bearing:
///
/// * The bound is what [`enumerate_tiles`] walks, so under `no-clip` a
///   `mask-repeat: repeat` lattice is finite (page-sized) instead of
///   infinite, and [`MAX_MASK_TILES`] still caps it. Print and preview
///   read the one truncated list, so they cannot disagree about where
///   tiling stopped.
/// * The area stays non-degenerate even when every tile falls outside
///   it. That matters: a resolved-but-empty tile list is a mask with
///   **zero** coverage, and CSS hides the element for it. Deriving the
///   bound from the tiles instead would collapse that case to "no mask"
///   and paint the artwork the author asked to cut away.
///
/// `(page_w, page_h)` is the trim page in the same page-relative,
/// y-down point space as `(box_x, box_y, w, h)` — margins included,
/// because the mask's rects are page-absolute, not content-box-relative.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mask_painting_area(
    clip: MaskClip,
    style: &otisk_style::computed::style::ComputedStyle,
    padding: Edges,
    margin: Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
    page_w: f32,
    page_h: f32,
) -> (f32, f32, f32, f32) {
    mask_image_clip_rect(clip, style, padding, margin, box_x, box_y, w, h)
        .unwrap_or((0.0, 0.0, page_w, page_h))
}

/// The margin box of a border box at `(box_x, box_y, w, h)`.
///
/// Mask-only: `background-origin` / `background-clip` have no
/// `margin-box` keyword, so there is no background function to delegate
/// to. Kept next to its callers rather than pushed into `clip.rs`, so
/// the background helpers keep exactly the keyword set their properties
/// accept.
fn margin_box_rect(margin: Edges, box_x: f32, box_y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
    (
        box_x - margin.left,
        box_y - margin.top,
        (w + margin.left + margin.right).max(0.0),
        (h + margin.top + margin.bottom).max(0.0),
    )
}

/// Resolve one mask layer's tile geometry against its positioning area.
///
/// Returns `(tile_x, tile_y, tile_w, tile_h, tile_mode)` — the identical
/// tuple [`super::clip::resolve_background_geometry`] returns, from the
/// identical function, because `mask-position` / `mask-size` /
/// `mask-repeat` *are* the background productions (CSS Masking 1 §4.4,
/// §4.8, §4.9). `otisk_page::tests::issue234_m2_mask_geometry_agrees_
/// with_background_geometry` is what stops the two drifting.
///
/// `(box_x, box_y, box_w, box_h)` is the positioning area from
/// [`mask_origin_rect`], **not** the border box — the same contract the
/// background call site honours.
pub(crate) fn resolve_mask_geometry(
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    intrinsic_w: f32,
    intrinsic_h: f32,
    layer: &MaskLayer,
) -> (f32, f32, f32, f32, BackgroundTile) {
    resolve_layer_tile_geometry(
        box_x,
        box_y,
        box_w,
        box_h,
        intrinsic_w,
        intrinsic_h,
        layer.size,
        layer.position,
        layer.repeat,
    )
}

/// The largest number of tiles one mask layer may place.
///
/// A `mask-repeat: repeat` lattice is bounded by the painting area, so the
/// count is finite for any real document — but `mask-size` is
/// author-controlled and a 0.01 pt tile across an A4 page is 8 million
/// cells. The cap is the same defensive shape (and the same value) the
/// raster preview already uses for background tiling
/// (`raster::paint_image`), so print and preview degrade at the same point
/// rather than one silently outrunning the other. Over the cap the mask
/// simply stops tiling; the uncovered remainder has coverage zero, which
/// hides content rather than revealing it — the safe direction for a mask.
pub(crate) const MAX_MASK_TILES: usize = 4096;

/// Issue 234 (M3, widened by M7) — resolve one element's CSS mask into
/// the descriptor the PDF soft-mask emitter and the raster preview both
/// paint from.
///
/// Returns `None` — meaning "this element is not masked, paint it plainly"
/// — when the style declares no mask stack this issue paints
/// ([`otisk_style::computed::style::Mask::painted_layers`]), when any
/// layer's source never resolved (its fetch or decode failed and `W0011
/// ImageLoadFailed` has already said so, or a `url(#m)` names no `<mask>`
/// in this document — CSS Masking 1 leaves that element unmasked), or
/// when any layer's resolved painting area is degenerate. All three are
/// all-or-nothing across the stack for the same reason `painted_layers`
/// is: a stack with one layer silently dropped composites to different
/// coverage, and the direction it fails in is *revealing* artwork the
/// author cut away.
///
/// The returned stack is **bottom-up** — `SoftMask`'s own fields are the
/// bottom-most layer and `above` runs upward — because CSS Masking 1
/// §4.5 composites each layer against the accumulation of the layers
/// below it. `Mask::layers` is stored top-first (author order, §3.10), so
/// this is the one place the two orders meet, and it meets them with a
/// single `.rev()`.
///
/// `(box_x, box_y, w, h)` is the element's **border box** in page-relative
/// engine coordinates (y-down, points) — the same rect the background
/// layer call sites pass. `padding` / `margin` must be the box's *used*
/// edges (`LayoutTree::used_padding` / `used_margin`), because a
/// percentage margin widens a `mask-origin: margin-box` positioning area
/// by its resolved value. `(page_w, page_h)` is the trim page in that
/// same space; it is what `mask-clip: no-clip` resolves its painting area
/// to (Issue 234 M6 — see [`mask_painting_area`]).
///
/// `mask-origin` and `mask-clip` stay **independent** here, exactly as
/// CSS Masking 1 §4.6 / §4.7 define them: the origin box is the
/// positioning area the tile lattice is laid out against, the clip box is
/// the painting area the lattice is bounded by, and the two are read from
/// separate declarations into separate rectangles. `mask-origin:
/// content-box; mask-clip: no-clip` positions a tile at the content box
/// and paints it wherever it falls; `mask-origin: border-box; mask-clip:
/// content-box` positions at the border box and paints only inside the
/// content box.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_soft_mask(
    style: &otisk_style::computed::style::ComputedStyle,
    arena: &otisk_box_tree::tree::BoxArena,
    padding: Edges,
    margin: Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
    page_w: f32,
    page_h: f32,
) -> Option<otisk_layout::fragment::SoftMask> {
    use otisk_layout::fragment::{SoftMask, SoftMaskLayer};

    let declared = style.mask.painted_layers()?;
    // Author order is top-first; compositing order is bottom-up.
    let mut resolved: Vec<SoftMaskLayer> = Vec::with_capacity(declared.len());
    for layer in declared.iter().rev() {
        resolved.push(resolve_one_layer(
            layer, style, arena, padding, margin, box_x, box_y, w, h, page_w, page_h,
        )?);
    }
    let mut stack = resolved.into_iter();
    let base = stack.next()?;
    Some(SoftMask {
        source: base.source,
        coverage: base.coverage,
        composite: base.composite,
        clip_x: base.clip_x,
        clip_y: base.clip_y,
        clip_w: base.clip_w,
        clip_h: base.clip_h,
        tiles: base.tiles,
        above: stack.collect(),
    })
}

/// Resolve one layer of a stack — geometry, painting area, coverage
/// channel and operator.
///
/// `None` when the source did not resolve (it never reached the image
/// registry, or a `url(#m)` names no `<mask>` in this document) or the
/// painting area is degenerate; the caller turns either into "not
/// masked".
///
/// `(page_w, page_h)` is the trim page, forwarded unchanged from
/// [`resolve_soft_mask`]: `mask-clip: no-clip` resolves *this layer's*
/// painting area to the page (Issue 234 M6), and `mask-clip` is cycled
/// per layer (§3.10), so the page rect is a per-layer input rather than a
/// stack-level one.
///
/// Issue 234 (M5) — every question about the *source* is asked of one
/// [`ResolvedMaskSource`], and it is asked **per layer**. That is what
/// lets a stack mix the kinds: a gradient layer composited over a raster
/// one resolves each on its own terms and hands the fold two planes of
/// coverage bytes, with no stack-level "are these all rasters?" test
/// anywhere.
#[allow(clippy::too_many_arguments)]
fn resolve_one_layer(
    layer: &MaskLayer,
    style: &otisk_style::computed::style::ComputedStyle,
    arena: &otisk_box_tree::tree::BoxArena,
    padding: Edges,
    margin: Edges,
    box_x: f32,
    box_y: f32,
    w: f32,
    h: f32,
    page_w: f32,
    page_h: f32,
) -> Option<otisk_layout::fragment::SoftMaskLayer> {
    let resolved = ResolvedMaskSource::of(layer, arena)?;
    let coverage = layer_coverage(layer, resolved.svg_mask_type())?;
    let (clip_x, clip_y, clip_w, clip_h) = mask_painting_area(
        layer.clip, style, padding, margin, box_x, box_y, w, h, page_w, page_h,
    );
    // A degenerate *painting area* is the one geometry failure that means
    // "not masked": there is no box to mask against, so both backends fall
    // back to painting the element plainly rather than disagreeing about
    // an empty rect. Everything else — a zero-sized tile, a tile the
    // painting area never reaches — is a mask that legitimately resolves
    // to **no coverage**, and CSS hides the element for it. That
    // distinction is why `tiles` may be empty and the mask still returned:
    // failing that case open would paint the artwork the author asked to
    // cut away, which is the failure direction this lane keeps refusing.
    if !(clip_w > 0.0 && clip_h > 0.0) {
        return None;
    }
    // An SVG `<mask>` element is not an image, and CSS Masking 1 does not
    // size it like one: `mask-size` / `mask-position` / `mask-repeat` do
    // not apply, the element's own `maskUnits` geometry does. Chrome does
    // the same. So that source kind covers the painting area exactly once
    // and skips the `background`-shaped tiling entirely; every other kind
    // goes through the tile lattice `mask-size` really does govern.
    let (tile_w, tile_h, tiles) = if resolved.covers_the_painting_area() {
        (
            clip_w,
            clip_h,
            vec![otisk_layout::fragment::MaskTile {
                x: clip_x,
                y: clip_y,
                w: clip_w,
                h: clip_h,
            }],
        )
    } else {
        let (origin_x, origin_y, origin_w, origin_h) =
            mask_origin_rect(layer.origin, style, padding, margin, box_x, box_y, w, h);
        // The source's intrinsic size in points, exactly as the background
        // layer call sites derive it — `mask-size: contain` / `cover` /
        // `auto` are the `background-size` productions and resolve against
        // the same number. A gradient has no intrinsic size at all (CSS
        // Images 3 §4.2), so its default concrete size *is* the
        // positioning area, which is what passing the area's own
        // dimensions produces.
        let (intrinsic_w, intrinsic_h) = resolved.intrinsic_pt(origin_w, origin_h);
        let (tile_x, tile_y, tile_w, tile_h, tile) = resolve_mask_geometry(
            origin_x,
            origin_y,
            origin_w,
            origin_h,
            intrinsic_w,
            intrinsic_h,
            layer,
        );
        let tiles = enumerate_tiles(
            tile_x, tile_y, tile_w, tile_h, tile, clip_x, clip_y, clip_w, clip_h,
        );
        (tile_w, tile_h, tiles)
    };
    let source = resolved.coverage_source(tile_w, tile_h, coverage)?;
    Some(otisk_layout::fragment::SoftMaskLayer {
        source,
        coverage,
        composite: layer_composite(layer),
        clip_x,
        clip_y,
        clip_w,
        clip_h,
        tiles,
    })
}

/// Issue 234 (M7) — one layer's `mask-composite` (CSS Masking 1 §4.5) in
/// the vocabulary of the shared fold [`otisk_image::composite_coverage`].
///
/// The twin of [`layer_coverage`] and a pure relabelling for the same
/// reason: `otisk-style` cannot name `otisk_image::MaskComposite` (it does
/// not depend on the image-codec tier, and should not), so the enum is
/// restated there and mapped here rather than the arithmetic being
/// written twice.
fn layer_composite(layer: &otisk_style::computed::style::MaskLayer) -> otisk_image::MaskComposite {
    use otisk_style::css::property::MaskCompositeValue;
    match layer.composite {
        MaskCompositeValue::Add => otisk_image::MaskComposite::Add,
        MaskCompositeValue::Subtract => otisk_image::MaskComposite::Subtract,
        MaskCompositeValue::Intersect => otisk_image::MaskComposite::Intersect,
        MaskCompositeValue::Exclude => otisk_image::MaskComposite::Exclude,
    }
}

/// Issue 234 (M4) — the coverage channel one mask layer reads, i.e. its
/// used `mask-mode` (CSS Masking 1 §4.3) expressed in the vocabulary of
/// the shared collapse [`otisk_image::coverage_plane`].
///
/// The **only** crossing between the two tiers, and a pure relabelling:
/// the `match-source` table itself lives once, in
/// [`otisk_style::computed::style::MaskLayer::used_mask_mode`], and the
/// arithmetic lives once, in `otisk_image::coverage_of`. `otisk-style`
/// cannot name `otisk_image::MaskCoverage` (it does not depend on the
/// image-codec tier, and should not), so the enum is restated and mapped
/// here rather than the rule being decided twice.
///
/// Issue 234 (M5) is what finally passes a real `svg_mask_type`: for a
/// `url(#m)` source it is the referenced element's own `usvg::MaskType`.
fn layer_coverage(
    layer: &otisk_style::computed::style::MaskLayer,
    svg_mask_type: Option<otisk_style::css::property::MaskTypeValue>,
) -> Option<MaskCoverage> {
    use otisk_style::computed::style::MaskModeUsed;
    Some(match layer.used_mask_mode(svg_mask_type)? {
        MaskModeUsed::Luminance => MaskCoverage::Luminance,
        MaskModeUsed::Alpha => MaskCoverage::Alpha,
    })
}

/// Issue 234 (M5) — one mask layer's `mask-image` after the registry (and,
/// for `url(#m)`, the document) has been consulted.
///
/// The four arms are the four modelled [`otisk_style::computed::style::
/// MaskSourceKind`]s; the fifth kind (`NoImage`) never reaches here because
/// `painted_layer` refuses it. Resolving them into one enum before any
/// geometry runs is what lets `resolve_soft_mask` ask each question —
/// "what `mask-type`?", "what intrinsic size?", "what coverage bytes?" —
/// exactly once, in the order CSS needs them.
enum ResolvedMaskSource<'a> {
    /// A decoded raster in the document image registry. The only arm that
    /// keeps M3's descriptor-not-a-plane contract: both backends collapse
    /// it themselves through `otisk_image::coverage_plane`, so a
    /// full-resolution buffer never rides on the page.
    Raster {
        /// The registry entry both backends collapse.
        idx: otisk_box_tree::tree::ImageId,
        /// Intrinsic width in points — the decoded source's own pixel
        /// width, which is what `mask-size: auto` resolves to.
        intrinsic_w: f32,
        /// Intrinsic height in points.
        intrinsic_h: f32,
    },
    /// An SVG file used as an image (`mask-image: url(shape.svg)`).
    SvgImage(&'a usvg::Tree),
    /// A same-document `url(#m)` naming an SVG `<mask>` element, together
    /// with the carrier whose viewport it is measured in.
    SvgMaskElement {
        /// The resolved `<mask>` element — `kind()` is the `mask-type`
        /// `mask-mode: match-source` asks for.
        mask: &'a usvg::Mask,
        /// The carrier tree, whose `size()` is the user-space viewport the
        /// mask's children are rasterised over.
        carrier: &'a usvg::Tree,
    },
    /// A CSS gradient (`mask-image: linear-gradient(…)`).
    Gradient(&'a Gradient),
}

impl<'a> ResolvedMaskSource<'a> {
    /// Look this layer's source up, or `None` when it did not resolve.
    ///
    /// `None` is always "leave the element unmasked", never "hide it": a
    /// mask asset that failed to fetch already spoke through
    /// `W0011 ImageLoadFailed`, and an unresolvable `url(#m)` is not an
    /// error at all (CSS Masking 1 — an invalid mask reference means the
    /// element is not masked).
    fn of(
        layer: &'a otisk_style::computed::style::MaskLayer,
        arena: &'a otisk_box_tree::tree::BoxArena,
    ) -> Option<Self> {
        if let Some(gradient) = layer.source.gradient() {
            return Some(Self::Gradient(gradient));
        }
        if let Some(fragment) = layer.source.fragment_id() {
            // `url(#m)`: the box-tree registered a carrier re-serialised
            // with a synthetic reference to the mask, precisely so usvg
            // kept it (`register_mask_element_sources`).
            let image_idx = arena.mask_element_image_by_id.get(fragment).copied()?;
            let decoded = &arena.images.get(image_idx.idx())?.decoded;
            let otisk_image::DecodedImage::Svg(doc) = decoded else {
                return None;
            };
            let mask = doc.tree.masks().iter().find(|m| m.id() == fragment)?;
            return Some(Self::SvgMaskElement {
                mask,
                carrier: &doc.tree,
            });
        }
        let url = layer.source.asset_url()?;
        let image_idx = arena.image_index_by_url.get(url).copied()?;
        let decoded = &arena.images.get(image_idx.idx())?.decoded;
        Some(match decoded {
            otisk_image::DecodedImage::Svg(doc) => Self::SvgImage(&doc.tree),
            // GH #79 — a placed PDF page cannot be a mask source. A mask
            // needs a *coverage plane*, and building one out of a PDF page
            // needs a PDF rasteriser, which this engine has on no backend.
            // Falling into the `Raster` arm below would silently mask the
            // element with a plane `otisk_image::coverage_plane` returns
            // `None` for; refusing the source means CSS Masking 1's
            // "an invalid mask reference leaves the element unmasked"
            // applies, which is what the author sees in every browser.
            otisk_image::DecodedImage::Pdf(_) => return None,
            _ => Self::Raster {
                idx: image_idx,
                intrinsic_w: otisk_layout::px_to_pt(decoded.width() as f32),
                intrinsic_h: otisk_layout::px_to_pt(decoded.height() as f32),
            },
        })
    }

    /// The referenced SVG `<mask>` element's `mask-type`, mapped onto the
    /// CSS keyword `mask-mode: match-source` resolves against.
    ///
    /// This is the whole of the M4 row M4 could not fill: `usvg` has
    /// already applied SVG's own `mask-type` / `style="mask-type:…"`
    /// cascade on its side of the fence, so the engine reads the resolved
    /// answer rather than re-parsing the attribute.
    fn svg_mask_type(&self) -> Option<otisk_style::css::property::MaskTypeValue> {
        use otisk_style::css::property::MaskTypeValue;
        match self {
            Self::SvgMaskElement { mask, .. } => Some(match mask.kind() {
                usvg::MaskType::Luminance => MaskTypeValue::Luminance,
                usvg::MaskType::Alpha => MaskTypeValue::Alpha,
            }),
            _ => None,
        }
    }

    /// Does this source ignore `mask-size` / `mask-position` /
    /// `mask-repeat` and simply cover the painting area?
    ///
    /// True only for an SVG `<mask>` element. It is not an *image*: CSS
    /// Masking 1 sizes it by its own `maskUnits` / `maskContentUnits`
    /// geometry, measured against the referencing element's box, so the
    /// `background`-shaped tiling productions have nothing to act on.
    /// Chrome behaves the same way, and the same file referenced as an
    /// image (`url(m.svg)`) does go through the tile lattice — the
    /// reference *form* is what decides, exactly as it does for
    /// `mask-mode: match-source` (plan §A3.2 row 6).
    fn covers_the_painting_area(&self) -> bool {
        matches!(self, Self::SvgMaskElement { .. })
    }

    /// The source's intrinsic size in points, or the positioning area's
    /// own dimensions for a source that has none.
    fn intrinsic_pt(&self, area_w: f32, area_h: f32) -> (f32, f32) {
        match self {
            // A gradient has no intrinsic dimensions and no intrinsic
            // aspect ratio (CSS Images 3 §4.2), so its default concrete
            // size is the positioning area — which `resolve_layer_tile_
            // geometry` produces when handed exactly those numbers, for
            // `auto` / `cover` / `contain` alike.
            Self::Gradient(_) => (area_w, area_h),
            Self::SvgImage(tree) | Self::SvgMaskElement { carrier: tree, .. } => (
                otisk_layout::px_to_pt(tree.size().width()),
                otisk_layout::px_to_pt(tree.size().height()),
            ),
            Self::Raster {
                intrinsic_w,
                intrinsic_h,
                ..
            } => (*intrinsic_w, *intrinsic_h),
        }
    }

    /// Where the backends get this mask's coverage samples.
    ///
    /// A raster stays a registry index (M3's contract). Everything else is
    /// collapsed **here, once**, through `otisk_image::coverage_of`, and
    /// both backends read the identical bytes — see
    /// [`otisk_layout::fragment::MaskCoverageSource`] for why running the
    /// gradient evaluator or the SVG renderer twice would be a defect
    /// rather than a duplication.
    fn coverage_source(
        &self,
        tile_w: f32,
        tile_h: f32,
        coverage: MaskCoverage,
    ) -> Option<MaskCoverageSource> {
        if let Self::Raster { idx, .. } = self {
            return Some(MaskCoverageSource::Image(*idx));
        }
        // A degenerate tile places no tiles at all, so the plane is never
        // sampled; one fully-transparent pixel keeps the descriptor total
        // without allocating for a mask that paints nothing.
        let Some((px_w, px_h)) = mask_plane_px(tile_w, tile_h) else {
            return Some(MaskCoverageSource::Plane(Arc::new(GrayPlane {
                width: 1,
                height: 1,
                bytes: vec![0],
            })));
        };
        let plane = match self {
            Self::Raster { .. } => unreachable!("handled above"),
            Self::Gradient(g) => gradient_coverage_plane(g, tile_w, tile_h, px_w, px_h, coverage),
            Self::SvgImage(tree) => svg_tree_coverage_plane(tree, px_w, px_h, coverage),
            Self::SvgMaskElement { mask, carrier } => {
                svg_mask_coverage_plane(mask, carrier, px_w, px_h, coverage, 0)
            }
        }?;
        Some(MaskCoverageSource::Plane(Arc::new(plane)))
    }
}

/// Issue 234 (M5) — sample density for a mask source that has no pixels of
/// its own: a CSS gradient, or an SVG that has to be rendered before it
/// can be read.
///
/// **300 dpi, and 300 is paired with [`MASK_PLANE_MAX_DIM`]** — masking
/// plan §A2. The pair is the point and neither number may move alone:
/// at 300 dpi the 4096 px cap corresponds to 983 pt / 347 mm, so a
/// full-bleed A4 mask (595 × 842 pt ⇒ 2480 × 3509 px) fits inside it,
/// while 600 dpi would put every full-page mask over the cap and cost a
/// 34.8 MB transient allocation to avoid it. Sharpness alone would not
/// have decided between them: §A2.3 measured 300 dpi at the threshold of
/// visibility at reading distance and 600 dpi below it, but §A2.4's
/// dimension-cap argument is the stronger one.
///
/// A raster source is *not* subject to this: it keeps its own native
/// resolution, which is not a density choice at all (plan §A7).
pub(crate) const MASK_PLANE_DPI: f32 = 300.0;

/// The dimension cap that goes with [`MASK_PLANE_DPI`] — see there. Over
/// it the plane scales down uniformly rather than degrading to nothing:
/// a coarser mask still cuts roughly the right shape, where no mask at
/// all would print the artwork the author asked to remove.
pub(crate) const MASK_PLANE_MAX_DIM: u32 = 4096;

/// The coverage plane's pixel dimensions for a tile `tile_w × tile_h`
/// points, at [`MASK_PLANE_DPI`], capped uniformly at
/// [`MASK_PLANE_MAX_DIM`].
///
/// `None` for a degenerate or non-finite tile — the caller then knows no
/// tile will be placed.
pub(crate) fn mask_plane_px(tile_w: f32, tile_h: f32) -> Option<(u32, u32)> {
    if !(tile_w.is_finite() && tile_h.is_finite()) || tile_w <= 0.0 || tile_h <= 0.0 {
        return None;
    }
    let per_pt = MASK_PLANE_DPI / 72.0;
    let raw_w = (tile_w * per_pt).ceil().max(1.0);
    let raw_h = (tile_h * per_pt).ceil().max(1.0);
    // Uniform, so an over-cap plane keeps the tile's aspect ratio instead
    // of squashing the artwork on one axis.
    let cap = MASK_PLANE_MAX_DIM as f32;
    let shrink = (raw_w / cap).max(raw_h / cap).max(1.0);
    let w = ((raw_w / shrink).round() as u32).clamp(1, MASK_PLANE_MAX_DIM);
    let h = ((raw_h / shrink).round() as u32).clamp(1, MASK_PLANE_MAX_DIM);
    Some((w, h))
}

/// Issue 234 (M5) — evaluate a CSS gradient straight into a coverage
/// plane.
///
/// ## Why the plane, and not a `/DeviceGray` shading
///
/// The plan's §9 M5 proposed painting an axial / radial shading inside the
/// mask group. Its own addendum is what argues against it:
///
/// * `mask-mode: match-source` on a gradient resolves to **alpha**
///   (measured against Chrome, §A3), and a PDF shading has no alpha — the
///   ramp would have to be re-expressed as gray stop values anyway, so the
///   "vector" route is not the source's own colours either way.
/// * The preview has no sweep shader, so a `conic-gradient()` mask painted
///   as PDF's `/ShadingType 1` and approximated as a radial ramp in the
///   preview (the documented reduction at `raster::paint_gradient`) would
///   give the two backends visibly different masks. Collapsing once here
///   makes all three gradient kinds byte-identical across backends —
///   strictly better than the background gradient path manages.
/// * §A1.4 / §A5's rule is that the coverage collapse lives in **one**
///   function in engine code. A shading puts the interpolation in the RIP
///   and the preview's own gradient shader on the other side of the fence,
///   which is the two-implementations hazard that rule exists to close.
///
/// The cost the plan worried about does not apply here. §A2's error
/// analysis is about hard silhouettes, whose edge is wrong at nearly full
/// contrast wherever it is wrong; a gradient is band-limited, and §A2.4
/// measured a 300 dpi gradient plane compressing to 3.3 KB.
///
/// ## Why interpolating coverage linearly is exact
///
/// CSS interpolates gradient stops **premultiplied**. Write a stop as
/// `(R', G', B', a)` with `R' = r·a`: both `R'…B'` and `a` are then linear
/// in the ramp parameter `t`. Coverage is
///
/// * `alpha` mode: `a` — linear in `t`;
/// * `luminance` mode: `luma(r,g,b)·a = luma(R',G',B')`, because `luma` is
///   itself linear — also linear in `t`.
///
/// So a linear ramp between two stops' *coverage values* is not an
/// approximation of the premultiplied interpolation; it is the same
/// number. That is why the LUT below interpolates collapsed bytes rather
/// than colours.
fn gradient_coverage_plane(
    gradient: &Gradient,
    tile_w: f32,
    tile_h: f32,
    px_w: u32,
    px_h: u32,
    coverage: MaskCoverage,
) -> Option<GrayPlane> {
    let ramp = GradientRamp::of(gradient, coverage)?;
    let repeating = match gradient {
        Gradient::Linear { repeating, .. }
        | Gradient::Radial { repeating, .. }
        | Gradient::Conic { repeating, .. } => *repeating,
    };
    // Geometry in the tile's own point space, shared with the preview's
    // background gradients (`crate::gradient_geom`) so a mask and a
    // background of the same declaration run the same gradient line.
    let param: Box<dyn Fn(f32, f32) -> f32> = match gradient {
        Gradient::Linear { angle, .. } => {
            let ((x0, y0), (x1, y1)) = gradient_line_endpoints(*angle, 0.0, 0.0, tile_w, tile_h);
            let (dx, dy) = (x1 - x0, y1 - y0);
            let len_sq = dx.mul_add(dx, dy * dy);
            if len_sq <= f32::EPSILON {
                return None;
            }
            Box::new(move |x, y| ((x - x0) * dx + (y - y0) * dy) / len_sq)
        }
        Gradient::Radial { shape, center, .. } => {
            let (cx, cy, rx, ry) =
                gradient_radial_extent(*shape, *center, 0.0, 0.0, tile_w, tile_h);
            Box::new(move |x, y| {
                let nx = (x - cx) / rx;
                let ny = (y - cy) / ry;
                nx.mul_add(nx, ny * ny).sqrt()
            })
        }
        Gradient::Conic {
            from_angle, center, ..
        } => {
            // The conic is evaluated exactly here — `atan2` costs nothing
            // at plane resolution — which is why a conic mask agrees
            // between the backends even though a conic *background*
            // preview is a documented approximation.
            let (cx, cy, _, _) = gradient_radial_extent(
                otisk_style::computed::style::RadialShape::Extent {
                    circular: true,
                    keyword: otisk_style::computed::style::RadialExtent::FarthestCorner,
                },
                *center,
                0.0,
                0.0,
                tile_w,
                tile_h,
            );
            let from = *from_angle;
            Box::new(move |x, y| {
                // CSS Images 4 §3.3: angle 0 points up, sweep clockwise.
                // Engine space is y-down, so "up" is -y.
                let turn = (x - cx).atan2(cy - y) - from;
                // Wrapped unconditionally: a sweep is periodic by
                // definition, so the parameter of a *non*-repeating conic
                // still has to come back round rather than clamp at the
                // seam (which would flatten the last quadrant to the
                // first stop's colour).
                (turn / std::f32::consts::TAU).rem_euclid(1.0)
            })
        }
    };
    let n = (px_w as usize).checked_mul(px_h as usize)?;
    let mut bytes = Vec::with_capacity(n);
    // The `as u16` hops below are exact: every plane dimension has been
    // through `mask_plane_px`, which caps at `MASK_PLANE_MAX_DIM` (4096).
    for row in 0..px_h {
        // Pixel centres, in the tile's point space.
        let y = (f32::from(row as u16) + 0.5) / px_h as f32 * tile_h;
        for col in 0..px_w {
            let x = (f32::from(col as u16) + 0.5) / px_w as f32 * tile_w;
            bytes.push(ramp.at(param(x, y), repeating));
        }
    }
    Some(GrayPlane {
        width: px_w,
        height: px_h,
        bytes,
    })
}

/// A gradient's stop list collapsed to coverage, ready to sample.
///
/// Positions are clamped to `[0, 1]` and made non-decreasing, so a
/// malformed or out-of-order stop list degrades to a monotone ramp instead
/// of producing negative-width segments.
struct GradientRamp {
    stops: Vec<(f32, u8)>,
}

impl GradientRamp {
    fn of(gradient: &Gradient, coverage: MaskCoverage) -> Option<Self> {
        use otisk_color::convert::{collapse_to_rgb, IccProfileRegistry};
        let declared = match gradient {
            Gradient::Linear { stops, .. }
            | Gradient::Radial { stops, .. }
            | Gradient::Conic { stops, .. } => stops,
        };
        if declared.is_empty() {
            return None;
        }
        // A mask's stops are overwhelmingly `transparent` / `black` /
        // `white`, none of which consult a profile. A `device-cmyk()` stop
        // collapses through the registry's own default here rather than
        // the document's `@color-profile` set — the mask plane is built
        // before the ICC registry reaches this tier, and both backends
        // read this one plane, so the two can still never disagree.
        let registry = IccProfileRegistry::default();
        let mut stops: Vec<(f32, u8)> = Vec::with_capacity(declared.len());
        let mut high = 0.0_f32;
        for (i, stop) in declared.iter().enumerate() {
            let rgb = collapse_to_rgb(&stop.color, &registry);
            let a = stop.color.alpha_u8();
            let value = coverage_of(rgb.r, rgb.g, rgb.b, a, coverage);
            let declared_pos = stop.position.unwrap_or_else(|| {
                // The compute pass fills omitted positions in; the even
                // spread is only a defensive fallback.
                if declared.len() > 1 {
                    i as f32 / (declared.len() - 1) as f32
                } else {
                    0.0
                }
            });
            let pos = declared_pos.clamp(0.0, 1.0).max(high);
            high = pos;
            stops.push((pos, value));
        }
        Some(Self { stops })
    }

    /// Coverage at ramp parameter `t`.
    fn at(&self, t: f32, repeating: bool) -> u8 {
        let t = if !t.is_finite() {
            0.0
        } else if repeating {
            // Matches the preview's `SpreadMode::Repeat` on the same stop
            // list: the cycle is the unit interval, not the stop range.
            t.rem_euclid(1.0)
        } else {
            t.clamp(0.0, 1.0)
        };
        let first = self.stops.first().copied().unwrap_or((0.0, 0));
        let last = self.stops.last().copied().unwrap_or((1.0, 0));
        if t <= first.0 {
            return first.1;
        }
        if t >= last.0 {
            return last.1;
        }
        for pair in self.stops.windows(2) {
            let (p0, v0) = pair[0];
            let (p1, v1) = pair[1];
            if t <= p1 {
                if p1 - p0 <= f32::EPSILON {
                    // A hard stop (two stops at one position) — the later
                    // colour wins, as it does in every renderer.
                    return v1;
                }
                let f = (t - p0) / (p1 - p0);
                // Linear in the *collapsed* value: exact under CSS's
                // premultiplied interpolation, see
                // `gradient_coverage_plane`.
                return f32::from(v0)
                    .mul_add(1.0 - f, f32::from(v1) * f)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
        last.1
    }
}

/// Issue 234 (M5) — rasterise an SVG carrier used as a mask *image* into a
/// coverage plane.
///
/// The tree is stretched from its usvg render viewport (`tree.size()`) onto
/// the plane, which is the same mapping `raster::render_svg_to_rgba` and
/// the PDF Form XObject's `cm` apply to an SVG `<img>` — a mask and a
/// picture of the same file therefore land in the same place.
fn svg_tree_coverage_plane(
    tree: &usvg::Tree,
    px_w: u32,
    px_h: u32,
    coverage: MaskCoverage,
) -> Option<GrayPlane> {
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(px_w, px_h)?;
    let transform =
        tiny_skia::Transform::from_scale(px_w as f32 / size.width(), px_h as f32 / size.height());
    resvg::render(tree, transform, &mut pixmap.as_mut());
    Some(collapse_pixmap(&pixmap, coverage))
}

/// How deep a chain of `<mask mask="url(#other)">` the resolver will
/// follow before giving up. SVG allows the chain; nothing sane authors
/// more than one link, and the bound is what keeps a pathological document
/// from recursing.
const MAX_SVG_MASK_NESTING: u32 = 4;

/// Issue 234 (M5) — rasterise the children of an SVG `<mask>` element into
/// a coverage plane.
///
/// The children are painted over the **carrier's viewport** and then
/// clipped to the mask's own resolved rectangle, so a `url(#m)` mask has
/// the same intrinsic box as the same file used as an image and the
/// standard `mask-size` / `mask-position` machinery places it. That is a
/// deliberate simplification of SVG's `maskUnits` model, which measures
/// `objectBoundingBox` against the *referencing* element — here, the
/// carrier's own viewport (the box-tree's synthetic reference is written
/// at `width="100%" height="100%"` precisely so the two coincide).
/// Documented in `docs/api-reference.md`.
///
/// A nested `mask` on the `<mask>` element is composited by multiplying
/// the two coverage planes, which is what SVG's own model does and what
/// the preview does for a mask inside a mask.
fn svg_mask_coverage_plane(
    mask: &usvg::Mask,
    carrier: &usvg::Tree,
    px_w: u32,
    px_h: u32,
    coverage: MaskCoverage,
    depth: u32,
) -> Option<GrayPlane> {
    let size = carrier.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let sx = px_w as f32 / size.width();
    let sy = px_h as f32 / size.height();
    let mut pixmap = tiny_skia::Pixmap::new(px_w, px_h)?;
    let node = usvg::Node::Group(Box::new(mask.root().clone()));
    // `resvg::render_node` re-origins the node on its own bounding box, so
    // the transform handed in has to cancel that translation to keep the
    // children in the carrier's user space (where the mask rectangle and
    // the viewport are both measured).
    if let Some(bbox) = node.abs_layer_bounding_box() {
        let transform = tiny_skia::Transform::from_scale(sx, sy).pre_translate(bbox.x(), bbox.y());
        resvg::render_node(&node, transform, &mut pixmap.as_mut());
    }
    let mut plane = collapse_pixmap(&pixmap, coverage);
    // Everything outside the mask's rectangle is masked out — SVG clips a
    // `<mask>`'s content to it, and the same rule is what makes `/BC [0]`
    // the right backdrop on the PDF side.
    clip_plane_to_rect(&mut plane, mask.rect(), sx, sy);
    if let Some(nested) = mask.mask() {
        if depth < MAX_SVG_MASK_NESTING {
            let nested_coverage = match nested.kind() {
                usvg::MaskType::Luminance => MaskCoverage::Luminance,
                usvg::MaskType::Alpha => MaskCoverage::Alpha,
            };
            if let Some(outer) =
                svg_mask_coverage_plane(nested, carrier, px_w, px_h, nested_coverage, depth + 1)
            {
                multiply_planes(&mut plane, &outer);
            }
        }
    }
    Some(plane)
}

/// Collapse a rendered premultiplied pixmap into coverage bytes through
/// the one shared [`otisk_image::coverage_of`].
///
/// This is the whole reason an SVG mask is rasterised rather than spliced
/// into the luminosity group as a Form XObject: splicing would hand the
/// luminance formula to the RIP (which cannot read alpha at all, and
/// `mask-mode: match-source` on an SVG image resolves to **alpha**), and
/// the preview would answer with tiny-skia's. One function, both backends,
/// masking plan §A1.4 / §A5.
fn collapse_pixmap(pixmap: &tiny_skia::Pixmap, coverage: MaskCoverage) -> GrayPlane {
    let mut bytes = Vec::with_capacity(pixmap.width() as usize * pixmap.height() as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        bytes.push(coverage_of(
            c.red(),
            c.green(),
            c.blue(),
            c.alpha(),
            coverage,
        ));
    }
    GrayPlane {
        width: pixmap.width(),
        height: pixmap.height(),
        bytes,
    }
}

/// Zero every sample outside `rect` (user-space) scaled by `sx` / `sy`
/// into the plane's grid.
fn clip_plane_to_rect(plane: &mut GrayPlane, rect: usvg::NonZeroRect, sx: f32, sy: f32) {
    let left = (rect.x() * sx).floor();
    let top = (rect.y() * sy).floor();
    let right = ((rect.x() + rect.width()) * sx).ceil();
    let bottom = ((rect.y() + rect.height()) * sy).ceil();
    for row in 0..plane.height {
        let inside_y = f32::from(row as u16) >= top && (f32::from(row as u16) + 1.0) <= bottom;
        for col in 0..plane.width {
            let inside_x = f32::from(col as u16) >= left && (f32::from(col as u16) + 1.0) <= right;
            if !(inside_x && inside_y) {
                plane.bytes[(row * plane.width + col) as usize] = 0;
            }
        }
    }
}

/// Per-sample product of two coverage planes of the same shape — the CSS
/// (and SVG) definition of one mask nested inside another, and the same
/// arithmetic the preview's `multiply_masks` applies.
fn multiply_planes(dst: &mut GrayPlane, src: &GrayPlane) {
    for (d, s) in dst.bytes.iter_mut().zip(&src.bytes) {
        *d = ((u16::from(*d) * u16::from(*s)) / 255) as u8;
    }
}

/// Expand a resolved tile rect + [`BackgroundTile`] mode into the explicit
/// placements that cover the painting area.
///
/// One list, both backends (see
/// `otisk_layout::fragment::SoftMask::tiles`). The lattice starts at the
/// resolved tile origin and walks **backwards** as well as forwards, so a
/// `mask-position: center` tile whose origin sits mid-area still covers the
/// area's left and top edges — the PDF side gets this for free from a
/// tiling pattern's infinite lattice, and an explicit list has to say it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enumerate_tiles(
    tile_x: f32,
    tile_y: f32,
    tile_w: f32,
    tile_h: f32,
    tile: BackgroundTile,
    clip_x: f32,
    clip_y: f32,
    clip_w: f32,
    clip_h: f32,
) -> Vec<otisk_layout::fragment::MaskTile> {
    use super::clip::NO_REPEAT_STEP;
    use otisk_layout::fragment::MaskTile;

    // A non-positive or non-finite step means "do not repeat on this
    // axis": `INFINITY` makes the loops below place one tile and break,
    // which is also what keeps a zero-sized tile from spinning the lattice
    // up to `MAX_MASK_TILES` without ever advancing.
    let axis_step = |step: f32| -> f32 {
        if step.is_finite() && step > 0.0 && step < NO_REPEAT_STEP {
            step
        } else {
            f32::INFINITY
        }
    };
    let (step_x, step_y) = match tile {
        BackgroundTile::NoRepeat => (f32::INFINITY, f32::INFINITY),
        BackgroundTile::Repeat => (axis_step(tile_w), axis_step(tile_h)),
        BackgroundTile::RepeatX => (axis_step(tile_w), f32::INFINITY),
        BackgroundTile::RepeatY => (f32::INFINITY, axis_step(tile_h)),
        BackgroundTile::Axes { step_x, step_y } => (axis_step(step_x), axis_step(step_y)),
    };
    // First lattice position at or before the painting area's near edge.
    let first = |origin: f32, step: f32, near: f32| -> f32 {
        if !step.is_finite() || step <= 0.0 || origin <= near {
            return origin;
        }
        origin - ((origin - near) / step).ceil() * step
    };
    let start_x = first(tile_x, step_x, clip_x);
    let start_y = first(tile_y, step_y, clip_y);
    let right = clip_x + clip_w;
    let bottom = clip_y + clip_h;
    let mut out: Vec<MaskTile> = Vec::new();
    let mut y = start_y;
    while y < bottom && out.len() < MAX_MASK_TILES {
        let mut x = start_x;
        while x < right && out.len() < MAX_MASK_TILES {
            // Skip a cell the painting area does not touch at all — a
            // `space` step can place one entirely in a gutter, and a
            // `mask-position` past the far edge places every one of them
            // outside (which leaves the list empty and the element fully
            // masked out, the correct CSS answer).
            if tile_w > 0.0 && tile_h > 0.0 && x + tile_w > clip_x && y + tile_h > clip_y {
                out.push(MaskTile {
                    x,
                    y,
                    w: tile_w,
                    h: tile_h,
                });
            }
            if !step_x.is_finite() {
                break;
            }
            x += step_x;
        }
        if !step_y.is_finite() {
            break;
        }
        y += step_y;
    }
    out
}
