//! Paint-ready [`Fragment`]s emitted by [`super::layout_page`].
//!
//! Three kinds:
//!
//! * [`Fragment::Glyph`] — one placed glyph, wrapping the
//!   [`crate::inline::GlyphFragment`] produced by Issue 17. The
//!   x/y on the inner type is rewritten by [`super::layout_page`] to be
//!   **page-relative** (top-left origin, y-down) so Issue 21 can emit it
//!   directly.
//! * [`Fragment::Rect`] — a filled axis-aligned rectangle (background
//!   colours).
//! * [`Fragment::Border`] — a rectangle with per-side border edges
//!   (width + style + colour each). Border edges are flattened from
//!   [`otisk_style::computed::style::Border`] at assembly time so the
//!   PDF emit pass doesn't need to re-read the box tree.
//!
//! All coordinates are in points; `+y` grows downward; origin is the
//! page's top-left. Conversion to PDF's y-up world is Issue 21's job.

use crate::inline::GlyphFragment;
use otisk_box_tree::tree::ImageId;
use otisk_style::computed::style::{BorderRadii, BorderStyle};
use otisk_style::css::value::Color;

/// One paintable primitive on a page.
#[derive(Clone, Debug, PartialEq)]
pub enum Fragment {
    /// Placed glyph. The inner [`GlyphFragment`]'s `x` is the **page-
    /// relative** X coordinate of the glyph's pen position; `y` (added by
    /// the page assembler — the inline-layout type doesn't carry one of
    /// its own) lives on this wrapper as a separate field instead. See
    /// the field docs on [`PlacedGlyph`].
    Glyph(PlacedGlyph),
    /// A filled rectangle — background colour, in the document's box
    /// order. No stroke, no rounded corners (Phase 1).
    Rect(RectFragment),
    /// A rectangle with per-side borders. Drawn around the box's border
    /// box (the same `Rect` the layout pass exposes); the four edges may
    /// have different widths / styles / colours.
    Border(BorderFragment),
    /// A `box-shadow` — Issue 41. Phase 2 supports a single non-inset
    /// shadow per box; the emitter dispatches on [`ShadowFragment::blur_radius`]
    /// — zero selects a fast filled-rect path, positive rasterises a
    /// Gaussian-blurred bitmap and embeds it as a PDF image XObject +
    /// alpha-only SMask. Always emitted **before** the box's own
    /// background / border / glyphs so the painter's algorithm puts the
    /// shadow underneath the element.
    Shadow(ShadowFragment),
    /// An embedded image — Issue 42. Carries the page-relative
    /// destination rectangle (in points), the source-image handle
    /// (deduplicated by URL in [`otisk_box_tree::tree::BoxArena::images`]),
    /// and the object-fit reduction the PDF emitter applies when the
    /// destination rect and the image's intrinsic aspect ratio
    /// disagree. The PDF emit pass writes one image XObject per
    /// unique `ImageId` and references it from every `Fragment::Image`
    /// via a `cm` + `Do` operator pair.
    Image(ImageFragment),
    /// A CSS `background-image` paint primitive — Issue 43. Always
    /// emitted **after** the box's `background-color` (so the colour
    /// is visible underneath when the image has transparent pixels)
    /// and **before** the box's borders / glyphs. Carries the image
    /// handle, the box-relative tile geometry (origin + size), the
    /// tile mode, and the box rectangle that clips the painting area
    /// (so a `cover`-sized tile or a `repeat`-tiled background never
    /// paints outside the box).
    BackgroundImage(BackgroundImageFragment),
    /// A CSS `background-image: linear-gradient(...)` paint primitive —
    /// Issue 439. Same paint-order slot as [`Self::BackgroundImage`]
    /// (after the colour, before borders / glyphs); the PDF emit pass
    /// installs a `/ShadingType 2` axial shading pattern clipped to the
    /// fragment's box rectangle.
    Gradient(GradientFragment),
    /// A hyperlink hit-rectangle — Issue 53. Carries the page-relative
    /// rectangle the PDF reader makes clickable plus the link's
    /// target. The PDF emitter folds every [`LinkFragment`] on a page
    /// into one `/Annot /Link` dictionary appended to the page's
    /// `/Annots` array; the content stream emit pass **ignores**
    /// link fragments (they paint nothing on their own — the
    /// underlying glyphs / borders are painted by the surrounding
    /// fragments).
    ///
    /// Each inline run inside an `<a href>` element produces exactly
    /// one `LinkFragment` (no merging across line breaks). A multi-
    /// line link therefore emits multiple rectangles — PDF 1.7
    /// §12.5.6.5 explicitly allows this and PDF readers handle it
    /// correctly.
    Link(LinkFragment),
    /// Issue 192 — start of a CSS `transform` envelope. The PDF
    /// emitter writes `q a b c d e f cm` and every subsequent
    /// fragment paints inside the transformed coordinate frame until
    /// the matching [`Self::TransformEnd`] writes the closing `Q`.
    /// Matrix is in PDF coordinates (Y-up); the page assembler does
    /// the engine→PDF Y flip before emitting.
    TransformBegin { matrix: [f32; 6] },
    /// Issue 192 — close the most-recent `q ... cm` envelope opened
    /// by [`Self::TransformBegin`]. Emits a `Q` operator.
    TransformEnd,
    /// Issue 196 — start of an `overflow: hidden` clip envelope.
    /// The PDF emitter writes `q <x> <y> <w> <h> re W n` and
    /// subsequent fragments paint clipped to this rect until
    /// [`Self::ClipEnd`] writes the closing `Q`. Coordinates are in
    /// page-relative engine y-down space; the emitter does the flip
    /// to PDF y-up.
    ClipBegin { x: f32, y: f32, w: f32, h: f32 },
    /// Issue 196 — close the most-recent clip envelope opened by
    /// [`Self::ClipBegin`]. Emits a `Q` operator.
    ClipEnd,
    /// Issue 229 — CSS Masking 1 `clip-path: inset(...)` envelope.
    /// The PDF emitter writes `q <rounded-rect path> W n`; subsequent
    /// fragments paint clipped to the inset rectangle (optionally
    /// rounded) until [`Self::ClipPathEnd`] writes the closing `Q`.
    /// Coordinates are post-resolution absolute page-relative engine
    /// y-down values.
    ClipBeginInset {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        /// Optional `round <border-radius>` corner radii (axis-aligned
        /// `(rx, ry)` per corner, already resolved to points).
        radii: Option<BorderRadii>,
    },
    /// Issue 229 — CSS Masking 1 `clip-path: polygon(...)` envelope.
    /// The PDF emitter writes a `q <move-to> <line-to>...h W n` path
    /// (or `W*` for the `evenodd` fill rule). Points are absolute
    /// page-relative engine y-down coordinates.
    ClipBeginPolygon {
        points: Vec<(f32, f32)>,
        fill_rule: otisk_style::css::property::FillRule,
    },
    /// Issue 229 — close the most-recent shape clip opened by
    /// [`Self::ClipBeginInset`] or [`Self::ClipBeginPolygon`]. Emits
    /// a `Q` operator.
    ClipPathEnd,
    /// Issue 199 — start of a CSS opacity envelope. The PDF emitter
    /// writes `q /GS_A<idx> gs` after looking up `alpha` in the
    /// per-page opacity_pool; subsequent fragments paint at this
    /// alpha until [`Self::OpacityEnd`] writes the closing `Q`.
    ///
    /// The alpha *replaces* the one in force and applies to each paint
    /// on its own (ISO 32000-1 §8.4.5), so this is not CSS `opacity`: the
    /// page assembler gives an element with `opacity` a [`BlendGroup`]
    /// with that `alpha` instead, and no longer emits this envelope. Kept
    /// for hosts that build display lists themselves; both backends still
    /// paint it.
    OpacityBegin { alpha: f32 },
    /// Issue 199 — close the most-recent opacity envelope opened by
    /// [`Self::OpacityBegin`]. Emits a `Q` operator.
    OpacityEnd,
}

