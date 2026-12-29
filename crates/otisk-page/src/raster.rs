//! Issue 297 — raster preview paint backend.
//!
//! A **second** paint backend over the engine's per-page [`Fragment`]
//! display list (the first being the PDF emitter in `crate::pdf`).
//! Where the PDF emitter turns each [`Fragment`] into content-stream
//! operators, this module rasterises the same fragments to an RGBA8
//! bitmap with [`tiny_skia`] — so an in-browser preview can show the
//! reader exactly what the printer will get, **without shipping the
//! print PDF to the client**.
//!
//! Because layout (the expensive, correctness-critical work) is computed
//! **once and shared** between the two backends, the preview is
//! guaranteed to agree with print geometry; only the rasteriser (tiny-
//! skia here, pdfium / the press RIP there) differs, and the fidelity
//! bar is "same page, same layout" — not pixel-exact parity.
//!
//! ## Coordinate convention
//!
//! Fragment coordinates are **page-relative points, y-down** (origin at
//! the page's top-left; see [`crate::fragment`]). Device pixels are
//! also y-down, so the mapping is a pure scale: `device_px = point *
//! scale`, where `scale = dpi / 72`. Unlike the PDF emitter (which flips
//! to y-up), this backend does **no** y flip.
//!
//! A glyph's `y` is the line-box top; the baseline sits `ascent_pt`
//! below it (Issue 295), so a glyph's device baseline is
//! `(y + ascent_pt) * scale`.
//!
//! ## Colour
//!
//! The engine keeps an sRGB "rasteriser preview" colour alongside the
//! CMYK print colour (see [`otisk_color::collapse_to_rgb`] and
//! [`otisk_color::spot`]); this backend uses that sRGB collapse for
//! every fill so the preview is a CMYK→sRGB software proof.
//!
//! ## Feature gate
//!
//! The whole module lives behind the `raster-preview` Cargo feature so
//! the default PDF build, and crucially the `wasm_parity` byte-identity
//! baselines, are untouched unless a consumer opts into the preview.

use std::sync::Arc;

use tiny_skia::{
    BlendMode, Color as SkColor, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect as SkRect,
    Transform,
};

use crate::fragment::{BackgroundTile, Fragment};
use crate::Page;
use otisk_color::{collapse_to_rgb, IccProfileRegistry};
use otisk_image::DecodedImage;
use otisk_style::computed::style::{BorderRadii, BorderStyle, CornerRadius};
use otisk_style::css::value::{Color, Rgb};
use otisk_text::FontFace;

/// One rasterised page.
///
/// The buffer is row-major RGBA8 (`4 * width_px * height_px` bytes),
/// premultiplied-alpha-free straight RGBA suitable for direct upload
/// into an HTML5 `ImageData` / `createImageBitmap`.
#[derive(Clone, Debug)]
pub struct RasterPage {
    /// Width in device pixels.
    pub width_px: u32,
    /// Height in device pixels.
    pub height_px: u32,
    /// Straight (non-premultiplied) RGBA8 samples, row-major, top-down.
    pub rgba: Vec<u8>,
}

/// Everything the backend needs to paint one page.
///
/// Bundled into a struct rather than a long argument list so the WASM
/// shim and the unit tests share one shape.
pub struct RasterContext<'a> {
    /// The font faces, indexed by `GlyphFragment::font_handle.0`. Same
    /// ordering the PDF emitter's `fonts_used` slice uses.
    pub fonts_used: &'a [Arc<FontFace>],
    /// Decoded image registry (shared with the PDF emitter); indexed by
    /// `ImageFragment::image_idx`.
    pub images: &'a [otisk_box_tree::tree::DocumentImage],
    /// ICC profile registry used to collapse CMYK / spot colours to the
    /// sRGB preview colour.
    pub icc: &'a IccProfileRegistry,
}

/// Maximum device dimension on either axis — a defensive cap mirroring
/// the image-decode and shadow caps so a hostile `scale` cannot request
/// a multi-gigabyte allocation.
pub const MAX_RASTER_DIM: u32 = 20_000;

/// The device dimensions [`render_page`] would allocate for `page` at
/// `scale` pixels-per-point — `None` under exactly the conditions that
/// make `render_page` return `None` for the size (degenerate, or over
/// [`MAX_RASTER_DIM`] on either axis).
///
/// Issue 469 — split out so a host can apply its **own** ceiling (an area
/// budget, say: 20 000 × 20 000 clears the per-axis cap and is still 1.6 GB
/// of RGBA) *before* the buffer is allocated. `render_page` calls this
/// itself, so the checked dimensions and the allocated ones cannot drift
/// apart.
///
/// A non-finite or non-positive `scale` is normalised to `1.0`, matching
/// [`render_page`] — this must never be the surface that reports a bad
/// scale, or the two would disagree about what they render.
#[must_use]
pub fn device_extent(page: &Page, scale: f32) -> Option<(u32, u32)> {
    let scale = normalize_scale(scale);
    let width_px = (page.size.width() * scale).round() as i64;
    let height_px = (page.size.height() * scale).round() as i64;
    if width_px <= 0 || height_px <= 0 {
        return None;
    }
    let width_px = u32::try_from(width_px).ok()?;
    let height_px = u32::try_from(height_px).ok()?;
    if width_px > MAX_RASTER_DIM || height_px > MAX_RASTER_DIM {
        return None;
    }
    Some((width_px, height_px))
}

/// Clamp a caller-supplied `scale` to something the backend can paint with.
fn normalize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Map the page onto its rounded pixel viewport. A scalar requested scale can
/// leave a fractional strip of white paper at the right or bottom edge. Every
/// painter and clip must use the same per-axis mapping, including glyphs/masks.
#[derive(Clone, Copy)]
struct RasterScale {
    x: f32,
    y: f32,
}

impl RasterScale {
    fn average(self) -> f32 {
        (self.x + self.y) * 0.5
    }
}

/// What a page is painted onto before its first fragment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
    /// White paper, the print proof (the default): every pixel comes out
    /// opaque.
    #[default]
    Paper,
    /// Nothing: a pixel no fragment paints stays fully transparent, and a
    /// translucent paint keeps its alpha. Whatever the document paints
    /// itself, backgrounds included, still paints.
    Transparent,
}

/// Rasterise a single [`Page`] to an RGBA8 [`RasterPage`] at `scale`
/// pixels-per-point (`scale = dpi / 72`), on white paper.
///
/// Returns `None` when the requested device dimensions are degenerate
/// (zero) or exceed [`MAX_RASTER_DIM`], or when the page's nested
/// transparency groups would hold more than [`MAX_GROUP_LAYER_BYTES`] of
/// layers at once; every other input paints best-effort (an unrenderable
/// fragment is skipped, never panics).
#[must_use]
pub fn render_page(page: &Page, scale: f32, ctx: &RasterContext<'_>) -> Option<RasterPage> {
    render_page_on(page, scale, ctx, Backdrop::Paper)
}

/// [`render_page`] onto `backdrop`. With [`Backdrop::Transparent`] the
/// returned samples are straight (non-premultiplied) RGBA with real alpha,
/// so a host can composite the page over anything in one render.
#[must_use]
pub fn render_page_on(
    page: &Page,
    scale: f32,
    ctx: &RasterContext<'_>,
    backdrop: Backdrop,
) -> Option<RasterPage> {
    render_page_within(page, scale, ctx, backdrop, MAX_GROUP_LAYER_BYTES)
}

/// [`render_page_on`] with `layer_budget` bytes for live group layers.
fn render_page_within(
    page: &Page,
    scale: f32,
    ctx: &RasterContext<'_>,
    backdrop: Backdrop,
    layer_budget: usize,
) -> Option<RasterPage> {
    let scale = normalize_scale(scale);
    let (width_px, height_px) = device_extent(page, scale)?;
    let scale = RasterScale {
        x: width_px as f32 / page.size.width(),
        y: height_px as f32 / page.size.height(),
    };

    let mut pixmap = Pixmap::new(width_px, height_px)?;
    // Print preview is on white paper. The page background-color (if any)
    // paints on top via the assembler's prepended Rect fragment / the
    // @page background; the white seed matches what a print shop's proof
    // viewer shows for unpainted paper. A transparent backdrop keeps the
    // pixmap's zero-initialised (transparent black) pixels.
    if backdrop == Backdrop::Paper {
        pixmap.fill(SkColor::WHITE);
    }

    let mut painter = Painter {
        page,
        ctx,
        scale,
        scopes: group_scopes(page),
        masks: vec![None; page.soft_masks.len()],
        layer_bytes: 0,
        layer_budget,
        over_budget: false,
    };
    painter.paint_scope(&mut pixmap, 0, Gs::page());
    if painter.over_budget {
        return None;
    }

    // tiny-skia stores premultiplied samples. Over opaque paper every
    // pixel has alpha 255, where premultiplied and straight are the same
    // bytes; over a transparent backdrop they differ, so un-premultiply.
    let mut rgba = pixmap.take();
    if backdrop == Backdrop::Transparent {
        for px in rgba.as_chunks_mut::<4>().0 {
            let [r, g, b, a] = *px;
            if let Some(p) = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a) {
                let c = p.demultiply();
                *px = [c.red(), c.green(), c.blue(), c.alpha()];
            }
        }
    }
    Some(RasterPage {
        width_px,
        height_px,
        rgba,
    })
}

/// CSS `filter: blur()` on a premultiplied layer: every channel, alpha
/// included, through the shared Gaussian (`otisk_layout::blur`), which
/// is what blurring the composited content means. Premultiplied channels
/// blur linearly, so each stays at or under the blurred alpha.
fn blur_pixmap(layer: &mut Pixmap, sigma: f32) {
    let (w, h) = (layer.width() as usize, layer.height() as usize);
    let data = layer.data_mut();
    let mut planes: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0_f32; w * h]);
    for (i, px) in data.as_chunks::<4>().0.iter().enumerate() {
        for (c, plane) in planes.iter_mut().enumerate() {
            plane[i] = f32::from(px[c]);
        }
    }
    for plane in &mut planes {
        otisk_layout::blur::gaussian_blur(plane, w, h, sigma);
    }
    for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = planes[3][i].round().clamp(0.0, 255.0);
        px[3] = a as u8;
        for c in 0..3 {
            px[c] = planes[c][i].round().clamp(0.0, a) as u8;
        }
    }
}

/// A `filter: blur()` group painted alone, for a backend that cannot blur
/// (the PDF places it as an image with a soft mask).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterGroup {
    /// Width in pixels.
    pub width_px: u32,
    /// Height in pixels.
    pub height_px: u32,
    /// Straight (non-premultiplied) RGBA8, row-major.
    pub rgba: Vec<u8>,
}

/// Paint blend group `gid` of `page` (its fragments and nested groups) on
/// its own, blurred by its `filter: blur()`, into a transparent layer
/// covering its `bbox` at `scale` pixels per point, with the top-left
/// pixel at the bbox's top-left corner. Its own alpha, blend mode and
/// mask are not applied: they belong to where the group is composited.
///
/// `None` for a group without a blur, an empty box, a layer over
/// [`MAX_RASTER_DIM`] on either axis, or nested layers over the budget.
#[must_use]
pub fn render_blur_group(
    page: &Page,
    gid: usize,
    scale: f32,
    ctx: &RasterContext<'_>,
) -> Option<RasterGroup> {
    let group = page.blend_groups.get(gid).copied()?;
    if !(group.blur_sigma > 0.0 && scale.is_finite() && scale > 0.0) {
        return None;
    }
    let (w, h) = ((group.bbox_w * scale).ceil(), (group.bbox_h * scale).ceil());
    if !(w >= 1.0 && h >= 1.0 && w <= MAX_RASTER_DIM as f32 && h <= MAX_RASTER_DIM as f32) {
        return None;
    }
    let mut layer = Pixmap::new(w as u32, h as u32)?;
    let ctm = Transform::from_translate(-group.bbox_x * scale, -group.bbox_y * scale);
    let bbox = device_rect(
        group.bbox_x * scale,
        group.bbox_y * scale,
        group.bbox_w * scale,
        group.bbox_h * scale,
    );
    let base = Gs {
        ctm,
        clip: Some(clip_rect_child(
            None,
            bbox,
            ctm,
            layer.width(),
            layer.height(),
        )),
        alpha: 1.0,
    };
    let mut painter = Painter {
        page,
        ctx,
        scale: RasterScale { x: scale, y: scale },
        scopes: group_scopes(page),
        masks: vec![None; page.soft_masks.len()],
        layer_bytes: 0,
        layer_budget: MAX_GROUP_LAYER_BYTES,
        over_budget: false,
    };
    painter.paint_scope(&mut layer, gid + 1, base);
    if painter.over_budget {
        return None;
    }
    blur_pixmap(&mut layer, group.blur_sigma * scale);
    let (width_px, height_px) = (layer.width(), layer.height());
    let mut rgba = layer.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *px;
        if let Some(p) = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a) {
            let c = p.demultiply();
            *px = [c.red(), c.green(), c.blue(), c.alpha()];
        }
    }
    Some(RasterGroup {
        width_px,
        height_px,
        rgba,
    })
}

/// The graphics state a fragment paints under: the raster counterpart of
/// the PDF emitter's `q` / `Q` stack.
///
/// Every `*Begin` envelope pushes a copy of the top and changes one field;
/// every `*End` pops, whatever kind of envelope it closes. That is what the
/// PDF does (each `*End` is a bare `Q`), so the two agree even where the
/// assembler interleaves envelopes of different kinds.
#[derive(Clone)]
struct Gs {
    /// Maps the device geometry a painter computes (points × scale, as if
    /// nothing were transformed) to pixels of the target pixmap: the open
    /// `TransformBegin` matrices, conjugated into the device frame by
    /// [`device_matrix`], and for a group layer its offset on the page.
    /// Identity on the common path, where every painter takes its
    /// untransformed branch.
    ctm: Transform,
    /// The clip, in pixels of the target pixmap.
    clip: Option<Clip>,
    /// The PDF constant alpha (`/ca`) in force. An `OpacityBegin` *sets*
    /// it (an `ExtGState`'s `/ca` replaces the current value, it does not
    /// multiply), and a fill whose colour carries its own alpha sets it
    /// for that one fill; see [`fill_alpha`].
    alpha: f32,
}

impl Gs {
    fn page() -> Self {
        Self {
            ctm: Transform::identity(),
            clip: None,
            alpha: 1.0,
        }
    }

    fn clip(&self) -> Option<&Clip> {
        self.clip.as_ref()
    }
}

/// One entry of a paint scope: a fragment, or the point where a blend or
/// mask group is composited into the scope.
#[derive(Clone, Copy)]
enum Item {
    Frag(usize),
    Group(usize),
}

/// Partition the page's fragments the way the PDF emitter partitions them
/// into the page content stream and one form XObject per blend group
/// (`build_grouped_stream`): scope 0 is the page, scope `g + 1` is group
/// `g`. A group is entered in its parent's scope at its first fragment,
/// which is where the emitter writes the group's `q gs Do Q`.
///
/// Empty for a page without groups; [`Painter::paint_scope`] then walks
/// the fragments directly.
fn group_scopes(page: &Page) -> Vec<Vec<Item>> {
    let n = page.blend_groups.len();
    if n == 0 {
        return Vec::new();
    }
    let mut scopes: Vec<Vec<Item>> = vec![Vec::new(); n + 1];
    let mut entered = vec![false; n];
    let mut path: Vec<usize> = Vec::new();
    for i in 0..page.fragments.len() {
        // Root → owner. A dangling id or a parent cycle cuts the chain at
        // the last group that is well formed.
        path.clear();
        let mut cursor = page.fragment_blend_owners.get(i).copied().flatten();
        while let Some(id) = cursor {
            if id.0 >= n || path.contains(&id.0) {
                break;
            }
            path.push(id.0);
            cursor = page.blend_groups[id.0].parent;
        }
        path.reverse();
        for (depth, &gid) in path.iter().enumerate() {
            if !entered[gid] {
                let parent_scope = if depth == 0 { 0 } else { path[depth - 1] + 1 };
                scopes[parent_scope].push(Item::Group(gid));
                entered[gid] = true;
            }
        }
        let scope = path.last().map_or(0, |g| g + 1);
        scopes[scope].push(Item::Frag(i));
    }
    scopes
}

/// The page being painted, and what every scope of it shares.
struct Painter<'a, 'ctx> {
    page: &'a Page,
    ctx: &'a RasterContext<'ctx>,
    scale: RasterScale,
    /// See [`group_scopes`].
    scopes: Vec<Vec<Item>>,
    /// Per-[`crate::fragment::SoftMaskId`] page-sized coverage for a group
    /// composited untransformed onto the page, built on first use;
    /// `Some(None)` for a source that could not be decoded.
    masks: Vec<Option<Option<Arc<tiny_skia::Mask>>>>,
    /// Bytes of the group layers alive right now: a group's layer lives
    /// while its children paint, so nesting stacks them up.
    layer_bytes: usize,
    /// [`MAX_GROUP_LAYER_BYTES`] outside tests.
    layer_budget: usize,
    /// Set when a group's layer would have taken the live layers past
    /// `layer_budget`; the render then fails as a whole.
    over_budget: bool,
}

/// The most memory the transparency-group layers of one page may hold at
/// once. Each `opacity`, `mix-blend-mode` or masked element paints into a
/// layer the size of its box, alive while everything nested in it paints,
/// so deeply nested large groups would otherwise grow without bound (120
/// nested page-sized groups at 3000 x 3000 px are 4.3 GB). A page that
/// needs more fails with a resource-limit error instead.
pub const MAX_GROUP_LAYER_BYTES: usize = 512 << 20;

impl Painter<'_, '_> {
    /// Paint scope `scope` into `target`, starting from `base`.
    fn paint_scope(&mut self, target: &mut Pixmap, scope: usize, base: Gs) {
        let mut stack: Vec<Gs> = vec![base];
        if self.scopes.is_empty() {
            for i in 0..self.page.fragments.len() {
                self.paint_item(target, Item::Frag(i), &mut stack);
            }
        } else {
            for k in 0..self.scopes[scope].len() {
                let item = self.scopes[scope][k];
                self.paint_item(target, item, &mut stack);
            }
        }
    }

