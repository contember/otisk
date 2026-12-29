//! Issue 41: rasterise `box-shadow` fragments into PDF image XObjects.
//!
//! Box-shadow has no native PDF operator — for blurred shadows we have
//! to bake the Gaussian-blurred alpha into a bitmap and embed it as an
//! image XObject + alpha-only soft mask. Sharp shadows (blur radius
//! zero) are emitted by the content-stream encoder as filled rounded
//! rectangles; the rasterisation path here is only invoked when
//! `blur_radius > 0`.
//!
//! ## Bitmap layout
//!
//! Each blurred shadow produces one bitmap sized to cover the shadow's
//! offset+spread rectangle **plus** a `blur_radius`-wide halo on every
//! side. The bitmap resolution is fixed at one pixel per point — Phase
//! 2's seed corpus uses small shadows and the visual regression
//! comparator is pHash + pixel-diff at 100% scale, so 72 dpi is
//! sufficient for the tolerance. Higher density would balloon the
//! file size without changing pHash output.
//!
//! ## Gaussian blur algorithm
//!
//! Separable Gaussian (CSS Filter Effects §3 reference algorithm).
//! Standard deviation is `blur_radius / 2` (matches Chrome / Firefox
//! conventions for `box-shadow`); the 1-D kernel is precomputed at
//! `kernel_size = 2 * blur_radius` (rounded up to the next integer)
//! and normalised so the coefficients sum to exactly `1.0` in `f32`.
//! The horizontal pass writes into a scratch buffer; the vertical
//! pass reads the scratch and writes back into the output.
//!
//! ## Determinism
//!
//! * Kernel coefficients are computed by a fixed Gaussian formula with
//!   integer pixel offsets — no floating-point order dependencies in
//!   the kernel itself.
//! * The horizontal + vertical pass walk pixels in row-major order
//!   (deterministic), accumulating into an `f32` per pixel; the final
//!   alpha byte is `round` clamped to `0..=255`.
//! * Edge handling uses *zero* outside the bitmap (samples beyond the
//!   edge are treated as alpha=0), which is the correct semantics for
//!   a shadow on a transparent background. No edge clamping, no wrap-
//!   around — anything else would leak the box's alpha into the halo.
//!
//! Two renders of the same shadow produce byte-identical bitmaps; the
//! WASM parity SHA-256 test (Issue 31) on a fixture *with* a blurred
//! shadow will be added to lock this in once the per-shadow bitmap
//! makes it into the baseline.

use crate::pdf::deflate;
use crate::pdf::emit::OutputIntent;
use otisk_color::{unit_to_byte, IccProfileRegistry};
use otisk_page::fragment::ShadowFragment;
use otisk_style::css::value::{CmykMode, Color};

/// Maximum bitmap dimension. Defensive cap so a hostile stylesheet
/// (`box-shadow: 0 0 100000pt black`) cannot allocate gigabytes. Phase
/// 2 fixtures never approach this bound; the cap is purely a safety
/// net.
pub const SHADOW_MAX_DIM: u32 = 4096;

/// Issue 424 — padded bitmap dimensions a shadow fragment would
/// rasterise at, **before** the [`SHADOW_MAX_DIM`] cap is applied.
///
/// The bitmap covers the shadow's offset+spread rect plus a
/// `blur_radius.ceil()`-wide halo on every side at the engine's
/// 1 px / 1 pt density — the same `pad = blur.ceil()` expansion the
/// content-stream emitter re-computes for the `cm` placement matrix.
/// Returns `None` only for degenerate fragments whose padded rect
/// collapses to zero area (`w`/`h` ≤ 0 with no blur halo).
///
/// This helper is the single source of truth for the bitmap geometry;
/// [`rasterise_one`] and [`shadow_rasterises`] both consult it so the
/// builder and the content emitter can never disagree about which
/// fragments produce an `SX{n}` slot.
#[must_use]
pub fn shadow_padded_dims(s: &ShadowFragment) -> Option<(u64, u64)> {
    // The largest buffer, uncapped (saturating for non-finite geometry),
    // so the callers can apply (and report) `SHADOW_MAX_DIM` with the
    // same numbers `shadow_plane` holds to it.
    otisk_layout::blur::shadow_extent(&shadow_shape(s))
}

/// Pixels per point of a blurred shadow's bitmap. 2 px/pt (144 dpi)
/// keeps a small blur smooth on screen and in print proofs; the shadow
/// is a soft mask, so it compresses to little. A shadow whose bitmap
/// would pass [`SHADOW_MAX_DIM`] at this density is drawn at
/// [`SHADOW_DENSITY_LARGE`] instead (see [`shadow_density`]).
pub const SHADOW_DENSITY: f32 = 2.0;

/// The density of a shadow too large for [`SHADOW_DENSITY`] (a poster or
/// a wide banner): 1 px/pt, the size limit the engine always had.
pub const SHADOW_DENSITY_LARGE: f32 = 1.0;

/// Pixels per point this shadow's bitmap uses: [`SHADOW_DENSITY`] when
/// its largest buffer fits [`SHADOW_MAX_DIM`], else
/// [`SHADOW_DENSITY_LARGE`]. Size, placement and the Issue 424 predicate
/// all go through it, so they agree.
#[must_use]
pub fn shadow_density(s: &ShadowFragment) -> f32 {
    let max = u64::from(SHADOW_MAX_DIM);
    match otisk_layout::blur::shadow_extent(&shadow_shape_at(s, SHADOW_DENSITY)) {
        Some((w, h)) if w > max || h > max => SHADOW_DENSITY_LARGE,
        _ => SHADOW_DENSITY,
    }
}

/// The fragment in the bitmap's pixel grid (page points ×
/// [`shadow_density`]), for `otisk_layout::blur`.
#[must_use]
pub fn shadow_shape(s: &ShadowFragment) -> otisk_layout::blur::ShadowShape {
    shadow_shape_at(s, shadow_density(s))
}