/// A glyph with a page-relative baseline `(x, y)`.
///
/// The Issue 17 [`GlyphFragment`] only carries an X offset (lines are
/// stacked in the inline layout's own y-frame). At page assembly we
/// translate to absolute page coordinates and pin the baseline Y here.
///
/// Issue 96 — the `Copy` derive was dropped because the inner
/// [`GlyphFragment::color`] widened to a typed [`otisk_style::css::value::Color`]
/// that may own a `Named` `String`. Callers updated to `.clone()`
/// (see `page::page_counter::substitute_page_counters` + the page
/// assembler's link-grouping pass).
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedGlyph {
    /// Page-relative X of the glyph's pen position, in points.
    pub x: f32,
    /// Page-relative Y of the glyph's baseline, in points.
    pub y: f32,
    /// The originating glyph (font handle, glyph id, advance, colour,
    /// size). The `GlyphFragment::x` field is overwritten to match
    /// `self.x` so callers that read the inner type still see the right
    /// X; tests assert this invariant.
    pub glyph: GlyphFragment,
    /// Issue 77 — per-glyph fill overprint flag (PDF 1.7 §8.6.7 `/op`).
    /// `Some(true)` triggers a `q /GS_<n> gs ... Q` ExtGState wrap
    /// around the glyph run; the run scanner breaks the run when this
    /// value changes between adjacent glyphs (just like `color` /
    /// `font_size_pt`). `None` (the WASM-parity baseline path) skips
    /// ExtGState entirely so the produced PDF byte stream is unchanged
    /// from the pre-Issue-77 emit for documents without overprint
    /// declarations.
    pub overprint_fill: Option<bool>,
}

/// A solid-fill axis-aligned rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct RectFragment {
    /// Page-relative top-left X in points.
    pub x: f32,
    /// Page-relative top-left Y in points.
    pub y: f32,
    /// Width in points.
    pub w: f32,
    /// Height in points.
    pub h: f32,
    /// Fill colour. `None` is currently unused — `Fragment::Rect` is only
    /// emitted for boxes that *have* a `background-color`. The field is
    /// kept `Option` so a future "stroke-only rect" (e.g. crop-marks)
    /// can reuse the type without breaking it.
    ///
    /// Issue 97 (Phase 5 — closes DEVIATIONS 73.B) widened this from the
    /// Phase 1 sRGB `Rgb` byte triple to the typed [`Color`] enum so
    /// `background-color: cmyk(...)` / `device-cmyk(...)` /
    /// `color(--name …)` declarations survive end-to-end down to the PDF
    /// emit pass without a sRGB round-trip. The PDF emit pass dispatches
    /// through the Issue 96 typed-`Color` helper
    /// `set_fill_for_intent_color` (private to `crate::pdf::content`) —
    /// the same registry-aware seam Issue 96 added for the text-glyph
    /// path.
    pub fill: Option<Color>,
    /// Issue 76 — spot-colour paint override.
    ///
    /// When `Some`, the PDF emit path registers a `/Separation` color
    /// space under `/CS_<name>` and emits `<tint> sc` against it
    /// instead of the cascade-resolved `[r g b] rg` fill. The
    /// [`Self::fill`] field is kept populated (with the spot's RGB
    /// fallback) so the rasteriser preview / pixel-diff tests have
    /// something to compare against; pdfium also honours the
    /// `/Separation` for visual rendering when it knows the colour
    /// space, which is what the visual-regression golden pins.
    ///
    /// `None` for every fragment built from non-spot colours — the
    /// WASM-parity baseline and every pre-Issue-76 fixture exercise
    /// this branch.
    pub spot: Option<SpotPaint>,
    /// Issue 77 — per-fragment fill overprint flag (PDF 1.7 §8.6.7
    /// `/op`). `Some(true)` instructs the PDF emit pass to wrap the
    /// `re f` marking operator in a `q /GS_<n> gs ... Q` ExtGState pair
    /// with `/op true`; `Some(false)` does the same with `/op false`
    /// (explicit knockout opt-out from an inherited overprint
    /// declaration); `None` skips ExtGState entirely (the PDF
    /// default — knockout). The five baseline fixtures all emit
    /// `None` here so the WASM-parity SHA-256 baseline stays byte-
    /// identical.
    pub overprint_fill: Option<bool>,
    /// Per-corner radii in points (Issue 40's clamped form, CSS
    /// Backgrounds 3 §5.5). Defaults to all-zero — the PDF emitter
    /// then writes the plain `<x> <y> <w> <h> re f` rectangle path
    /// (byte-identical to the pre-rounded-background baseline so the
    /// WASM-parity SHA-256 contract holds for every fixture without
    /// a non-zero `border-radius`).
    ///
    /// When any corner is positive, the emitter swaps `re f` for a
    /// traced rounded-rect path (`m` / `l` / `c` / `h` / `f`) so
    /// `background-color` on a `border-radius: 8pt` div paints with
    /// rounded corners that match the box's silhouette — fixing the
    /// `box_shadow` / `border_radius` fixture where a sharp white
    /// rectangle was poking past a rounded shadow's halo.
    pub radii: BorderRadii,
}