    fn paint_item(&mut self, target: &mut Pixmap, item: Item, stack: &mut Vec<Gs>) {
        let Some(gs) = stack.last() else {
            return;
        };
        let (page, ctx, scale) = (self.page, self.ctx, self.scale);
        let (w, h) = (target.width(), target.height());
        let frag = match item {
            Item::Frag(i) => &page.fragments[i],
            Item::Group(g) => {
                let gs = gs.clone();
                self.paint_group(target, g, &gs);
                return;
            }
        };
        match frag {
            Fragment::Rect(r) => {
                if let Some(fill) = &r.fill {
                    let rgb = preview_rgb(fill, &r.spot, ctx.icc);
                    // GH issue #30 — a `border-radius` box paints its
                    // traced rounded silhouette, the same one the PDF
                    // emitter fills; an all-zero `radii` keeps the plain
                    // `fill_rect` path.
                    paint_rect_radii(
                        target,
                        r.x * scale.x,
                        r.y * scale.y,
                        r.w * scale.x,
                        r.h * scale.y,
                        r.radii,
                        scale,
                        rgb,
                        gs,
                    );
                }
            }
            Fragment::Gradient(g) => {
                paint_gradient(target, g, scale, ctx, gs);
            }
            Fragment::Border(b) => {
                paint_border(target, b, scale, ctx, gs);
            }
            Fragment::Glyph(_) => {
                // Glyphs are coalesced into runs by the PDF emitter; here
                // each paints on its own (the run is a PDF size
                // optimisation, not a visual one).
                paint_glyph(target, frag, scale, ctx, gs);
            }
            Fragment::Shadow(s) => {
                paint_shadow(target, s, scale, ctx, gs);
            }
            Fragment::Image(im) => {
                paint_image(
                    target,
                    im.x * scale.x,
                    im.y * scale.y,
                    im.w * scale.x,
                    im.h * scale.y,
                    im.image_idx.idx(),
                    im.clip_box.and_then(|(x, y, w, h)| {
                        device_rect(x * scale.x, y * scale.y, w * scale.x, h * scale.y)
                    }),
                    BackgroundTile::NoRepeat,
                    gs,
                    im.orientation,
                    ctx,
                );
            }
            Fragment::BackgroundImage(bg) => {
                let clip = device_rect(
                    bg.clip_x * scale.x,
                    bg.clip_y * scale.y,
                    bg.clip_w * scale.x,
                    bg.clip_h * scale.y,
                );
                paint_image(
                    target,
                    bg.tile_x * scale.x,
                    bg.tile_y * scale.y,
                    bg.tile_w * scale.x,
                    bg.tile_h * scale.y,
                    bg.image_idx.idx(),
                    clip,
                    bg.tile,
                    gs,
                    // Background images are not EXIF-oriented (CSS Images 3
                    // §6 `image-orientation` applies to `content` images).
                    crate::fragment::ImagePlacementOrientation::default(),
                    ctx,
                );
            }
            Fragment::ClipBegin { x, y, w: cw, h: ch } => {
                let rect = device_rect(x * scale.x, y * scale.y, cw * scale.x, ch * scale.y);
                let clip = clip_rect_child(gs.clip(), rect, gs.ctm, w, h);
                let next = Gs {
                    clip: Some(clip),
                    ..gs.clone()
                };
                stack.push(next);
            }
            Fragment::ClipBeginInset {
                x,
                y,
                w: cw,
                h: ch,
                radii,
            } => {
                let rect = device_rect(x * scale.x, y * scale.y, cw * scale.x, ch * scale.y);
                // GH issue #30 — `inset(… round …)` clips to the traced
                // rounded path in the PDF; the bbox would show corner
                // content the print artifact drops.
                let clip = match (rect, radii.filter(|r| r.any_rounded())) {
                    (Some(r), Some(radii)) => match rounded_rect_path(r, radii, scale) {
                        Some(path) if gs.ctm.is_identity() => {
                            clip_rounded_child(gs.clip(), w, h, r, &path)
                        }
                        Some(path) => {
                            clip_path_child(gs.clip(), &path, FillRule::Winding, gs.ctm, w, h)
                        }
                        None => clip_rect_child(gs.clip(), rect, gs.ctm, w, h),
                    },
                    _ => clip_rect_child(gs.clip(), rect, gs.ctm, w, h),
                };
                let next = Gs {
                    clip: Some(clip),
                    ..gs.clone()
                };
                stack.push(next);
            }
            Fragment::ClipBeginPolygon { points, fill_rule } => {
                // The polygon itself, under the same fill rule the PDF
                // clips with (`W` / `W*`).
                let rule = match fill_rule {
                    otisk_style::css::property::FillRule::Nonzero => FillRule::Winding,
                    otisk_style::css::property::FillRule::EvenOdd => FillRule::EvenOdd,
                };
                // Under three points the emitter writes no path, and its
                // `W n` narrows nothing.
                let clip = polygon_path(points, scale)
                    .map(|path| clip_path_child(gs.clip(), &path, rule, gs.ctm, w, h))
                    .or_else(|| gs.clip.clone());
                let next = Gs { clip, ..gs.clone() };
                stack.push(next);
            }
            Fragment::TransformBegin { matrix } => {
                let m = device_matrix(*matrix, page.size.height(), scale);
                let ctm = gs.ctm.pre_concat(m);
                let next = if ctm_is_paintable(ctm) {
                    Gs { ctm, ..gs.clone() }
                } else {
                    // A singular or non-finite matrix paints nothing in
                    // the PDF either: everything inside collapses to a
                    // line or a point.
                    Gs {
                        clip: Some(Clip::new(empty_clip_rect(), None)),
                        ..gs.clone()
                    }
                };
                stack.push(next);
            }
            Fragment::OpacityBegin { alpha } => {
                // Mirrors `opacity_gs_for_alpha`: the alpha is quantised to
                // a byte, and 255 writes no `gs` at all (so the alpha in
                // force stays).
                let q = otisk_color::unit_to_byte(alpha.clamp(0.0, 1.0));
                let alpha = if q == 255 {
                    gs.alpha
                } else {
                    f32::from(q) / 255.0
                };
                let next = Gs {
                    alpha,
                    ..gs.clone()
                };
                stack.push(next);
            }
            Fragment::ClipEnd
            | Fragment::ClipPathEnd
            | Fragment::TransformEnd
            | Fragment::OpacityEnd => {
                // The scope's base state is never popped: a stray `Q` at
                // the start of a form content stream does nothing either.
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Fragment::Link(_) => {}
        }
    }

    /// Paint blend / mask / opacity group `gid` into its own layer and
    /// composite it into `target` under `parent`, the state its parent
    /// scope is in where the group is entered.
    ///
    /// This is the PDF's transparency group, step for step: the group's
    /// fragments paint into an isolated, initially transparent layer
    /// (`/I true`), clipped to the group's `/BBox` in the parent's
    /// coordinates, with the constant alpha reset to 1 (ISO 32000-1
    /// §11.6.6: alpha, soft mask and blend mode start at their initial
    /// values inside a group). The layer is then composited with the
    /// group's blend mode, its own alpha (CSS `opacity`; the parent's alpha
    /// when it has none), the parent's clip, and the group's
    /// soft mask, which is placed by the parent's transformation (§11.6.5.2:
    /// a soft mask is positioned by the CTM in force when the `gs` that
    /// sets it runs). So a masked element under a `rotate()` shows a
    /// rotated mask, as it prints.
    ///
    /// The layer covers only the group's bounding box on the target, not
    /// the whole page.
    fn paint_group(&mut self, target: &mut Pixmap, gid: usize, parent: &Gs) {
        let Some(group) = self.page.blend_groups.get(gid).copied() else {
            return;
        };
        let scale = self.scale;
        let (tw, th) = (target.width(), target.height());
        let Some(bbox) = device_rect(
            group.bbox_x * scale.x,
            group.bbox_y * scale.y,
            group.bbox_w * scale.x,
            group.bbox_h * scale.y,
        ) else {
            return;
        };
        let Some(mut bound) = transformed_bounds(bbox, parent.ctm) else {
            return;
        };
        if let Some(c) = parent.clip() {
            let Some(b) = intersect(bound, c.rect) else {
                return;
            };
            bound = b;
        }
        let x0 = bound.left().floor().max(0.0);
        let y0 = bound.top().floor().max(0.0);
        let x1 = bound.right().ceil().min(tw as f32);
        let y1 = bound.bottom().ceil().min(th as f32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (ox, oy) = (x0 as i32, y0 as i32);
        let (lw, lh) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let bytes = lw as usize * lh as usize * 4;
        if self.over_budget || self.layer_bytes.saturating_add(bytes) > self.layer_budget {
            self.over_budget = true;
            return;
        }
        let Some(mut layer) = Pixmap::new(lw, lh) else {
            return;
        };
        self.layer_bytes += bytes;
        let ctm = Transform::from_translate(-x0, -y0).pre_concat(parent.ctm);
        let base = Gs {
            ctm,
            clip: Some(clip_rect_child(
                None,
                Some(bbox),
                ctm,
                layer.width(),
                layer.height(),
            )),
            alpha: 1.0,
        };
        self.paint_scope(&mut layer, gid + 1, base);
        self.layer_bytes -= bytes;
        if self.over_budget {
            return;
        }
        if group.blur_sigma > 0.0 {
            // σ in layer pixels: points × device scale × the parent's
            // transform (its area scale, for a rotated or skewed parent).
            let c = parent.ctm;
            let ctm_scale = (c.sx * c.sy - c.kx * c.ky).abs().sqrt();
            let sigma = group.blur_sigma * (scale.x * scale.y).sqrt() * ctm_scale;
            blur_pixmap(&mut layer, sigma);
        }

        let mut mask: Option<tiny_skia::Mask> = parent
            .clip()
            .and_then(|c| c.full_mask(tw, th))
            .map(|m| (*m).clone());
        // A mask whose source cannot be decoded leaves the group unmasked
        // (opaque), as in `build_layer_coverage`.
        if let Some(coverage) = group
            .mask
            .and_then(|mask_id| self.mask_coverage(mask_id, parent.ctm, tw, th))
        {
            match &mut mask {
                Some(m) => multiply_masks(m, &coverage),
                None => mask = Some((*coverage).clone()),
            }
        }
        // The group's own `opacity` is set by the `gs` that invokes it and
        // replaces the alpha in force there, as in the PDF; a group without
        // one composites with the alpha in force.
        let q = otisk_color::unit_to_byte(group.alpha.clamp(0.0, 1.0));
        let paint = PixmapPaint {
            opacity: if q == 255 {
                parent.alpha
            } else {
                f32::from(q) / 255.0
            },
            blend_mode: sk_blend_mode(group.mode),
            quality: tiny_skia::FilterQuality::Nearest,
        };
        target.draw_pixmap(
            ox,
            oy,
            layer.as_ref(),
            &paint,
            Transform::identity(),
            mask.as_ref(),
        );
    }

    /// The coverage of soft mask `mask_id` on a `w` x `h` target, placed by
    /// `ctm`. The untransformed page-sized plane, by far the common case,
    /// is built once per page.
    fn mask_coverage(
        &mut self,
        mask_id: crate::fragment::SoftMaskId,
        ctm: Transform,
        w: u32,
        h: u32,
    ) -> Option<Arc<tiny_skia::Mask>> {
        let mask = self.page.soft_masks.get(mask_id.0)?;
        let page_sized = (w, h)
            == (
                (self.page.size.width() * self.scale.x).round() as u32,
                (self.page.size.height() * self.scale.y).round() as u32,
            );
        if !(ctm.is_identity() && page_sized) {
            return build_mask_coverage(mask, w, h, self.scale, self.ctx, ctm).map(Arc::new);
        }
        let slot = self.masks.get_mut(mask_id.0)?;
        if slot.is_none() {
            *slot = Some(
                build_mask_coverage(mask, w, h, self.scale, self.ctx, Transform::identity())
                    .map(Arc::new),
            );
        }
        slot.clone().flatten()
    }
}

/// `TransformBegin`'s matrix, which is in PDF user space (points, y up),
/// as a transform of device pixels (y down).
///
/// The PDF paints a fragment at `D(M(F(p)))`, where `F` flips engine
/// y-down points into PDF y-up points (`F(x, y) = (x, H - y)`, its own
/// inverse) and `D = S ∘ F` maps PDF points to pixels with the per-axis
/// scale `S`. The painters here compute `S(p)`, so the transform that
/// takes their output to where the PDF puts it is `S ∘ F ∘ M ∘ F ∘ S⁻¹`.
/// Nested envelopes compose by `pre_concat`, as `cm` does.
fn device_matrix(m: [f32; 6], page_h: f32, scale: RasterScale) -> Transform {
    let [a, b, c, d, e, f] = m;
    // F ∘ M ∘ F in engine points: x' = a x - c y + (c H + e),
    // y' = -b x + d y + (H (1 - d) - f).
    let (ea, eb, ec, ed) = (a, -b, -c, d);
    let ee = c * page_h + e;
    let ef = page_h * (1.0 - d) - f;
    // Conjugated by S = diag(sx, sy).
    let (sx, sy) = (scale.x, scale.y);
    Transform::from_row(ea, eb * sy / sx, ec * sx / sy, ed, ee * sx, ef * sy)
}

/// Whether `ctm` maps an area to an area: finite and not singular.
fn ctm_is_paintable(ctm: Transform) -> bool {
    let det = ctm.sx * ctm.sy - ctm.kx * ctm.ky;
    [ctm.sx, ctm.kx, ctm.ky, ctm.sy, ctm.tx, ctm.ty]
        .iter()
        .all(|v| v.is_finite())
        && det.abs() > 1e-9
}

/// The axis-aligned bounds of `rect` under `ctm`.
fn transformed_bounds(rect: SkRect, ctm: Transform) -> Option<SkRect> {
    if ctm.is_identity() {
        return Some(rect);
    }
    let mut pts = [
        tiny_skia::Point::from_xy(rect.left(), rect.top()),
        tiny_skia::Point::from_xy(rect.right(), rect.top()),
        tiny_skia::Point::from_xy(rect.right(), rect.bottom()),
        tiny_skia::Point::from_xy(rect.left(), rect.bottom()),
    ];
    ctm.map_points(&mut pts);
    SkRect::from_points(&pts)
}

/// CSS `mix-blend-mode` → tiny-skia's blend mode, the one-to-one mapping
/// the PDF's `/BM` names (`BlendMode::to_pdf_name`) also make.
fn sk_blend_mode(mode: otisk_style::css::property::BlendMode) -> BlendMode {
    use otisk_style::css::property::BlendMode as Css;
    match mode {
        Css::Normal => BlendMode::SourceOver,
        Css::Multiply => BlendMode::Multiply,
        Css::Screen => BlendMode::Screen,
        Css::Overlay => BlendMode::Overlay,
        Css::Darken => BlendMode::Darken,
        Css::Lighten => BlendMode::Lighten,
        Css::ColorDodge => BlendMode::ColorDodge,
        Css::ColorBurn => BlendMode::ColorBurn,
        Css::HardLight => BlendMode::HardLight,
        Css::SoftLight => BlendMode::SoftLight,
        Css::Difference => BlendMode::Difference,
        Css::Exclusion => BlendMode::Exclusion,
        Css::Hue => BlendMode::Hue,
        Css::Saturation => BlendMode::Saturation,
        Css::Color => BlendMode::Color,
        Css::Luminosity => BlendMode::Luminosity,
    }
}

/// The alpha a fill with colour alpha `color_a` paints at under `gs`.
///
/// Mirrors the PDF emitter: an opaque colour paints at the constant alpha
/// in force, and a colour with its own alpha writes that alpha as `/ca`,
/// which *replaces* the constant alpha for the fill rather than multiplying
/// it (ISO 32000-1 §8.4.5: `ca` is a graphics-state value, set by `gs`).
/// So an `rgba(…, 0.5)` fill inside `opacity: 0.5` prints at 0.5, and the
/// preview shows what prints.
fn fill_alpha(color_a: u8, gs: &Gs) -> f32 {
    if color_a < 255 {
        f32::from(color_a) / 255.0
    } else {
        gs.alpha
    }
}

/// A tiny-skia colour for `rgb` painted under `gs`. Byte-for-byte
/// [`sk_color`] when no opacity is in force.
fn paint_color(rgb: Rgb, gs: &Gs) -> SkColor {
    // A colour with its own alpha paints at exactly that alpha (see
    // [`fill_alpha`]), which `sk_color` already carries.
    if rgb.a < 255 || gs.alpha >= 1.0 {
        return sk_color(rgb);
    }
    SkColor::from_rgba8(
        rgb.r,
        rgb.g,
        rgb.b,
        otisk_color::unit_to_byte(fill_alpha(rgb.a, gs)),
    )
}

/// Build an `Option<SkRect>` from device-space `(x, y, w, h)`; `None`
/// for degenerate rects so callers can `?`-skip them.
fn device_rect(x: f32, y: f32, w: f32, h: f32) -> Option<SkRect> {
    SkRect::from_xywh(x, y, w.max(0.0), h.max(0.0))
}

/// One entry on the clip stack.
///
/// `rect` is the axis-aligned bound every paint intersects against — the
/// cheap cull this backend has always done. `mask` is the exact coverage
/// when the clip is *not* a rectangle (GH issue #30 — `clip-path:
/// inset(… round …)`), and is `None` for the rectangular majority, which
/// therefore allocates nothing and paints exactly as before.
///
/// The two are read together: a rounded mask covers only its own
/// rounded shape, never an ancestor's rectangle, so the full clip is
/// `rect` ∩ `mask`. [`combined_mask`] is the one place that pairing is
/// resolved.
#[derive(Clone)]
struct Clip {
    rect: SkRect,
    /// Shared because every pushed graphics state clones the clip; a
    /// page-sized mask is far too big to copy per envelope.
    mask: Option<Arc<tiny_skia::Mask>>,
    /// `rect` ∩ `mask` as one mask over the target, built the first time a
    /// painter needs it ([`Clip::full_mask`]) and then shared by every
    /// paint under this clip: a clipped paragraph is hundreds of glyphs.
    full: std::cell::OnceCell<Option<Arc<tiny_skia::Mask>>>,
}

impl Clip {
    fn new(rect: SkRect, mask: Option<Arc<tiny_skia::Mask>>) -> Self {
        Self {
            rect,
            mask,
            full: std::cell::OnceCell::new(),
        }
    }

    /// The whole clip as one mask over a `width` x `height` target (the
    /// target this clip was built for).
    fn full_mask(&self, width: u32, height: u32) -> Option<Arc<tiny_skia::Mask>> {
        self.full
            .get_or_init(|| {
                combined_mask(width, height, Some(self.rect), self.mask.as_deref()).map(Arc::new)
            })
            .clone()
    }
}

/// The clip rect a paint should cull against.
fn clip_rect(clip: Option<&Clip>) -> Option<SkRect> {
    clip.map(|c| c.rect)
}

/// "Clips everything": tiny-skia's `from_xywh` rejects a zero extent, so
/// a degenerate clip is represented by a tiny off-canvas rect.
fn empty_clip_rect() -> SkRect {
    SkRect::from_xywh(-1.0, -1.0, 0.0001, 0.0001).unwrap()
}

/// The clip `parent` narrowed by `rect` (device geometry, placed on the
/// target by `ctm`). `None` for `rect` is a degenerate clip, which clips
/// everything.
///
/// Untransformed, or only scaled and translated, the result is still a
/// rectangle: the bound narrows and any rounded mask already in force is
/// inherited unchanged, so an inner rectangular clip never squares off an
/// outer rounded envelope. Rotated or skewed, the rectangle becomes a
/// coverage mask ([`clip_path_child`]).
fn clip_rect_child(
    parent: Option<&Clip>,
    rect: Option<SkRect>,
    ctm: Transform,
    width: u32,
    height: u32,
) -> Clip {
    let mask = parent.and_then(|c| c.mask.clone());
    let Some(rect) = rect else {
        return Clip::new(empty_clip_rect(), mask);
    };
    if !ctm.is_identity() && !ctm.is_scale_translate() {
        return clip_path_child(
            parent,
            &PathBuilder::from_rect(rect),
            FillRule::Winding,
            ctm,
            width,
            height,
        );
    }
    let new = transformed_bounds(rect, ctm).and_then(|r| match parent {
        Some(top) => intersect(r, top.rect),
        None => Some(r),
    });
    Clip::new(new.unwrap_or_else(empty_clip_rect), mask)
}

/// GH issue #30 — an untransformed *rounded* clip: `clip-path: inset(…
/// round …)`.
///
/// The PDF emitter clips to the traced rounded path
/// (`trace_clip_inset_path`), so clipping to the bounding box here would
/// show, in the preview, the four corners of content the print drops.
/// The mask is the rounded coverage, intersected with any mask already
/// in force so nested rounded envelopes compose.
fn clip_rounded_child(
    parent: Option<&Clip>,
    width: u32,
    height: u32,
    rect: SkRect,
    path: &tiny_skia::Path,
) -> Clip {
    let bound = match parent {
        Some(top) => intersect(rect, top.rect),
        None => Some(rect),
    };
    let mask = match parent.and_then(|c| c.mask.as_deref()) {
        Some(outer) => {
            let mut m = outer.clone();
            m.intersect_path(path, FillRule::Winding, true, Transform::identity());
            Some(m)
        }
        None => tiny_skia::Mask::new(width.max(1), height.max(1)).map(|mut m| {
            m.fill_path(path, FillRule::Winding, true, Transform::identity());
            m
        }),
    };
    Clip::new(bound.unwrap_or_else(empty_clip_rect), mask.map(Arc::new))
}

/// The clip `parent` narrowed by an arbitrary `path` (device geometry,
/// placed on the target by `ctm`) under `rule`: a coverage mask, bounded
/// by the path's transformed bounds.
fn clip_path_child(
    parent: Option<&Clip>,
    path: &tiny_skia::Path,
    rule: FillRule,
    ctm: Transform,
    width: u32,
    height: u32,
) -> Clip {
    let inherited = parent.and_then(|c| c.mask.clone());
    let Some(device) = path.clone().transform(ctm) else {
        return Clip::new(empty_clip_rect(), inherited);
    };
    let bound = match parent {
        Some(top) => intersect(device.bounds(), top.rect),
        None => Some(device.bounds()),
    };
    let Some(bound) = bound else {
        return Clip::new(empty_clip_rect(), inherited);
    };
    let mask = match inherited.as_deref() {
        Some(outer) => {
            let mut m = outer.clone();
            m.intersect_path(&device, rule, true, Transform::identity());
            Some(m)
        }
        None => tiny_skia::Mask::new(width.max(1), height.max(1)).map(|mut m| {
            m.fill_path(&device, rule, true, Transform::identity());
            m
        }),
    };
    Clip::new(bound, mask.map(Arc::new))
}

/// In-place per-sample product of two page-sized coverage masks — the CSS
/// definition of nesting two masks, and (Issue 234 M7) the same function
/// `mask-composite: intersect` folds a layer stack with.
///
/// Delegates to [`otisk_image::composite_coverage`] rather than repeating
/// the product: one rule for both, and the rounding it brings is the one
/// the PDF side is asserted against.
fn multiply_masks(dst: &mut tiny_skia::Mask, src: &tiny_skia::Mask) {
    for (d, s) in dst.data_mut().iter_mut().zip(src.data()) {
        *d = otisk_image::composite_coverage(otisk_image::MaskComposite::Intersect, *d, *s);
    }
}

/// Rasterise one [`crate::fragment::SoftMask`] into a page-sized coverage
/// mask.
///
/// Issue 234 (M7) — a **stack**: each layer is rasterised on its own and
/// folded onto the accumulation below it with
/// [`otisk_image::composite_coverage`], the single definition of CSS
/// Masking 1 §4.5's four operators. The fold starts from an all-zero
/// plane, which is exactly the transparent-black backdrop the spec puts
/// under the bottom layer — so `add`, `exclude` and `subtract` reproduce
/// the bottom layer verbatim and `intersect` erases it, with no
/// bottom-layer special case anywhere in this function.
///
/// A single-layer `add` stack therefore comes out byte-identical to what
/// M3 and M4 produced: `composite_coverage(Add, 0, s) == s` for every
/// `s`, asserted in `otisk_image::rgba`'s own tests.
///
/// `ctm` places the mask on the target, as the CTM in force at the group's
/// `gs` places the PDF's soft mask; identity for an untransformed element.
///
/// **Not `tiny_skia::MaskType::Luminance`.** That applies Rec.709 to
/// sRGB-encoded values inside tiny-skia; the coverage bytes here come from
/// [`otisk_image::coverage_plane`], the same function the PDF emitter
/// hands to its `/DeviceGray` plane. If the preview built its own the two
/// backends would disagree by construction, and nothing in CI would say so
/// (masking plan §5.2).
fn build_mask_coverage(
    mask: &crate::fragment::SoftMask,
    width: u32,
    height: u32,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    ctm: Transform,
) -> Option<tiny_skia::Mask> {
    let mut acc = tiny_skia::Mask::new(width.max(1), height.max(1))?;
    for index in 0..mask.layer_count() {
        let layer = mask.layer(index)?;
        let plane = build_layer_coverage(&layer, width, height, scale, ctx, ctm)?;
        for (d, s) in acc.data_mut().iter_mut().zip(plane.data()) {
            *d = otisk_image::composite_coverage(layer.composite, *d, *s);
        }
    }
    Some(acc)
}

/// Rasterise one mask **layer** into a page-sized coverage plane.
///
/// The tile list and the painting area come from the assembler, already
/// resolved — the same list the PDF emitter writes one `cm` / `Do` pair
/// per — so print and preview place the artwork identically and only the
/// resampler differs (tiny-skia here, the RIP there). Coverage starts at
/// zero, which is what makes everything outside the painting area masked
/// out, matching the PDF group's `/BC [0]` backdrop.
fn build_layer_coverage(
    layer: &crate::fragment::SoftMaskLayerRef<'_>,
    width: u32,
    height: u32,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    ctm: Transform,
) -> Option<tiny_skia::Mask> {
    // A source that cannot be decoded is treated as fully opaque over its
    // tiles — byte-for-byte the same degradation the PDF emitter applies
    // (it writes a 1x1 `255` plane), so a decode failure cannot make the
    // two backends disagree about a *stack* the way returning "no mask"
    // here would. Unreachable on today's paths: the assembler admits only
    // sources already decoded into the registry.
    //
    // Issue 234 (M5) — where the samples come from is asked per **layer**,
    // so a stack may mix the kinds: a raster is collapsed here through the
    // one shared `coverage_plane`, while a gradient or an SVG arrives
    // pre-collapsed from the page assembler (through the same
    // `coverage_of`) because evaluating either of them twice, once per
    // backend, is how the two would come to disagree.
    let plane = match layer.source {
        crate::fragment::MaskCoverageSource::Image(idx) => ctx
            .images
            .get(idx.idx())
            .and_then(|img| otisk_image::coverage_plane(&img.decoded, layer.coverage))
            .map(std::borrow::Cow::Owned),
        crate::fragment::MaskCoverageSource::Plane(plane) => {
            Some(std::borrow::Cow::Borrowed(&**plane))
        }
    };
    let plane = plane.unwrap_or(std::borrow::Cow::Owned(otisk_image::GrayPlane {
        width: 1,
        height: 1,
        bytes: vec![255],
    }));
    // The coverage bytes travel as a gray RGB source so the existing
    // `draw_image` places and resamples them exactly as it places the
    // artwork itself; the alpha is opaque, so a painted sample lands
    // verbatim and an unpainted one stays at the scratch pixmap's
    // transparent black — coverage zero.
    let mut rgba = Vec::with_capacity(plane.bytes.len() * 4);
    for v in &plane.bytes {
        rgba.extend_from_slice(&[*v, *v, *v, 255]);
    }
    let src = RgbaSource {
        width: plane.width,
        height: plane.height,
        rgba,
    };
    let mut scratch = Pixmap::new(width.max(1), height.max(1))?;
    let bound = device_rect(
        layer.clip_x * scale.x,
        layer.clip_y * scale.y,
        layer.clip_w * scale.x,
        layer.clip_h * scale.y,
    )?;
    let clip = clip_rect_child(None, Some(bound), ctm, scratch.width(), scratch.height());
    let src = premultiplied(&src)?;
    for tile in layer.tiles {
        let Some(dest) = device_rect(
            tile.x * scale.x,
            tile.y * scale.y,
            tile.w * scale.x,
            tile.h * scale.y,
        ) else {
            continue;
        };
        draw_image(&mut scratch, &src, dest, ctm, Some(&clip), 1.0);
    }
    let mut out = tiny_skia::Mask::new(width.max(1), height.max(1))?;
    for (dst, px) in out
        .data_mut()
        .iter_mut()
        .zip(scratch.data().as_chunks::<4>().0)
    {
        // Premultiplied red == the gray coverage wherever a tile painted
        // (its alpha is 255), and 0 everywhere else.
        *dst = px[0];
    }
    Some(out)
}

/// Resolve a clip into the single [`tiny_skia::Mask`] the paint calls
/// take, pairing the axis-aligned bound with the rounded coverage.
///
/// Returns `None` when there is nothing to clip against, and
/// `Some(None)` is not representable — a caller that must distinguish
/// "no clip" from "clips everything" checks the rect itself.
fn combined_mask(
    width: u32,
    height: u32,
    rect: Option<SkRect>,
    rounded: Option<&tiny_skia::Mask>,
) -> Option<tiny_skia::Mask> {
    match (rect, rounded) {
        (None, None) => None,
        (Some(r), None) => make_clip_mask_dims(width, height, r),
        (None, Some(m)) => Some(m.clone()),
        (Some(r), Some(m)) => {
            let mut out = make_clip_mask_dims(width, height, r)?;
            // Both are 8-bit coverage over the same page-sized grid, so
            // the intersection is a per-sample product.
            for (o, s) in out.data_mut().iter_mut().zip(m.data()) {
                *o = ((u16::from(*o) * u16::from(*s)) / 255) as u8;
            }
            Some(out)
        }
    }
}

/// Intersect two device rects, `None` when they don't overlap.
fn intersect(a: SkRect, b: SkRect) -> Option<SkRect> {
    let left = a.left().max(b.left());
    let top = a.top().max(b.top());
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    SkRect::from_ltrb(left, top, right, bottom)
}

/// A `clip-path: polygon()`'s closed outline in device space, the same
/// polyline `emit_clip_polygon` traces in the PDF. `None` when it encloses
/// nothing (fewer than three points).
fn polygon_path(points: &[(f32, f32)], scale: RasterScale) -> Option<tiny_skia::Path> {
    if points.len() < 3 {
        return None;
    }
    let mut pb = PathBuilder::new();
    for (i, &(x, y)) in points.iter().enumerate() {
        if i == 0 {
            pb.move_to(x * scale.x, y * scale.y);
        } else {
            pb.line_to(x * scale.x, y * scale.y);
        }
    }
    pb.close();
    pb.finish()
}

/// Resolve a fragment's typed [`Color`] (plus optional spot override) to
/// the sRGB preview triple. Spot inks use their CMYK fallback's sRGB
/// collapse via the registry-aware path.
fn preview_rgb(
    color: &Color,
    spot: &Option<crate::fragment::SpotPaint>,
    icc: &IccProfileRegistry,
) -> Rgb {
    if let Some(sp) = spot {
        // The spot paint carries a CMYK fallback; collapse it through
        // the ICC registry the same way the cascade builds the preview
        // colour. Apply the tint as a linear interpolation from paper
        // white (tint 0) to the full-ink colour (tint 1).
        let full = collapse_to_rgb(
            &Color::Cmyk {
                c: sp.fallback_cmyk[0],
                m: sp.fallback_cmyk[1],
                y: sp.fallback_cmyk[2],
                k: sp.fallback_cmyk[3],
                mode: otisk_style::css::value::CmykMode::Device,
            },
            icc,
        );
        let t = sp.tint.clamp(0.0, 1.0);
        return Rgb::new(
            lerp_u8(255, full.r, t),
            lerp_u8(255, full.g, t),
            lerp_u8(255, full.b, t),
        );
    }
    collapse_to_rgb(color, icc)
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Convert an sRGB triple (with alpha) into a tiny-skia colour.
fn sk_color(rgb: Rgb) -> SkColor {
    SkColor::from_rgba8(rgb.r, rgb.g, rgb.b, rgb.a)
}

/// Paint a solid rectangle (device geometry) under `gs`.
fn paint_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgb: Rgb, gs: &Gs) {
    let Some(mut rect) = device_rect(x, y, w, h) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(paint_color(rgb, gs));
    paint.anti_alias = true;
    if !gs.ctm.is_identity() {
        fill_transformed(pixmap, &PathBuilder::from_rect(rect), &paint, gs);
        return;
    }
    let clip = gs.clip();
    if let Some(c) = clip_rect(clip) {
        match intersect(rect, c) {
            Some(r) => rect = r,
            None => return,
        }
    }
    // GH issue #30 — the rect is already narrowed to the clip bound; the
    // mask carries the rounded part, when there is one.
    pixmap.fill_rect(
        rect,
        &paint,
        Transform::identity(),
        clip.and_then(|c| c.mask.as_deref()),
    );
}

/// GH issue #30 — paint a solid rectangle that may carry
/// `border-radius`, honouring an optional clip.
///
/// The radius-free case delegates to [`paint_rect`] verbatim, so every
/// fixture without a `border-radius` rasterises byte-identically to the
/// pre-issue backend. When any corner is rounded the fill switches to a
/// traced path — the y-down mirror of the PDF emitter's
/// `trace_rounded_rect_fill`, so the preview and the print artifact
/// round a given corner the same way.
///
/// `x` / `y` / `w` / `h` are **device** pixels (already multiplied by
/// `scale`); `radii` is in **points**, as it sits on the fragment, and
/// is scaled here.
#[allow(clippy::too_many_arguments)]
fn paint_rect_radii(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: BorderRadii,
    scale: RasterScale,
    rgb: Rgb,
    gs: &Gs,
) {
    if !radii.any_rounded() {
        paint_rect(pixmap, x, y, w, h, rgb, gs);
        return;
    }
    let Some(rect) = device_rect(x, y, w, h) else {
        return;
    };
    let Some(path) = rounded_rect_path(rect, radii, scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(paint_color(rgb, gs));
    paint.anti_alias = true;
    // Unlike the axis-aligned case, the clip cannot be folded into the
    // painted rectangle — intersecting a rect with a rounded path is not
    // a rect — so it becomes a tiny-skia mask instead.
    fill_transformed(pixmap, &path, &paint, gs);
}

/// Fill `path` (device geometry) with `paint` under `gs`: placed by the
/// CTM, clipped by the whole clip as one mask.
fn fill_transformed(pixmap: &mut Pixmap, path: &tiny_skia::Path, paint: &Paint, gs: &Gs) {
    let mask = match gs.clip() {
        Some(c) => match c.full_mask(pixmap.width(), pixmap.height()) {
            Some(m) => Some(m),
            // A degenerate clip rect clips everything away.
            None => return,
        },
        None => None,
    };
    pixmap.fill_path(path, paint, FillRule::Winding, gs.ctm, mask.as_deref());
}

/// Trace the rounded-rect silhouette of `rect` (device px) with `radii`
/// (points, scaled here by `scale`).
///
/// GH issue #30 — the traversal itself is
/// [`otisk_layout::path::trace_rounded_rect`], the same code the PDF
/// emitter fills and clips with; this end supplies only the y-down axis
/// and a `PathBuilder` sink. Sharing it is the point: a preview that
/// traced its own corners is how a rounded box came to preview square
/// while printing correctly.
///
/// Radii arrive pre-clamped to the border box (percentages folded, the
/// CSS Backgrounds 3 §5.5 overlap shrink applied) by the assembly-time
/// `clamp_radii_to_box` chokepoint, so only the device scale is applied
/// here.
fn rounded_rect_path(
    rect: SkRect,
    radii: BorderRadii,
    scale: RasterScale,
) -> Option<tiny_skia::Path> {
    let sc = |c: CornerRadius| CornerRadius {
        rx: c.rx * scale.x,
        ry: c.ry * scale.y,
        ..c
    };
    let mut sink = PathBuilderSink(PathBuilder::new());
    otisk_layout::path::trace_rounded_rect(
        &mut sink,
        otisk_layout::path::RoundedRect {
            left: rect.left(),
            right: rect.right(),
            top: rect.top(),
            bottom: rect.bottom(),
            radii: BorderRadii {
                top_left: sc(radii.top_left),
                top_right: sc(radii.top_right),
                bottom_right: sc(radii.bottom_right),
                bottom_left: sc(radii.bottom_left),
            },
            axis: otisk_layout::path::YAxis::Down,
        },
    );
    sink.0.finish()
}

/// GH issue #30 — adapt `tiny_skia::PathBuilder` to the shared
/// [`otisk_layout::path::PathSink`].
struct PathBuilderSink(PathBuilder);

impl otisk_layout::path::PathSink for PathBuilderSink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x3, y3);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

/// Issue 439 — paint a linear-gradient background into the preview
/// pixmap using tiny-skia's linear-gradient shader. The gradient-line
/// endpoints are derived from the CSS angle and the clip rectangle by
/// [`gradient_line_endpoints`] (the same geometry the PDF emit pass
/// uses for the axial shading `/Coords`). `repeating` gradients are
/// approximated with [`SpreadMode::Repeat`].
fn paint_gradient(
    pixmap: &mut Pixmap,
    g: &crate::fragment::GradientFragment,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    gs: &Gs,
) {
    use crate::gradient_geom::{gradient_line_endpoints, gradient_radial_extent};
    let clip = gs.clip();
    use otisk_style::computed::style::Gradient;
    use tiny_skia::{GradientStop as SkStop, LinearGradient, RadialGradient, SpreadMode};
    let stops = match &g.gradient {
        Gradient::Linear { stops, .. }
        | Gradient::Radial { stops, .. }
        | Gradient::Conic { stops, .. } => stops,
    };
    let repeating = match &g.gradient {
        Gradient::Linear { repeating, .. }
        | Gradient::Radial { repeating, .. }
        | Gradient::Conic { repeating, .. } => *repeating,
    };
    let Some(mut rect) = device_rect(
        g.clip_x * scale.x,
        g.clip_y * scale.y,
        g.clip_w * scale.x,
        g.clip_h * scale.y,
    ) else {
        return;
    };
    // Transformed, the clip is applied as a mask instead (`fill_gradient`).
    if gs.ctm.is_identity() {
        if let Some(c) = clip_rect(clip) {
            match intersect(rect, c) {
                Some(r) => rect = r,
                None => return,
            }
        }
    }
    // The constant alpha applies only to opaque stops: stops with their
    // own alpha set `/ca` themselves in the PDF (see `fill_alpha`).
    let opacity = if stops.iter().all(|s| s.color.alpha_u8() == 255) {
        gs.alpha
    } else {
        1.0
    };
    let sk_stops: Vec<SkStop> = stops
        .iter()
        .map(|s| {
            let rgb = collapse_to_rgb(&s.color, ctx.icc);
            let a = s.color.alpha_u8();
            SkStop::new(
                s.position.unwrap_or(0.0).clamp(0.0, 1.0),
                SkColor::from_rgba8(rgb.r, rgb.g, rgb.b, a),
            )
        })
        .collect();
    let spread = if repeating {
        SpreadMode::Repeat
    } else {
        SpreadMode::Pad
    };
    // Issue 446 — `conic-gradient()` has no tiny-skia shader primitive
    // (no sweep/angular gradient). The on-screen PREVIEW is best-effort
    // (the visual-regression goldens render the authoritative PDF via
    // pdfium, where the conic is painted exactly by the Type 1 +
    // Type 4 function-based shading); approximate the sweep here by a
    // RADIAL gradient over the same stop ramp so the preview shows a
    // representative multi-colour fill of the box rather than nothing.
    // The angular distribution is not reproduced — documented reduction.
    if let Gradient::Conic { center, .. } = &g.gradient {
        let resolve_axis = |len: otisk_style::css::value::LengthValue, extent: f32| -> f32 {
            match len.unit {
                otisk_style::css::value::LengthUnit::Percent => extent * len.value / 100.0,
                _ => len.value,
            }
        };
        let cx = g.clip_x * scale.x + resolve_axis(center.x, g.clip_w * scale.x);
        let cy = g.clip_y * scale.y + resolve_axis(center.y, g.clip_h * scale.y);
        let radius = ((g.clip_w * scale.x).max(g.clip_h * scale.y) * 0.5).max(1.0);
        let center_pt = tiny_skia::Point::from_xy(cx, cy);
        if let Some(shader) = RadialGradient::new(
            center_pt,
            0.0,
            center_pt,
            radius,
            sk_stops,
            spread,
            Transform::identity(),
        ) {
            fill_gradient(pixmap, rect, shader, opacity, gs);
        }
        return;
    }
    let shader = match &g.gradient {
        Gradient::Linear { angle, .. } => {
            // Gradient-line endpoints in device pixels (engine y-down —
            // matches tiny-skia's pixel space, so the angle passes
            // straight through).
            let ((x0, y0), (x1, y1)) = gradient_line_endpoints(
                *angle,
                g.clip_x * scale.x,
                g.clip_y * scale.y,
                g.clip_w * scale.x,
                g.clip_h * scale.y,
            );
            LinearGradient::new(
                tiny_skia::Point::from_xy(x0, y0),
                tiny_skia::Point::from_xy(x1, y1),
                sk_stops,
                spread,
                Transform::identity(),
            )
        }
        Gradient::Radial { shape, center, .. } => {
            // Resolve the two-circle geometry in engine y-down device
            // pixels (mirrors the PDF emit pass's
            // `gradient_radial_geometry`). An ellipse (`rx != ry`) is
            // rendered as a circle of radius `rx` scaled by `ry / rx` on
            // the y axis about the centre.
            let (cx, cy, rx, ry) = gradient_radial_extent(
                *shape,
                *center,
                g.clip_x * scale.x,
                g.clip_y * scale.y,
                g.clip_w * scale.x,
                g.clip_h * scale.y,
            );
            let transform = if (ry - rx).abs() > f32::EPSILON && rx > f32::EPSILON {
                let sy = ry / rx;
                // Scale y by `sy` about `cy`.
                Transform::from_row(1.0, 0.0, 0.0, sy, 0.0, cy * (1.0 - sy))
            } else {
                Transform::identity()
            };
            let center_pt = tiny_skia::Point::from_xy(cx, cy);
            RadialGradient::new(center_pt, 0.0, center_pt, rx, sk_stops, spread, transform)
        }
        // Issue 446 — handled above (radial-approximated preview) with an
        // early return; never reached here.
        Gradient::Conic { .. } => unreachable!("conic preview handled earlier"),
    };
    let Some(shader) = shader else {
        return;
    };
    fill_gradient(pixmap, rect, shader, opacity, gs);
}

/// Fill `rect` (device geometry; already narrowed to the clip bound when
/// untransformed) with a gradient `shader` under `gs`.
fn fill_gradient(
    pixmap: &mut Pixmap,
    rect: SkRect,
    mut shader: tiny_skia::Shader<'static>,
    opacity: f32,
    gs: &Gs,
) {
    if opacity < 1.0 {
        shader.apply_opacity(opacity);
    }
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    if gs.ctm.is_identity() {
        pixmap.fill_rect(
            rect,
            &paint,
            Transform::identity(),
            gs.clip().and_then(|c| c.mask.as_deref()),
        );
    } else {
        fill_transformed(pixmap, &PathBuilder::from_rect(rect), &paint, gs);
    }
}

/// Paint a [`crate::fragment::BorderFragment`]'s four edges as
/// stroked rectangles. Only solid edges paint (matching the PDF
/// emitter's Phase-1 contract); other styles approximate to solid.
fn paint_border(
    pixmap: &mut Pixmap,
    b: &crate::fragment::BorderFragment,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    gs: &Gs,
) {
    // GH issue #30 — a rounded box's frame follows the same silhouette
    // its background does. Painting the four square edge rectangles here
    // would leave a wedge of bare paper between the rounded fill and the
    // square corner of the frame -- a preview that contradicts itself as
    // well as the print.
    if b.radii.any_rounded() {
        paint_rounded_border(pixmap, b, scale, ctx, gs);
        return;
    }
    let edges = [
        (&b.edges.top, Side::Top),
        (&b.edges.right, Side::Right),
        (&b.edges.bottom, Side::Bottom),
        (&b.edges.left, Side::Left),
    ];
    for (edge, side) in edges {
        if !edge.is_visible() || matches!(edge.style, BorderStyle::None | BorderStyle::Hidden) {
            continue;
        }
        let rgb = collapse_to_rgb(&edge.color, ctx.icc);
        let (rx, ry, rw, rh) = match side {
            Side::Top => (b.x, b.y, b.w, edge.width),
            Side::Bottom => (b.x, b.y + b.h - edge.width, b.w, edge.width),
            Side::Left => (b.x, b.y, edge.width, b.h),
            Side::Right => (b.x + b.w - edge.width, b.y, edge.width, b.h),
        };
        paint_rect(
            pixmap,
            rx * scale.x,
            ry * scale.y,
            rw * scale.x,
            rh * scale.y,
            rgb,
            gs,
        );
    }
}

/// GH issue #30 — stroke a rounded box's border along its silhouette.
///
/// Mirrors `otisk_pdf`'s `emit_rounded_border`: the first visible edge
/// in CSS paint order (top → right → bottom → left) supplies width,
/// colour and style for the whole ring, and the border-box path is
/// stroked centred on itself at that width. The emitter documents that
/// collapse as covering ~95% of real rounded borders; its finer
/// treatments (per-side splits when four visible edges genuinely
/// differ, `double`'s two concentric rings, the partial-edge open runs
/// at a page break) stay approximated here, on the same terms as the
/// existing "non-solid border styles approximate to solid" degradation.
///
/// A box with no visible edge paints nothing (CSS Backgrounds 3 §3.5),
/// which is also what the emitter does.
fn paint_rounded_border(
    pixmap: &mut Pixmap,
    b: &crate::fragment::BorderFragment,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    gs: &Gs,
) {
    let Some(edge) = [&b.edges.top, &b.edges.right, &b.edges.bottom, &b.edges.left]
        .into_iter()
        .find(|e| e.is_visible() && !matches!(e.style, BorderStyle::None | BorderStyle::Hidden))
    else {
        return;
    };
    let Some(rect) = device_rect(b.x * scale.x, b.y * scale.y, b.w * scale.x, b.h * scale.y) else {
        return;
    };
    let Some(path) = rounded_rect_path(rect, b.radii, scale) else {
        return;
    };
    let clip_mask = match gs.clip() {
        Some(c) => match c.full_mask(pixmap.width(), pixmap.height()) {
            Some(m) => Some(m),
            None => return,
        },
        None => None,
    };
    let mut paint = Paint::default();
    paint.set_color(paint_color(collapse_to_rgb(&edge.color, ctx.icc), gs));
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width: edge.width * scale.average(),
        ..tiny_skia::Stroke::default()
    };
    // The stroke is placed by the CTM as a whole, so a scaled element's
    // ring thickens with it, as the PDF's `cm` makes it.
    pixmap.stroke_path(&path, &paint, &stroke, gs.ctm, clip_mask.as_deref());
}

enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// Paint one glyph by filling its outline path. Uses `ttf_parser`'s
/// outline builder (the same face the PDF subsetter reads) so the
/// preview's letterforms match the embedded font.
fn paint_glyph(
    pixmap: &mut Pixmap,
    frag: &Fragment,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    gs: &Gs,
) {
    let Fragment::Glyph(pg) = frag else {
        return;
    };
    let g = &pg.glyph;
    let font_idx = g.font_handle.0 as usize;
    let Some(face) = ctx.fonts_used.get(font_idx) else {
        return;
    };
    let upem = f32::from(face.face.units_per_em());
    if upem == 0.0 {
        return;
    }
    let ascent_pt = f32::from(face.face.ascender()) * g.font_size_pt / upem;
    // Baseline in engine y-down space: line-box top + ascent. PDF y is
    // up so the emitter subtracts the baseline shift; in y-down device
    // space a positive (upward) shift moves the baseline UP, i.e. lower
    // device y, so we subtract it. Issue 362 — the GPOS y placement
    // offset shares the +up convention, so it subtracts the same way;
    // the GPOS x offset shifts the painted position right (+) without
    // ever having moved the pen.
    let baseline_y_pt = pg.y + ascent_pt - g.baseline_shift_pt - g.gpos_y_offset_pt;
    let pen_x_dev = (pg.x + g.gpos_x_offset_pt) * scale.x;
    let pen_y_dev = baseline_y_pt * scale.y;

    let gid = ttf_parser::GlyphId(u16::try_from(g.glyph_id & 0xffff).unwrap_or(0));
    let mut builder = GlyphPathBuilder::new();
    if face.face.outline_glyph(gid, &mut builder).is_none() {
        // Space / control glyphs have no outline — nothing to paint.
        return;
    }
    let Some(path) = builder.0.finish() else {
        return;
    };

    // Font units (y-up) → device px (y-down). The per-em scale is
    // `font_size_pt * scale / upem`; we negate the y axis and translate
    // to the pen position.
    let sx = g.font_size_pt * scale.x / upem;
    let sy = g.font_size_pt * scale.y / upem;
    let transform = gs
        .ctm
        .pre_concat(Transform::from_row(sx, 0.0, 0.0, -sy, pen_x_dev, pen_y_dev));

    let rgb = collapse_to_rgb(&g.color, ctx.icc);
    let mut paint = Paint::default();
    paint.set_color(paint_color(rgb, gs));
    paint.anti_alias = true;

    // GH issue #30 — a rounded clip masks glyphs by its real shape; the
    // rectangular case takes the page-sized rect mask, built once per clip.
    let clip_mask = gs
        .clip()
        .and_then(|c| c.full_mask(pixmap.width(), pixmap.height()));
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        transform,
        clip_mask.as_deref(),
    );
}