fn shadow_shape_at(s: &ShadowFragment, d: f32) -> otisk_layout::blur::ShadowShape {
    let sc = |c: otisk_style::computed::style::CornerRadius| {
        otisk_style::computed::style::CornerRadius {
            rx: (c.rx * d).max(0.0),
            ry: (c.ry * d).max(0.0),
            ..c
        }
    };
    let rbox = |x: f32, y: f32, w: f32, h: f32, r: otisk_style::computed::style::BorderRadii| {
        otisk_layout::blur::RoundedBox {
            x: x * d,
            y: y * d,
            w: (w * d).max(0.0),
            h: (h * d).max(0.0),
            radii: otisk_style::computed::style::BorderRadii {
                top_left: sc(r.top_left),
                top_right: sc(r.top_right),
                bottom_right: sc(r.bottom_right),
                bottom_left: sc(r.bottom_left),
            },
        }
    };
    otisk_layout::blur::ShadowShape {
        shape: rbox(s.x, s.y, s.w, s.h, s.radii),
        clip: s.clip.map(|c| rbox(c.x, c.y, c.w, c.h, c.radii)),
        inset: s.inset,
        sigma: otisk_layout::blur::shadow_sigma(s.blur_radius) * d,
    }
}

/// Where a blurred shadow's bitmap lands, in page points `(x, y, w, h)`
/// (engine y-down), or `None` when it does not rasterise. The content
/// stream places the `/SXn` image with exactly this rect.
#[must_use]
pub fn shadow_bitmap_rect(s: &ShadowFragment) -> Option<(f32, f32, f32, f32)> {
    let (bx, by, w, h) =
        otisk_layout::blur::shadow_bounds(&shadow_shape(s), SHADOW_MAX_DIM as usize)?;
    let d = shadow_density(s);
    Some((bx as f32 / d, by as f32 / d, w as f32 / d, h as f32 / d))
}

/// Issue 424 — shared predicate: `true` iff this fragment is a blurred
/// shadow that [`rasterise_one`] will actually rasterise (and therefore
/// consumes an `SX{n}` resource slot).
///
/// Both sides of the blurred-shadow seam consult it:
///
/// * [`build_shadow_images_with_intent`] only allocates a slot for
///   fragments that pass, and
/// * `pdf::content::emit_shadow` only emits the `q cm /SX{n} Do Q`
///   reference (and bumps its running index) for fragments that pass.
///
/// Pre-424 the two sides used different rules — the builder consumed a
/// slot only when `rasterise_one` succeeded while the emitter bumped
/// its index for *every* blurred fragment — so one oversize shadow
/// (padded bitmap over [`SHADOW_MAX_DIM`]) shifted every later
/// `/SXn Do` by one and left the last name dangling.
#[must_use]
pub fn shadow_rasterises(s: &ShadowFragment) -> bool {
    if s.blur_radius <= 0.0 {
        // Sharp shadows are emitted as filled paths by the content
        // stream encoder; they never consume an image slot.
        return false;
    }
    match shadow_padded_dims(s) {
        Some((w, h)) => w <= u64::from(SHADOW_MAX_DIM) && h <= u64::from(SHADOW_MAX_DIM),
        None => false,
    }
}

/// Issue 120 — colour space the rasterised shadow's image XObject is
/// tagged with.
///
/// The blurred-shadow rasteriser used to be DeviceRGB-only — the bitmap
/// always carried 3 bytes per pixel and the emit pass wrote
/// `/ColorSpace /DeviceRGB`. Issue 120 widens the path: when the
/// shadow's resolved `Color` is CMYK (Managed or Device) AND the
/// document's output intent is CMYK, the bitmap carries 4 bytes per
/// pixel (the same CMYK quadruple repeated) and the emit pass writes
/// `/ColorSpace /DeviceCMYK`. The SMask plane (alpha) is unchanged —
/// always 1 byte / pixel `/DeviceGray`.
///
/// The dispatch table mirrors the sharp-shadow path's
/// `set_fill_for_intent_color` decision:
///
/// | shadow `Color`          | intent | image XObject CS |
/// |-------------------------|--------|------------------|
/// | `Cmyk { Managed }`      | CMYK   | `DeviceCMYK`     |
/// | `Cmyk { Device }`       | CMYK   | `DeviceCMYK`     |
/// | `Cmyk { _ }`            | sRGB   | `DeviceRGB` (collapse + warn) |
/// | `Rgb` (+ intent CMYK)   | CMYK   | `DeviceCMYK` (ICC convert) |
/// | `Rgb` (+ intent sRGB)   | sRGB   | `DeviceRGB`      |
/// | anything else (`Named`, `Spot`, …) | both  | `DeviceRGB` (fall through to fallback) |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowColorSpace {
    /// Three-channel `/DeviceRGB`. Pre-Issue-120 default — every shadow
    /// rendered under an sRGB output intent reaches the emit pass on
    /// this arm.
    DeviceRgb,
    /// Four-channel `/DeviceCMYK` (Issue 120). Selected only when the
    /// shadow `Color` is CMYK (Managed or Device) AND the output intent
    /// is CMYK, or when an `Rgb` shadow is ICC-converted to CMYK to
    /// match the output intent.
    DeviceCmyk,
}