/// Issue 76 — per-fragment spot-colour paint reference.
///
/// Re-exported from [`otisk_color::spot::SpotPaint`] so the fragment
/// type stays a thin paint-primitive surface (no upward dependency on
/// the colour-management module).
pub use otisk_color::spot::SpotPaint;

/// One side of a [`BorderFragment`].
///
/// Issue 98 (Phase 5 — closes DEVIATIONS 73.C) — `color` widened from
/// `Rgb` to typed [`otisk_style::css::value::Color`]. Author-declared
/// `border-color: cmyk(...)` / `device-cmyk(...)` / `color(--name …)`
/// flows verbatim into the PDF emit pass without an sRGB round-trip.
/// `Color::Named` / `Color::Spot` own a `String`, so `BorderEdge` (and
/// the transitively wider [`BorderEdges`] / [`BorderFragment`]) is no
/// longer `Copy`.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderEdge {
    /// Width in points. `0.0` when the side has `border-style: none`.
    pub width: f32,
    /// Stroke style. Phase 1 only paints [`BorderStyle::Solid`] (Issue 21);
    /// the other variants are preserved here so they can be diagnosed /
    /// painted in later phases without an interface change.
    pub style: BorderStyle,
    /// Stroke colour. Typed [`Color`] since Issue 98 — see struct doc.
    pub color: otisk_style::css::value::Color,
}

impl BorderEdge {
    /// Convenience: `true` iff the edge actually paints something — width
    /// is positive **and** style is not `None` / `Hidden`.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.width > 0.0 && !matches!(self.style, BorderStyle::None | BorderStyle::Hidden)
    }
}

/// Per-side borders for one box's border-box.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderEdges {
    pub top: BorderEdge,
    pub right: BorderEdge,
    pub bottom: BorderEdge,
    pub left: BorderEdge,
}

impl BorderEdges {
    /// `true` if **any** edge would paint. Used by the page assembler to
    /// skip emitting `Fragment::Border` for boxes whose border is
    /// entirely invisible.
    #[must_use]
    pub fn any_visible(&self) -> bool {
        self.top.is_visible()
            || self.right.is_visible()
            || self.bottom.is_visible()
            || self.left.is_visible()
    }
}

/// A `box-shadow` paint primitive (Issue 41).
///
/// Carries the **already-resolved** geometry the PDF emit pass needs:
/// the shadow's offset + spread are folded into `(x, y, w, h)` at page
/// assembly time, so the emitter doesn't have to redo the math.
/// `radii` mirrors the box's border-radii after the
/// `crate::page::assemble::clamp_radii_to_box` clamp — a rounded box casts
/// a rounded shadow, matching Issue 40's geometry.
///
/// `blur_radius` drives the emit dispatch: `0.0` selects a fast filled
/// path (no rasterisation); positive selects the Gaussian-blurred
/// bitmap path. Phase 2 single-shadow scope means at most one
/// [`Fragment::Shadow`] per box.
///
/// Issue 98 (Phase 5 — closes DEVIATIONS 73.D) — `color` widened from
/// `Rgb` to typed [`otisk_style::css::value::Color`] so author-declared
/// `box-shadow: 0 4pt 8pt cmyk(...)` reaches the content-stream
/// dispatcher verbatim under a CMYK output intent. `Color::Named` /
/// `Color::Spot` own a `String`, so `ShadowFragment` is no longer
/// `Copy`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowFragment {
    /// Page-relative top-left X of the shadow's (offset + spread)
    /// rectangle, in points. For a blurred shadow this is the top-left
    /// of the *unblurred* shadow rect; the emit pass expands by
    /// `blur_radius` outwards to cover the blur's halo.
    pub x: f32,
    /// Page-relative top-left Y of the shadow's rectangle, in points.
    pub y: f32,
    /// Width of the shadow's rectangle (excluding blur halo) in points.
    pub w: f32,
    /// Height of the shadow's rectangle (excluding blur halo) in points.
    pub h: f32,
    /// Blur radius in points (non-negative). Zero selects the sharp
    /// path; positive selects the Gaussian-blurred bitmap path.
    pub blur_radius: f32,
    /// Per-corner radii in points (Issue 40's clamped form). Defaults
    /// to all-zero for a square-cornered shadow.
    pub radii: BorderRadii,
    /// Shadow tint — typed [`Color`] since Issue 98 (was `Rgb`). The
    /// PDF emitter dispatches the sharp-path fill through the typed-
    /// `Color` `set_fill_for_intent_color` helper in
    /// `crate::pdf::content` so a CMYK declaration lands verbatim
    /// under a CMYK output intent; the blurred-path bitmap still pre-
    /// rasterises against an sRGB fallback (the bitmap is intent-blind).
    pub color: otisk_style::css::value::Color,
    /// `inset`: `(x, y, w, h)` and `radii` are the hole the shadow
    /// surrounds (the padding box moved by the offset, shrunk by the
    /// spread), and the shadow is drawn only inside [`Self::clip`].
    pub inset: bool,
    /// The box the shadow is cut against, in page points (CSS
    /// Backgrounds 3 §7.1): for an outer shadow the border box, which it
    /// is not drawn inside; for an inset one the padding box, which it is
    /// drawn only inside. `None` draws the whole shadow.
    pub clip: Option<ShadowClip>,
}

/// The rounded box a [`ShadowFragment`] is cut against, in page points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowClip {
    /// Page-relative left edge.
    pub x: f32,
    /// Page-relative top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
    /// Per-corner radii, clamped to the box.
    pub radii: BorderRadii,
}