/// Build a tiny-skia clip [`tiny_skia::Mask`] covering an axis-aligned
/// device rect, over a page of `width` × `height` device pixels.
///
/// GH issue #30 — the `(page, scale)` wrapper this used to carry is
/// gone: every caller now goes through [`combined_mask`], which pairs
/// the rect with a rounded clip's coverage, and holds the pixmap rather
/// than the [`Page`].
fn make_clip_mask_dims(width: u32, height: u32, rect: SkRect) -> Option<tiny_skia::Mask> {
    let mut mask = tiny_skia::Mask::new(width.max(1), height.max(1))?;
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let path = pb.finish()?;
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    Some(mask)
}

/// tiny-skia [`tiny_skia::PathBuilder`] adapter for `ttf_parser`'s
/// `OutlineBuilder`. Font outline coordinates are in font units; the
/// caller applies the per-em + flip transform when filling.
struct GlyphPathBuilder(PathBuilder);

impl GlyphPathBuilder {
    fn new() -> Self {
        Self(PathBuilder::new())
    }
}

impl ttf_parser::OutlineBuilder for GlyphPathBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

/// A shadow fragment in device pixels, for `otisk_layout::blur`.
fn shadow_shape(
    s: &crate::fragment::ShadowFragment,
    scale: RasterScale,
) -> otisk_layout::blur::ShadowShape {
    let sc = |c: CornerRadius| CornerRadius {
        rx: (c.rx * scale.x).max(0.0),
        ry: (c.ry * scale.y).max(0.0),
        ..c
    };
    let radii = |r: BorderRadii| BorderRadii {
        top_left: sc(r.top_left),
        top_right: sc(r.top_right),
        bottom_right: sc(r.bottom_right),
        bottom_left: sc(r.bottom_left),
    };
    let rbox = |x: f32, y: f32, w: f32, h: f32, r: BorderRadii| otisk_layout::blur::RoundedBox {
        x: x * scale.x,
        y: y * scale.y,
        w: (w * scale.x).max(0.0),
        h: (h * scale.y).max(0.0),
        radii: radii(r),
    };
    otisk_layout::blur::ShadowShape {
        shape: rbox(s.x, s.y, s.w, s.h, s.radii),
        clip: s.clip.map(|c| rbox(c.x, c.y, c.w, c.h, c.radii)),
        inset: s.inset,
        sigma: otisk_layout::blur::shadow_sigma(s.blur_radius) * scale.average(),
    }
}