/// One rasterised box-shadow ready for emit as a PDF image XObject +
/// alpha-only SMask.
///
/// `name` is the resource name the content stream's `Do` operator
/// references. `image_bytes` and `smask_bytes` are the flate-compressed
/// streams to embed verbatim. `width` / `height` are the bitmap
/// dimensions in **pixels** (which equal the bitmap's size in points
/// at the engine's 1 px / 1 pt density).
///
/// `x` / `y` are the page-relative top-left of the bitmap in points
/// (i.e. the shadow rect's top-left **minus** the blur halo).
#[derive(Debug, Clone)]
pub struct EncodedShadowImage {
    /// `/SX<index>` — registered into the page's `/Resources /XObject`
    /// dictionary and referenced by the content stream's `Do` operator.
    pub name: String,
    /// Bitmap width in pixels (equal to width in points at 72 dpi).
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Page-relative top-left X (engine y-down space).
    pub x: f32,
    /// Page-relative top-left Y (engine y-down space).
    pub y: f32,
    /// Issue 120 — colour space the image XObject is tagged with.
    /// Drives `bytes_per_pixel` (3 for RGB, 4 for CMYK) AND the
    /// `/ColorSpace` entry the emit pass writes on the XObject dict.
    pub color_space: ShadowColorSpace,
    /// Flate-compressed image samples. Layout depends on
    /// [`Self::color_space`]:
    ///
    /// * [`ShadowColorSpace::DeviceRgb`] → 3 bytes/pixel (`R G B`).
    ///   Embedded as `/Subtype /Image /ColorSpace /DeviceRGB
    ///   /BitsPerComponent 8` — the engine's sRGB output intent
    ///   applies.
    /// * [`ShadowColorSpace::DeviceCmyk`] → 4 bytes/pixel
    ///   (`C M Y K`, each in `[0, 255]`). Embedded as `/Subtype /Image
    ///   /ColorSpace /DeviceCMYK /BitsPerComponent 8` — the output
    ///   intent's CMYK profile applies.
    pub image_bytes: Vec<u8>,
    /// Flate-compressed alpha samples (1 byte/pixel). Embedded as
    /// `/Subtype /Image /ColorSpace /DeviceGray /BitsPerComponent 8`
    /// and referenced from the parent image's `/SMask` field.
    pub smask_bytes: Vec<u8>,
}

/// Rasterise every blurred `box-shadow` on a page into encoded image
/// XObjects, in fragment order.
///
/// Sharp shadows (`blur_radius == 0`) are emitted as filled rounded-
/// rect paths by the content stream encoder; this function skips them
/// and only produces entries for blurred shadows.
///
/// The returned slice's index aligns with the names the content-
/// stream encoder generates (`SX0`, `SX1`, …). That alignment is the
/// only thing that ties the rasterised image to its `Do` reference;
/// callers must not reorder or filter the slice after this call.
///
/// Issue 120 — the rasteriser dispatches on `(shadow Color, intent)`:
/// blurred CMYK shadows under a CMYK output intent emit a 4-channel
/// `/DeviceCMYK` image XObject; every other path (including the
/// existing CMYK-shadow + sRGB-intent collapse-and-warn) keeps the
/// pre-Issue-120 `/DeviceRGB` layout, byte-identical to the existing
/// WASM-parity baseline. The legacy single-arg form remains via
/// [`build_shadow_images`] which forwards `OutputIntent::Srgb` and a
/// `None` registry — the path Phase 1-4 fixtures hit.
#[must_use]
pub fn build_shadow_images(page: &otisk_page::Page) -> Vec<EncodedShadowImage> {
    build_shadow_images_with_intent(page, OutputIntent::Srgb, None)
}

/// Issue 120 — same as [`build_shadow_images`] but threads the
/// document's output intent (and optional ICC profile registry) so the
/// blurred-shadow rasteriser can pick `/DeviceCMYK` when the shadow's
/// resolved `Color` is CMYK AND the output intent is CMYK.
///
/// The legacy [`build_shadow_images`] is preserved as a thin forwarder
/// (`OutputIntent::Srgb`, registry `None`) so the existing WASM-parity
/// baseline and every sRGB-output call site stay byte-identical.
#[must_use]
pub fn build_shadow_images_with_intent(
    page: &otisk_page::Page,
    intent: OutputIntent,
    registry: Option<&IccProfileRegistry>,
) -> Vec<EncodedShadowImage> {
    let mut out = Vec::new();
    for fragment in &page.fragments {
        let otisk_page::fragment::Fragment::Shadow(s) = fragment else {
            continue;
        };
        if s.blur_radius <= 0.0 {
            continue;
        }
        let idx = out.len();
        let name = format!("SX{idx}");
        let img = rasterise_one(s, &name, intent, registry);
        // Issue 424 — the shared predicate must agree with the
        // rasteriser's success/failure: `emit_shadow` consults
        // `shadow_rasterises` to decide whether to emit `/SX{idx} Do`
        // and bump its running index, so any divergence here would
        // desync the content stream's names from the XObjects.
        debug_assert_eq!(
            img.is_some(),
            shadow_rasterises(s),
            "shadow_rasterises must predict rasterise_one's outcome (Issue 424)"
        );
        if let Some(img) = img {
            out.push(img);
        }
    }
    out
}

/// Issue 120 — resolved bitmap colour for a blurred shadow under a
/// given output intent.
///
/// The blurred-shadow path emits a single-colour bitmap (every pixel
/// carries the same paint; the SMask supplies the alpha modulation),
/// so the rasteriser collapses the shadow's typed `Color` into one of
/// these two representations before walking pixels. The dispatch
/// mirrors the sharp-shadow seam's `set_fill_for_intent_color`
/// decision (Issue 96 + 98) so the blurred path is intent-faithful
/// without per-pixel CMYK arithmetic (Path A in the Issue 120 brief).
#[derive(Debug, Clone, Copy)]
enum ShadowPaint {
    /// Three-channel RGB byte triple. The pre-Issue-120 default; every
    /// sRGB-output document hits this arm.
    Rgb { r: u8, g: u8, b: u8 },
    /// Four-channel CMYK quadruple in `[0, 255]` (each component is
    /// the round-clamped `c * 255` byte). The Issue 120 path —
    /// selected only when the shadow `Color` is CMYK (Managed OR
    /// Device) AND the output intent is CMYK, or when an `Rgb` shadow
    /// is ICC-converted to CMYK to match the output intent.
    Cmyk { c: u8, m: u8, y: u8, k: u8 },
}