/// An embedded image's page-relative destination rectangle plus a
/// handle into the document's image registry (Issue 42 — Fragment).
///
/// The PDF emitter:
///
/// 1. Allocates one image XObject per unique `image_idx`.
/// 2. For each `Fragment::Image`, emits a `q cm /IM<index> Do Q`
///    sequence whose `cm` matrix scales the unit-sized XObject to
///    `(w, h)` and translates to `(x, y)` (after the engine y-down →
///    PDF y-up flip).
///
/// `object_fit`-driven scaling is **already folded** into `(w, h)`:
/// the page assembler picks the destination rect according to the
/// fit mode, so this fragment is `object-fit`-agnostic. For
/// `Cover`-clipping cases the assembler may pass `(w, h)` larger than
/// the box; the emitter then sets a PDF clip path matching the box's
/// own rectangle so the overflow is clipped at draw time.
///
/// `clip_box` carries the original (pre-fit) content-box rectangle in
/// **page** coordinates so the emitter can install a clip rect when
/// `Cover` / `None` would otherwise paint outside the box. `None`
/// (the assembler's typical Fill / Contain / no-clip case) means no
/// clipping — the destination rect equals the content box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageFragment {
    /// Page-relative top-left X of the image's destination rect, in
    /// points.
    pub x: f32,
    /// Page-relative top-left Y of the image's destination rect, in
    /// points.
    pub y: f32,
    /// Destination width in points.
    pub w: f32,
    /// Destination height in points.
    pub h: f32,
    /// Optional clip rectangle in page coordinates `(x, y, w, h)`
    /// (engine y-down). Set by the page assembler when `object-fit:
    /// cover` / `none` makes the destination rect overshoot the
    /// content box; PDF emit installs a `q W n` clip path before the
    /// `Do` and `Q`-restores after.
    pub clip_box: Option<(f32, f32, f32, f32)>,
    /// Index into [`otisk_box_tree::tree::BoxArena::images`]; same
    /// index for every `<img>` referencing the same `src` URL.
    pub image_idx: ImageId,
    /// Issue 367 — the resolved placement orientation, folded together
    /// from the source's EXIF Orientation tag and the element's CSS
    /// `image-orientation`. The page assembler resolves it once (so the
    /// PDF-emit and raster-preview paths apply the *same* transform);
    /// `(w, h)` already carry the orientation-corrected *display* size,
    /// so this only supplies the rotate/flip the painter wraps around
    /// the `Do`.
    pub orientation: ImagePlacementOrientation,
}

/// Issue 367 — resolved image rotation + horizontal flip to apply at
/// paint time, expressed as a unit-square → unit-square remap.
///
/// This single representation covers both axes of the issue:
///
/// * **EXIF** Orientation 1–8 (when CSS `image-orientation: from-image`,
///   the initial value) maps to the eight standard rotate/flip combos.
/// * **CSS** `image-orientation: <angle> [flip]?` maps directly
///   (`quarter_turns` clockwise + optional `flip`).
/// * `image-orientation: none` resolves to the identity
///   ([`Self::default`]).
///
/// `quarter_turns` counts **clockwise** quarter-turns in the engine's
/// y-down display space (matching the CSS grammar's clockwise angle).
/// `flip_horizontal` mirrors the *displayed* image left-to-right and is
/// applied conceptually *after* the rotation (the EXIF mirror cases 2 /
/// 4 / 5 / 7 are pre-composed into this `(quarter_turns, flip)` pair so
/// the painter never has to special-case EXIF ordering).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImagePlacementOrientation {
    /// Clockwise quarter-turns (`0..=3`) applied to the displayed image.
    pub quarter_turns: u8,
    /// Mirror the displayed image horizontally.
    pub flip_horizontal: bool,
}

impl ImagePlacementOrientation {
    /// Resolve the eight EXIF Orientation tag values (1–8) to a
    /// `(quarter_turns clockwise, flip_horizontal)` placement.
    ///
    /// The canonical EXIF → display mapping (TIFF 6.0 §Orientation;
    /// quarter-turns are clockwise to match the engine's y-down
    /// display frame and the CSS clockwise angle grammar):
    ///
    /// | EXIF | meaning                | turns | flipH |
    /// |------|------------------------|-------|-------|
    /// | 1    | top-left (identity)    | 0     | false |
    /// | 2    | top-right (mirror)     | 0     | true  |
    /// | 3    | bottom-right (180°)    | 2     | false |
    /// | 4    | bottom-left (mirror+180)| 2    | true  |
    /// | 5    | left-top (transpose)   | 1     | true  |
    /// | 6    | right-top (90° CW)     | 1     | false |
    /// | 7    | right-bottom (transverse)| 3   | true  |
    /// | 8    | left-bottom (270° CW)  | 3     | false |
    ///
    /// Any out-of-range value degrades to identity (orientation 1).
    #[must_use]
    pub fn from_exif(orientation: u8) -> Self {
        let (quarter_turns, flip_horizontal) = match orientation {
            2 => (0, true),
            3 => (2, false),
            4 => (2, true),
            5 => (1, true),
            6 => (1, false),
            7 => (3, true),
            8 => (3, false),
            _ => (0, false), // 1 and anything unexpected
        };
        Self {
            quarter_turns,
            flip_horizontal,
        }
    }
}

/// Tile mode for a [`BackgroundImageFragment`] (Issue 43).
///
/// `NoRepeat` paints the image once at the resolved position; the PDF
/// emit clips overflow to the box. `Repeat` / `RepeatX` / `RepeatY`
/// register a PDF tiling pattern whose tile size matches the
/// per-axis tile dimensions and whose `XStep` / `YStep` is set to a
/// huge sentinel on the non-repeating axis (so the pattern stops
/// tiling outside the box on that axis — same trick every print
/// renderer uses).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackgroundTile {
    /// Paint once at `(x, y)`; clip overflow to `clip_box`.
    NoRepeat,
    /// Tile on both axes.
    Repeat,
    /// Tile horizontally only.
    RepeatX,
    /// Tile vertically only.
    RepeatY,
    /// Issue 387 — explicit per-axis tiling steps for `round` / `space`
    /// and mixed 2-value `background-repeat`. The page assembler folds
    /// every rescale (`round` shrinks / grows `tile_w` / `tile_h` so a
    /// whole number fits) and every gap (`space` sets the step to
    /// `tile + gap`) into these numbers, so the PDF emit just copies
    /// them onto the pattern's `/XStep` / `/YStep`. A non-repeating axis
    /// carries the same huge sentinel the legacy `RepeatX` / `RepeatY`
    /// paths use, so a `round`/`space` paired with `no-repeat` keeps the
    /// non-repeating axis byte-compatible with the legacy lattice.
    Axes {
        /// Pattern `/XStep` in points (tile width for `round`,
        /// `tile + gap` for `space`, huge sentinel for a non-repeating
        /// X axis).
        step_x: f32,
        /// Pattern `/YStep` in points (mirror on Y).
        step_y: f32,
    },
}