/// Paint a box-shadow: the coverage plane the PDF embeds as the
/// shadow image's soft mask, composited into the pixmap in the shadow's
/// colour (the preview has no XObject layer). Both come from
/// `otisk_layout::blur::shadow_plane`, so preview and print draw the
/// same Gaussian, corners, spread and cut.
fn paint_shadow(
    pixmap: &mut Pixmap,
    s: &crate::fragment::ShadowFragment,
    scale: RasterScale,
    ctx: &RasterContext<'_>,
    gs: &Gs,
) {
    let clip = gs.clip();
    let rgb = collapse_to_rgb(&s.color, ctx.icc);
    // The shadow's own colour alpha rides in `blend_pixel`; the constant
    // alpha in force multiplies it, as `/ca` does the shadow image's `Do`.
    let opacity = gs.alpha;
    // The same coverage plane the PDF embeds as the shadow's soft mask
    // (`otisk_layout::blur::shadow_plane`), built in device pixels:
    // Gaussian σ = blur / 2, padded to 3σ, rounded and spread like the
    // box, cut out of the border box (outer) or into the padding box
    // (inset).
    let Some((origin_x, origin_y, w, h, alpha)) =
        otisk_layout::blur::shadow_plane(&shadow_shape(s, scale), MAX_RASTER_DIM as usize)
    else {
        return;
    };
    let (origin_x, origin_y) = (origin_x as f32, origin_y as f32);
    if !gs.ctm.is_identity() {
        // Transformed: the plane becomes a premultiplied pixmap placed by
        // the CTM, like the image XObject the PDF shadow is.
        let Some(mut plane) = Pixmap::new(w as u32, h as u32) else {
            return;
        };
        let base = f32::from(rgb.a) / 255.0;
        for (px, a) in plane
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&alpha)
        {
            let a = (a * base).clamp(0.0, 1.0);
            *px = [
                (f32::from(rgb.r) * a).round() as u8,
                (f32::from(rgb.g) * a).round() as u8,
                (f32::from(rgb.b) * a).round() as u8,
                (255.0 * a).round() as u8,
            ];
        }
        let dest = SkRect::from_xywh(origin_x, origin_y, w as f32, h as f32);
        if let Some(dest) = dest {
            draw_image(pixmap, &plane, dest, gs.ctm, clip, opacity);
        }
        return;
    }
    for py in 0..h {
        for px in 0..w {
            let a = alpha[py * w + px];
            if a <= 0.0 {
                continue;
            }
            let dx = origin_x + px as f32;
            let dy = origin_y + py as f32;
            if let Some(c) = clip_rect(clip) {
                if dx < c.left() || dx >= c.right() || dy < c.top() || dy >= c.bottom() {
                    continue;
                }
            }
            let dxi = dx.floor() as i32;
            let dyi = dy.floor() as i32;
            if dxi < 0 || dyi < 0 || dxi as u32 >= pixmap.width() || dyi as u32 >= pixmap.height() {
                continue;
            }
            // GH issue #30 — this path composites by hand rather than
            // through tiny-skia, so a rounded clip is sampled here: the
            // mask shares the pixmap's grid, so the coverage byte at the
            // same index scales the shadow's alpha.
            let mut a = a;
            if let Some(m) = clip.and_then(|c| c.mask.as_deref()) {
                let idx = dyi as usize * m.width() as usize + dxi as usize;
                match m.data().get(idx) {
                    Some(0) | None => continue,
                    Some(&cov) => a *= f32::from(cov) / 255.0,
                }
            }
            blend_pixel(
                pixmap,
                dxi as u32,
                dyi as u32,
                rgb,
                (a * opacity).clamp(0.0, 1.0),
            );
        }
    }
}

/// Source-over blend of `rgb` at coverage `a` into the pixmap pixel.
fn blend_pixel(pixmap: &mut Pixmap, x: u32, y: u32, rgb: Rgb, a: f32) {
    let w = pixmap.width();
    let idx = ((y * w + x) * 4) as usize;
    let data = pixmap.data_mut();
    let src_a = a * (f32::from(rgb.a) / 255.0);
    let inv = 1.0 - src_a;
    for (i, c) in [rgb.r, rgb.g, rgb.b].into_iter().enumerate() {
        let dst = f32::from(data[idx + i]);
        data[idx + i] = (f32::from(c) * src_a + dst * inv).round().clamp(0.0, 255.0) as u8;
    }
    let dst_a = f32::from(data[idx + 3]);
    data[idx + 3] = (255.0 * src_a + dst_a * inv).round().clamp(0.0, 255.0) as u8;
}