/// Issue 120 — resolve the shadow's typed `Color` (plus the document's
/// output intent and optional ICC profile registry) into the bitmap
/// paint the rasteriser will tile across every pixel.
///
/// Mirrors `pdf::content::set_fill_for_intent_color` (Issue 96 + 98) so
/// the blurred-shadow image XObject's colour space matches what the
/// sharp-shadow path would write into the content stream for the same
/// `Color` + intent pair. Spec-quoted dispatch table from the Issue
/// 120 brief:
///
/// 1. **CMYK shadow + CMYK intent** → `Cmyk` (Path A — single-colour
///    DeviceCMYK image + alpha SMask).
/// 2. **CMYK shadow + sRGB intent** → `Rgb` via the existing
///    collapse-and-warn from Issue 98 (the `to_rgb_fallback` path
///    inside `Color`).
/// 3. **RGB shadow + CMYK intent** → `Cmyk` via the engine's
///    ICC-aware `convert_color` (Issue 73 / 96-99). When no registry
///    is threaded the path falls back to the naïve GCR-inverse so the
///    pre-Issue-96 byte-identity is preserved.
/// 4. **RGB shadow + sRGB intent** → `Rgb` (verbatim — pre-Issue-120
///    default).
///
/// `Color::Named` is resolved against the registry first (same as the
/// fill dispatcher) so the table sees a concrete variant.
/// `Color::Spot`, `Color::CurrentColor`, and `Color::Mix` fall through
/// on their declared / resolved fallback — the blurred shadow path
/// has no dedicated Separation / current-colour / mix handling, so
/// the dispatcher recurses on the fallback colour exactly like the
/// fill-side helper does.
fn resolve_shadow_paint(
    color: &Color,
    intent: OutputIntent,
    registry: Option<&IccProfileRegistry>,
) -> ShadowPaint {
    // `Color::Named` is registry-resolved first so the dispatch table
    // below sees a concrete `Rgb` / `Cmyk` / `Spot` variant. Missing
    // profile names recurse on the declared fallback (the resolver
    // handles that loop).
    let resolved: Color = match (color, registry) {
        (Color::Named { .. }, Some(reg)) => color.resolve_named_against(reg.profiles_view()),
        _ => color.clone(),
    };

    match (&resolved, intent.is_cmyk()) {
        // ---------- `Color::Rgb` ----------
        (Color::Rgb(rgb), false) => ShadowPaint::Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        },
        (Color::Rgb(rgb), true) => {
            // RGB shadow + CMYK intent — ICC convert sRGB → output
            // CMYK. Mirrors `set_fill_for_intent_color`'s `(Rgb, true)`
            // arm so the blurred and sharp paths agree byte-wise on
            // the paint they emit.
            if let Some(reg) = registry {
                let converted = otisk_color::convert_color(
                    &Color::Rgb(*rgb),
                    otisk_color::ColorSpaceKind::Cmyk,
                    reg,
                );
                if let Color::Cmyk { c, m, y, k, .. } = converted {
                    return ShadowPaint::Cmyk {
                        c: unit_to_byte(c),
                        m: unit_to_byte(m),
                        y: unit_to_byte(y),
                        k: unit_to_byte(k),
                    };
                }
            }
            // No registry — naïve GCR fallback. Matches the
            // pre-Issue-96 path on `set_fill_for_intent_color`.
            let (c, m, y, k) = rgb_to_cmyk_naive(rgb.r, rgb.g, rgb.b);
            ShadowPaint::Cmyk {
                c: unit_to_byte(c),
                m: unit_to_byte(m),
                y: unit_to_byte(y),
                k: unit_to_byte(k),
            }
        }
        // ---------- `Color::Cmyk { Managed | Device }` + CMYK intent ----------
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Managed | CmykMode::Device,
            },
            true,
        ) => ShadowPaint::Cmyk {
            c: unit_to_byte(*c),
            m: unit_to_byte(*m),
            y: unit_to_byte(*y),
            k: unit_to_byte(*k),
        },
        // ---------- `Color::Cmyk { _ }` + sRGB intent ----------
        // Issue 98's existing collapse-and-warn path. The
        // `to_rgb_fallback` helper carries the one-shot eprintln so
        // dev runs flag the loss visibly without spamming.
        (Color::Cmyk { .. }, false) => {
            let rgb = resolved.to_rgb_fallback();
            ShadowPaint::Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            }
        }
        // ---------- `Color::Named` (unresolved by the registry above) ----------
        // After `resolve_named_against` we should never see a `Named`
        // here unless the registry is `None` and the bare lookup
        // failed. Recurse on the declared fallback to keep the
        // dispatch total — same shape as the fill dispatcher.
        (Color::Named { fallback, .. }, _) => resolve_shadow_paint(fallback, intent, registry),
        // ---------- `Color::Spot` ----------
        // Blurred shadows do not carry Separation tint transforms (the
        // PDF representation is a raster). Forward to the cascade-
        // resolved fallback colour.
        (Color::Spot { fallback, .. }, _) => resolve_shadow_paint(fallback, intent, registry),
        // ---------- `Color::CurrentColor` / `Color::Mix` (leaked) ----------
        // Cascade is supposed to resolve these at the apply seam;
        // defensive fall-through to the typed fallback so the
        // dispatcher stays total even if a sentinel leaks.
        (Color::CurrentColor, _) | (Color::Mix { .. }, _) => {
            let rgb = resolved.to_rgb_fallback();
            if intent.is_cmyk() {
                resolve_shadow_paint(&Color::Rgb(rgb), intent, registry)
            } else {
                ShadowPaint::Rgb {
                    r: rgb.r,
                    g: rgb.g,
                    b: rgb.b,
                }
            }
        }
    }
}

/// Naïve sRGB → CMYK conversion via the canonical EMIT-tier policy
/// [`otisk_color::naive_rgb_to_cmyk_pdf`]: exact `k >= 1.0` pure-black
/// guard + 0.001 rounding (which also clamps) on all four channels.
///
/// This shadow path previously passed **K raw** (clamped C/M/Y only);
/// adopting the shared emit policy now rounds+clamps K as well.
/// Downstream `unit_to_byte` re-quantises to a `u8`, so a pixel byte can
/// flip by ±1 at a 0.001-rounding boundary — an intentional change.
fn rgb_to_cmyk_naive(r: u8, g: u8, b: u8) -> (f32, f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    otisk_color::naive_rgb_to_cmyk_pdf(rf, gf, bf)
}