/// Issue 43 — paint a background image into a box's painting area.
///
/// Fields:
///
/// * `image_idx` — handle into the shared
///   [`otisk_box_tree::tree::BoxArena::images`] registry (same
///   registry `<img>` uses; one image XObject per unique URL).
/// * `(tile_x, tile_y)` — page-relative top-left of the first tile,
///   in points. For `NoRepeat` this is the only paint site; for the
///   tiled modes this is the anchor of the tile grid.
/// * `(tile_w, tile_h)` — tile dimensions in points (after
///   `background-size` resolution).
/// * `(clip_x, clip_y, clip_w, clip_h)` — the box rectangle (in page
///   coordinates) that the PDF emit installs as a clip path before
///   painting; ensures `cover`-sized images and repeated tiles
///   never spill outside the box.
/// * `tile` — repeat mode.
///
/// The page-assembler folds every `background-size` / `-position`
/// reduction into these resolved numbers; the PDF emit pass just
/// applies the `cm` matrix and either calls `Do` (NoRepeat) or
/// installs a tiling pattern (Repeat / RepeatX / RepeatY).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackgroundImageFragment {
    /// Page-relative X of the first tile's top-left, in points.
    pub tile_x: f32,
    /// Page-relative Y of the first tile's top-left, in points.
    pub tile_y: f32,
    /// Tile width in points (= image dest width after
    /// `background-size` resolution).
    pub tile_w: f32,
    /// Tile height in points.
    pub tile_h: f32,
    /// Box clip rectangle (page coordinates, engine y-down).
    pub clip_x: f32,
    /// Box clip rectangle Y.
    pub clip_y: f32,
    /// Box clip rectangle width.
    pub clip_w: f32,
    /// Box clip rectangle height.
    pub clip_h: f32,
    /// Tile mode.
    pub tile: BackgroundTile,
    /// Issue 274 — X-axis phase offset of the repeating tile lattice,
    /// contributed by `background-position` (CSS Backgrounds 3 §3.7).
    /// Equals `tile_x - background_origin_x`: zero for the initial
    /// `0% 0%` value (lattice aligned to the box edge) and non-zero
    /// when the author declared a length / percentage offset. The
    /// PDF tiling-pattern emit pass reads this to write a `/Matrix`
    /// translation onto the pattern dict; the default-position case
    /// (`pos_x == 0 && pos_y == 0`) keeps the identity `/Matrix` so
    /// the pre-Issue-274 baseline stays byte-identical on every
    /// fixture that did not declare an explicit position. Carried as
    /// a relative offset (not an absolute page coord) so the
    /// `@page :first|:left|:right` margin-shift dispatcher in
    /// `crate::page::at_page` doesn't need to translate it.
    pub pos_x: f32,
    /// Same as [`Self::pos_x`] on the vertical axis (engine y-down).
    pub pos_y: f32,
    /// Source image handle (shared with the `<img>` registry).
    pub image_idx: ImageId,
}

/// Issue 439 — a CSS `background-image: linear-gradient(...)` paint
/// primitive.
///
/// Like [`BackgroundImageFragment`] this paints **after** the box's
/// `background-color` and **before** borders / glyphs, so a gradient
/// with `transparent` stops shows the colour underneath (CSS Backgrounds
/// 3 paint order). The clip rectangle is the `background-clip`-resolved
/// painting area (page coordinates, engine y-down); the PDF emit pass
/// installs a `/ShadingType 2` axial shading pattern as the fill and
/// fills this rect (the rect acts as the clip — a `cover`-sized
/// gradient never paints outside the box).
///
/// The gradient line geometry (`coords`) is computed by the PDF emit
/// pass from [`Self::angle`] + the clip rectangle, so this fragment
/// stays geometry-agnostic enough for Issue 440's radial variant to
/// slot in a `Gradient::Radial` without reshaping the fragment.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientFragment {
    /// Box clip rectangle X (page coordinates, engine y-down).
    pub clip_x: f32,
    /// Box clip rectangle Y.
    pub clip_y: f32,
    /// Box clip rectangle width.
    pub clip_w: f32,
    /// Box clip rectangle height.
    pub clip_h: f32,
    /// The resolved gradient (angle in radians, stops with positions in
    /// `[0, 1]`, repeating flag).
    pub gradient: otisk_style::computed::style::Gradient,
}

/// Issue 53 — what an `<a href>` link points at.
///
/// Defined in [`otisk_box_tree::tree`] (the lowest producer of link
/// targets, so the box-tree crate does not depend upward on the page
/// tier) and re-exported here for source compatibility — every
/// `page::fragment::LinkTarget` path continues to resolve.
///
/// External targets carry the raw URI string (`http://`, `https://`,
/// `mailto:`, `tel:`, …); the PDF emitter wraps each as a
/// `/Action /S /URI /URI (<bytes>)` annotation action. Internal
/// targets carry the bare HTML `id` (no leading `#`); the emitter
/// resolves the id against the document-wide
/// `crate::page::Document`'s id-position map and writes the
/// resolved `(page, x, y)` as a `/Dest [page /XYZ x y null]` entry.
/// Unresolved ids drop the annotation with a `warning!` (Phase 4
/// will surface a typed diagnostic).
///
/// # Issue 102 — PDF/X-4 forbidden annotation enforcement
///
/// This enum is the compile-time gate that proves the engine cannot
/// emit any of the PDF/X-4 §6.4 forbidden annotation subtypes
/// (`/Movie`, `/Sound`, `/FileAttachment`, `/Widget`, `/Screen`,
/// `/PrinterMark`, `/TrapNet`) or any JavaScript-action Link. The
/// engine has no `LinkTarget::JavaScript(...)` / `Movie(...)` /
/// `Sound(...)` variants, and the only consumer
/// (the `write_all_link_annotations` function in
/// [`mod@crate::pdf::emit`]) dispatches over `External` → `/A /S /URI`
/// and `Internal` → `/Dest`. Adding a new variant would force a
/// compile error at every exhaustive `match` site — see the
/// `tests::link_target_shape_is_pinned_to_external_or_internal`
/// pattern-match unit test in this module's `tests` submodule for
/// the explicit shape pin, and
/// `crate::pdf::emit::PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES` for
/// the corresponding emit-tier scanner surface.
pub use otisk_box_tree::tree::LinkTarget;

/// Issue 53 — one PDF link annotation rectangle.
///
/// `(x, y, w, h)` is the page-relative hit rectangle in points,
/// using the engine's y-down coordinate system. The PDF emitter
/// flips to y-up when writing the `/Rect` entry. One fragment per
/// inline `<a href>` run; a multi-line `<a>` emits one fragment per
/// line.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkFragment {
    /// Page-relative top-left X of the hit rectangle, in points.
    pub x: f32,
    /// Page-relative top-left Y of the hit rectangle, in points
    /// (engine y-down).
    pub y: f32,
    /// Width of the hit rectangle in points.
    pub w: f32,
    /// Height of the hit rectangle in points.
    pub h: f32,
    /// What the link points at.
    pub target: LinkTarget,
}