/// Decode (if needed) and blit an image into the device rect, honouring
/// the tile mode and an optional clip rect.
#[allow(clippy::too_many_arguments)]
fn paint_image(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    image_idx: usize,
    clip_box: Option<SkRect>,
    tile: BackgroundTile,
    gs: &Gs,
    orientation: crate::fragment::ImagePlacementOrientation,
    ctx: &RasterContext<'_>,
) {
    let Some(doc_image) = ctx.images.get(image_idx) else {
        return;
    };
    let outer_clip = gs.clip();
    let identity = gs.ctm.is_identity();
    // The image's own `clip_box` narrows the enclosing clip. Untransformed
    // it narrows the bound, and the rounded mask, if any, carries through
    // untouched (GH issue #30); transformed it is a clip of its own, placed
    // by the CTM like any `ClipBegin`.
    let owned_clip: Option<Clip> = if identity {
        let clip_bound = match (clip_box, clip_rect(outer_clip)) {
            (Some(a), Some(b)) => intersect(a, b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let clip = Clip::new(
            clip_bound.unwrap_or_else(empty_clip_rect),
            outer_clip.and_then(|c| c.mask.clone()),
        );
        (clip_bound.is_some() || clip.mask.is_some()).then_some(clip)
    } else {
        match clip_box {
            Some(b) => Some(clip_rect_child(
                outer_clip,
                Some(b),
                gs.ctm,
                pixmap.width(),
                pixmap.height(),
            )),
            None => outer_clip.cloned(),
        }
    };
    let clip = owned_clip.as_ref();
    let dest = match device_rect(x, y, w, h) {
        Some(r) => r,
        None => return,
    };
    // The size the image covers on the target: what an SVG is rendered
    // at and what a JPEG may be decoded down to. The CTM's column lengths
    // are its scale along each of the image's own axes.
    let (fx, fy) = if identity {
        (1.0, 1.0)
    } else {
        (gs.ctm.sx.hypot(gs.ctm.ky), gs.ctm.kx.hypot(gs.ctm.sy))
    };
    let device_size = cap_to_target(
        (dest.width() * fx, dest.height() * fy),
        pixmap.width(),
        pixmap.height(),
    );
    // GH issue #16 — SVG carriers rasterise at the destination device
    // size (vectors stay crisp at any preview scale); raster codecs
    // decode at their intrinsic size and let `draw_image` resample.
    let Some(src) = (match &doc_image.decoded {
        DecodedImage::Svg(doc) => svg_pixmap_cached(doc, device_size),
        // GH #79 — a placed PDF page has no rasteriser here. See
        // `render_pdf_placeholder_rgba` for why this paints a marked
        // panel rather than nothing.
        DecodedImage::Pdf(_) => render_pdf_placeholder_rgba(device_size.0, device_size.1)
            .and_then(|src| premultiplied(&src))
            .map(Arc::new),
        other => oriented_pixmap_cached(other, orientation, device_size),
    }) else {
        return;
    };

    match tile {
        BackgroundTile::NoRepeat => {
            draw_image(pixmap, &src, dest, gs.ctm, clip, gs.alpha);
        }
        BackgroundTile::Repeat
        | BackgroundTile::RepeatX
        | BackgroundTile::RepeatY
        | BackgroundTile::Axes { .. } => {
            // Tile across the clip rect. Without a clip there is nothing
            // bounding the tiling, so fall back to a single blit.
            let Some(bounds) = clip else {
                draw_image(pixmap, &src, dest, gs.ctm, clip, gs.alpha);
                return;
            };
            // The tiles are laid out in the image's own (untransformed)
            // frame, so a transformed tiling is bounded by its own
            // `clip_box`, not by the clip's bound on the target.
            let tile_bound = if identity {
                bounds.rect
            } else {
                match clip_box {
                    Some(b) => b,
                    None => {
                        draw_image(pixmap, &src, dest, gs.ctm, clip, gs.alpha);
                        return;
                    }
                }
            };
            let tw = dest.width().max(1.0);
            let th = dest.height().max(1.0);
            // Issue 387 — the `Axes` mode carries explicit per-axis
            // pattern steps in *points* (the same units as the tile
            // `w` / `h`); convert to device space with the tile's own
            // point→device scale (`tw / w`). A no-repeat sentinel step
            // maps to `f32::INFINITY` so the loop breaks after one tile,
            // exactly like the legacy `RepeatX` / `RepeatY` arms.
            let (step_x, step_y) = match tile {
                BackgroundTile::Repeat => (tw, th),
                BackgroundTile::RepeatX => (tw, f32::INFINITY),
                BackgroundTile::RepeatY => (f32::INFINITY, th),
                BackgroundTile::Axes { step_x, step_y } => {
                    use crate::assemble::NO_REPEAT_STEP;
                    let sx = if w > 0.0 { tw / w } else { 1.0 };
                    let sy = if h > 0.0 { th / h } else { 1.0 };
                    let dev_x = if step_x >= NO_REPEAT_STEP {
                        f32::INFINITY
                    } else {
                        (step_x * sx).max(1.0)
                    };
                    let dev_y = if step_y >= NO_REPEAT_STEP {
                        f32::INFINITY
                    } else {
                        (step_y * sy).max(1.0)
                    };
                    (dev_x, dev_y)
                }
                BackgroundTile::NoRepeat => unreachable!(),
            };
            let max_tiles = 4096; // defensive
            let mut count = 0;
            let mut ty = dest.top();
            while ty < tile_bound.bottom() && count < max_tiles {
                let mut tx = dest.left();
                while tx < tile_bound.right() && count < max_tiles {
                    if let Some(cell) = device_rect(tx, ty, tw, th) {
                        draw_image(pixmap, &src, cell, gs.ctm, Some(bounds), gs.alpha);
                    }
                    count += 1;
                    if !step_x.is_finite() {
                        break;
                    }
                    tx += step_x;
                }
                if !step_y.is_finite() {
                    break;
                }
                ty += step_y;
            }
        }
    }
}

/// The size to rasterise an SVG (or decode a JPEG) at, for an image that
/// covers `size` pixels on a `width` x `height` target: `size` itself,
/// scaled down (keeping its aspect) so its longer side is at most twice
/// the target's longer side.
///
/// Without the cap a modest image under `transform: scale(20)` would be
/// rendered at tens of thousands of pixels a side, hundreds of megabytes
/// that wasm never gives back, only for the target to show a corner of
/// it. Past the cap the visible part is resampled up, so it loses
/// sharpness, not position.
fn cap_to_target(size: (f32, f32), width: u32, height: u32) -> (f32, f32) {
    let cap = 2.0 * width.max(height) as f32;
    let longest = size.0.max(size.1);
    if longest > cap && longest.is_finite() {
        let k = cap / longest;
        (size.0 * k, size.1 * k)
    } else {
        size
    }
}

/// A decoded straight-RGBA8 source image plus its pixel dimensions.
///
/// Issue 234 (M3) — an alias for [`otisk_image::Rgba8Plane`], the tier
/// where the decode now lives, so the preview and the PDF mask emitter
/// pass the same buffer shape around.
type RgbaSource = otisk_image::Rgba8Plane;

/// GH #83: budget of [`PIXMAP_CACHE`]. A 2880 x 2160 photo is about 25 MB
/// of pixels, so this keeps the photos of a typical page (and the page after
/// it) without letting a long-lived preview worker grow past it.
pub const PIXMAP_CACHE_BUDGET: usize = 192 << 20;

/// GH #83: decoded, oriented, premultiplied source pixels, kept across
/// renders.
///
/// Turning a raster image into paintable pixels was nearly the whole cost of
/// a preview render: about 230 ms per keystroke for a 2880 x 2160 JPEG in
/// wasm, the same on every call because each call starts from the encoded
/// bytes. The cached value is the finished source pixmap (decoded, EXIF
/// orientation applied, premultiplied), so a hit leaves only the scaled draw.
/// The key is the image's encoded planes plus its header and the placement
/// orientation, so the 2nd and later renders of an unchanged image reuse the
/// pixels whichever engine instance asks. See [`otisk_image::cache`].
static PIXMAP_CACHE: otisk_image::cache::DecodeCache<Arc<Pixmap>> =
    otisk_image::cache::DecodeCache::new(PIXMAP_CACHE_BUDGET);

/// The paintable source pixmap of a raster codec image drawn at `dest`
/// device pixels (display orientation), from [`PIXMAP_CACHE`] when it was
/// built before.
///
/// A JPEG drawn at half its size or less is decoded reduced (see
/// [`jpeg_reduction`]); the reduction is part of the key, so the small size
/// changes of a live edit keep hitting the same entry.
fn oriented_pixmap_cached(
    decoded: &DecodedImage,
    orientation: crate::fragment::ImagePlacementOrientation,
    dest: (f32, f32),
) -> Option<Arc<Pixmap>> {
    let reduction = jpeg_reduction(decoded, orientation, dest);
    let header = decoded.sample_header();
    let placement = [
        orientation.quarter_turns,
        u8::from(orientation.flip_horizontal),
        reduction,
    ];
    let mut key: Vec<&[u8]> = vec![&header, &placement];
    key.extend(decoded.sample_parts());
    PIXMAP_CACHE.get_or_insert_with(&key, || {
        let mut src = match decoded {
            DecodedImage::Jpeg { bytes, .. } if reduction > 1 => {
                decode_jpeg_reduced(bytes, reduction).or_else(|| decode_to_rgba(decoded))?
            }
            _ => decode_to_rgba(decoded)?,
        };
        // Issue 367: the `image` crate decode ignores EXIF, so apply the
        // resolved placement orientation to the pixel buffer here. This
        // mirrors the PDF content-stream `cm` so the raster preview /
        // visual-regression golden matches the embedded result.
        if orientation != crate::fragment::ImagePlacementOrientation::default() {
            src = orient_rgba(&src, orientation);
        }
        let pixmap = premultiplied(&src)?;
        let weight = pixmap.data().len();
        Some((Arc::new(pixmap), weight))
    })
}

/// GH #92: budget of [`SVG_PIXMAP_CACHE`]. Kept apart from
/// [`PIXMAP_CACHE`] so SVGs rendered at many sizes (a live resize, a zoom)
/// push out only each other, never the page's photos.
const SVG_PIXMAP_CACHE_BUDGET: usize = 64 << 20;

/// GH #92: rendered SVG carriers, kept across renders.
///
/// An inline `<svg>` used to be parsed and drawn from scratch on every
/// render, and `resvg` decodes each raster `<image>` inside it with its own
/// decoder, so the GH #83 caches never saw those images: a photo placed
/// through `<svg><image>` cost a full decode and a full-size draw on every
/// keystroke.
///
/// `otisk_image` now hands back the same parsed tree while the SVG's
/// inputs are unchanged, so the key is that tree's identity plus the device
/// size. The value holds the tree, so its address cannot be reused by
/// another tree while the entry exists, and an address match is the same
/// tree. A changed shape, font or image is a new parse and a new tree, so
/// it misses.
static SVG_PIXMAP_CACHE: otisk_image::cache::DecodeCache<(Arc<resvg::usvg::Tree>, Arc<Pixmap>)> =
    otisk_image::cache::DecodeCache::new(SVG_PIXMAP_CACHE_BUDGET);

/// GH #92: an SVG carrier rendered at `dest` device pixels and
/// premultiplied, from [`SVG_PIXMAP_CACHE`] when it was rendered before.
///
/// On a miss, a JPEG the SVG draws at half its size or less is decoded
/// reduced first (see [`svg_tree_with_reduced_jpegs`]), the same saving
/// GH #83 gave `<img>`.
fn svg_pixmap_cached(doc: &otisk_svg::SvgDocument, dest: (f32, f32)) -> Option<Arc<Pixmap>> {
    let (w, h) = svg_device_size(dest)?;
    let tree = (Arc::as_ptr(&doc.tree) as usize).to_le_bytes();
    let size = [w.to_le_bytes(), h.to_le_bytes()].concat();
    let (_, pixmap) = SVG_PIXMAP_CACHE.get_or_insert_with(&[&tree, &size], || {
        let reduced = svg_tree_with_reduced_jpegs(&doc.tree, (w, h));
        let source = reduced.as_ref().unwrap_or(&doc.tree);
        let pixmap = render_svg_tree_to_rgba(source, w, h).and_then(|src| premultiplied(&src))?;
        let weight = pixmap.data().len();
        Some(((doc.tree.clone(), Arc::new(pixmap)), weight))
    })?;
    Some(pixmap)
}

/// GH #92: `tree` with every JPEG it draws at half its size or less swapped
/// for a reduced decode, or `None` when nothing qualifies or the swap
/// cannot be made safely (the caller then renders `tree` itself).
///
/// resvg decodes images itself and a usvg tree cannot be edited, so the
/// swap happens on the way back in: the tree is written out by usvg and
/// parsed again with a data-URL resolver that hands back the reduced
/// pixels, PNG-encoded, for each chosen JPEG. usvg stores an image at its
/// pixel size under a fit transform and writes `width` / `height` as that
/// pixel size, so with `preserveAspectRatio="none"` forced onto every
/// `<image>` the smaller bitmap stretches onto exactly the original box and
/// no geometry moves. Every other image keeps the aspect it was written at,
/// so `none` changes nothing for it. The attribute is added to the written
/// text, so the swap is skipped unless the text has exactly one `<image `
/// per image node and none of them already carries the attribute.
///
/// The reduction is chosen as for `<img>` ([`reduction_covering`]): the
/// largest one that still covers the image's device size on both axes,
/// measured through its absolute transform. Images reached through a
/// pattern, mask or filter are never reduced: their transform is relative
/// to that subroot, not to the canvas, so their device size is unknown
/// here. Skipped entirely when the tree embeds a nested SVG (its images
/// could share bytes with an outer one at another size) and per image when
/// it is drawn nearest-neighbour, where fewer source pixels would show.
fn svg_tree_with_reduced_jpegs(
    tree: &resvg::usvg::Tree,
    device: (u32, u32),
) -> Option<resvg::usvg::Tree> {
    use resvg::usvg::{Group, ImageHrefResolver, ImageKind, ImageRendering, Node};

    fn visit(group: &Group, in_subroot: bool, f: &mut dyn FnMut(&resvg::usvg::Image, bool)) {
        for node in group.children() {
            if let Node::Group(g) = node {
                visit(g, in_subroot, f);
            }
            node.subroots(|g| visit(g, true, f));
            if let Node::Image(image) = node {
                f(image, in_subroot);
            }
        }
    }

    let size = tree.size();
    let root = Transform::from_scale(
        device.0 as f32 / size.width(),
        device.1 as f32 / size.height(),
    );
    // (JPEG bytes, reduction). The same bytes drawn twice keep the smaller
    // reduction, so neither placement draws from too few pixels.
    let mut chosen: Vec<(Arc<Vec<u8>>, u8)> = Vec::new();
    let mut nested_svg = false;
    let mut images = 0_usize;
    visit(tree.root(), false, &mut |image, in_subroot| {
        images += 1;
        let data = match image.kind() {
            ImageKind::JPEG(data) => data,
            ImageKind::SVG(_) => {
                nested_svg = true;
                return;
            }
            _ => return,
        };
        let smooth = matches!(
            image.rendering_mode(),
            ImageRendering::OptimizeQuality | ImageRendering::HighQuality | ImageRendering::Smooth
        );
        let reduction = if smooth && !in_subroot {
            let t = root.pre_concat(image.abs_transform());
            let pixels = image.size();
            reduction_covering(
                (
                    pixels.width().round() as u32,
                    pixels.height().round() as u32,
                ),
                (
                    pixels.width() * t.sx.hypot(t.ky),
                    pixels.height() * t.kx.hypot(t.sy),
                ),
            )
        } else {
            1
        };
        match chosen.iter_mut().find(|(bytes, _)| bytes == data) {
            Some((_, r)) => *r = (*r).min(reduction),
            None => chosen.push((data.clone(), reduction)),
        }
    });
    if nested_svg || chosen.iter().all(|&(_, r)| r == 1) {
        return None;
    }
    let options = resvg::usvg::WriteOptions {
        indent: resvg::usvg::Indent::None,
        attributes_indent: resvg::usvg::Indent::None,
        ..resvg::usvg::WriteOptions::default()
    };
    let content = tree.to_string(&options);
    let tags = content.matches("<image ").count();
    let has_aspect = content.split("<image ").skip(1).any(|tag| {
        tag.split('>')
            .next()
            .is_some_and(|t| t.contains("preserveAspectRatio"))
    });
    if tags != images || has_aspect {
        return None;
    }
    let swaps: Vec<_> = chosen
        .into_iter()
        .filter(|&(_, r)| r > 1)
        .filter_map(|(bytes, r)| {
            let png = stored_png(&decode_jpeg_reduced(&bytes, r)?)?;
            Some((bytes, Arc::new(png)))
        })
        .collect();
    if swaps.is_empty() {
        return None;
    }
    // The written tree has its text as paths and its colours resolved, so
    // the parse options (fonts, cascade) have nothing left to apply. Its
    // hrefs are all `data:` URLs; the string arm refuses anything else, so
    // this parse can never read a file the asset resolver would not.
    let fallback = ImageHrefResolver::default_data_resolver();
    let parse = resvg::usvg::Options {
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(move |mime, data, opts| {
                match swaps.iter().find(|(bytes, _)| *bytes == data) {
                    Some((_, png)) => Some(ImageKind::PNG(png.clone())),
                    None => fallback(mime, data, opts),
                }
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..resvg::usvg::Options::default()
    };
    let text = content.replace("<image ", "<image preserveAspectRatio=\"none\" ");
    resvg::usvg::Tree::from_str(&text, &parse).ok()
}

/// The device pixel size [`render_svg_to_rgba`] renders `dest` at, or
/// `None` for a degenerate destination. Shared so the cache key and the
/// render agree.
fn svg_device_size(dest: (f32, f32)) -> Option<(u32, u32)> {
    let (dest_w, dest_h) = dest;
    if !(dest_w.is_finite() && dest_h.is_finite()) || dest_w < 0.5 || dest_h < 0.5 {
        return None;
    }
    // Mirror the page-level defensive cap: a hostile scale/tile size
    // cannot request a multi-gigabyte pixmap.
    let w = (dest_w.ceil() as u32).clamp(1, MAX_RASTER_DIM);
    let h = (dest_h.ceil() as u32).clamp(1, MAX_RASTER_DIM);
    Some((w, h))
}

/// GH #92: `src` (opaque, from a JPEG) as an RGB PNG with no compression
/// and no filtering. It only carries pixels from [`decode_jpeg_reduced`]
/// back into resvg, which decodes it at once, so a compressed encode would
/// cost more than the reduction saves.
fn stored_png(src: &RgbaSource) -> Option<Vec<u8>> {
    let rgb: Vec<u8> = src
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    let mut out = Vec::with_capacity(rgb.len() + rgb.len() / 32 + 1024);
    let mut encoder = png::Encoder::new(&mut out, src.width, src.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.set_filter(png::Filter::NoFilter);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgb).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// GH #83: the JPEG DCT reduction (1, 2, 4 or 8) for drawing `decoded` at
/// `dest` device pixels: the largest one whose output still covers the
/// destination on both axes, so the preview never draws from fewer pixels
/// than it shows. `1` (full decode, the unchanged path) for every other
/// codec and for a JPEG drawn at more than half its size.
///
/// `dest` is in display orientation; a quarter-turned image is stored with
/// its axes swapped, so the stored size is compared against the swapped
/// destination.
fn jpeg_reduction(
    decoded: &DecodedImage,
    orientation: crate::fragment::ImagePlacementOrientation,
    dest: (f32, f32),
) -> u8 {
    let DecodedImage::Jpeg { width, height, .. } = decoded else {
        return 1;
    };
    let (need_w, need_h) = if orientation.quarter_turns % 2 == 1 {
        (dest.1, dest.0)
    } else {
        dest
    };
    reduction_covering((*width, *height), (need_w, need_h))
}

/// The JPEG DCT reduction (1, 2, 4 or 8) for an image of `pixels` shown at
/// `need` device pixels: the largest one whose output still covers `need`
/// on both axes. Shared by `<img>` ([`jpeg_reduction`]) and `<svg><image>`
/// ([`svg_tree_with_reduced_jpegs`]).
fn reduction_covering(pixels: (u32, u32), need: (f32, f32)) -> u8 {
    let (need_w, need_h) = (need.0.ceil().max(1.0), need.1.ceil().max(1.0));
    [8_u8, 4, 2]
        .into_iter()
        .find(|&d| {
            let d = u32::from(d);
            pixels.0.div_ceil(d) as f32 >= need_w && pixels.1.div_ceil(d) as f32 >= need_h
        })
        .unwrap_or(1)
}

/// GH #83: decode a JPEG at `1 / reduction` of its size with a reduced
/// IDCT, which skips most of the work of a full decode (zune-jpeg, behind
/// `image`, cannot do this). `None` when `jpeg-decoder` rejects the stream
/// or would not give exactly the requested reduction, and for CMYK, so
/// those keep the full-size path and its colour handling.
fn decode_jpeg_reduced(bytes: &[u8], reduction: u8) -> Option<RgbaSource> {
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let d = u16::from(reduction);
    let want = (info.width.div_ceil(d), info.height.div_ceil(d));
    if decoder.scale(want.0, want.1).ok()? != want {
        return None;
    }
    let samples = decoder.decode().ok()?;
    let (w, h) = (u32::from(want.0), u32::from(want.1));
    let n = (w as usize) * (h as usize);
    let rgba: Vec<u8> = match decoder.info()?.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 if samples.len() == n * 3 => samples
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        jpeg_decoder::PixelFormat::L8 if samples.len() == n => {
            samples.iter().flat_map(|&v| [v, v, v, 255]).collect()
        }
        _ => return None,
    };
    Some(RgbaSource {
        width: w,
        height: h,
        rgba,
    })
}

/// Issue 367 — apply a resolved [`crate::fragment::ImagePlacementOrientation`]
/// to a straight-RGBA8 buffer, returning the upright (display)
/// orientation. Used by the raster preview / visual-regression path so
/// it matches the PDF content-stream `cm` orientation transform.
///
/// The transform is `clockwise rotation by quarter_turns × 90°` then an
/// optional horizontal mirror — identical composition order to
/// [`crate::fragment::ImagePlacementOrientation`]'s contract and the
/// `orientation_unit_cm` matrix on the PDF side. Pixel arithmetic is
/// exact (nearest-neighbour index remap), so the preview is
/// deterministic.
fn orient_rgba(
    src: &RgbaSource,
    orientation: crate::fragment::ImagePlacementOrientation,
) -> RgbaSource {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let qt = (orientation.quarter_turns % 4) as usize;
    let flip = orientation.flip_horizontal;
    // Display dims after the rotation (odd quarter-turns swap axes).
    let (dw, dh) = if qt % 2 == 1 { (sh, sw) } else { (sw, sh) };
    let mut out = vec![0_u8; dw * dh * 4];
    for dy in 0..dh {
        for dx in 0..dw {
            // Undo the horizontal mirror first (it is applied last on
            // the display side, so inverse-map it first).
            let rx = if flip { dw - 1 - dx } else { dx };
            let ry = dy;
            // Inverse of the clockwise rotation: map display (rx, ry)
            // back to the stored (sx, sy).
            let (sx, sy) = match qt {
                0 => (rx, ry),
                1 => (ry, dw - 1 - rx),          // 90° CW
                2 => (dw - 1 - rx, dh - 1 - ry), // 180°
                _ => (dh - 1 - ry, rx),          // 270° CW
            };
            let s = (sy * sw + sx) * 4;
            let d = (dy * dw + dx) * 4;
            out[d..d + 4].copy_from_slice(&src.rgba[s..s + 4]);
        }
    }
    RgbaSource {
        width: dw as u32,
        height: dh as u32,
        rgba: out,
    }
}

/// Decode a [`DecodedImage`] into a straight-RGBA8 source.
///
/// Issue 234 (M3) moved the raster-codec arms down to
/// [`otisk_image::decode_to_rgba8`], because the PDF soft-mask emitter
/// needs the same pixels to build the same coverage plane; the SVG arm
/// stays here, where resvg is linked. One implementation, two backends.
fn decode_to_rgba(decoded: &DecodedImage) -> Option<RgbaSource> {
    match decoded {
        // GH issue #16 — SVG normally renders at destination device
        // size via `render_svg_to_rgba` in `paint_image`; this fallback
        // (a caller without a destination rect) renders at the CSS
        // intrinsic size instead of degrading to nothing.
        DecodedImage::Svg(doc) => render_svg_to_rgba(doc, doc.width, doc.height),
        DecodedImage::Pdf(carrier) => render_pdf_placeholder_rgba(
            carrier.placed.width_pt as f32,
            carrier.placed.height_pt as f32,
        ),
        other => otisk_image::decode_to_rgba8(other),
    }
}

/// GH #79 — the preview's stand-in for a placed PDF page.
///
/// ## Why a placeholder and not nothing
///
/// The print backend splices the source page in as a Form XObject and the
/// logo appears. This backend has no PDF rasteriser, and cannot get one:
/// the published `@otisk/preview` bundle targets
/// `wasm32-unknown-unknown`, where pdfium/mupdf are not available and
/// `lopdf` does not even compile. So the preview cannot show the artwork.
///
/// That leaves three options, and only one of them is honest. Painting
/// nothing makes the preview *silently* wrong — an author looking at a
/// blank corner cannot tell "the logo is missing" from "the logo did not
/// load" from "there is no logo here", and a print/preview divergence the
/// viewer cannot see is the failure mode Issue 297 exists to prevent.
/// Guessing at the artwork is worse. Painting a panel that is
/// unmistakably not final, at **exactly** the rectangle the logo will
/// occupy, keeps everything the preview does know — position, size,
/// `object-fit` result, aspect ratio, z-order, clipping — and is visibly
/// wrong about only the thing it cannot know.
///
/// Listed under "Documented degradations" in `docs/raster-preview.md`.
///
/// ## The pattern
///
/// 8-pixel diagonal stripes in two greys, inside a one-pixel border. All
/// integer arithmetic on the pixel index, so it is byte-identical native
/// and under `wasm32-unknown-unknown` like every other plane this backend
/// builds.
fn render_pdf_placeholder_rgba(dest_w: f32, dest_h: f32) -> Option<RgbaSource> {
    let w = (dest_w.ceil() as u32).clamp(1, MAX_RASTER_DIM);
    let h = (dest_h.ceil() as u32).clamp(1, MAX_RASTER_DIM);
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for y in 0..h {
        for x in 0..w {
            let edge = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
            let px = if edge {
                [0x78, 0x78, 0x78, 0xFF]
            } else if ((x + y) / 8) % 2 == 0 {
                [0xE6, 0xE6, 0xE6, 0xFF]
            } else {
                [0xCD, 0xCD, 0xCD, 0xFF]
            };
            rgba.extend_from_slice(&px);
        }
    }
    Some(RgbaSource {
        width: w,
        height: h,
        rgba,
    })
}

/// GH issue #16 — rasterise an SVG carrier to straight RGBA8 at
/// `dest_w × dest_h` device pixels via resvg, so `<img src="*.svg">`,
/// `background-image: url(*.svg)`, and inline `<svg>` paint in the
/// raster preview (previously a documented no-op).
///
/// The tree is scaled from its usvg render viewport (`tree.size()`) to
/// the destination rect non-uniformly — the same stretch `draw_image`
/// applies to raster sources, and the same `cm` the PDF backend's Form
/// XObject invocation encodes — so preview geometry matches print.
/// Rendering happens at the *device* size (not the CSS intrinsic size)
/// so vectors stay crisp at any preview `scale`.
///
/// Returns `None` for degenerate destination or viewport sizes; the
/// caller skips the fragment (best-effort contract of this backend).
fn render_svg_to_rgba(
    doc: &otisk_svg::SvgDocument,
    dest_w: f32,
    dest_h: f32,
) -> Option<RgbaSource> {
    let (w, h) = svg_device_size((dest_w, dest_h))?;
    render_svg_tree_to_rgba(&doc.tree, w, h)
}

/// [`render_svg_to_rgba`] for a tree already sized to `w` x `h` device
/// pixels.
fn render_svg_tree_to_rgba(tree: &resvg::usvg::Tree, w: u32, h: u32) -> Option<RgbaSource> {
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let mut pm = Pixmap::new(w, h)?;
    let transform = Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    resvg::render(tree, transform, &mut pm.as_mut());
    // `RgbaSource` carries straight (non-premultiplied) RGBA —
    // `premultiplied` converts it on the way back into tiny-skia.
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for px in pm.pixels() {
        let c = px.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    Some(RgbaSource {
        width: w,
        height: h,
        rgba,
    })
}

/// A straight-RGBA source as a premultiplied tiny-skia [`Pixmap`], so it can
/// be drawn with tiny-skia's scaling and clip via a shader, which is both
/// faster and higher quality than a hand-rolled loop. `None` for an empty
/// source.
fn premultiplied(src: &RgbaSource) -> Option<Pixmap> {
    if src.width == 0 || src.height == 0 {
        return None;
    }
    let mut src_pm = Pixmap::new(src.width, src.height)?;
    // tiny-skia wants premultiplied; copy straight RGBA then premultiply.
    {
        let data = src_pm.data_mut();
        for (i, px) in src.rgba.as_chunks::<4>().0.iter().enumerate() {
            let a = px[3];
            let af = f32::from(a) / 255.0;
            data[i * 4] = (f32::from(px[0]) * af).round() as u8;
            data[i * 4 + 1] = (f32::from(px[1]) * af).round() as u8;
            data[i * 4 + 2] = (f32::from(px[2]) * af).round() as u8;
            data[i * 4 + 3] = a;
        }
    }
    Some(src_pm)
}

/// Draw a premultiplied source pixmap stretched onto `dest` (device
/// geometry), placed on the target by `ctm`, at constant alpha `opacity`.
fn draw_image(
    pixmap: &mut Pixmap,
    src: &Pixmap,
    dest: SkRect,
    ctm: Transform,
    clip: Option<&Clip>,
    opacity: f32,
) {
    let sx = dest.width() / src.width() as f32;
    let sy = dest.height() / src.height() as f32;
    if !(sx.is_finite() && sy.is_finite()) || sx <= 0.0 || sy <= 0.0 {
        return;
    }
    let placement = Transform::from_row(sx, 0.0, 0.0, sy, dest.left(), dest.top());
    // GH issue #30 — the bound and the rounded coverage resolve to the
    // one mask tiny-skia takes.
    let mask = clip.and_then(|c| c.full_mask(pixmap.width(), pixmap.height()));
    if ctm.is_identity() {
        let paint = PixmapPaint {
            opacity,
            blend_mode: BlendMode::SourceOver,
            quality: tiny_skia::FilterQuality::Bilinear,
        };
        pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, placement, mask.as_deref());
        return;
    }
    // `draw_pixmap` fills its rectangle without anti-aliasing, which is
    // invisible on the pixel grid and a staircase on a rotated edge, so a
    // transformed image fills an anti-aliased rectangle with the image as
    // its pattern instead.
    let paint = Paint {
        shader: tiny_skia::Pattern::new(
            src.as_ref(),
            tiny_skia::SpreadMode::Pad,
            tiny_skia::FilterQuality::Bilinear,
            opacity,
            placement,
        ),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_rect(dest, &paint, ctm, mask.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{
        BorderEdge, BorderEdges, BorderFragment, PlacedGlyph, RectFragment, ShadowFragment,
    };
    use crate::geometry::PageSize;
    use crate::Page;
    use otisk_style::computed::style::{BorderRadii, BorderStyle, CornerRadius};
    use otisk_style::css::value::{Color, Rgb};
    use std::collections::BTreeMap;

    fn icc() -> IccProfileRegistry {
        IccProfileRegistry::new(BTreeMap::new())
    }

    /// Issue 367 — `orient_rgba` applies a 90° CW rotation (EXIF
    /// orientation 6). A horizontal `red | green` stored strip becomes a
    /// vertical `red / green` display strip with swapped dims.
    #[test]
    fn issue_367_orient_rgba_90cw() {
        use crate::fragment::ImagePlacementOrientation;
        // 2×1 stored: red at (0,0), green at (1,0).
        let src = RgbaSource {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };
        let out = orient_rgba(&src, ImagePlacementOrientation::from_exif(6));
        assert_eq!((out.width, out.height), (1, 2), "90° swaps axes");
        // Display (0,0) = red (the left/first stored pixel rotates to top).
        assert_eq!(&out.rgba[0..4], &[255, 0, 0, 255]);
        // Display (0,1) = green.
        assert_eq!(&out.rgba[4..8], &[0, 255, 0, 255]);
    }

    /// Issue 367 — `orient_rgba` round-trips: correcting a buffer that
    /// was stored with the *inverse* of a correction yields the
    /// original upright buffer, for every EXIF orientation.
    #[test]
    fn issue_367_orient_rgba_roundtrip_all_exif() {
        use crate::fragment::ImagePlacementOrientation;
        // 3×2 upright reference with distinct per-pixel colours.
        let (w, h) = (3_u32, 2_u32);
        let upright: Vec<u8> = (0..w * h)
            .flat_map(|i| [i as u8 * 40, 255 - i as u8 * 40, 128, 255])
            .collect();
        for ori in 1..=8 {
            let corr = ImagePlacementOrientation::from_exif(ori);
            // The "stored" buffer is the upright passed through the
            // inverse correction; applying the correction must recover
            // the upright. Build the inverse by brute search over the 8
            // dihedral combos.
            let inverse = (0..4)
                .flat_map(|qt| {
                    [false, true].map(move |fl| ImagePlacementOrientation {
                        quarter_turns: qt,
                        flip_horizontal: fl,
                    })
                })
                .find(|cand| {
                    let stored = orient_rgba(
                        &RgbaSource {
                            width: w,
                            height: h,
                            rgba: upright.clone(),
                        },
                        *cand,
                    );
                    let back = orient_rgba(&stored, corr);
                    back.width == w && back.height == h && back.rgba == upright
                });
            assert!(
                inverse.is_some(),
                "orientation {ori} has no recoverable inverse"
            );
        }
    }

    fn empty_ctx(
        fonts: &[Arc<FontFace>],
    ) -> (
        Vec<otisk_box_tree::tree::DocumentImage>,
        IccProfileRegistry,
        &[Arc<FontFace>],
    ) {
        (Vec::new(), icc(), fonts)
    }

    fn rect_page(fill: Color) -> Page {
        let mut p = Page {
            size: PageSize::custom(100.0, 50.0),
            ..Page::default()
        };
        p.fragments.push(Fragment::Rect(RectFragment {
            x: 10.0,
            y: 10.0,
            w: 30.0,
            h: 20.0,
            fill: Some(fill),
            spot: None,
            overprint_fill: None,
            radii: BorderRadii::default(),
        }));
        p
    }

    fn pixel(page_rgba: &RasterPage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * page_rgba.width_px + x) * 4) as usize;
        [
            page_rgba.rgba[i],
            page_rgba.rgba[i + 1],
            page_rgba.rgba[i + 2],
            page_rgba.rgba[i + 3],
        ]
    }

    /// GH issue #30 — the reporter's repro, as a test: rasterising the
    /// same box at several radii must not produce one identical buffer.
    ///
    /// `0` / `10pt` / `30pt` on a 60pt box hashed byte-identically on
    /// 1.7.0, which is what made a square disc indistinguishable from a
    /// round one. The fill is red on white paper so a cut-away corner
    /// reads as paper rather than as more fill.
    #[test]
    fn gh30_border_radius_paints_rounded_background() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let disc = |r: f32| {
            let mut page = Page {
                size: PageSize::custom(100.0, 100.0),
                ..Page::default()
            };
            page.fragments.push(Fragment::Rect(RectFragment {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 60.0,
                fill: Some(Color::Rgb(Rgb {
                    r: 204,
                    g: 0,
                    b: 0,
                    a: 255,
                })),
                spot: None,
                overprint_fill: None,
                radii: BorderRadii {
                    top_left: CornerRadius::circular(r),
                    top_right: CornerRadius::circular(r),
                    bottom_right: CornerRadius::circular(r),
                    bottom_left: CornerRadius::circular(r),
                },
            }));
            render_page(&page, 1.0, &ctx).expect("renders")
        };

        // Device px == pt at scale 1.0, so the box spans 20..80 and a
        // 30pt radius inscribes a circle in it.
        let square = disc(0.0);
        let slight = disc(10.0);
        let round = disc(30.0);

        assert_eq!(
            pixel(&square, 21, 21),
            [204, 0, 0, 255],
            "control: a square box paints its corner"
        );
        assert_eq!(
            pixel(&round, 50, 50),
            [204, 0, 0, 255],
            "the rounded box still paints its centre"
        );
        // Box corner (21,21) is ~41pt from the centre, outside the r=30
        // disc: paper, not fill.
        assert_eq!(
            pixel(&round, 21, 21),
            [255, 255, 255, 255],
            "the radius cuts the corner away"
        );
        // The whole point of the issue: these are three different
        // pictures, not one buffer under three declarations.
        assert_ne!(
            round.rgba, square.rgba,
            "a 30pt radius must not rasterise identically to 0 (GH #30)"
        );
        assert_ne!(
            slight.rgba, square.rgba,
            "a 10pt radius must not rasterise identically to 0 (GH #30)"
        );
        assert_ne!(
            slight.rgba, round.rgba,
            "10pt and 30pt radii must not rasterise identically (GH #30)"
        );
    }

    /// GH issue #30 — a rounded box's border follows the silhouette
    /// rather than boxing it in a square frame.
    ///
    /// The failure this guards is specific: with a rounded background
    /// and a square frame, the box's corner shows a wedge of bare paper
    /// between the two, and the frame's corner sits outside the shape
    /// entirely.
    #[test]
    fn gh30_rounded_border_follows_the_silhouette() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let blue = Color::Rgb(Rgb {
            r: 0,
            g: 0,
            b: 255,
            a: 255,
        });
        let radii = BorderRadii {
            top_left: CornerRadius::circular(30.0),
            top_right: CornerRadius::circular(30.0),
            bottom_right: CornerRadius::circular(30.0),
            bottom_left: CornerRadius::circular(30.0),
        };
        let edge = || BorderEdge {
            width: 4.0,
            style: BorderStyle::Solid,
            color: blue.clone(),
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::Border(BorderFragment {
            x: 20.0,
            y: 20.0,
            w: 60.0,
            h: 60.0,
            edges: BorderEdges {
                top: edge(),
                right: edge(),
                bottom: edge(),
                left: edge(),
            },
            radii,
            overprint_stroke: None,
        }));
        let out = render_page(&page, 2.0, &ctx).expect("renders");

        // The box corner (pt 20,20 → device 40,40) is outside a r=30
        // silhouette: a square frame would ink it, the rounded one does
        // not.
        assert_eq!(
            pixel(&out, 40, 40),
            [255, 255, 255, 255],
            "no ink at the square corner the radius removed"
        );
        // The top edge's midpoint (pt 50,20 → device 100,40) is on the
        // silhouette and carries the stroke.
        let mid = pixel(&out, 100, 40);
        assert!(
            mid[2] > 200 && mid[0] < 60,
            "the straight run of the border still paints, got {mid:?}"
        );
        // The arc at 45° — pt (50,50) + r=30 at 225° ≈ (28.8, 28.8),
        // device (57.6, 57.6) — is where a square frame paints nothing
        // and the rounded one paints.
        let arc = pixel(&out, 58, 58);
        assert!(
            arc[2] > 200 && arc[0] < 60,
            "the corner arc paints, got {arc:?}"
        );
    }

    /// GH issue #30 — `clip-path: inset(… round …)` clips to the rounded
    /// path, not to its bounding box.
    ///
    /// The PDF emitter clips to the traced path (`trace_clip_inset_path`),
    /// so a preview that clipped to the bbox showed, in the four corners,
    /// content the print artifact drops.
    #[test]
    fn gh30_rounded_inset_clip_cuts_the_corners() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let black = Color::Rgb(Rgb {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        });
        // A page-covering black ground, then a white square painted
        // inside a rounded inset clip. The square itself has no radius:
        // any rounding in the output comes from the clip alone.
        let page_with = |radii: Option<BorderRadii>| {
            let mut page = Page {
                size: PageSize::custom(100.0, 100.0),
                ..Page::default()
            };
            page.fragments.push(Fragment::Rect(RectFragment {
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 100.0,
                fill: Some(black.clone()),
                spot: None,
                overprint_fill: None,
                radii: BorderRadii::default(),
            }));
            page.fragments.push(Fragment::ClipBeginInset {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 60.0,
                radii,
            });
            page.fragments.push(Fragment::Rect(RectFragment {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 60.0,
                fill: Some(Color::Rgb(Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: 255,
                })),
                spot: None,
                overprint_fill: None,
                radii: BorderRadii::default(),
            }));
            page.fragments.push(Fragment::ClipPathEnd);
            render_page(&page, 2.0, &ctx).expect("renders")
        };

        let rounded = page_with(Some(BorderRadii {
            top_left: CornerRadius::circular(30.0),
            top_right: CornerRadius::circular(30.0),
            bottom_right: CornerRadius::circular(30.0),
            bottom_left: CornerRadius::circular(30.0),
        }));
        let square = page_with(None);

        // Clip centre (pt 50,50 → device 100,100): painted either way.
        assert_eq!(
            pixel(&rounded, 100, 100),
            [255, 255, 255, 255],
            "the clip's interior still paints"
        );
        // Clip corner (pt 21,21 → device 42,42): inside the bbox, outside
        // the r=30 rounded shape.
        assert_eq!(
            pixel(&square, 42, 42),
            [255, 255, 255, 255],
            "control: a square inset clip keeps its corner"
        );
        assert_eq!(
            pixel(&rounded, 42, 42),
            [0, 0, 0, 255],
            "a rounded inset clip cuts the corner, as the PDF clip does"
        );
    }

    /// GH issue #30 — the corner a radius cuts away is genuinely
    /// unpainted, tested against a contrasting page background so
    /// "rounded" cannot be confused with "white on white".
    #[test]
    fn gh30_border_radius_corner_is_unpainted() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let black = Color::Rgb(Rgb {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        });
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        // Page-covering black ground, then a white disc on top.
        page.fragments.push(Fragment::Rect(RectFragment {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
            fill: Some(black),
            spot: None,
            overprint_fill: None,
            radii: BorderRadii::default(),
        }));
        page.fragments.push(Fragment::Rect(RectFragment {
            x: 20.0,
            y: 20.0,
            w: 60.0,
            h: 60.0,
            fill: Some(Color::Rgb(Rgb {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            })),
            spot: None,
            overprint_fill: None,
            radii: BorderRadii {
                top_left: CornerRadius::circular(30.0),
                top_right: CornerRadius::circular(30.0),
                bottom_right: CornerRadius::circular(30.0),
                bottom_left: CornerRadius::circular(30.0),
            },
        }));
        let out = render_page(&page, 2.0, &ctx).expect("renders");
        // Centre of the disc (pt 50,50 → device 100,100): white.
        assert_eq!(
            pixel(&out, 100, 100),
            [255, 255, 255, 255],
            "disc centre paints the fill"
        );
        // Box corner (pt 21,21 → device 42,42): ~41pt from the centre,
        // outside the r=30 disc — the black ground must show through.
        assert_eq!(
            pixel(&out, 42, 42),
            [0, 0, 0, 255],
            "the radius cuts the corner away rather than filling it"
        );
        // Edge midpoint (pt 50,21 → device 100,42): inside the disc,
        // 29pt from the centre — still the fill.
        assert_eq!(
            pixel(&out, 100, 42),
            [255, 255, 255, 255],
            "the edge midpoint stays painted"
        );
    }

    /// GH issue #16 — an SVG `DocumentImage` (the `<img src="*.svg">` /
    /// inline `<svg>` carrier) paints via the resvg pass instead of the
    /// former silent no-op.
    #[test]
    fn gh16_svg_image_paints_in_preview() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="50" cy="50" r="45" fill="#ff0000"/></svg>"##;
        let decoded = otisk_image::decode_svg(
            svg,
            &otisk_svg::SvgCascade::default(),
            fontdb::Database::new(),
        )
        .expect("svg decodes");
        let images = vec![otisk_box_tree::tree::DocumentImage {
            url: "inline.svg".into(),
            decoded,
            icc_pool_idx: 0,
            image_rendering: Default::default(),
        }];
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &images,
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments
            .push(Fragment::Image(crate::fragment::ImageFragment {
                x: 10.0,
                y: 10.0,
                w: 80.0,
                h: 80.0,
                clip_box: None,
                image_idx: otisk_box_tree::tree::ImageId(0),
                orientation: Default::default(),
            }));
        let out = render_page(&page, 2.0, &ctx).expect("renders");
        // Circle centre (page pt 50,50 → device 100,100): red.
        let c = pixel(&out, 100, 100);
        assert!(
            c[0] > 200 && c[1] < 60 && c[2] < 60,
            "svg circle centre paints red, got {c:?}"
        );
        // Outside the circle but inside the dest rect (corner of the
        // 80×80 box, outside r=45 of the viewBox): white paper shows
        // through the transparent SVG background.
        let bg = pixel(&out, 24, 24);
        assert_eq!(bg, [255, 255, 255, 255], "svg background transparent");
        // Outside the dest rect entirely: white paper.
        let paper = pixel(&out, 5, 5);
        assert_eq!(paper, [255, 255, 255, 255], "paper stays white");
    }

    /// GH issue #16 — the same SVG carrier paints through the
    /// `background-image` tiling path.
    #[test]
    fn gh16_svg_background_image_paints() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#0000ff"/></svg>"##;
        let decoded = otisk_image::decode_svg(
            svg,
            &otisk_svg::SvgCascade::default(),
            fontdb::Database::new(),
        )
        .expect("svg decodes");
        let images = vec![otisk_box_tree::tree::DocumentImage {
            url: "tile.svg".into(),
            decoded,
            icc_pool_idx: 0,
            image_rendering: Default::default(),
        }];
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &images,
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::BackgroundImage(
            crate::fragment::BackgroundImageFragment {
                clip_x: 10.0,
                clip_y: 10.0,
                clip_w: 40.0,
                clip_h: 40.0,
                tile_x: 10.0,
                tile_y: 10.0,
                tile_w: 20.0,
                tile_h: 20.0,
                image_idx: otisk_box_tree::tree::ImageId(0),
                tile: BackgroundTile::Repeat,
                pos_x: 0.0,
                pos_y: 0.0,
            },
        ));
        let out = render_page(&page, 1.0, &ctx).expect("renders");
        // Inside the clip box (both first and repeated tile): blue.
        for (x, y) in [(20, 20), (45, 45)] {
            let c = pixel(&out, x, y);
            assert!(
                c[2] > 200 && c[0] < 60 && c[1] < 60,
                "svg bg tile paints blue at ({x},{y}), got {c:?}"
            );
        }
        // Outside the clip: paper.
        let paper = pixel(&out, 60, 60);
        assert_eq!(paper, [255, 255, 255, 255], "clip respected");
    }

    #[test]
    fn dimensions_follow_scale() {
        let page = rect_page(Color::Rgb(Rgb::new(255, 0, 0)));
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let (images, icc, fonts) = empty_ctx(&fonts);
        let ctx = RasterContext {
            fonts_used: fonts,
            images: &images,
            icc: &icc,
        };
        // 100x50 pt at scale 2 → 200x100 px.
        let out = render_page(&page, 2.0, &ctx).expect("renders");
        assert_eq!(out.width_px, 200);
        assert_eq!(out.height_px, 100);
        assert_eq!(out.rgba.len(), 200 * 100 * 4);
    }

    #[test]
    fn rect_paints_its_colour_and_leaves_paper_white() {
        let page = rect_page(Color::Rgb(Rgb::new(255, 0, 0)));
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let (images, icc, fonts) = empty_ctx(&fonts);
        let ctx = RasterContext {
            fonts_used: fonts,
            images: &images,
            icc: &icc,
        };
        let out = render_page(&page, 1.0, &ctx).expect("renders");
        // Inside the rect (centre at ~25, 20): red.
        let c = pixel(&out, 25, 20);
        assert!(
            c[0] > 200 && c[1] < 60 && c[2] < 60,
            "rect centre red, got {c:?}"
        );
        // Corner of the page: white paper.
        let bg = pixel(&out, 1, 1);
        assert_eq!(bg, [255, 255, 255, 255], "paper stays white");
    }

    #[test]
    fn cmyk_rect_collapses_to_srgb_preview() {
        // device-cmyk(0,0,0,1) → black preview.
        let page = rect_page(Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 1.0,
            mode: otisk_style::css::value::CmykMode::Device,
        });
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let (images, icc, fonts) = empty_ctx(&fonts);
        let ctx = RasterContext {
            fonts_used: fonts,
            images: &images,
            icc: &icc,
        };
        let out = render_page(&page, 1.0, &ctx).expect("renders");
        let c = pixel(&out, 25, 20);
        assert!(
            c[0] < 60 && c[1] < 60 && c[2] < 60,
            "k=1 collapses dark, got {c:?}"
        );
    }

    #[test]
    fn zero_scale_is_clamped_not_degenerate() {
        let page = rect_page(Color::Rgb(Rgb::new(0, 0, 0)));
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let (images, icc, fonts) = empty_ctx(&fonts);
        let ctx = RasterContext {
            fonts_used: fonts,
            images: &images,
            icc: &icc,
        };
        // scale 0 / NaN clamps to 1.0 rather than producing a 0-px page.
        let out = render_page(&page, 0.0, &ctx).expect("clamped to scale 1");
        assert_eq!(out.width_px, 100);
        assert_eq!(out.height_px, 50);
    }

    #[test]
    fn border_top_edge_paints() {
        let mut page = Page {
            size: PageSize::custom(60.0, 60.0),
            ..Page::default()
        };
        let edge = BorderEdge {
            width: 4.0,
            style: BorderStyle::Solid,
            color: Color::Rgb(Rgb::new(0, 0, 255)),
        };
        let none = BorderEdge {
            width: 0.0,
            style: BorderStyle::None,
            color: Color::Rgb(Rgb::new(0, 0, 0)),
        };
        page.fragments.push(Fragment::Border(BorderFragment {
            x: 10.0,
            y: 10.0,
            w: 40.0,
            h: 40.0,
            edges: BorderEdges {
                top: edge,
                right: none.clone(),
                bottom: none.clone(),
                left: none,
            },
            radii: BorderRadii::default(),
            overprint_stroke: None,
        }));
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let (images, icc, fonts) = empty_ctx(&fonts);
        let ctx = RasterContext {
            fonts_used: fonts,
            images: &images,
            icc: &icc,
        };
        let out = render_page(&page, 1.0, &ctx).expect("renders");
        // Top edge band (y in 10..14) is blue at x=30.
        let c = pixel(&out, 30, 11);
        assert!(c[2] > 200 && c[0] < 60, "top border blue, got {c:?}");
        // Below the top edge (y=30) is white (no other edge painted).
        let inside = pixel(&out, 30, 30);
        assert_eq!(inside, [255, 255, 255, 255]);
    }

    #[test]
    fn glyph_outline_produces_coverage() {
        // Use the bundled font face so we exercise the real outline path.
        let face = FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES)
            .expect("bundled default font parses");
        let fonts: Vec<Arc<FontFace>> = vec![Arc::new(face)];
        // Shape a single 'H' glyph id by asking the face for its gid.
        let gid = fonts[0]
            .face
            .glyph_index('H')
            .expect("bundled font has 'H'")
            .0;
        let mut page = Page {
            size: PageSize::custom(40.0, 40.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::Glyph(PlacedGlyph {
            x: 5.0,
            y: 5.0,
            glyph: otisk_layout::inline::GlyphFragment {
                x: 5.0,
                glyph_id: u32::from(gid),
                advance: 20.0,
                font_handle: otisk_layout::inline::FontHandle(0),
                color: Color::Rgb(Rgb::new(0, 0, 0)),
                font_size_pt: 24.0,
                codepoint: Some('H' as u32),
                additional_codepoints: Vec::new(),
                page_counter: None,
                target_counter: None,
                link_box: None,
                baseline_shift_pt: 0.0,
                y_offset_pt: 0.0,
                text_decoration: otisk_style::computed::style::TextDecorationLine::None,
                text_decoration_color: None,
                text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
                text_decoration_thickness: None,
                text_underline_offset: None,
                is_break_hyphen: false,
                is_word_space: false,
                gpos_x_offset_pt: 0.0,
                gpos_y_offset_pt: 0.0,
                leader: None,
            },
            overprint_fill: None,
        }));
        let images: Vec<otisk_box_tree::tree::DocumentImage> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &images,
            icc: &icc,
        };
        let out = render_page(&page, 3.0, &ctx).expect("renders");
        // Count non-white pixels — the glyph must produce *some*
        // coverage.
        let dark = out
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] < 200 && p[3] > 0)
            .count();
        assert!(
            dark > 20,
            "glyph 'H' produced too little coverage: {dark} px"
        );
    }

    /// Issue 360 — `DecodedImage::Indexed` previews via palette
    /// lookup: a 4×2, 2-bit plane (row 0 indices 0,1,2,3 / row 1
    /// 3,2,1,0) over an RGBW palette expands to the exact RGBA
    /// pixels, with out-of-range indices clamped like a PDF reader
    /// clamps values above hival.
    #[test]
    fn issue_360_indexed_preview_expands_via_palette() {
        let palette = vec![255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let packed = [0x1Bu8, 0xE4]; // [0,1,2,3] / [3,2,1,0] at 2 bpp
        let decoded = DecodedImage::Indexed {
            width: 4,
            height: 2,
            bits_per_component: 2,
            palette,
            index_bytes: miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6),
        };
        let src = decode_to_rgba(&decoded).expect("indexed preview");
        assert_eq!((src.width, src.height), (4, 2));
        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            255, 0, 0, 255,  0, 255, 0, 255,  0, 0, 255, 255,  255, 255, 255, 255,
            255, 255, 255, 255,  0, 0, 255, 255,  0, 255, 0, 255,  255, 0, 0, 255,
        ];
        assert_eq!(src.rgba, expected);
    }

    /// GH #83: the second paint of an unchanged image reuses the cached
    /// pixmap, and nothing outside the key's bytes can alias two images:
    /// the same index plane read as 4 x 2 and as 2 x 4, or placed with a
    /// different orientation, gets its own entry.
    #[test]
    fn gh83_pixmap_cache_hits_on_identical_images_only() {
        use crate::fragment::ImagePlacementOrientation;
        let indexed = |width, height| DecodedImage::Indexed {
            width,
            height,
            bits_per_component: 8,
            // A palette no other test uses, so a parallel test cannot have
            // filled these entries first.
            palette: vec![83, 0, 0, 0, 83, 0, 0, 0, 83, 83, 83, 83],
            index_bytes: miniz_oxide::deflate::compress_to_vec_zlib(&[0, 1, 2, 3, 3, 2, 1, 0], 6),
        };
        let upright = ImagePlacementOrientation::default();
        let first = oriented_pixmap_cached(&indexed(4, 2), upright, (4.0, 2.0)).expect("decodes");
        let again = oriented_pixmap_cached(&indexed(4, 2), upright, (4.0, 2.0)).expect("decodes");
        assert!(Arc::ptr_eq(&first, &again), "an identical image must hit");

        let tall = oriented_pixmap_cached(&indexed(2, 4), upright, (2.0, 4.0)).expect("decodes");
        assert_eq!((tall.width(), tall.height()), (2, 4));

        let turned = oriented_pixmap_cached(
            &indexed(4, 2),
            ImagePlacementOrientation::from_exif(6),
            (2.0, 4.0),
        )
        .expect("decodes");
        assert_eq!((turned.width(), turned.height()), (2, 4));
        assert!(!Arc::ptr_eq(&tall, &turned));
    }

    fn gradient_jpeg(w: u32, h: u32) -> DecodedImage {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                ((x + y) % 256) as u8,
            ])
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&img)
            .expect("encode");
        otisk_image::decode(&bytes).expect("decode")
    }

    /// GH #83: the reduction is the largest that still covers the
    /// destination on both axes, compared in stored orientation.
    #[test]
    fn gh83_jpeg_reduction_covers_the_destination() {
        use crate::fragment::ImagePlacementOrientation;
        let jpeg = gradient_jpeg(800, 400);
        let upright = ImagePlacementOrientation::default();
        assert_eq!(jpeg_reduction(&jpeg, upright, (100.0, 50.0)), 8);
        assert_eq!(jpeg_reduction(&jpeg, upright, (100.5, 50.0)), 4);
        assert_eq!(jpeg_reduction(&jpeg, upright, (400.0, 10.0)), 2);
        assert_eq!(jpeg_reduction(&jpeg, upright, (401.0, 10.0)), 1);
        // Turned a quarter: displayed 400 x 800, so a 50 x 100 box fits 1/8,
        // while 100 x 50 needs the stored height (400) to cover 100.
        let turned = ImagePlacementOrientation::from_exif(6);
        assert_eq!(jpeg_reduction(&jpeg, turned, (50.0, 100.0)), 8);
        assert_eq!(jpeg_reduction(&jpeg, turned, (100.0, 50.0)), 4);
        // Other codecs never reduce.
        let png = DecodedImage::LowBitGray {
            width: 800,
            height: 400,
            bits_per_component: 1,
            gray_bytes: Vec::new(),
        };
        assert_eq!(jpeg_reduction(&png, upright, (1.0, 1.0)), 1);
    }

    /// GH #83: a reduced decode is the full image at a lower resolution:
    /// every 8 x 8 block of the full decode averages to within a few levels
    /// of the matching pixel of the 1/8 decode.
    #[test]
    fn gh83_reduced_jpeg_decode_matches_a_downscaled_full_decode() {
        let DecodedImage::Jpeg { bytes, .. } = gradient_jpeg(256, 128) else {
            unreachable!()
        };
        let full = decode_to_rgba(&otisk_image::decode(&bytes).unwrap()).unwrap();
        let small = decode_jpeg_reduced(&bytes, 8).expect("reduced decode");
        assert_eq!((small.width, small.height), (32, 16));
        let mut worst = 0_u32;
        for by in 0..16 {
            for bx in 0..32 {
                for c in 0..3 {
                    let mut sum = 0_u32;
                    for y in 0..8 {
                        for x in 0..8 {
                            let i = (((by * 8 + y) * 256 + bx * 8 + x) * 4 + c) as usize;
                            sum += u32::from(full.rgba[i]);
                        }
                    }
                    let got = u32::from(small.rgba[((by * 32 + bx) * 4 + c) as usize]);
                    worst = worst.max((sum / 64).abs_diff(got));
                }
            }
        }
        assert!(
            worst <= 6,
            "1/8 decode strays {worst} levels from the block mean"
        );
    }

    /// GH #92: an SVG whose `<image href="asset:photo">` resolves to
    /// `jpeg`, parsed the way an inline `<svg>` is.
    fn svg_with_jpeg(markup: &str, jpeg: &[u8]) -> otisk_svg::SvgDocument {
        let mut resolver = otisk_asset::InMemoryResolver::new();
        resolver.add("asset:photo", jpeg.to_vec());
        match otisk_image::decode_svg_with_resolver(
            markup.as_bytes(),
            &otisk_svg::SvgCascade::default(),
            fontdb::Database::new(),
            Some(&resolver),
        )
        .expect("svg decodes")
        {
            DecodedImage::Svg(doc) => doc,
            _ => unreachable!(),
        }
    }

    fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let DecodedImage::Jpeg { bytes, .. } = gradient_jpeg(w, h) else {
            unreachable!()
        };
        bytes
    }

    /// A photo-like JPEG: smooth ramps only. [`gradient_jpeg`]'s blue
    /// channel wraps every 256 px, a hard edge that a bicubic draw from
    /// full size aliases and a reduced decode averages, so it cannot
    /// compare the two renders' colours.
    fn smooth_jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                ((x * h + y * w) * 255 / (2 * w * h)) as u8,
            ])
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&img)
            .expect("encode");
        bytes
    }

    const GH92_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><image href="asset:photo" x="0" y="0" width="100" height="100" preserveAspectRatio="xMidYMid slice"/><rect x="20" y="30" width="40" height="20" fill="#0000ff" transform="rotate(15 50 50)"/></svg>"##;

    /// GH #92: the rendered SVG is cached by content, so a second decode of
    /// the same markup and image hits, and other image bytes, other markup
    /// or another device size miss.
    #[test]
    fn gh92_svg_render_is_cached_by_content() {
        // Markup no other test uses. The cache of parsed SVGs is shared by the
        // whole process and holds one entry per markup, so a parallel test
        // that parses the same markup with another photo would replace this
        // test's entry between two lookups.
        let svg = GH92_SVG.replace("rotate(15", "rotate(17");
        let photo = jpeg_bytes(192, 92);
        let first = svg_pixmap_cached(&svg_with_jpeg(&svg, &photo), (40.0, 40.0)).unwrap();
        let again = svg_pixmap_cached(&svg_with_jpeg(&svg, &photo), (40.0, 40.0)).unwrap();
        assert!(
            Arc::ptr_eq(&first, &again),
            "a re-parsed identical SVG must hit"
        );

        let other =
            svg_pixmap_cached(&svg_with_jpeg(&svg, &jpeg_bytes(192, 93)), (40.0, 40.0)).unwrap();
        assert!(!Arc::ptr_eq(&first, &other), "other image bytes must miss");

        let bigger = svg_pixmap_cached(&svg_with_jpeg(&svg, &photo), (41.0, 40.0)).unwrap();
        assert_eq!((bigger.width(), bigger.height()), (41, 40));

        // Other markup is another tree.
        let moved = GH92_SVG.replace("rotate(15", "rotate(16");
        let moved = svg_pixmap_cached(&svg_with_jpeg(&moved, &photo), (40.0, 40.0)).unwrap();
        assert!(!Arc::ptr_eq(&first, &moved), "a changed shape must miss");
    }

    /// GH #92: a JPEG the SVG draws at 1/8 of its size is rendered from a
    /// reduced decode, and the result is the full render at a lower source
    /// resolution: the same coverage everywhere (no geometry moved, the
    /// `slice` crop included) and colours within a few levels.
    #[test]
    fn gh92_reduced_svg_render_matches_the_full_render() {
        let doc = svg_with_jpeg(GH92_SVG, &smooth_jpeg_bytes(800, 400));
        // A 50 x 50 device box shows the slice-fitted 800 x 400 image at
        // 100 x 50, so 1/8 still covers it.
        let reduced =
            svg_tree_with_reduced_jpegs(&doc.tree, (50, 50)).expect("a 1/8 reduction applies");
        let full = render_svg_tree_to_rgba(&doc.tree, 50, 50).unwrap();
        let small = render_svg_tree_to_rgba(&reduced, 50, 50).unwrap();
        let (mut worst, mut total) = (0_u8, 0_u64);
        for (a, b) in full
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(small.rgba.as_chunks::<4>().0)
        {
            assert_eq!(a[3], b[3], "coverage must not move");
            for c in 0..3 {
                worst = worst.max(a[c].abs_diff(b[c]));
                total += u64::from(a[c].abs_diff(b[c]));
            }
        }
        // Measured: worst 3, mean 0.85.
        let mean = total as f64 / (50.0 * 50.0 * 3.0);
        assert!(
            worst <= 6 && mean <= 1.5,
            "reduced render strays: worst {worst}, mean {mean:.2}"
        );
    }

    /// GH #92: nothing is reduced when no JPEG is drawn small enough, or
    /// when the image is drawn nearest-neighbour (fewer source pixels would
    /// show).
    #[test]
    fn gh92_svg_reduction_only_when_it_cannot_show() {
        let doc = svg_with_jpeg(GH92_SVG, &jpeg_bytes(800, 400));
        // 200 x 200 shows the image at 400 x 200: 1/2 covers it, 1/4 not.
        assert!(svg_tree_with_reduced_jpegs(&doc.tree, (200, 200)).is_some());
        // 401 x 401 needs more than half the source height.
        assert!(svg_tree_with_reduced_jpegs(&doc.tree, (401, 401)).is_none());

        let speed = GH92_SVG.replace("<image ", r#"<image image-rendering="optimizeSpeed" "#);
        let doc = svg_with_jpeg(&speed, &jpeg_bytes(800, 400));
        assert!(svg_tree_with_reduced_jpegs(&doc.tree, (50, 50)).is_none());

        // A pattern fill: the image's transform is relative to the pattern,
        // so the 10x scale-up below is invisible to it. Never reduced.
        let pattern = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000" viewBox="0 0 100 100"><defs><pattern id="p" patternUnits="userSpaceOnUse" width="100" height="100"><image href="asset:photo" width="100" height="100"/></pattern></defs><rect width="100" height="100" fill="url(#p)"/></svg>"#;
        let doc = svg_with_jpeg(pattern, &jpeg_bytes(800, 800));
        assert!(svg_tree_with_reduced_jpegs(&doc.tree, (1000, 1000)).is_none());
    }

    /// Issue 360 — `DecodedImage::LowBitGray` previews by scaling the
    /// packed samples to 8 bits (1-bit: 0/255; 4-bit: v × 17).
    #[test]
    fn issue_360_low_bit_gray_preview_scales_samples() {
        let packed = [0x8Fu8]; // 4-bit samples [8, 15]
        let decoded = DecodedImage::LowBitGray {
            width: 2,
            height: 1,
            bits_per_component: 4,
            gray_bytes: miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6),
        };
        let src = decode_to_rgba(&decoded).expect("gray preview");
        assert_eq!(
            src.rgba,
            vec![136, 136, 136, 255, 255, 255, 255, 255],
            "8 → 136 (8×17), 15 → 255"
        );
    }

    /// Issue 362 — the preview painter honours the GPOS placement
    /// offsets exactly like the PDF emitter: `gpos_x_offset_pt` shifts
    /// the painted glyph right, `gpos_y_offset_pt` (+up) shifts it up
    /// in device (y-down) space. Pure-translation check: rendering the
    /// same glyph with `(+10pt, +5pt)` offsets at scale 3 moves the
    /// dark-pixel bounding box exactly `(+30, -15)` device px.
    #[test]
    fn issue_362_gpos_offsets_shift_painted_glyph() {
        fn glyph_page(gpos_x: f32, gpos_y: f32, gid: u16) -> Page {
            let mut page = Page {
                size: PageSize::custom(60.0, 60.0),
                ..Page::default()
            };
            page.fragments.push(Fragment::Glyph(PlacedGlyph {
                x: 5.0,
                y: 20.0,
                glyph: otisk_layout::inline::GlyphFragment {
                    x: 5.0,
                    glyph_id: u32::from(gid),
                    advance: 20.0,
                    font_handle: otisk_layout::inline::FontHandle(0),
                    color: Color::Rgb(Rgb::new(0, 0, 0)),
                    font_size_pt: 24.0,
                    codepoint: Some('H' as u32),
                    additional_codepoints: Vec::new(),
                    page_counter: None,
                    target_counter: None,
                    link_box: None,
                    baseline_shift_pt: 0.0,
                    y_offset_pt: 0.0,
                    text_decoration: otisk_style::computed::style::TextDecorationLine::None,
                    text_decoration_color: None,
                    text_decoration_style:
                        otisk_style::css::property::TextDecorationStyleValue::Solid,
                    text_decoration_thickness: None,
                    text_underline_offset: None,
                    is_break_hyphen: false,
                    is_word_space: false,
                    gpos_x_offset_pt: gpos_x,
                    gpos_y_offset_pt: gpos_y,
                    leader: None,
                },
                overprint_fill: None,
            }));
            page
        }
        /// Bounding box (min_x, min_y, max_x, max_y) of dark pixels.
        fn dark_bbox(out: &RasterPage) -> (u32, u32, u32, u32) {
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
            for y in 0..out.height_px {
                for x in 0..out.width_px {
                    let i = ((y * out.width_px + x) * 4) as usize;
                    if out.rgba[i] < 200 && out.rgba[i + 3] > 0 {
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }
            assert!(min_x != u32::MAX, "glyph must paint some coverage");
            (min_x, min_y, max_x, max_y)
        }

        let face = FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES)
            .expect("bundled default font parses");
        let fonts: Vec<Arc<FontFace>> = vec![Arc::new(face)];
        let gid = fonts[0]
            .face
            .glyph_index('H')
            .expect("bundled font has 'H'")
            .0;
        let images: Vec<otisk_box_tree::tree::DocumentImage> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &images,
            icc: &icc,
        };

        let base = render_page(&glyph_page(0.0, 0.0, gid), 3.0, &ctx).expect("renders");
        let shifted = render_page(&glyph_page(10.0, 5.0, gid), 3.0, &ctx).expect("renders");

        let (bx, by, bx2, by2) = dark_bbox(&base);
        let (sx, sy, sx2, sy2) = dark_bbox(&shifted);
        // +10pt x at scale 3 → +30 px right; +5pt y (up) → -15 px.
        assert_eq!(sx, bx + 30, "gpos x offset shifts paint right 30px");
        assert_eq!(sx2, bx2 + 30, "gpos x offset shifts paint right 30px");
        assert_eq!(sy + 15, by, "gpos y offset (+up) shifts paint up 15px");
        assert_eq!(sy2 + 15, by2, "gpos y offset (+up) shifts paint up 15px");
    }
    /// GH issue #36 — build a page carrying one black `box-shadow` over
    /// a 60pt box at `(20, 20)`, with the given per-corner radii and
    /// blur. At scale 1.0 device px == pt, so the shadow spans
    /// `20..80` on both axes and a corner pixel can be named directly.
    fn shadow_page(radii: BorderRadii, blur: f32) -> Page {
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::Shadow(ShadowFragment {
            x: 20.0,
            y: 20.0,
            w: 60.0,
            h: 60.0,
            blur_radius: blur,
            radii,
            color: Color::Rgb(Rgb {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            }),
            inset: false,
            clip: None,
        }));
        page
    }

    /// GH issue #36 — per-corner radii, clockwise from the top-left,
    /// the order `border-radius` is written in.
    fn corners(tl: f32, tr: f32, br: f32, bl: f32) -> BorderRadii {
        BorderRadii {
            top_left: CornerRadius::circular(tl),
            top_right: CornerRadius::circular(tr),
            bottom_right: CornerRadius::circular(br),
            bottom_left: CornerRadius::circular(bl),
        }
    }

    /// GH issue #36 — the sharp (`blur-radius: 0`) preview shadow
    /// rounds the corners the artifact rounds, not four copies of the
    /// top-left one.
    ///
    /// The two arms are the issue's own repro. `0 20pt 20pt 20pt`
    /// previewed a **completely square** shadow, because the seed read
    /// `radii.top_left` and the single-radius predicate short-circuited
    /// `true` on `rx <= 0` — one zero corner squared off the other
    /// three. `20pt 20pt 0 0` (a card or a tab) previewed all four
    /// corners rounded while the PDF rounded two. Both are asserted at
    /// the corner pixel, so a regression is a colour flip rather than a
    /// hash wobble.
    #[test]
    fn gh36_sharp_preview_shadow_rounds_each_corner_separately() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let paper = [255, 255, 255, 255];
        let ink = [0, 0, 0, 255];
        let render = |radii| render_page(&shadow_page(radii, 0.0), 1.0, &ctx).expect("renders");

        // Control: every corner rounded, so every corner pixel is
        // chipped away. (21, 21) is 26.2pt from the corner arc's centre
        // at (40, 40) — outside the r=20 quarter-ellipse.
        let all_round = render(corners(20.0, 20.0, 20.0, 20.0));
        for (x, y) in [(21, 21), (78, 21), (78, 78), (21, 78)] {
            assert_eq!(
                pixel(&all_round, x, y),
                paper,
                "a 20pt radius on every corner chips ({x}, {y})"
            );
        }

        // `border-radius: 0 20pt 20pt 20pt` — the square corner is the
        // top-left one, and *only* that one. Pre-#36 this previewed
        // square everywhere.
        let square_tl = render(corners(0.0, 20.0, 20.0, 20.0));
        assert_eq!(
            pixel(&square_tl, 21, 21),
            ink,
            "the 0 corner keeps its square shadow"
        );
        for (x, y) in [(78, 21), (78, 78), (21, 78)] {
            assert_eq!(
                pixel(&square_tl, x, y),
                paper,
                "one 0 corner must not square off ({x}, {y}) (GH #36)"
            );
        }

        // `border-radius: 20pt 20pt 0 0` — a card or a tab: rounded on
        // top, square along the bottom. Pre-#36 the bottom rounded too.
        let card = render(corners(20.0, 20.0, 0.0, 0.0));
        for (x, y) in [(21, 21), (78, 21)] {
            assert_eq!(
                pixel(&card, x, y),
                paper,
                "the top corners stay rounded ({x}, {y})"
            );
        }
        for (x, y) in [(78, 78), (21, 78)] {
            assert_eq!(
                pixel(&card, x, y),
                ink,
                "the bottom corners must not round (GH #36) ({x}, {y})"
            );
        }

        // And the three declarations are three pictures, not one buffer.
        assert_ne!(all_round.rgba, square_tl.rgba);
        assert_ne!(all_round.rgba, card.rgba);
        assert_ne!(square_tl.rgba, card.rgba);
    }

    /// GH issue #36 — the blurred arm seeds from the same per-corner
    /// predicate as the sharp one.
    ///
    /// The pair is chosen so the *old* code could not tell them apart:
    /// `20pt 0 20pt 20pt` and `20pt 20pt 20pt 20pt` share a top-left
    /// radius, so a seed reading `radii.top_left` produced one
    /// identical alpha plane for both. The differing corner is the
    /// top-right, and the assertion is directional — squaring a corner
    /// can only add coverage there, never remove it.
    #[test]
    fn gh36_blurred_preview_shadow_rounds_each_corner_separately() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let render = |radii| render_page(&shadow_page(radii, 6.0), 1.0, &ctx).expect("renders");
        let all_round = render(corners(20.0, 20.0, 20.0, 20.0));
        let square_tr = render(corners(20.0, 0.0, 20.0, 20.0));

        assert_ne!(
            all_round.rgba, square_tr.rgba,
            "a square top-right corner must not blur identically to a \
             rounded one just because top-left agrees (GH #36)"
        );

        // Darkness = shadow coverage. The square corner is covered at
        // least as much as the rounded one everywhere, and strictly
        // more somewhere in its own corner zone.
        let square_is_darker_at = |x, y| lightness(&square_tr, x, y) < lightness(&all_round, x, y);
        assert!(
            (60..80).any(|x| (21..40).any(|y| square_is_darker_at(x, y))),
            "squaring the top-right corner must darken that corner (GH #36)"
        );
        // The top-left corner zone is untouched by the change.
        for x in 21..38 {
            for y in 21..38 {
                assert_eq!(
                    pixel(&all_round, x, y),
                    pixel(&square_tr, x, y),
                    "the shared top-left radius must paint identically at ({x}, {y})"
                );
            }
        }
    }

    /// Red channel of a pixel — the shadow is pure black on white
    /// paper, so one channel is a faithful stand-in for coverage
    /// (higher = lighter = less shadow).
    fn lightness(page_rgba: &RasterPage, x: u32, y: u32) -> u8 {
        pixel(page_rgba, x, y)[0]
    }

    fn red() -> Color {
        Color::Rgb(Rgb {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        })
    }

    fn red_rect(x: f32, y: f32, w: f32, h: f32) -> Fragment {
        Fragment::Rect(RectFragment {
            x,
            y,
            w,
            h,
            fill: Some(red()),
            spot: None,
            overprint_fill: None,
            radii: BorderRadii::default(),
        })
    }

    /// `device_matrix` is `S ∘ F ∘ M ∘ F ∘ S⁻¹`: a point the painters put
    /// at `S(q)` lands where the PDF's `cm M` puts engine point `q`.
    #[test]
    fn device_matrix_conjugates_the_pdf_matrix_into_device_pixels() {
        let (page_h, sx, sy) = (200.0_f32, 2.0_f32, 3.0_f32);
        // A rotation by 30deg about PDF point (60, 80) plus a skew, as the
        // assembler would compose it.
        let (s, c) = 30f32.to_radians().sin_cos();
        let m = [
            c,
            s,
            -s + 0.2,
            c,
            60.0 - 60.0 * c + 80.0 * s,
            80.0 - 60.0 * s - 80.0 * c,
        ];
        let t = device_matrix(m, page_h, RasterScale { x: sx, y: sy });
        for (qx, qy) in [(0.0_f32, 0.0_f32), (60.0, 120.0), (13.0, 170.0)] {
            // The PDF: flip to y-up, apply `m`, flip back, scale.
            let (px, py) = (qx, page_h - qy);
            let (mx, my) = (m[0] * px + m[2] * py + m[4], m[1] * px + m[3] * py + m[5]);
            let want = (mx * sx, (page_h - my) * sy);
            let mut got = tiny_skia::Point::from_xy(qx * sx, qy * sy);
            t.map_point(&mut got);
            assert!(
                (got.x - want.0).abs() < 1e-3 && (got.y - want.1).abs() < 1e-3,
                "({qx}, {qy}): got ({}, {}), want {want:?}",
                got.x,
                got.y
            );
        }
    }

    /// A rect inside a `TransformBegin` paints where the matrix puts it,
    /// and the `TransformEnd` restores identity for what follows.
    #[test]
    fn transform_envelope_moves_its_contents_and_only_them() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        // In PDF y-up, translate by (50, -50): engine (x, y) → (x + 50,
        // y + 50).
        page.fragments.push(Fragment::TransformBegin {
            matrix: [1.0, 0.0, 0.0, 1.0, 50.0, -50.0],
        });
        page.fragments.push(red_rect(10.0, 10.0, 20.0, 20.0));
        page.fragments.push(Fragment::TransformEnd);
        page.fragments.push(red_rect(0.0, 80.0, 10.0, 10.0));
        let r = render_page(&page, 1.0, &ctx).expect("renders");
        assert_eq!(pixel(&r, 20, 20), [255, 255, 255, 255], "moved away");
        assert_eq!(pixel(&r, 70, 70), [255, 0, 0, 255], "moved here");
        assert_eq!(pixel(&r, 5, 85), [255, 0, 0, 255], "after the envelope");
    }

    /// A clip opened under a rotation clips to the rotated shape: a corner
    /// of the clip's bounding box that the rotated square leaves out stays
    /// paper.
    #[test]
    fn clip_under_rotation_is_the_rotated_shape() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        // 45deg about the page centre (PDF (50, 50)).
        let (s, c) = std::f32::consts::FRAC_PI_4.sin_cos();
        page.fragments.push(Fragment::TransformBegin {
            matrix: [
                c,
                s,
                -s,
                c,
                50.0 - 50.0 * c + 50.0 * s,
                50.0 - 50.0 * s - 50.0 * c,
            ],
        });
        page.fragments.push(Fragment::ClipBegin {
            x: 30.0,
            y: 30.0,
            w: 40.0,
            h: 40.0,
        });
        page.fragments.push(Fragment::TransformEnd);
        // Interleaved on purpose: this `TransformEnd` pops the state the
        // clip pushed, as a `Q` would, leaving the rotation in force. The
        // fill below is the page square turned 45deg and unclipped: (50,
        // 10) lies inside the turned square but outside the clip's diamond.
        page.fragments.push(red_rect(0.0, 0.0, 100.0, 100.0));
        let r = render_page(&page, 1.0, &ctx).expect("renders");
        assert_eq!(pixel(&r, 50, 10), [255, 0, 0, 255], "`Q` popped the clip");
        assert_eq!(
            pixel(&r, 2, 2),
            [255, 255, 255, 255],
            "and kept the rotation"
        );

        // ...and properly nested, the diamond clips the corners away.
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::TransformBegin {
            matrix: [
                c,
                s,
                -s,
                c,
                50.0 - 50.0 * c + 50.0 * s,
                50.0 - 50.0 * s - 50.0 * c,
            ],
        });
        page.fragments.push(Fragment::ClipBegin {
            x: 30.0,
            y: 30.0,
            w: 40.0,
            h: 40.0,
        });
        page.fragments.push(red_rect(0.0, 0.0, 100.0, 100.0));
        page.fragments.push(Fragment::ClipEnd);
        page.fragments.push(Fragment::TransformEnd);
        let r = render_page(&page, 1.0, &ctx).expect("renders");
        assert_eq!(pixel(&r, 50, 50), [255, 0, 0, 255], "centre is inside");
        assert_eq!(pixel(&r, 50, 24), [255, 0, 0, 255], "the diamond's top tip");
        assert_eq!(
            pixel(&r, 32, 32),
            [255, 255, 255, 255],
            "the box corner is not"
        );
    }

    /// On a transparent backdrop the constant alpha and a blend group's
    /// layer keep real alpha: a red rect at `opacity: 0.5` comes out
    /// straight red at half alpha, and a `multiply` group over nothing
    /// keeps its own colour, opaque.
    #[test]
    fn transparent_backdrop_keeps_opacity_and_group_alpha() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::OpacityBegin { alpha: 0.5 });
        page.fragments.push(red_rect(0.0, 0.0, 40.0, 40.0));
        page.fragments.push(Fragment::OpacityEnd);
        page.fragments.push(red_rect(60.0, 60.0, 30.0, 30.0));
        page.blend_groups.push(crate::fragment::BlendGroup {
            id: crate::fragment::BlendGroupId(0),
            mode: otisk_style::css::property::BlendMode::Multiply,
            mask: None,
            alpha: 1.0,
            parent: None,
            bbox_x: 60.0,
            bbox_y: 60.0,
            bbox_w: 30.0,
            bbox_h: 30.0,
            blur_sigma: 0.0,
        });
        page.fragment_blend_owners = vec![None, None, None, Some(crate::fragment::BlendGroupId(0))];
        let r = render_page_on(&page, 1.0, &ctx, Backdrop::Transparent).expect("renders");
        let half = pixel(&r, 20, 20);
        assert_eq!(&half[..3], &[255, 0, 0], "straight colour");
        assert!(
            (126..=129).contains(&half[3]),
            "alpha {} is not half",
            half[3]
        );
        assert_eq!(pixel(&r, 75, 75), [255, 0, 0, 255], "the group's layer");
        assert_eq!(pixel(&r, 50, 50)[3], 0, "unpainted stays transparent");
    }

    /// Nested group layers are alive together; past the layer budget the
    /// render fails as a whole instead of growing without bound, and a
    /// budget that holds them renders the group's alpha.
    #[test]
    fn nested_group_layers_stay_within_the_budget() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        // Ten page-sized groups, each inside the last, at 0.9 alpha.
        for g in 0..10 {
            page.blend_groups.push(crate::fragment::BlendGroup {
                id: crate::fragment::BlendGroupId(g),
                mode: otisk_style::css::property::BlendMode::Normal,
                mask: None,
                alpha: 0.9,
                parent: g.checked_sub(1).map(crate::fragment::BlendGroupId),
                bbox_x: 0.0,
                bbox_y: 0.0,
                bbox_w: 100.0,
                bbox_h: 100.0,
                blur_sigma: 0.0,
            });
        }
        page.fragments.push(red_rect(0.0, 0.0, 100.0, 100.0));
        page.fragment_blend_owners = vec![Some(crate::fragment::BlendGroupId(9))];
        let layer = 100 * 100 * 4;
        assert!(
            render_page_within(&page, 1.0, &ctx, Backdrop::Paper, 9 * layer).is_none(),
            "ten live layers do not fit in nine"
        );
        let r = render_page_within(&page, 1.0, &ctx, Backdrop::Paper, 10 * layer)
            .expect("ten fit in ten");
        // Red at 0.9 ^ 10 (about 0.35) over white leaves green at about 165.
        let g = pixel(&r, 50, 50)[1];
        assert!((155..=175).contains(&g), "green {g}");
    }

    /// An image far larger than the target is rasterised at twice the
    /// target's longer side, keeping its aspect; one that fits is left
    /// alone.
    #[test]
    fn image_raster_size_is_capped_by_the_target() {
        let (w, h) = cap_to_target((24_000.0, 12_000.0), 800, 600);
        assert!(
            (w - 1600.0).abs() < 0.01 && (h - 800.0).abs() < 0.01,
            "{w} x {h}"
        );
        assert_eq!(cap_to_target((300.0, 150.0), 800, 600), (300.0, 150.0));
    }

    /// `OpacityBegin` sets the alpha (it does not multiply), and an
    /// `rgba()` fill paints at its own alpha: the PDF's `/ca` model.
    #[test]
    fn opacity_sets_the_constant_alpha_as_the_pdf_does() {
        let fonts: Vec<Arc<FontFace>> = Vec::new();
        let icc = icc();
        let ctx = RasterContext {
            fonts_used: &fonts,
            images: &[],
            icc: &icc,
        };
        let mut page = Page {
            size: PageSize::custom(100.0, 100.0),
            ..Page::default()
        };
        page.fragments.push(Fragment::OpacityBegin { alpha: 0.5 });
        page.fragments.push(Fragment::OpacityBegin { alpha: 0.5 });
        page.fragments.push(red_rect(0.0, 0.0, 50.0, 100.0));
        page.fragments.push(Fragment::OpacityEnd);
        page.fragments.push(Fragment::OpacityEnd);
        let r = render_page(&page, 1.0, &ctx).expect("renders");
        // 0.5 (quantised to 128/255) of red over white, not 0.25.
        let p = pixel(&r, 25, 50);
        assert_eq!(p[0], 255);
        assert!((126..=128).contains(&p[1]), "green {} is not half", p[1]);
    }
}