/// Rasterise a single blurred shadow into an [`EncodedShadowImage`].
/// Returns `None` if the resulting bitmap would exceed [`SHADOW_MAX_DIM`]
/// on either axis or collapses to zero area (Issue 424 — the dropped
/// shadow consumes no `SX{n}` slot; `pdf::content::emit_shadow`
/// consults [`shadow_rasterises`] and skips the `Do` reference for the
/// same fragments, and the pipeline surfaces the drop as a `W0031`
/// diagnostic).
fn rasterise_one(
    s: &ShadowFragment,
    name: &str,
    intent: OutputIntent,
    registry: Option<&IccProfileRegistry>,
) -> Option<EncodedShadowImage> {
    // The coverage plane both backends share
    // (`otisk_layout::blur::shadow_plane`): σ = blur / 2, padded to 3σ,
    // anti-aliased rounded shape, cut out of the border box (outer) or
    // into the padding box (inset), at [`shadow_density`]. Its `None`
    // paths (empty plane, `SHADOW_MAX_DIM`) are exactly the ones
    // [`shadow_rasterises`] predicts (Issue 424), so the `/SXn` slots
    // stay aligned with the content stream.
    let (_, _, w, h, alpha) =
        otisk_layout::blur::shadow_plane(&shadow_shape(s), SHADOW_MAX_DIM as usize)?;
    let (x, y, _, _) = shadow_bitmap_rect(s)?;
    // Lossless: both are ≤ SHADOW_MAX_DIM (4096) here.
    let width = w as u32;
    let height = h as u32;

    // Convert alpha to 8-bit bytes (clamp + round). Image plane: solid
    // colour for every pixel (the SMask carries the visibility).
    //
    // Issue 98 widened `ShadowFragment.color` to a typed `Color`. Pre-
    // Issue-120 the blurred-path bitmap was intent-blind — every pixel
    // collapsed to `to_rgb_fallback` and the emitted image XObject was
    // tagged `/DeviceRGB`, which silently lost any CMYK that travelled
    // through `color`. Issue 120 (Path A from the brief) widens the
    // path: when the resolved shadow paint is CMYK we emit a 4-channel
    // bitmap whose pixels all carry the same `(C, M, Y, K)` quadruple
    // and the emit pass tags the XObject `/DeviceCMYK`. The SMask
    // (alpha) plane is unchanged.
    //
    // Sharp shadows continue to use the fill-operator path
    // (`pdf::content::emit_sharp_shadow`) — Issue 120 does not touch
    // it.
    let paint = resolve_shadow_paint(&s.color, intent, registry);
    let n = (width * height) as usize;
    let mut alpha_bytes: Vec<u8> = Vec::with_capacity(n);
    let (image_bytes_raw, color_space) = match paint {
        ShadowPaint::Rgb { r, g, b } => {
            let mut rgb_bytes: Vec<u8> = Vec::with_capacity(n * 3);
            for a in &alpha {
                let v = unit_to_byte(*a);
                alpha_bytes.push(v);
                rgb_bytes.push(r);
                rgb_bytes.push(g);
                rgb_bytes.push(b);
            }
            (rgb_bytes, ShadowColorSpace::DeviceRgb)
        }
        ShadowPaint::Cmyk { c, m, y, k } => {
            let mut cmyk_bytes: Vec<u8> = Vec::with_capacity(n * 4);
            for a in &alpha {
                let v = unit_to_byte(*a);
                alpha_bytes.push(v);
                // Issue 120 — every pixel carries the same CMYK
                // quadruple (Path A: single-colour mask). The SMask
                // alpha plane (`alpha_bytes`) modulates visibility,
                // so no per-pixel CMYK arithmetic is needed.
                cmyk_bytes.push(c);
                cmyk_bytes.push(m);
                cmyk_bytes.push(y);
                cmyk_bytes.push(k);
            }
            (cmyk_bytes, ShadowColorSpace::DeviceCmyk)
        }
    };
    let image_compressed = deflate::encode(&image_bytes_raw);
    let smask_compressed = deflate::encode(&alpha_bytes);

    Some(EncodedShadowImage {
        name: name.to_owned(),
        width,
        height,
        x,
        y,
        color_space,
        image_bytes: image_compressed,
        smask_bytes: smask_compressed,
    })
}