/// A border surrounding the box's border-box rectangle.
///
/// Issue 98 — no longer `Copy` because [`BorderEdges`] now carries a
/// typed [`otisk_style::css::value::Color`] which owns heap-allocated
/// data on the `Color::Named` / `Color::Spot` variants.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderFragment {
    /// Page-relative top-left X in points.
    pub x: f32,
    /// Page-relative top-left Y in points.
    pub y: f32,
    /// Border-box width in points.
    pub w: f32,
    /// Border-box height in points.
    pub h: f32,
    /// Per-side edges.
    pub edges: BorderEdges,
    /// Per-corner radii in points (Issue 40 — CSS Backgrounds 3 §5.5).
    /// Defaults to all-zero, which the PDF emitter (Issue 21) treats as
    /// the straight-edge rectangle path (byte-identical to the Phase 1
    /// border emit).
    pub radii: BorderRadii,
    /// Issue 77 — per-fragment stroke overprint flag (PDF 1.7 §8.6.7
    /// `/OP`). See [`RectFragment::overprint_fill`] for the
    /// `Some(true)` / `Some(false)` / `None` semantics; the stroke
    /// variant gates the uppercase `/OP` entry.
    pub overprint_stroke: Option<bool>,
}

/// Issue 80 — per-page identifier of one `mix-blend-mode` element. Each
/// box whose computed style declares a non-`Normal` blend mode is
/// assigned a sequential id (counted per page in document order). The
/// id doubles as the `/BG<n>` resource-name suffix the page's content
/// stream emits and as the index into `crate::page::Page::blend_groups`.
///
/// The ids are not stable across pages — a multi-page document may re-
/// use the same numeric id on different pages without conflict (each
/// page's resource dict scopes its own names).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlendGroupId(pub usize);

/// Issue 234 (M3) — per-page identifier of one resolved soft mask, i.e.
/// an index into `crate::page::Page::soft_masks`.
///
/// Kept out of [`BlendGroup`] as an *index* rather than the mask itself so
/// the group descriptor stays `Copy` (the page assembler pushes it through
/// `Cell`/`RefCell` machinery that would otherwise need cloning) and so the
/// PDF emitter's ExtGState pool key — which must stay `Copy + Hash + Eq`
/// — can name a mask at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SoftMaskId(pub usize);

/// Issue 234 (M3) — one placement of a mask layer's tile, in page-relative
/// engine coordinates (y-down, points).
///
/// `mask-repeat` (CSS Masking 1 §4.8) is resolved into an explicit list of
/// these by the page assembler, so both backends iterate one list instead
/// of each re-deriving the lattice: the PDF emitter writes one `cm`/`Do`
/// pair per tile inside the soft-mask group and the raster preview blits
/// one scaled plane per tile. Geometry resolved once, consumed twice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaskTile {
    /// Tile's top-left X (engine y-down, points).
    pub x: f32,
    /// Tile's top-left Y (engine y-down, points).
    pub y: f32,
    /// Tile width in points.
    pub w: f32,
    /// Tile height in points.
    pub h: f32,
}

/// Issue 234 (M3) — one resolved CSS Masking 1 §4 soft mask attached to a
/// content group.
///
/// A *descriptor*, not a plane: it names the registered mask source and the
/// geometry, and each backend builds the coverage bytes itself through the
/// shared [`otisk_image::coverage_plane`]. That keeps a page-sized buffer
/// out of [`crate::page::Page`] (which is cloned and compared) and keeps
/// the collapse-to-gray formula in exactly one place (masking plan §A1.4 /
/// §A5 — the pdfium-vs-RIP divergence makes a second copy of that formula
/// a correctness hazard, not a style one).
#[derive(Clone, Debug, PartialEq)]
pub struct SoftMask {
    /// Where this mask's coverage samples come from.
    ///
    /// Issue 234 (M5) widened this from a bare registry index: a CSS
    /// gradient has no registry entry at all, and an SVG carrier has one
    /// whose pixels only exist once a renderer has run. See
    /// [`MaskCoverageSource`].
    pub source: MaskCoverageSource,
    /// Resolved coverage semantics — how this source's samples become mask
    /// values. Issue 234 (M4): the used value of `mask-mode` after
    /// `match-source` has been resolved against the source's kind
    /// (`otisk_style::computed::style::MaskLayer::used_mask_mode`), mapped
    /// once by the page assembler. Both backends read *this* field and
    /// neither re-derives the channel.
    pub coverage: otisk_image::MaskCoverage,
    /// The mask painting area — `mask-clip` (CSS Masking 1 §4.7), in
    /// page-relative engine coordinates (y-down, points). Coverage is zero
    /// outside it, which the PDF path gets for free from the group's
    /// `/BBox` + `/BC [0]` backdrop and the preview gets from clearing the
    /// mask outside the rect.
    ///
    /// Always a concrete rectangle, `mask-clip: no-clip` included: that
    /// value resolves to the **page** box (Issue 234 M6,
    /// `otisk_page::assemble::mask::mask_painting_area`), which is
    /// observably the same as unbounded and keeps the PDF `/BBox`, the
    /// PDF group's clip and the preview's blit bound one rectangle
    /// instead of three `no-clip` special cases.
    pub clip_x: f32,
    /// Painting area top-left Y (engine y-down, points).
    pub clip_y: f32,
    /// Painting area width in points.
    pub clip_w: f32,
    /// Painting area height in points.
    pub clip_h: f32,
    /// Every tile placement of the layer, in paint order. Non-empty for a
    /// mask that paints; a single entry for `mask-repeat: no-repeat`.
    pub tiles: Vec<MaskTile>,
    /// Issue 234 (M7) — the bottom-most layer's own `mask-composite`
    /// operator (CSS Masking 1 §4.5), against the transparent-black
    /// accumulation the spec puts below the bottom of every stack.
    ///
    /// `add`, `exclude` and `subtract` all reduce to the layer itself
    /// there; **`intersect` reduces to nothing** (`s x 0`), and that is
    /// the whole reason this is carried rather than assumed. Both
    /// backends fold it through
    /// [`otisk_image::composite_coverage`] like any other layer.
    pub composite: otisk_image::MaskComposite,
    /// Issue 234 (M7) — the layers **above** the bottom-most one, in
    /// bottom-up order, each with its own operator against everything
    /// below it.
    ///
    /// Empty for the single-layer mask M3 and M4 shipped, which is what
    /// makes a stack of one cost nothing: the PDF emitter's segmentation
    /// collapses to one group with one plane and no `/ExtGState` at all,
    /// byte-identical to the pre-M7 output.
    pub above: Vec<SoftMaskLayer>,
}