/// Encode a straight RGBA8 raster (a `filter: blur()` group, rendered
/// by the raster preview) as an image XObject with a soft mask, placed
/// with its top-left at `(x, y)` (page points, engine y-down). Under a
/// CMYK output intent the colour goes through the same naive RGB → CMYK
/// coercion a blurred RGB shadow does, so the PDF/X device space holds.
///
/// `None` when `rgba` is not `width × height × 4` bytes.
#[must_use]
pub fn encode_rgba_image(
    name: &str,
    x: f32,
    y: f32,
    width: u32,
    height: u32,
    rgba: &[u8],
    intent: OutputIntent,
) -> Option<EncodedShadowImage> {
    let n = (width as usize).checked_mul(height as usize)?;
    if rgba.len() != n.checked_mul(4)? {
        return None;
    }
    let cmyk = !matches!(intent, OutputIntent::Srgb);
    let mut color: Vec<u8> = Vec::with_capacity(n * if cmyk { 4 } else { 3 });
    let mut alpha: Vec<u8> = Vec::with_capacity(n);
    for px in rgba.as_chunks::<4>().0 {
        if cmyk {
            let (c, m, y, k) = rgb_to_cmyk_naive(px[0], px[1], px[2]);
            color.extend([c, m, y, k].map(unit_to_byte));
        } else {
            color.extend_from_slice(&px[..3]);
        }
        alpha.push(px[3]);
    }
    Some(EncodedShadowImage {
        name: name.to_owned(),
        width,
        height,
        x,
        y,
        color_space: if cmyk {
            ShadowColorSpace::DeviceCmyk
        } else {
            ShadowColorSpace::DeviceRgb
        },
        image_bytes: deflate::encode(&color),
        smask_bytes: deflate::encode(&alpha),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_layout::path::inside_rounded_rect;
    use otisk_style::computed::style::{BorderRadii, CornerRadius};

    #[test]
    fn rasterise_zero_blur_returns_none_or_passthrough() {
        // Zero-blur shadows should never reach this function — the
        // caller filters them out. We assert the function doesn't
        // panic on a degenerate input though, to keep the path safe
        // if the contract slips.
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
            blur_radius: 0.0,
            radii: BorderRadii::default(),
            color: otisk_style::css::value::Color::Rgb(otisk_style::css::value::Rgb::new(0, 0, 0)),
            inset: false,
            clip: None,
        };
        // With blur=0 the rasteriser still produces a bitmap (no halo,
        // alpha is the unblurred rect). This is a defensive path; the
        // production `build_shadow_images` filters blur=0 out.
        let img = rasterise_one(&frag, "SX0", OutputIntent::Srgb, None);
        assert!(img.is_some());
    }

    #[test]
    fn inside_rounded_rect_axis_aligned_corner_rejected() {
        // A rounded rectangle has its corners chipped off: the exact
        // corner pixel is outside, the inscribed-rect midpoint is
        // inside.
        let radii = BorderRadii {
            top_left: CornerRadius::circular(4.0),
            top_right: CornerRadius::circular(4.0),
            bottom_right: CornerRadius::circular(4.0),
            bottom_left: CornerRadius::circular(4.0),
        };
        // (0, 0) is the box top-left corner; with a 4pt circular
        // radius the corner is chipped — (0, 0) is *outside*.
        assert!(!inside_rounded_rect(0.0, 0.0, 20.0, 20.0, radii));
        // The centre of the box is comfortably inside.
        assert!(inside_rounded_rect(10.0, 10.0, 20.0, 20.0, radii));
        // A point just inside the chip should remain inside.
        assert!(inside_rounded_rect(4.0, 4.0, 20.0, 20.0, radii));
    }

    #[test]
    fn build_shadow_images_skips_sharp_shadows() {
        use otisk_page::fragment::Fragment;
        use otisk_page::Page;
        let sharp = ShadowFragment {
            x: 10.0,
            y: 10.0,
            w: 50.0,
            h: 30.0,
            blur_radius: 0.0,
            radii: BorderRadii::default(),
            color: otisk_style::css::value::Color::Rgb(otisk_style::css::value::Rgb::new(0, 0, 0)),
            inset: false,
            clip: None,
        };
        // Issue 98 — `ShadowFragment` is no longer `Copy` (typed
        // `Color` owns heap data on `Named` / `Spot`). Clone before
        // moving into the blurred clone.
        let blurred = ShadowFragment {
            blur_radius: 4.0,
            ..sharp.clone()
        };
        let page = Page {
            fragments: vec![Fragment::Shadow(sharp), Fragment::Shadow(blurred)],
            ..Page::default()
        };
        let imgs = build_shadow_images(&page);
        assert_eq!(imgs.len(), 1, "only the blurred shadow should rasterise");
        assert_eq!(imgs[0].name, "SX0");
    }

    #[test]
    fn rasterise_blurred_shadow_is_deterministic() {
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
            blur_radius: 4.0,
            radii: BorderRadii::default(),
            color: otisk_style::css::value::Color::Rgb(otisk_style::css::value::Rgb::new(
                255, 0, 0,
            )),
            inset: false,
            clip: None,
        };
        let a = rasterise_one(&frag, "SX0", OutputIntent::Srgb, None).expect("rasterise");
        let b = rasterise_one(&frag, "SX0", OutputIntent::Srgb, None).expect("rasterise");
        assert_eq!(a.image_bytes, b.image_bytes);
        assert_eq!(a.smask_bytes, b.smask_bytes);
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(a.color_space, ShadowColorSpace::DeviceRgb);
    }

    // ---------- Issue 424 — oversize shadows consume no slot ----------

    /// Helper: black RGB blurred shadow with the given geometry.
    fn blurred_frag(x: f32, y: f32, w: f32, h: f32, blur: f32) -> ShadowFragment {
        ShadowFragment {
            x,
            y,
            w,
            h,
            blur_radius: blur,
            radii: BorderRadii::default(),
            color: otisk_style::css::value::Color::Rgb(otisk_style::css::value::Rgb::new(0, 0, 0)),
            inset: false,
            clip: None,
        }
    }

    /// Issue 424 — an oversize blurred shadow (padded bitmap over
    /// `SHADOW_MAX_DIM`) must not consume an `SX{n}` slot: the next
    /// rasterising shadow gets `SX0` and its own geometry.
    #[test]
    fn issue_424_oversize_blurred_shadow_consumes_no_slot() {
        use otisk_page::fragment::Fragment;
        // pad = 3000 → 6050×6030 px, over the 4096 px cap.
        let oversize = blurred_frag(10.0, 10.0, 50.0, 30.0, 3000.0);
        // pad = 8 → 116×56 px, comfortably in range.
        let normal = blurred_frag(50.0, 50.0, 100.0, 40.0, 8.0);
        let page = otisk_page::Page {
            fragments: vec![Fragment::Shadow(oversize), Fragment::Shadow(normal)],
            ..otisk_page::Page::default()
        };
        let imgs = build_shadow_images(&page);
        assert_eq!(
            imgs.len(),
            1,
            "the oversize shadow must not rasterise; only the in-range one"
        );
        assert_eq!(
            imgs[0].name, "SX0",
            "the surviving shadow must take the first (dense) slot"
        );
        // Geometry must be the SECOND fragment's: σ = 4 pt = 8 px at
        // 2 px/pt, padded by 3σ = 24 px: 200+48 × 80+48 px at
        // (50−12, 50−12) pt.
        assert_eq!(imgs[0].width, 248);
        assert_eq!(imgs[0].height, 128);
        assert_eq!(imgs[0].x, 38.0);
        assert_eq!(imgs[0].y, 38.0);
    }

    /// Issue 424 — the shared predicate must agree with
    /// `rasterise_one`'s success/failure for every blurred fragment
    /// (the slot arithmetic on both sides of the seam keys off this).
    #[test]
    fn issue_424_shadow_rasterises_predicate_matches_rasterise_one() {
        let cases = [
            // In-range blurred shadow.
            blurred_frag(0.0, 0.0, 30.0, 20.0, 4.0),
            // Oversize via blur halo (pad inflates the bitmap).
            blurred_frag(0.0, 0.0, 30.0, 20.0, 3000.0),
            // Oversize via raw width.
            blurred_frag(0.0, 0.0, 5000.0, 20.0, 4.0),
            // Oversize via raw height.
            blurred_frag(0.0, 0.0, 30.0, 5000.0, 4.0),
            // Boundary: σ = 1 px, reach 3 px; 2045 pt = 4090 px + 6
            // → exactly 4096 (rasterises).
            blurred_frag(0.0, 0.0, 2045.0, 20.0, 1.0),
            // 2046 pt → 4098 at 2 px/pt: drawn at 1 px/pt instead.
            blurred_frag(0.0, 0.0, 2046.0, 20.0, 1.0),
            // Boundary at 1 px/pt: σ = 0.5 px, reach 2 px; 4092 pt →
            // exactly 4096 (rasterises), 4093 pt → 4097 (rejected).
            blurred_frag(0.0, 0.0, 4092.0, 20.0, 1.0),
            blurred_frag(0.0, 0.0, 4093.0, 20.0, 1.0),
            // Inset with a blur far wider than the box: the seed follows
            // the box, not σ.
            ShadowFragment {
                inset: true,
                clip: Some(otisk_page::fragment::ShadowClip {
                    x: 0.0,
                    y: 0.0,
                    w: 30.0,
                    h: 20.0,
                    radii: BorderRadii::default(),
                }),
                ..blurred_frag(0.0, 0.0, 30.0, 20.0, 3000.0)
            },
        ];
        for frag in &cases {
            let rasterised = rasterise_one(frag, "SX0", OutputIntent::Srgb, None).is_some();
            assert_eq!(
                shadow_rasterises(frag),
                rasterised,
                "predicate must match rasterise_one for blur={} w={} h={}",
                frag.blur_radius,
                frag.w,
                frag.h
            );
        }
        // Sharp shadows never consume a slot regardless of size.
        let sharp = ShadowFragment {
            blur_radius: 0.0,
            ..blurred_frag(0.0, 0.0, 30.0, 20.0, 0.0)
        };
        assert!(!shadow_rasterises(&sharp));
    }

    /// Issue 424 — `shadow_padded_dims` reports the would-be bitmap
    /// size (used by the pipeline's W0031 diagnostic args) without
    /// applying the cap.
    #[test]
    fn issue_424_shadow_padded_dims_reports_uncapped_size() {
        let oversize = blurred_frag(10.0, 10.0, 50.0, 30.0, 3000.0);
        // Too large at 2 px/pt, so reported at 1 px/pt: σ = 1500 px,
        // reach 4500 px on each side.
        assert_eq!(shadow_padded_dims(&oversize), Some((9050, 9030)));
        let normal = blurred_frag(50.0, 50.0, 100.0, 40.0, 8.0);
        assert_eq!(shadow_padded_dims(&normal), Some((248, 128)));
        // Non-finite geometry saturates (W0031 still fires) instead of
        // vanishing.
        let wild = blurred_frag(0.0, 0.0, 50.0, 30.0, f32::INFINITY);
        assert_eq!(shadow_padded_dims(&wild), Some((u64::MAX, u64::MAX)));
        assert!(!shadow_rasterises(&wild));
    }

    /// A poster-wide shadow, over the cap at 2 px/pt, is drawn at
    /// 1 px/pt rather than dropped (the size limit the engine had before
    /// 2 px/pt).
    #[test]
    fn wide_shadow_falls_back_to_one_px_per_pt() {
        let wide = blurred_frag(100.0, 100.0, 2100.0, 200.0, 20.0);
        assert_eq!(shadow_density(&wide), SHADOW_DENSITY_LARGE);
        assert!(shadow_rasterises(&wide));
        let img = rasterise_one(&wide, "SX0", OutputIntent::Srgb, None).unwrap();
        // σ = 10 px, reach 30 px: 2160 × 260 px at (70, 70) pt.
        assert_eq!((img.width, img.height), (2160, 260));
        assert_eq!((img.x, img.y), (70.0, 70.0));
        let small = blurred_frag(100.0, 100.0, 200.0, 200.0, 20.0);
        assert_eq!(shadow_density(&small), SHADOW_DENSITY);
    }

    // ---------- Issue 120 — blurred CMYK shadow path ----------

    /// Helper: build a one-shadow `Page` with the given fragment.
    fn page_with_shadow(s: ShadowFragment) -> otisk_page::Page {
        use otisk_page::fragment::Fragment;
        otisk_page::Page {
            fragments: vec![Fragment::Shadow(s)],
            ..otisk_page::Page::default()
        }
    }

    /// Issue 120 — acceptance: a blurred shadow whose `Color` is CMYK
    /// (Managed) rendered under FOGRA39 must emit a `/DeviceCMYK` image
    /// XObject (4 bytes/pixel) instead of the pre-Issue-120
    /// `/DeviceRGB` (3 bytes/pixel) layout.
    ///
    /// This is the load-bearing dispatch test for Issue 120 — the
    /// integration-level `/DeviceCMYK` byte-grep on the rendered PDF
    /// is exercised by `tests/issue_120_box_shadow_cmyk_blur.rs`; this
    /// unit covers the rasteriser's own branching so a regression on
    /// the dispatch surface fires before the integration harness loads.
    #[test]
    fn issue_120_blurred_cmyk_shadow_emits_device_cmyk_xobject() {
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
            blur_radius: 4.0,
            radii: BorderRadii::default(),
            color: Color::Cmyk {
                c: 0.0,
                m: 0.0,
                y: 0.0,
                k: 0.5,
                mode: CmykMode::Managed,
            },
            inset: false,
            clip: None,
        };
        let imgs =
            build_shadow_images_with_intent(&page_with_shadow(frag), OutputIntent::Fogra39, None);
        assert_eq!(imgs.len(), 1, "one blurred shadow → one image XObject");
        let img = &imgs[0];
        assert_eq!(
            img.color_space,
            ShadowColorSpace::DeviceCmyk,
            "issue 120: CMYK shadow under CMYK intent must emit \
             /DeviceCMYK image XObject (got {:?})",
            img.color_space,
        );
        // Sanity: 4-channel raw plane → 4 bytes/pixel after inflate.
        let inflated =
            miniz_oxide::inflate::decompress_to_vec_zlib(&img.image_bytes).expect("inflate image");
        let expected_len = (img.width * img.height * 4) as usize;
        assert_eq!(
            inflated.len(),
            expected_len,
            "issue 120: DeviceCMYK image plane must be 4 bytes/pixel \
             ({} × {} × 4 = {}, got {})",
            img.width,
            img.height,
            expected_len,
            inflated.len(),
        );
        // Every quadruple is the same `(0, 0, 0, 128)` (k=0.5 → 128).
        assert!(
            inflated
                .as_chunks::<4>()
                .0
                .iter()
                .all(|q| *q == [0, 0, 0, 128]),
            "issue 120: every pixel must carry the literal CMYK quadruple"
        );
    }

    /// Issue 120 — collapse-and-warn path is unchanged for the
    /// mixed-intent case. A CMYK shadow rendered under an sRGB output
    /// intent must continue emitting a `/DeviceRGB` image XObject via
    /// the existing `to_rgb_fallback` path Issue 98 left in place.
    #[test]
    fn issue_120_blurred_cmyk_shadow_under_srgb_intent_collapses_to_rgb() {
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
            blur_radius: 4.0,
            radii: BorderRadii::default(),
            color: Color::Cmyk {
                c: 0.0,
                m: 0.0,
                y: 0.0,
                k: 0.5,
                mode: CmykMode::Managed,
            },
            inset: false,
            clip: None,
        };
        let imgs =
            build_shadow_images_with_intent(&page_with_shadow(frag), OutputIntent::Srgb, None);
        assert_eq!(imgs.len(), 1);
        let img = &imgs[0];
        assert_eq!(
            img.color_space,
            ShadowColorSpace::DeviceRgb,
            "issue 120: CMYK shadow under sRGB intent must keep the \
             pre-Issue-120 /DeviceRGB collapse path (got {:?})",
            img.color_space,
        );
        let inflated =
            miniz_oxide::inflate::decompress_to_vec_zlib(&img.image_bytes).expect("inflate image");
        let expected_len = (img.width * img.height * 3) as usize;
        assert_eq!(inflated.len(), expected_len);
    }

    /// Issue 120 — regression guard for Issue 98. The sharp-shadow
    /// path is implemented in `pdf::content::emit_sharp_shadow` and
    /// never reaches the rasteriser; this test pins that contract by
    /// asserting `build_shadow_images_with_intent` ignores a sharp
    /// (`blur_radius == 0`) CMYK shadow exactly the same way it
    /// ignores a sharp RGB shadow, regardless of the output intent.
    ///
    /// Without this guard, a future change that started emitting an
    /// image XObject for sharp shadows would silently break the Issue
    /// 98 acceptance bullet (`0 0 0 0.5 k` literal fill-operator).
    #[test]
    fn issue_120_sharp_cmyk_shadow_path_unchanged() {
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
            blur_radius: 0.0, // sharp — emits via `emit_sharp_shadow`.
            radii: BorderRadii::default(),
            color: Color::Cmyk {
                c: 0.0,
                m: 0.0,
                y: 0.0,
                k: 0.5,
                mode: CmykMode::Managed,
            },
            inset: false,
            clip: None,
        };
        let imgs =
            build_shadow_images_with_intent(&page_with_shadow(frag), OutputIntent::Fogra39, None);
        assert!(
            imgs.is_empty(),
            "issue 120: sharp CMYK shadow must NOT rasterise to an \
             image XObject (the sharp path uses fill operators — \
             Issue 98). Found {} image(s).",
            imgs.len(),
        );
    }

    /// Issue 120 (optional coverage from the brief) — RGB shadow +
    /// CMYK intent path goes through the engine's ICC-aware colour
    /// coercion (Issue 73 / 96-99) and lands on `/DeviceCMYK`. The
    /// no-registry path falls back to the naïve GCR inverse so the
    /// pre-Issue-96 byte-identity is preserved.
    #[test]
    fn issue_120_blurred_rgb_shadow_under_cmyk_intent_uses_engine_cmyk_coercion() {
        let frag = ShadowFragment {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
            blur_radius: 4.0,
            radii: BorderRadii::default(),
            color: Color::Rgb(otisk_style::css::value::Rgb::new(255, 0, 0)),
            inset: false,
            clip: None,
        };
        let imgs =
            build_shadow_images_with_intent(&page_with_shadow(frag), OutputIntent::Fogra39, None);
        assert_eq!(imgs.len(), 1);
        let img = &imgs[0];
        assert_eq!(
            img.color_space,
            ShadowColorSpace::DeviceCmyk,
            "issue 120: RGB shadow under CMYK intent must ICC-convert \
             (or naive-GCR fallback) to /DeviceCMYK (got {:?})",
            img.color_space,
        );
        // Naive GCR inverse for `rgb(255, 0, 0)` → `cmyk(0, 1, 1, 0)`.
        let inflated =
            miniz_oxide::inflate::decompress_to_vec_zlib(&img.image_bytes).expect("inflate image");
        assert!(
            inflated
                .as_chunks::<4>()
                .0
                .iter()
                .all(|q| *q == [0, 255, 255, 0]),
            "issue 120: naive GCR-inverse for pure red must produce \
             CMYK(0, 1, 1, 0) → bytes (0, 255, 255, 0) per pixel"
        );
    }
}