/// Issue 234 (M7) — one layer of a [`SoftMask`] stack above the
/// bottom-most one.
///
/// The same shape as [`SoftMask`]'s own layer fields plus the operator;
/// [`SoftMask::layer`] hands both out through one borrowed view so
/// neither backend has a bottom-layer special case.
#[derive(Clone, Debug, PartialEq)]
pub struct SoftMaskLayer {
    /// Where this layer's coverage samples come from. Issue 234 (M5)
    /// widened this from a bare registry index for the same reason it
    /// widened [`SoftMask::source`]: a gradient has no registry entry and
    /// an SVG carrier's samples only exist once a renderer has run, and a
    /// stack may mix those kinds with a raster one layer by layer.
    pub source: MaskCoverageSource,
    /// Resolved coverage semantics — this layer's used `mask-mode`.
    pub coverage: otisk_image::MaskCoverage,
    /// This layer's `mask-composite` operator, against the accumulated
    /// coverage of every layer below it.
    pub composite: otisk_image::MaskComposite,
    /// This layer's painting area — `mask-clip` — in page-relative engine
    /// coordinates (y-down, points).
    pub clip_x: f32,
    /// Painting area top-left Y (engine y-down).
    pub clip_y: f32,
    /// Painting area width in points.
    pub clip_w: f32,
    /// Painting area height in points.
    pub clip_h: f32,
    /// Every tile placement of this layer, in paint order.
    pub tiles: Vec<MaskTile>,
}

/// Issue 234 (M7) — a borrowed view of one layer of a [`SoftMask`],
/// bottom-most first.
///
/// Exists so the PDF emitter and the raster preview iterate a stack
/// uniformly: `SoftMask`'s own fields describe layer 0 (they predate the
/// stack and the public surface is additive), and this view erases that
/// difference at the one seam where it would otherwise become a branch in
/// both backends.
#[derive(Clone, Copy, Debug)]
pub struct SoftMaskLayerRef<'a> {
    /// Where this layer's coverage samples come from. Borrowed rather
    /// than cloned so the view stays `Copy` — [`MaskCoverageSource`]
    /// owns an `Arc` for the collapsed-plane kinds (Issue 234 M5).
    pub source: &'a MaskCoverageSource,
    /// Resolved coverage semantics — this layer's used `mask-mode`.
    pub coverage: otisk_image::MaskCoverage,
    /// This layer's `mask-composite` operator.
    pub composite: otisk_image::MaskComposite,
    /// Painting area top-left X (engine y-down, points).
    pub clip_x: f32,
    /// Painting area top-left Y (engine y-down, points).
    pub clip_y: f32,
    /// Painting area width in points.
    pub clip_w: f32,
    /// Painting area height in points.
    pub clip_h: f32,
    /// Every tile placement of this layer, in paint order.
    pub tiles: &'a [MaskTile],
}

impl SoftMask {
    /// Issue 234 (M7) — how many layers this mask composites. Always at
    /// least one.
    #[must_use]
    pub fn layer_count(&self) -> usize {
        1 + self.above.len()
    }

    /// Issue 234 (M7) — layer `index` counted **bottom-up**: `0` is the
    /// bottom-most layer (the last `mask-image` entry in author order),
    /// `layer_count() - 1` the top-most.
    ///
    /// Bottom-up because that is compositing order: CSS Masking 1 §4.5
    /// composites each layer against the accumulation of the layers below
    /// it, so a backend that walks `0 .. layer_count()` and folds is
    /// conformant by construction.
    #[must_use]
    pub fn layer(&self, index: usize) -> Option<SoftMaskLayerRef<'_>> {
        if index == 0 {
            return Some(SoftMaskLayerRef {
                source: &self.source,
                coverage: self.coverage,
                composite: self.composite,
                clip_x: self.clip_x,
                clip_y: self.clip_y,
                clip_w: self.clip_w,
                clip_h: self.clip_h,
                tiles: &self.tiles,
            });
        }
        let l = self.above.get(index - 1)?;
        Some(SoftMaskLayerRef {
            source: &l.source,
            coverage: l.coverage,
            composite: l.composite,
            clip_x: l.clip_x,
            clip_y: l.clip_y,
            clip_w: l.clip_w,
            clip_h: l.clip_h,
            tiles: &l.tiles,
        })
    }

    /// Issue 234 (M7) — the union of every layer's painting area, in
    /// page-relative engine coordinates (y-down, points).
    ///
    /// The mask group's `/BBox` and the preview's bound both need the
    /// whole stack's reach, not the bottom layer's.
    #[must_use]
    pub fn clip_union(&self) -> (f32, f32, f32, f32) {
        let mut x0 = self.clip_x;
        let mut y0 = self.clip_y;
        let mut x1 = self.clip_x + self.clip_w;
        let mut y1 = self.clip_y + self.clip_h;
        for l in &self.above {
            x0 = x0.min(l.clip_x);
            y0 = y0.min(l.clip_y);
            x1 = x1.max(l.clip_x + l.clip_w);
            y1 = y1.max(l.clip_y + l.clip_h);
        }
        (x0, y0, x1 - x0, y1 - y0)
    }
}

/// Issue 234 (M5) — where one [`SoftMask`]'s coverage samples come from.
///
/// M3 needed only the first variant: a raster `mask-image: url(m.png)` is
/// already a decoded image in the document registry, and each backend
/// collapses it on demand through `otisk_image::coverage_plane` so a
/// page-sized buffer never has to live on the (cloned, compared)
/// `crate::page::Page`.
///
/// The two source kinds M5 adds have no such entry to collapse:
///
/// * a CSS gradient is **painted, not fetched** — there is no registry
///   image and no pixels until something evaluates the stop ramp;
/// * an SVG carrier (`url(shape.svg)`, or the `<mask>` element a
///   same-document `url(#m)` names) *is* in the registry, but as a
///   `usvg::Tree` — turning it into samples takes a renderer, and
///   running that renderer twice (once per backend) is exactly the
///   two-implementations hazard the masking plan's §A1.4 / §A5 exists to
///   close.
///
/// Both therefore resolve to [`Self::Plane`]: the page assembler collapses
/// them **once**, through the same `otisk_image::coverage_of`, and both
/// backends read the identical bytes. The `Arc` is what keeps `Page`
/// cheap to clone; `PartialEq` still compares the samples, so a page
/// snapshot test sees a changed mask.
#[derive(Clone, Debug, PartialEq)]
pub enum MaskCoverageSource {
    /// A raster source in the document image registry
    /// (`otisk_box_tree::tree::BoxArena::images`), already fetched and
    /// decoded by the box-tree builder (Issue 234 M2). Each backend
    /// collapses it through `otisk_image::coverage_plane`.
    Image(otisk_box_tree::tree::ImageId),
    /// Coverage the page assembler already collapsed — one `/DeviceGray`
    /// tile's worth of samples, at the density
    /// `otisk_page`'s mask assembler chose. Both backends embed / blit
    /// these bytes verbatim.
    Plane(std::sync::Arc<otisk_image::GrayPlane>),
}

/// Issue 80 — descriptor for one transparency group on a page. Produced
/// by the page assembler for a box whose computed style declares a
/// non-`Normal` [`otisk_style::css::property::BlendMode`], a paintable CSS
/// mask, or an `opacity` below 1, on every page the box paints on (each
/// page carries its own groups).
///
/// The PDF emit pass turns each [`BlendGroup`] into one form XObject
/// with `/Group /S /Transparency /CS … /I true /K false`, and the
/// page's content stream invokes it via `q /BM_<mode> gs /BG<id> Do Q`
/// (the `/BM_<mode>` ExtGState carries the
/// [`otisk_style::css::property::BlendMode`]'s `/BM` entry).
/// Nested groups (a `mix-blend-mode` element inside another) appear in
/// the page's `blend_groups` vec with `parent` set to the enclosing
/// group's [`BlendGroupId`] — the form XObject for the outer group
/// invokes the inner one via its own `q /BM_<mode> gs /BG<id> Do Q`
/// inside the outer's content stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendGroup {
    /// Per-page id (= index into `crate::page::Page::blend_groups`).
    pub id: BlendGroupId,
    /// CSS `mix-blend-mode` value.
    ///
    /// Issue 234 (M3) — may now be `Normal`: a group is also recorded for
    /// an element that carries only a CSS mask, because a soft mask set in
    /// the graphics state applies **per painting operation** (masking plan
    /// §1.4, measured: two overlapping rects under one uniform 0.5 mask
    /// read 159 once and 101 twice), so the masked subtree has to be one
    /// `Do` of one transparency group. `Normal` contributes no `/BM` entry.
    pub mode: otisk_style::css::property::BlendMode,
    /// Issue 234 (M3) — the soft mask applied to this group's composited
    /// result, or `None` for a plain `mix-blend-mode` group.
    ///
    /// The PDF emitter folds it into the **same** `/ExtGState` as the
    /// group's `/BM` (and, once opacity groups route through here, its
    /// `/ca`): PDF composites `alpha = ca × smask`, which is exactly CSS's
    /// mask-then-opacity order (plan §7).
    pub mask: Option<SoftMaskId>,
    /// CSS `opacity` of the originating element, applied to the group's
    /// composited result (`1.0` for a group that only blends or masks).
    ///
    /// CSS Color 4 §3.2 applies `opacity` to the element as a whole, as an
    /// isolated group: overlapping parts of it do not show through each
    /// other, and nested opacities multiply. The PDF emitter puts it in
    /// the invoking `gs` as `/ca` and `/CA`, next to the group's `/BM` and
    /// `/SMask` (a transparency group starts with alpha 1 inside, ISO
    /// 32000-1 §11.6.6, so an inner group's alpha multiplies with this
    /// one); the raster preview composites the group's layer with it.
    pub alpha: f32,
    /// Parent group id, or `None` for a top-level group whose direct
    /// parent is the page's outer content stream.
    pub parent: Option<BlendGroupId>,
    /// Page-relative bounding box of the originating element's painted
    /// content, in points (engine y-down). Folded into the form
    /// XObject's `/BBox` entry (after y-up conversion) so PDF readers
    /// can cull / sample-correct the group accurately.
    pub bbox_x: f32,
    /// `bbox` top-left Y (engine y-down).
    pub bbox_y: f32,
    /// `bbox` width (points).
    pub bbox_w: f32,
    /// `bbox` height (points).
    pub bbox_h: f32,
    /// CSS `filter: blur()` on the originating element: the Gaussian's σ
    /// in points (CSS Filter Effects 1 §12.1: the length is the standard
    /// deviation), `0.0` for none. A group is also recorded for an
    /// element that only blurs, because the blur applies to the
    /// element's composited content, not per painting operation. The
    /// assembler grows the `bbox` by `3σ` so it holds the halo.
    ///
    /// The raster preview blurs the group's layer. The PDF has no blur,
    /// so the pipeline rasterises the group (`/FX<id>`, an image with a
    /// soft mask) and leaves `blur_sigma > 0` only on groups it supplied
    /// that image for; it resets the rest to `0.0` (drawn sharp, with a
    /// `W0042` diagnostic).
    pub blur_sigma: f32,
}

#[cfg(test)]
mod tests {
    //! Issue 102 — compile-time gate proving the engine's link-action
    //! domain is closed against the PDF/X-4-forbidden families.
    use super::LinkTarget;

    /// Exhaustive pattern match across [`LinkTarget`]. If a new
    /// variant is added (e.g. a hypothetical
    /// `LinkTarget::JavaScript(String)`) this test fails to compile
    /// with `non-exhaustive patterns` — exactly the compile-time gate
    /// Issue 102 requires. The runtime assertions just exercise both
    /// arms so the test panics meaningfully if the dispatch table is
    /// ever rewired.
    #[test]
    fn link_target_shape_is_pinned_to_external_or_internal() {
        // Don't use a `_` arm — that would defeat the purpose of the
        // gate. Both variants must be named explicitly so an added
        // variant trips the compiler.
        fn classify(t: &LinkTarget) -> &'static str {
            match t {
                LinkTarget::External(_) => "external",
                LinkTarget::Internal(_) => "internal",
            }
        }
        assert_eq!(
            classify(&LinkTarget::External("https://example.com/".to_owned())),
            "external",
        );
        assert_eq!(
            classify(&LinkTarget::Internal("sec2".to_owned())),
            "internal",
        );
    }
}
