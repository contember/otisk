//! Single-page PDF 1.7 RGB emit driver.
//!
//! Take a [`Page`] (Issue 19), a list of [`FontFace`]s to embed
//! ([`otisk_text::FontCache`] hands these out), a pre-built content
//! stream (Issue 21 produces this from [`Page::fragments`]), and a set
//! of [`EmitOptions`]; return the serialised PDF bytes.
//!
//! The split between "skeleton" (this issue) and "content stream
//! encoder" (Issue 21) keeps each pass independently testable: Issue 20
//! tests pass an empty / stub content stream and assert on the structural
//! framing; Issue 21 tests the content-stream emitter against a known
//! list of fragments without spinning up the full PDF skeleton.
//!
//! Determinism contract: given identical [`EmitOptions`] + identical
//! `page` + identical `content_bytes` + identical `fonts_used`, two
//! [`emit`] calls produce byte-identical output. The three sources of
//! non-determinism the PDF format permits — `CreationDate`/`ModDate`,
//! the file ID, and stream compression — are all pinned:
//!
//! * Dates come from `EmitOptions::source_date_epoch` (UNIX seconds,
//!   UTC), not the system clock.
//! * The file ID is FNV-1a over the document title — see
//!   `deterministic_file_id` (private).
//! * Stream compression uses [`super::deflate::encode`]: one encoder
//!   (`miniz_oxide`, pure integer code) at one pinned level, so the same
//!   bytes come out natively and on `wasm32`.
//!
//! CMYK fail-fast: the page-fragment colour type
//! ([`otisk_style::css::value::Rgb`]) is RGB-only at the type level,
//! so a CMYK colour can't reach this emitter today. The private
//! `check_no_cmyk` helper is documentary — it's the seam Phase 4 will
//! plug a real `cmyk()` variant into without an API break, and a
//! belt-and-brace safety net against a custom [`Fragment`] producer
//! that sneaks a non-RGB colour through.

use std::collections::BTreeMap;
use std::sync::Arc;

use pdf_writer::types::{
    CidFontType, FontFlags, OutputIntentSubtype, PaintType, SystemInfo, TilingType, TrappingStatus,
};
use pdf_writer::writers::{Group, Resources};
use pdf_writer::{Array, Content, Filter, Finish, Name, Null, Pdf, Rect, Ref, Str, TextStr};

use super::date::pdf_writer_date;
use super::deflate;
use super::refs::{FontRefs, PageRefs, RefCounts};
use super::shadow::{EncodedShadowImage, ShadowColorSpace};
use super::subset::SubsetResult;
use crate::pdf::content::{BlendGroupStream, OverprintGState};
use otisk_box_tree::tree::DocumentImage;
use otisk_image::DecodedImage;
use otisk_options::error::RenderError;
use otisk_page::fragment::Fragment;
use otisk_page::{Document, Page};
use otisk_style::css::property::WritingModeValue;
use otisk_text::FontFace;

// The three bundled ICC profiles (sRGB for the PDF/X-4 `DestOutputProfile`
// by default, Coated FOGRA39 and the SWOP v2 substitute for the CMYK output
// intents, Issue 74) are `otisk-color`'s, read through `IccProfile::srgb()`,
// `fogra39()` and `swop_v2()`. See `crates/otisk-color/assets/icc/README.md`
// for provenance and licences.
//
// They are read at run time, inside the `OnceLock` closures below, never
// through this crate's own `include_bytes!` or a `const` / `static`
// initialiser: either puts a second copy of the bytes into this crate's
// object (Rust copies what a compile-time reference points at, and what a
// `const` holds, into every crate that evaluates it; `otisk-color` keeps
// them in `static`s for that reason). For FOGRA39 that second copy was
// 1 MiB, and 794 KB of the `@otisk/preview` bundle's gzip size.
// `otisk-pdf`'s `bundled_icc_profiles_are_embedded_once` test holds this.

// Compress the three bundled ICC profiles into their final
// `/DestOutputProfile` stream payloads once per process, behind a
// `OnceLock`. `deflate::encode` is byte-deterministic, so the cached
// bytes are identical to a fresh compression. The largest profile
// (Coated FOGRA39, ~1 MiB) costs about 5 ms to compress; a long-lived
// engine (the server, a wasm instance) pays that once rather than on
// every render.
//
// We intentionally do NOT pre-compute these at compile time via
// `LazyLock` of a literal byte slice — the encoder lives in another
// module and computing a 1 MiB constant at `const` context isn't
// feasible. `OnceLock` is the right tool: lazy, thread-safe, free
// after the first hit.
static SRGB_ICC_COMPRESSED: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
static FOGRA39_ICC_COMPRESSED: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
static SWOP_V2_ICC_COMPRESSED: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

/// Issue 74 — output-intent selection for the PDF emit pass.
///
/// The default ([`Self::Srgb`]) preserves the Phase 1+ behaviour: the
/// catalog's `/OutputIntent` declares `sRGB IEC61966-2.1` with the
/// bundled sRGB ICC as the `DestOutputProfile`, and content-stream
/// colours are emitted via PDF `rg` / `RG` operators (DeviceRGB).
///
/// The two CMYK variants ([`Self::Fogra39`], [`Self::SwopV2`]) switch
/// the output intent to a CMYK profile and instruct the content-stream
/// emitter to convert every fragment colour through the configured
/// profile and emit `k` / `K` operators (DeviceCMYK).
///
/// ## Determinism
///
/// Selection is caller-driven; the same `OutputIntent` value produces
/// byte-identical PDFs for byte-identical inputs. The five WASM-parity
/// baseline fixtures all use [`Self::Srgb`] (the default), so their
/// SHA-256 baselines remain pinned post Issue 74.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputIntent {
    /// sRGB IEC 61966-2.1 — the Phase 1+ default. Content stream emits
    /// `r g b rg` / `R G B RG` for every coloured operator.
    #[default]
    Srgb,
    /// Coated FOGRA39 — European print reference. Content stream emits
    /// `c m y k k` / `C M Y K K` for every coloured operator; RGB
    /// fragments are converted to CMYK via the bundled FOGRA39 profile
    /// at emit time.
    Fogra39,
    /// US Web Coated SWOP v2 (CGATS001 substitute). Same emit path as
    /// [`Self::Fogra39`] but routes through the SWOP profile.
    SwopV2,
}

impl OutputIntent {
    /// `true` if this intent emits DeviceCMYK operators in the content
    /// stream. The PDF emitter's content-builder gates the `k` / `K`
    /// dispatch on this method.
    #[must_use]
    pub fn is_cmyk(self) -> bool {
        matches!(self, OutputIntent::Fogra39 | OutputIntent::SwopV2)
    }
}

/// Issue 447 — which ISO conformance level the emitted document claims
/// (`PdfX4` — the default — or `PdfA2b`).
///
/// Sibling axis to [`OutputIntent`]: the conformance target picks the
/// *standard* the file claims (and therefore its identification
/// metadata plus the `/OutputIntent` `/S` subtype), while
/// [`OutputIntent`] picks the *colour space* that intent describes. The
/// two are independent — every (target × intent) pair is valid — and
/// must not be coupled.
///
/// The two targets are **mutually exclusive**: a file cannot claim both
/// PDF/X-4 and PDF/A-2b, because PDF/A-2b requires dropping the
/// `pdfxid:GTS_PDFXVersion` identifier and swapping `/S /GTS_PDFX` for
/// `/S /GTS_PDFA1`, which un-claims PDF/X-4. Hence an enum on
/// [`EmitOptions::conformance`], not an additive flag.
///
/// Issue 448 made the field observable in exactly two places, both
/// document *identity*, neither structural nor geometric:
///
/// 1. the XMP identification schema ([`super::xmp::build_xmp`]) —
///    `pdfxid:GTS_PDFXVersion` vs `pdfaid:part`/`pdfaid:conformance`,
///    and `pdf:Trapped` present vs dropped;
/// 2. the `/OutputIntents` `/S` subtype (`write_catalog`) — `/GTS_PDFX`
///    vs `/GTS_PDFA1`.
///
/// Nothing else moves: same `%PDF-1.7` header (correct for both
/// standards), same Info dict (including `/Trapped /False`), same page
/// tree, same content streams, same `/ID`. The default
/// [`ConformanceTarget::PdfX4`] therefore still reproduces every pinned
/// `wasm_parity` SHA-256 byte-for-byte.
///
/// Defined in `otisk-options` (`otisk::options::ConformanceTarget`) and
/// re-exported here so it reads as a sibling of [`OutputIntent`] at the
/// emit call sites — the same arrangement
/// [`super::preflight::PreflightLevel`] uses. `otisk-pdf` depends on
/// `otisk-options`, so the config type cannot be defined here without
/// inverting the dependency.
pub use otisk_options::options::ConformanceTarget;

/// Issue 43 — metadata needed to emit one tiling-pattern PDF object.
///
/// Captured from `Fragment::BackgroundImage` at the start of
/// [`emit`] so the per-pattern emit pass at the
/// bottom of the function can write the streams without re-walking
/// every page.
#[derive(Clone, Copy, Debug)]
struct BackgroundPatternMeta {
    /// Source image handle; the pattern's content stream paints this
    /// image XObject via `/IM<idx> Do`.
    image_idx: otisk_box_tree::tree::ImageId,
    /// Tile width in points.
    tile_w: f32,
    /// Tile height in points.
    tile_h: f32,
    /// Tile mode — drives the `/XStep` / `/YStep` choice
    /// (`Repeat` uses tile_w / tile_h; `RepeatX` sets a huge
    /// vertical sentinel so the tile doesn't repeat on Y; `RepeatY`
    /// mirrors).
    mode: otisk_page::fragment::BackgroundTile,
    /// Issue 274 — phase-shift of the tile lattice along the X axis,
    /// in points, contributed by `background-position`. Zero (the
    /// initial `0% 0%` value of CSS Backgrounds 3 §3.7) keeps the
    /// pre-Issue-274 lattice phase (identity `/Matrix`, byte-identical
    /// to every fixture that did not declare an explicit
    /// `background-position`). A declared `<length>` offset survives
    /// as a non-zero `pos_x` and feeds the pattern's `/Matrix`
    /// translation so the first tile cell lands at the spec-correct
    /// position relative to the box edges.
    pos_x: f32,
    /// Same as [`Self::pos_x`] on the Y axis (engine y-down). The
    /// pattern emit pass flips the sign when building the PDF
    /// `/Matrix` so a positive engine offset moves the tile DOWN in
    /// the PDF y-up coordinate space.
    pos_y: f32,
    /// The CTM the fragment paints under within its content stream, or
    /// `None` for identity; see [`super::content::pattern_ctms`].
    ctm: Option<[f32; 6]>,
}

/// `XStep` / `YStep` sentinel that's effectively "do not repeat on
/// this axis". PDF requires both Steps to be non-zero (pdf-writer
/// panics on `0.0`), but a value large enough to push the second
/// tile outside the clip rect is the canonical way to model
/// `repeat-x` / `repeat-y` with a tiling pattern. 1e6 pt ≈ 13,888
/// inches — well past any printable surface.
const PATTERN_NO_REPEAT_STEP: f32 = 1_000_000.0;

/// Issue 439 — captured paint state for one `Fragment::Gradient`,
/// walked once up-front so [`write_all_gradient_shadings`] can write the
/// shading + function tree without re-walking the page fragments. The
/// clip rect is in engine y-down page coordinates; the page height
/// converts it to the PDF y-up user space the axial shading `/Coords`
/// live in.
#[derive(Clone, Debug)]
struct GradientShadingMeta {
    /// The resolved gradient (angle radians, `[0, 1]` stop fractions).
    gradient: otisk_style::computed::style::Gradient,
    /// Box clip rect X (engine y-down page coords).
    clip_x: f32,
    /// Box clip rect Y.
    clip_y: f32,
    /// Box clip rect width.
    clip_w: f32,
    /// Box clip rect height.
    clip_h: f32,
    /// Page height in points (engine→PDF y-flip).
    page_height: f32,
    /// The CTM the fragment paints under within its content stream, or
    /// `None` for identity; see [`super::content::pattern_ctms`].
    ctm: Option<[f32; 6]>,
}

/// A pattern's `/Matrix`: the pattern's own matrix `own` (identity when
/// `None`) followed by the CTM it is painted under.
///
/// A pattern lives in the default coordinate space of the content stream
/// that uses it, not in the current user space (ISO 32000-1 §8.7.3.1), so
/// a `cm` in force when the pattern fills does not move it. A gradient or
/// a tiled background inside a `transform` therefore needs that CTM folded
/// into its `/Matrix`, or it stays upright while its box turns. `None`
/// when both are identity, so an untransformed pattern writes no
/// `/Matrix` and its bytes do not change.
fn pattern_matrix(own: Option<[f32; 6]>, ctm: Option<[f32; 6]>) -> Option<[f32; 6]> {
    match (own, ctm) {
        (None, None) => None,
        (Some(m), None) | (None, Some(m)) => Some(m),
        (Some(m), Some(c)) => Some(super::content::concat_matrix(m, c)),
    }
}

/// 2026-01-01T00:00:00Z in UNIX seconds. Default
/// [`EmitOptions::source_date_epoch`] — same constant the Phase 0 spike
/// pinned to.
pub const DEFAULT_EPOCH: i64 = 1_767_225_600;

/// Caller-supplied knobs that influence the PDF metadata but never the
/// rendered geometry.
///
/// Every field is observable in the output bytes (Info dict + file ID;
/// [`Self::conformance`] in the XMP identification schema and the
/// `/OutputIntents` subtype), so changing any of them is a deterministic
/// change to the emitted PDF. Defaults match the Phase 0 spike's pinned
/// constants so snapshot tests across the two crates can be
/// cross-referenced.
#[derive(Clone, Debug)]
pub struct EmitOptions {
    /// `/Creator` string in the Info dict. Free-form designer-facing
    /// text — e.g. "otisk 0.1.0" or a downstream tool name.
    pub creator: String,
    /// `/Producer` string in the Info dict. By convention this is the
    /// library that emitted the file; otisk ships its own marker so
    /// preflight tools can identify our output.
    pub producer: String,
    /// `/Title` string in the Info dict. Also seeds the deterministic
    /// file ID via FNV-1a — two PDFs with different titles get
    /// different IDs without any random source.
    pub title: String,
    /// UNIX seconds (UTC) used for both `/CreationDate` and `/ModDate`.
    /// Per `SPECIFICATION.md` §4.4 the emitter must not read the system
    /// clock; callers thread `SOURCE_DATE_EPOCH` (or any other pin) in
    /// here.
    pub source_date_epoch: i64,
    /// Issue 74 — output-intent selection for the PDF. The default
    /// ([`OutputIntent::Srgb`]) preserves the Phase 1+ sRGB DeviceRGB
    /// emit path; the CMYK variants switch the OutputIntent dict +
    /// content-stream operators to DeviceCMYK. The five WASM-parity
    /// baseline fixtures all rely on the default and remain byte-
    /// identical post Issue 74.
    pub output_intent: OutputIntent,
    /// Issue 447 — which ISO conformance level this document claims:
    /// [`ConformanceTarget::PdfX4`] (the default) or
    /// [`ConformanceTarget::PdfA2b`].
    ///
    /// **Read by the emitter as of Issue 448**, in two places and two
    /// only: the XMP identification schema ([`super::xmp::build_xmp`])
    /// and the `/OutputIntents` `/S` subtype. The default
    /// [`ConformanceTarget::PdfX4`] reproduces the pre-447 bytes
    /// exactly, so the whole `wasm_parity` SHA-256 corpus stays pinned
    /// — that is this lane's load-bearing acceptance criterion. Issue
    /// 449 adds the mode-aware self-preflight; Issue 450 the CI gate.
    ///
    /// Deliberately **not** part of the deterministic document-ID
    /// derivation in [`super::xmp`]: folding it into the FNV-1a hash
    /// would move `/ID` and every XMP `xmpMM:` UUID for the default
    /// target too (the hash input would grow a byte). The two targets
    /// are alternative *claims* about the same rendered document, so
    /// sharing a DocumentID is also semantically right.
    ///
    /// Orthogonal to [`Self::output_intent`] — see
    /// [`ConformanceTarget`].
    pub conformance: ConformanceTarget,
    /// Issue 128 — document-level writing-mode used to rotate the
    /// per-page content stream at PDF emit time (closes 111.A).
    ///
    /// When this is [`WritingModeValue::HorizontalTb`] (the initial
    /// value), no rotation is applied and the produced bytes stay
    /// byte-identical to the pre-Issue-128 emit — every WASM-parity
    /// fixture except `writing_mode_vertical_rl` hits this branch.
    /// When the resolved document writing-mode is `VerticalRl` /
    /// `VerticalLr`, the per-page content stream is wrapped in a
    /// `q <rot+translate> cm ... Q` envelope so the body content
    /// (backgrounds, borders, margin boxes, footnotes, glyph runs —
    /// everything written between `q` at the start and `Q` at the
    /// end of the stream) rotates as one unit. The page's
    /// `MediaBox` / `TrimBox` / `BleedBox` / `ArtBox` dimensions are
    /// unchanged — the rotation is content-only, NOT a `/Rotate`
    /// page-dict entry (PDF 1.7 §14.11.1 page rotation is for viewer
    /// orientation and would double-rotate the content in some
    /// readers).
    pub writing_mode: WritingModeValue,
}

impl Default for EmitOptions {
    fn default() -> Self {
        Self {
            creator: "otisk".to_owned(),
            producer: "otisk".to_owned(),
            title: "otisk PDF".to_owned(),
            source_date_epoch: DEFAULT_EPOCH,
            output_intent: OutputIntent::default(),
            // Issue 447/448 — `PdfX4` keeps the emitter on the
            // historical identification path, so this default is what
            // pins the `wasm_parity` SHA-256 baseline.
            conformance: ConformanceTarget::default(),
            writing_mode: WritingModeValue::default(),
        }
    }
}

/// Page resources the content streams reference, passed to [`emit`].
///
/// Every field defaults to empty. A per-page field (`shadow_images`,
/// `overprint_pools`, `blend_groups`) left empty means "none on any
/// page"; a non-empty one must hold exactly one entry per page.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmitResources<'a> {
    /// Blurred `box-shadow` image XObjects per page, from
    /// [`super::shadow::build_shadow_images_with_intent`]. Entry `j` on a
    /// page is the `/SX<j>` the content stream names. Sharp shadows are
    /// painted as paths and need no entry.
    pub shadow_images: &'a [Vec<EncodedShadowImage>],
    /// The deduplicated `<img>` registry
    /// ([`otisk_box_tree::tree::BoxArena::images`]). Entry `i` is
    /// written as an image XObject (plus an `/SMask` when it has alpha)
    /// and registered on every page as `/IM<i>`.
    pub images: &'a [DocumentImage],
    /// Each page's `/ExtGState` pool: the `overprint_pool` of the
    /// [`PageContentStream`](super::content::PageContentStream) its
    /// content stream came from. Slot `n` becomes `/GS_<n>`.
    pub overprint_pools: &'a [Vec<OverprintGState>],
    /// The deduplicated ICC profile registry
    /// ([`otisk_box_tree::tree::BoxArena::icc_pool`]). Each
    /// [`DocumentImage::icc_pool_idx`] indexes it; with an empty pool,
    /// images are tagged `/DeviceRGB` / `/DeviceGray`.
    pub icc_pool: &'a [otisk_box_tree::tree::IccPoolEntry],
    /// Each page's transparency-group form XObjects: the `blend_groups`
    /// of the [`PageContentStream`](super::content::PageContentStream)
    /// its content stream came from. Entry `j` becomes `/BG<j>`, and
    /// each distinct blend mode on the page one `/ExtGState /BM_<mode>`
    /// entry.
    pub blend_groups: &'a [Vec<BlendGroupStream>],
    /// The document's `@spot-color` registry. The SVG splice resolves a
    /// `spot-color(...)` fill or gradient stop inside an SVG image
    /// against it and writes a `/Separation` for the ink. With `None`, a
    /// spot paint in an SVG falls back to its declared fallback colour.
    pub spot_registry: Option<&'a otisk_color::SpotColorRegistry>,
    /// Faces shared between the document's HTML text and SVG `<text>`,
    /// from [`crate::svg_emit::font_dedup::build_external_fonts_for_svg`].
    /// The SVG splice reuses the engine's `/Type0` font and GID remap for
    /// each face listed, instead of embedding it a second time. With
    /// `None` (or an empty table) every SVG face is embedded by svg2pdf.
    pub svg_external_fonts:
        Option<&'a BTreeMap<fontdb::ID, crate::svg_emit::emit::ExternalFontEntry>>,
}

/// Emit a multi-page PDF covering `document` with the given per-page
/// pre-built `content_streams`.
///
/// `content_streams.len()` must equal `document.pages.len()`; the i-th
/// stream is the content stream for the i-th page.
///
/// `fonts_used` lists every distinct font face referenced by
/// `content_streams`. The emitter embeds each face under the resource
/// name `/F<index>` matching the order in `fonts_used`. `subsets[i]`
/// is the pre-built subset for `fonts_used[i]`, produced by
/// [`super::subset::subset_all_fonts`] over the GIDs collected by
/// [`super::content::collect_used_glyphs`]. The caller must pass the
/// **same** subsets (via their remappers) to
/// [`super::content::build_content_stream`], otherwise the content
/// stream references GIDs the embedded subsets don't carry and every
/// glyph renders as `.notdef`.
///
/// `resources` carries the shadow, image, ICC, `/ExtGState` and
/// blend-group objects the streams reference; pass
/// `&EmitResources::default()` when they reference none.
///
/// # Errors
///
/// Returns [`RenderError::Pdf`] when the document has no pages, when
/// `content_streams` or a non-empty per-page field of `resources` does
/// not have one entry per page, or when a fragment carries a colour the
/// emitter cannot write.
pub fn emit(
    document: &Document,
    fonts_used: &[Arc<FontFace>],
    content_streams: &[Vec<u8>],
    subsets: &[SubsetResult],
    codepoints: &[BTreeMap<u16, Vec<u32>>],
    resources: &EmitResources<'_>,
    options: &EmitOptions,
) -> Result<Vec<u8>, RenderError> {
    let page_count = document.pages.len();
    let no_shadows: Vec<Vec<EncodedShadowImage>>;
    let mut shadow_images = resources.shadow_images;
    if shadow_images.is_empty() {
        no_shadows = vec![Vec::new(); page_count];
        shadow_images = &no_shadows;
    }
    let no_pools: Vec<Vec<OverprintGState>>;
    let mut overprint_pools = resources.overprint_pools;
    if overprint_pools.is_empty() {
        no_pools = vec![Vec::new(); page_count];
        overprint_pools = &no_pools;
    }
    let no_groups: Vec<Vec<BlendGroupStream>>;
    let mut blend_groups = resources.blend_groups;
    if blend_groups.is_empty() {
        no_groups = vec![Vec::new(); page_count];
        blend_groups = &no_groups;
    }
    emit_inner(
        document,
        fonts_used,
        content_streams,
        subsets,
        codepoints,
        &EmitResources {
            shadow_images,
            overprint_pools,
            blend_groups,
            ..*resources
        },
        options,
    )
}

/// Issue 100 — assert the PDF 1.7 §14.11.2 + PDF/X-4 §6.3 box-
/// containment chain on a single page's resolved rectangles. Runs
/// inside the per-page emit loop (private `emit_inner`), right after
/// the four (or five) rects are computed, so a misconfigured
/// authoring stack (`bleed: 3mm; art-box: 30cm`, a per-page `:first`
/// override that shrinks TrimBox past BleedBox, …) panics
/// immediately rather than producing a malformed PDF veraPDF would
/// later flag.
///
/// The contract enforced:
///
///   * `MediaBox ⊇ BleedBox` — PDF 1.7 §14.11.2.
///   * `BleedBox ⊇ TrimBox` — PDF 1.7 §14.11.2.
///   * `TrimBox ⊇ ArtBox` — PDF 1.7 §14.11.2 + PDF/X-4 §6.3.
///   * `MediaBox ⊇ CropBox` — PDF 32000-1:2008 §14.11.2 ("CropBox
///     shall always be contained within the MediaBox"). Added in
///     Issue 284: the previous Issue 127 outward-from-TrimBox CropBox
///     semantic could protrude past MediaBox on every side; the new
///     inward-from-MediaBox semantic + this arm together close the
///     gap. The `crop_box` argument is `Option`al: `None` means the
///     author did not declare a `crop-box` descriptor on `@page` and
///     the arm is skipped (the WASM-parity baseline — PDF readers
///     default `/CropBox` to MediaBox per §14.11.2).
///
/// Pre-Issue-284 the validator also asserted `CropBox ⊇ TrimBox`
/// (Issue 100 / 127's over-interpretation of PDF/X-4 §6.3). That arm
/// was dropped because PDF 32000-1:2008 §14.11.2 does not require it
/// and the new Option-A `crop-box: <length>` semantic (inward inset
/// from MediaBox) is incompatible with it on no-bleed pages — the
/// natural CropBox sits inside TrimBox there, which is spec-legal:
/// the visible region clips trimmed content per the author's choice.
///
/// The function panics with a descriptive `format!` message — this
/// is a programmer-error / authoring-error trap, not a fallible
/// runtime path. Each panic message names the violating pair and
/// quotes both rects so a render-time failure is debuggable from
/// the log alone.
///
/// `page_index` is the zero-based page index, included in the panic
/// message so multi-page documents pinpoint the offending page.
///
/// # Panics
///
/// On any violation of the four containment relations above.
pub fn validate_box_invariants(
    page_index: usize,
    media_box: Rect,
    bleed_box: Rect,
    trim_box: Rect,
    art_box: Rect,
    crop_box: Option<Rect>,
) {
    // Issue 104 refactor — defer the containment math to the new
    // [`check_box_invariants`] helper so the engine's self-preflight
    // pass can call it without the panic side. The historical panic
    // surface (Issue 100's authoring-error trap) is preserved
    // verbatim: the helper returns the descriptive message and we
    // `panic!` with it.
    if let Err(msg) = check_box_invariants(
        page_index, media_box, bleed_box, trim_box, art_box, crop_box,
    ) {
        panic!("{}", msg);
    }
}

/// Issue 104 — derive the per-page MediaBox / BleedBox / TrimBox /
/// ArtBox quadruple the way the emit pass does internally. Kept as
/// a `pub` helper so the engine's self-preflight pass
/// ([`super::preflight::run_preflight`]) can assemble the same
/// geometry side-channel from a [`otisk_page::Document`] without
/// re-implementing the bleed / inset arithmetic.
///
/// The PDF coordinate system is y-up; TrimBox sits at `(0, 0)` to
/// `(width, height)`, and MediaBox / BleedBox extend outward by the
/// page's bleed amounts. ArtBox shrinks inward from TrimBox by
/// `page.art_inset` on all four sides. CropBox (Issue 127) shrinks
/// inward from MediaBox by `page.crop_inset` on all four sides when
/// the descriptor is declared; `None` means the author did not
/// declare a `crop-box` and the engine omits the `/CropBox` write
/// (PDF readers default it to MediaBox per PDF 1.7 §14.11.2).
#[must_use]
pub fn page_geometry(page: &otisk_page::Page) -> super::preflight::PreflightPageGeometry {
    let trim = Rect::new(0.0, 0.0, page.size.width(), page.size.height());
    // Issue 55 / 289 — MediaBox + BleedBox via the shared helper so
    // the self-preflight side-channel matches the emit pass exactly
    // (BleedBox = trim + bleed; MediaBox expands beyond it to hold the
    // printer's marks when any are declared).
    let (media, bleed) = page_media_and_bleed_boxes(
        page.size.width(),
        page.size.height(),
        &page.bleed,
        &page.marks,
    );
    // Issue 100 / 126 — ArtBox = TrimBox shrunk inward per-side.
    let inset = page.art_inset;
    let art = Rect::new(
        inset.left,
        inset.bottom,
        page.size.width() - inset.right,
        page.size.height() - inset.top,
    );
    // Issue 284 — CropBox shrinks INWARD from the MediaBox by the
    // per-side `crop-box-*` longhands (mirrors the per-side `art-box`
    // inward-inset convention from Issue 100). PDF 32000-1:2008
    // §14.11.2 requires `CropBox ⊆ MediaBox`; the previous Issue 127
    // outward-from-TrimBox semantic violated that contract whenever
    // `crop-box` was declared without matching `bleed` (CropBox would
    // protrude past MediaBox on every side — the Class D finding
    // surfaced by the Issue 283 bug-locking-tests audit).
    //
    // `None` means the author did not declare a `crop-box` descriptor
    // on `@page`; the PDF emit pass omits the `/CropBox` dict entry
    // and PDF readers default it to MediaBox per §14.11.2 — the
    // byte-stable WASM-parity baseline.
    let crop = page.crop_inset.map(|c| {
        Rect::new(
            media.x1 + c.left,
            media.y1 + c.bottom,
            media.x2 - c.right,
            media.y2 - c.top,
        )
    });
    super::preflight::PreflightPageGeometry {
        media,
        bleed,
        trim,
        art,
        crop,
    }
}

/// Issue 104 — non-panicking variant of [`validate_box_invariants`].
///
/// Returns `Ok(())` when every PDF 1.7 §14.11.2 / PDF/X-4 §6.3 box
/// containment relation holds, or `Err(message)` carrying the same
/// descriptive diagnostic the panic site emits. The
/// [`crate::pdf::preflight`] module calls this directly per page so
/// preflight at `PreflightLevel::Warn` does not abort the render.
///
/// Visibility is `pub(crate)` — the helper is an engine-internal
/// seam between Issue 100's authoring-error trap and Issue 104's
/// self-preflight surface. The public, fallible-by-panic
/// [`validate_box_invariants`] stays the documented entry point for
/// the rest of the codebase.
pub(crate) fn check_box_invariants(
    page_index: usize,
    media_box: Rect,
    bleed_box: Rect,
    trim_box: Rect,
    art_box: Rect,
    crop_box: Option<Rect>,
) -> Result<(), String> {
    // Pure containment check on `pdf_writer::Rect` quadruples
    // `(x1, y1, x2, y2)` — the outer rect must lie at or beyond the
    // inner rect on every side. The PDF coordinate system is y-up,
    // so `y1` is the bottom edge and `y2` is the top edge.
    //
    // Returns the offending side as a static string (one of `"left"`,
    // `"bottom"`, `"right"`, `"top"`) so the error message can name
    // the violation rather than dumping the whole rect pair.
    fn containment_violation(outer: Rect, inner: Rect) -> Option<&'static str> {
        // Floating-point comparison uses strict `<` / `>` — the
        // resolver writes either zero or a declared length, both of
        // which compare cleanly. A tolerance band would mask the
        // exact mis-author cases this assertion exists to catch.
        if outer.x1 > inner.x1 {
            Some("left")
        } else if outer.y1 > inner.y1 {
            Some("bottom")
        } else if outer.x2 < inner.x2 {
            Some("right")
        } else if outer.y2 < inner.y2 {
            Some("top")
        } else {
            None
        }
    }
    fn fmt_rect(r: Rect) -> String {
        format!("[{} {} {} {}]", r.x1, r.y1, r.x2, r.y2)
    }
    if let Some(side) = containment_violation(media_box, bleed_box) {
        return Err(format!(
            "Issue 100: page {page_index} violates MediaBox ⊇ BleedBox \
             on the {side} side — MediaBox {media}, BleedBox {bleed}",
            page_index = page_index,
            side = side,
            media = fmt_rect(media_box),
            bleed = fmt_rect(bleed_box),
        ));
    }
    if let Some(side) = containment_violation(bleed_box, trim_box) {
        return Err(format!(
            "Issue 100: page {page_index} violates BleedBox ⊇ TrimBox \
             on the {side} side — BleedBox {bleed}, TrimBox {trim}",
            page_index = page_index,
            side = side,
            bleed = fmt_rect(bleed_box),
            trim = fmt_rect(trim_box),
        ));
    }
    if let Some(side) = containment_violation(trim_box, art_box) {
        return Err(format!(
            "Issue 100: page {page_index} violates TrimBox ⊇ ArtBox \
             on the {side} side — TrimBox {trim}, ArtBox {art}",
            page_index = page_index,
            side = side,
            trim = fmt_rect(trim_box),
            art = fmt_rect(art_box),
        ));
    }
    if let Some(crop) = crop_box {
        // Issue 284 — `MediaBox ⊇ CropBox` arm. PDF 32000-1:2008
        // §14.11.2: "CropBox shall always be contained within the
        // MediaBox." Strict viewers (Acrobat Preflight PDF/X-4) flag
        // any page where CropBox protrudes past MediaBox as a
        // structural error. This arm closes the gap-stack that let
        // the pre-Issue-284 outward-from-TrimBox CropBox semantic
        // ship: `validate_box_invariants` only checked `CropBox ⊇
        // TrimBox`, the `pdf_spec_rules/page_boxes_nested.rs` gate
        // skipped CropBox, and veraPDF doesn't enforce the rule.
        if let Some(side) = containment_violation(media_box, crop) {
            return Err(format!(
                "Issue 284: page {page_index} violates MediaBox ⊇ CropBox \
                 on the {side} side — MediaBox {media}, CropBox {crop}",
                page_index = page_index,
                side = side,
                media = fmt_rect(media_box),
                crop = fmt_rect(crop),
            ));
        }
        // Note (Issue 284) — the engine no longer asserts `CropBox ⊇
        // TrimBox`. PDF 32000-1:2008 §14.11.2 only requires `CropBox
        // ⊆ MediaBox`; CropBox-smaller-than-TrimBox is spec-legal
        // (the visible region clips some trimmed page content — the
        // author's stylistic choice, e.g. a hidden bleed-side
        // technical marking band). The Issue 100 doc-claim that
        // PDF/X-4 §6.3 required `CropBox ⊇ TrimBox` was an over-
        // interpretation; with Option A semantics (`crop-box: 3mm`
        // insetting inward from MediaBox), the no-bleed common case
        // makes `CropBox ⊆ TrimBox` the natural result and forcing
        // ⊇ TrimBox would block any usable `crop-box` declaration on
        // a no-bleed page.
    }
    Ok(())
}

/// Issue 102 — annotation subtypes PDF/X-4 §6.4 forbids on every
/// page of a conformant document. The scanner
/// [`validate_no_forbidden_annotations`] reports any of these
/// subtype Names found in an emitted PDF byte stream; the emit-time
/// predicate [`annotation_subtype_is_pdfx4_allowed`] rejects them at
/// the write seam so the engine cannot produce them in the first
/// place.
///
/// `PrinterMark` is on the list because PDF/X-4 §6.4 permits it
/// only via the printer-marks pictogram path — which otisk
/// implements as content-stream drawing (the private
/// `append_printer_marks` helper paints the crop / cross / register
/// marks directly into each page's content stream), never as an
/// `/Annot /Subtype /PrinterMark` object. The two surfaces stay
/// decoupled: marks painted into the content stream are PDF/X-4
/// conformant; an annotation-typed PrinterMark would not be.
///
/// `Widget` covers form fields (out of v1 — see issue's "Out of
/// scope"); `FileAttachment`, `Sound`, `Movie`, `Screen`, and
/// `TrapNet` round out the multimedia / interactive forbidden set.
pub const PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES: &[&[u8]] = &[
    b"Movie",
    b"Sound",
    b"FileAttachment",
    b"Widget",
    b"Screen",
    b"PrinterMark",
    b"TrapNet",
];

/// Issue 102 — annotation subtypes the engine is allowed to emit
/// under PDF/X-4 §6.4. Today the only entry is `Link` (Issue 53
/// `<a href>`); the [`otisk_page::fragment::LinkTarget`] enum is
/// the compile-time gate that proves the engine has no path to any
/// of the [`PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES`].
///
/// Outline destinations (Issue 54) are NOT annotations — they're
/// `/Outlines` dict entries, not `/Annot` objects — so they don't
/// appear in this list.
pub const PDFX4_ALLOWED_ANNOTATION_SUBTYPES: &[&[u8]] = &[b"Link"];

/// Issue 102 — emit-time predicate: returns `true` iff `subtype` is
/// in the [`PDFX4_ALLOWED_ANNOTATION_SUBTYPES`] set. The PDF emit
/// pass calls this immediately before writing every annotation; if
/// it returns `false` the annotation is DROPPED (skipped) and the
/// process logs a one-shot warning via the private
/// `warn_dropped_forbidden_annotation_once` bus. Today every
/// annotation the engine produces is `Link`, so the predicate is
/// purely defensive — a belt-and-brace safety net against a future
/// custom `Fragment` producer that smuggles a non-Link annotation
/// through.
///
/// The matcher is exact (case-sensitive byte equality) because PDF
/// Names are case-sensitive per PDF 1.7 §7.3.5 and the standard
/// subtype Names use mixed-case forms (`Link`, `FileAttachment`, …).
#[must_use]
pub fn annotation_subtype_is_pdfx4_allowed(subtype: &[u8]) -> bool {
    PDFX4_ALLOWED_ANNOTATION_SUBTYPES.contains(&subtype)
}

/// Issue 102 — one-shot warning bus. Emits an `eprintln!` the first
/// time the engine drops a forbidden annotation at emit time; later
/// drops are silent so a runaway loop doesn't flood stderr. Mirrors
/// the one-shot pattern other Phase 4 / 5 issues established
/// (`warn_fallback_exhausted`, `warn_percentage_sum_once`, …).
///
/// The engine has no code path to a forbidden annotation today; the
/// warning exists to surface a future regression loudly the first
/// time it fires.
pub(crate) fn warn_dropped_forbidden_annotation_once(subtype: &[u8]) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SEEN: AtomicBool = AtomicBool::new(false);
    if !SEEN.swap(true, Ordering::SeqCst) {
        eprintln!(
            "otisk: dropping annotation with PDF/X-4-forbidden /Subtype /{} \
             (Issue 102 — emit-time defensive guard; this should never fire in \
             practice because the engine has no path to forbidden subtypes)",
            String::from_utf8_lossy(subtype),
        );
    }
}

/// Issue 102 — scanner that asserts a serialised PDF carries no
/// PDF/X-4-forbidden annotation subtypes.
///
/// Returns `Ok(())` when every `/Subtype /<name>` token in `pdf_bytes`
/// — only ones immediately following an `/Annot` `/Type` declaration
/// would matter formally, but the conservative scanner flags any
/// occurrence of the forbidden Names — is outside
/// [`PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES`]. Returns `Err(Vec<String>)`
/// with one human-readable diagnostic per forbidden Name observed
/// otherwise.
///
/// Issue 104 will wire this into the engine's self-preflight pass;
/// here, the function is the standalone byte-level grep so Issue
/// 102's acceptance bullet ("integration test that grep-asserts the
/// PDF byte stream for forbidden subtype Names") can call it
/// directly.
///
/// # Scanner shape
///
/// The scan is a byte-level slide over the PDF — no PDF-parsing,
/// no zlib decompression, no streaming. We look for the literal
/// token sequence `/Subtype /<name>` (one or more whitespace bytes
/// between the two Names per PDF 1.7 §7.3.5) and check whether
/// `<name>` matches any forbidden entry. The match is **followed by
/// a delimiter character** (`/`, whitespace, `[`, `]`, `<`, `>`,
/// `(`, `)`, end-of-buffer) so a Name like `MovieLite` is NOT
/// flagged as `Movie`.
///
/// The scanner does NOT decompress content streams — annotation
/// dicts are emitted as plain indirect objects, never inside
/// compressed object streams (`/ObjStm`) on otisk's emit path
/// (see DEVIATIONS 101.A — `/ObjStm` is deferred to Phase 6), so a
/// byte-level grep over the raw PDF is sufficient for the engine's
/// own output. Adversarial PDFs (e.g. files post-processed through
/// a third-party `/ObjStm` packer) are out of scope.
///
/// # Determinism
///
/// Pure byte iteration — no allocation outside the returned error
/// vector, no system calls, no clocks. Idempotent and side-effect-
/// free.
pub fn validate_no_forbidden_annotations(pdf_bytes: &[u8]) -> Result<(), Vec<String>> {
    /// PDF 1.7 §7.2.2 — token terminators after a Name.
    fn is_pdf_delim(b: u8) -> bool {
        matches!(
            b,
            b'/' | b' '
                | b'\t'
                | b'\r'
                | b'\n'
                | 0x0C
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'('
                | b')'
                | b'{'
                | b'}'
                | b'%'
        )
    }

    /// `true` iff `bytes[start..]` begins with the byte sequence
    /// `needle` *and* the byte immediately after is a delimiter (or
    /// past EOF). Stops false matches on Name prefixes like `Movie`
    /// vs. `MovieLite`.
    fn starts_with_at_word_boundary(bytes: &[u8], start: usize, needle: &[u8]) -> bool {
        let end = start.saturating_add(needle.len());
        if end > bytes.len() {
            return false;
        }
        if &bytes[start..end] != needle {
            return false;
        }
        if end == bytes.len() {
            // End-of-buffer counts as a delimiter.
            return true;
        }
        is_pdf_delim(bytes[end])
    }

    let prefix = b"/Subtype";
    let mut violations: Vec<String> = Vec::new();
    let mut byte_offset: usize = 0;
    while byte_offset + prefix.len() < pdf_bytes.len() {
        if &pdf_bytes[byte_offset..byte_offset + prefix.len()] != prefix {
            byte_offset += 1;
            continue;
        }
        // Peek the byte after the `/Subtype` Name — must be a
        // delimiter, otherwise we matched mid-Name (e.g.
        // `/SubtypeFoo`).
        if !pdf_bytes
            .get(byte_offset + prefix.len())
            .copied()
            .map(is_pdf_delim)
            .unwrap_or(false)
        {
            byte_offset += 1;
            continue;
        }
        // Skip whitespace + the `/` that opens the value Name.
        let mut cursor = byte_offset + prefix.len();
        while cursor < pdf_bytes.len()
            && matches!(pdf_bytes[cursor], b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
        {
            cursor += 1;
        }
        if cursor >= pdf_bytes.len() || pdf_bytes[cursor] != b'/' {
            byte_offset += 1;
            continue;
        }
        cursor += 1; // Past the `/` opening the value Name.
        for &forbidden in PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES {
            if starts_with_at_word_boundary(pdf_bytes, cursor, forbidden) {
                violations.push(format!(
                    "PDF/X-4 §6.4 forbidden annotation /Subtype /{} found at byte offset {}",
                    String::from_utf8_lossy(forbidden),
                    byte_offset,
                ));
                break;
            }
        }
        byte_offset += 1;
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// [`emit`] with every per-page resource slice expanded to one entry
/// per page.
fn emit_inner(
    document: &Document,
    fonts_used: &[Arc<FontFace>],
    content_streams: &[Vec<u8>],
    subsets: &[SubsetResult],
    codepoints: &[BTreeMap<u16, Vec<u32>>],
    resources: &EmitResources<'_>,
    options: &EmitOptions,
) -> Result<Vec<u8>, RenderError> {
    let &EmitResources {
        shadow_images: shadow_images_per_page,
        images,
        overprint_pools: overprint_pools_per_page,
        icc_pool,
        blend_groups: blend_groups_per_page,
        ..
    } = resources;
    if blend_groups_per_page.len() != document.pages.len() {
        return Err(RenderError::Pdf(format!(
            "blend_groups_per_page length {} does not match document.pages.len() {}",
            blend_groups_per_page.len(),
            document.pages.len(),
        )));
    }
    if overprint_pools_per_page.len() != document.pages.len() {
        return Err(RenderError::Pdf(format!(
            "overprint_pools_per_page length {} does not match document.pages.len() {}",
            overprint_pools_per_page.len(),
            document.pages.len(),
        )));
    }
    // Defensive: at least one page is required. The page-flow loop
    // already emits at least one (possibly empty) page even for an
    // empty document; the assertion catches a hand-constructed
    // `Document` with `pages: Vec::new()`.
    if document.pages.is_empty() {
        return Err(RenderError::Pdf(
            "Document has zero pages; the PDF/X-4 emitter requires at least one".to_owned(),
        ));
    }
    if content_streams.len() != document.pages.len() {
        return Err(RenderError::Pdf(format!(
            "content_streams length {} does not match document.pages.len() {}",
            content_streams.len(),
            document.pages.len(),
        )));
    }
    if shadow_images_per_page.len() != document.pages.len() {
        return Err(RenderError::Pdf(format!(
            "shadow_images_per_page length {} does not match document.pages.len() {}",
            shadow_images_per_page.len(),
            document.pages.len(),
        )));
    }
    for page in &document.pages {
        check_no_cmyk(page)?;
    }

    let shadows_per_page: Vec<usize> = shadow_images_per_page.iter().map(Vec::len).collect();
    let image_needs_smask: Vec<bool> = images
        .iter()
        .map(|img| {
            matches!(
                &img.decoded,
                DecodedImage::RgbDeviceRgb {
                    smask_bytes: Some(_),
                    ..
                }
            )
        })
        .collect();
    // Issue 43 — gather, in document order, every repeating
    // background-image fragment on each page. The vector counts AND
    // the per-fragment metadata feed two downstream stages:
    //   * The refs allocator reserves one Ref per pattern so the
    //     content stream's `/BGP<n>` resource name lines up with the
    //     n-th pattern on the page.
    //   * The PDF emit pass writes each tiling pattern's stream
    //     using the captured `(image_idx, tile_w, tile_h, mode)`.
    let bg_patterns_per_page_meta: Vec<Vec<BackgroundPatternMeta>> = document
        .pages
        .iter()
        .map(|p| {
            let ctms = super::content::pattern_ctms(p);
            p.fragments
                .iter()
                .zip(ctms)
                .filter_map(|(f, ctm)| match f {
                    Fragment::BackgroundImage(bi) => match bi.tile {
                        otisk_page::fragment::BackgroundTile::NoRepeat => None,
                        mode => Some(BackgroundPatternMeta {
                            image_idx: bi.image_idx,
                            tile_w: bi.tile_w,
                            tile_h: bi.tile_h,
                            mode,
                            // Issue 274 — `background-position` phase
                            // offset travels with the pattern so the
                            // emit pass below can write a `/Matrix
                            // [1 0 0 1 pos_x -pos_y]` entry. A
                            // declared `(6in, 0)` offset on a
                            // `repeat-y` tile lands the lattice at
                            // `(432pt, 0)` instead of the page origin.
                            // The default `(0, 0)` case keeps the
                            // identity matrix so the pre-Issue-274
                            // visual / wasm-parity baselines stay
                            // byte-identical.
                            pos_x: bi.pos_x,
                            pos_y: bi.pos_y,
                            ctm,
                        }),
                    },
                    _ => None,
                })
                .collect()
        })
        .collect();
    let bg_patterns_per_page: Vec<usize> = bg_patterns_per_page_meta.iter().map(Vec::len).collect();
    // Issue 53 — count `Fragment::Link` per page so the refs
    // allocator can reserve one indirect ref per annotation. The
    // count is zero for every page in a link-free document, in
    // which case the allocator behaves byte-identically to the
    // pre-Issue-53 path.
    let link_annots_per_page_count: Vec<usize> = document
        .pages
        .iter()
        .map(|p| {
            p.fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Link(_)))
                .count()
        })
        .collect();
    // Issue 54 — one outline ref per resolved heading entry.
    // Documents without any `<h1>`–`<h6>` element pass `0` here
    // and the allocator skips both the root + items, preserving
    // the pre-Issue-54 numbering exactly. The WASM-parity SHA-
    // 256 baseline keys off this invariant.
    let outline_item_count = document.outline.len();
    // Issue 80 — per-page count of `mix-blend-mode` transparency
    // groups. Empty (or all-zero) for documents with no blend mode
    // declarations; the allocator then short-circuits and the
    // resulting numbering is byte-identical to the pre-Issue-80
    // layout.
    let blend_groups_count_per_page: Vec<usize> =
        blend_groups_per_page.iter().map(Vec::len).collect();
    // Issue 105 — same per-page blend-mode list `register_resources`
    // builds, computed once up-front so [`write_all_blend_groups`] can
    // mirror the page's `/ExtGState /BM_<mode>` entries into the form
    // XObject's explicit `/Resources` dict (PDF/A-4 §6.2.2 testNumber
    // 2: no inherited resource names).
    let blend_modes_per_page: Vec<Vec<otisk_style::css::property::BlendMode>> =
        blend_groups_per_page
            .iter()
            .map(|streams| collect_blend_modes(streams))
            .collect();
    // Issue 105 + Issue 282 — when ANY page declares `marks:
    // registration`, the emitter writes a `/All_registration`
    // Separation colour space as an indirect object (see
    // [`write_registration_devicen_cs`]). One extra `Ref` is allocated
    // up-front for that indirect object; documents that do not use
    // the registration marks skip the allocation and keep the
    // pre-Issue-105 numbering byte-identical.
    //
    // Pre-Issue-282 this was emitted as a DeviceN `[/All]` space with
    // a PDF/A-4 §6.2.4.4 Colorants attrs dict; Acrobat 2025 rejected
    // that form under PDF 32000-1:2008 §8.6.6.5 (which forbids `/All`
    // in DeviceN names arrays). The Separation form (§8.6.6.4) is the
    // standards-blessed shape for the registration-mark colour space.
    let needs_registration_all_colorant = document.pages.iter().any(|p| p.marks.registration);
    let mut refs = PageRefs::allocate(&RefCounts {
        pages: document.pages.len(),
        fonts: fonts_used.len(),
        shadows_per_page: &shadows_per_page,
        image_needs_smask: &image_needs_smask,
        bg_patterns_per_page: &bg_patterns_per_page,
        link_annots_per_page: &link_annots_per_page_count,
        outline_items: outline_item_count,
        icc_profiles: icc_pool.len(),
        blend_groups_per_page: &blend_groups_count_per_page,
        registration_colorant: needs_registration_all_colorant,
    });

    // Issue 439 — per-page `Fragment::Gradient` list (the resolved
    // gradients in paint order) and their stop counts, used to
    // pre-allocate the axial-shading refs off `tail_alloc` (strictly
    // after every other tier — additive, so a gradient-free document is
    // byte-identical). The content-stream emit and the resource-dict
    // registration both index this list positionally (`/GRAD<j>`).
    let gradients_per_page: Vec<Vec<GradientShadingMeta>> = document
        .pages
        .iter()
        .map(|p| {
            let page_height = p.size.height();
            let ctms = super::content::pattern_ctms(p);
            p.fragments
                .iter()
                .zip(ctms)
                .filter_map(|(f, ctm)| match f {
                    Fragment::Gradient(g) => Some(GradientShadingMeta {
                        gradient: g.gradient.clone(),
                        clip_x: g.clip_x,
                        clip_y: g.clip_y,
                        clip_w: g.clip_w,
                        clip_h: g.clip_h,
                        page_height,
                        ctm,
                    }),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let gradient_subfn_counts_per_page: Vec<Vec<usize>> = gradients_per_page
        .iter()
        .map(|page| {
            page.iter()
                .map(|m| gradient_subfunction_count(&m.gradient))
                .collect()
        })
        .collect();
    refs.allocate_gradient_shadings(&gradient_subfn_counts_per_page);
    // Issue 234 (M3) — one form + one coverage-plane ref per resolved CSS
    // soft mask, bumped off the same `tail_alloc` cursor for the same
    // reason: a document that declares no mask allocates nothing and its
    // object numbering is byte-identical to the pre-mask layout.
    let soft_masks_count_per_page: Vec<usize> =
        document.pages.iter().map(|p| p.soft_masks.len()).collect();
    refs.allocate_soft_masks(&soft_masks_count_per_page);
    // Issue 234 (M7) — and one more plane per further layer, one more form
    // per `intersect` / `subtract` boundary, plus the document's single
    // inverting `/TR` if any boundary is `subtract`. All-zero for a
    // single-layer stack, so this bumps nothing and the numbering above
    // stands unchanged.
    let soft_mask_shapes_per_page: Vec<Vec<crate::pdf::refs::SoftMaskStackShape>> = document
        .pages
        .iter()
        .map(|p| p.soft_masks.iter().map(soft_mask_stack_shape).collect())
        .collect();
    refs.allocate_soft_mask_stacks(&soft_mask_shapes_per_page);
    // One shared `/Resources` object per page with groups, for the group
    // forms to reference; last off `tail_alloc`, so it only appends.
    refs.allocate_group_resources();

    let mut pdf = Pdf::new();
    pdf.set_version(1, 7);

    write_catalog(&mut pdf, &refs, options.output_intent, options.conformance);
    write_outline(&mut pdf, &refs, document);
    write_page_tree(&mut pdf, &refs, document);
    for (idx, page) in document.pages.iter().enumerate() {
        // Issue 55 — TrimBox sits at the page-content extents (the
        // size the body was laid out at); MediaBox expands by the
        // resolved bleed on each side. BleedBox == MediaBox (the
        // simplest valid choice per PDF 1.7 §14.11.2). CropBox is
        // implicit (PDF readers default it to MediaBox).
        //
        // Issue 100 — Section B of Phase 5 adds the ArtBox derived
        // from the TrimBox by shrinking inward by `page.art_inset`
        // on all four sides (zero by default — `ArtBox == TrimBox`).
        // The per-page invariant check
        // [`validate_box_invariants`] runs immediately after the
        // four rects are built so a misconfigured authoring stack
        // (e.g. `bleed: 3mm; art-box: 30cm` — inset larger than
        // the trim) panics here rather than emitting a malformed
        // PDF that veraPDF would later flag.
        //
        // Coordinates: PDF emit uses a y-up coordinate system anchored
        // at the page's bottom-left. The TrimBox stays at `(0, 0)` to
        // `(trim_w, trim_h)`; bleed extends the MediaBox outward by
        // pushing `llx`/`lly` negative and `urx`/`ury` past the trim
        // edges. The content stream coordinates never shift — bleed
        // only widens the canvas around the laid-out content.
        let trim_box = Rect::new(0.0, 0.0, page.size.width(), page.size.height());
        // Issue 55 / 289 — MediaBox + BleedBox. BleedBox = TrimBox +
        // bleed; MediaBox = BleedBox when no marks, else expanded so
        // the printer's marks (which paint beyond the bleed) land
        // inside the sheet rather than being clipped at the MediaBox
        // edge. See [`page_media_and_bleed_boxes`].
        let (media_box, bleed_box) = page_media_and_bleed_boxes(
            page.size.width(),
            page.size.height(),
            &page.bleed,
            &page.marks,
        );
        // Issue 100 / 126 — ArtBox is the TrimBox shrunk inward by
        // the per-side `art_inset.{top,right,bottom,left}` longhands
        // (or the four equal sides emitted by the `art-box: <length>`
        // shorthand at parse time). The PDF 1.7 §14.11.2 contract
        // `TrimBox ⊇ ArtBox` is enforced by the validator below per
        // side; a negative-sized ArtBox (any side inset larger than
        // the trim extent it shrinks) trips the assert.
        let art_inset = page.art_inset;
        let art_box = Rect::new(
            art_inset.left,
            art_inset.bottom,
            page.size.width() - art_inset.right,
            page.size.height() - art_inset.top,
        );
        // Issue 284 — CropBox shrinks INWARD from the MediaBox by
        // the per-side `crop_inset.{top,right,bottom,left}` longhands
        // (mirrors the per-side `art-box` inward-inset convention
        // from Issue 100). PDF 32000-1:2008 §14.11.2 requires
        // `CropBox ⊆ MediaBox`; the previous Issue 127 outward-from-
        // TrimBox semantic violated that contract whenever `crop-box`
        // was declared without matching `bleed` (CropBox would
        // protrude past MediaBox on every side). `None` means the
        // author did not declare any `crop-box` descriptor — the
        // `/CropBox` dict entry is omitted and PDF readers default it
        // to MediaBox per §14.11.2 (the byte-stable WASM-parity
        // baseline; no fixture declares `crop-box`). Both PDF 1.7
        // §14.11.2 contracts `MediaBox ⊇ CropBox` AND `CropBox ⊇
        // TrimBox` are enforced by the validator below.
        let crop_box = page.crop_inset.map(|c| {
            Rect::new(
                media_box.x1 + c.left,
                media_box.y1 + c.bottom,
                media_box.x2 - c.right,
                media_box.y2 - c.top,
            )
        });
        // Issue 100 / 127 / 284 — fail fast on a misconfigured
        // authoring stack (Phase 5 PDF/X-4 strict mode). The CropBox
        // argument is plumbed from `page.crop_inset` so a declared
        // `crop-box` violating `MediaBox ⊇ CropBox` panics here. When
        // the descriptor is absent (`None`), the CropBox arm is
        // skipped — preserving the pre-Issue-127 baseline.
        validate_box_invariants(idx, media_box, bleed_box, trim_box, art_box, crop_box);
        let spot_paints = collect_spot_uses(page);
        // Issue 80 — collect the unique [`BlendMode`]s referenced by
        // this page's blend groups so the resource-register pass can
        // emit one `/ExtGState /BM_<mode>` entry per. Encounter
        // order keeps the output deterministic.
        //
        // Issue 105 — read from the per-document `blend_modes_per_page`
        // pool so [`write_all_blend_groups`] later mirrors the same
        // list into each form XObject's `/Resources` dict.
        let blend_modes_used = blend_modes_per_page[idx].as_slice();
        // Issue 81 + Issue 282 — when the page declares `marks:
        // registration` (the Separation `/All` variant of the
        // register-cross marks, per PDF 32000-1 §8.6.6.4), the
        // mark-emission helper references `/All_registration` in the
        // appended content stream. Flag the resource-register pass so
        // it lays down the matching `/ColorSpace` entry.
        let needs_registration_cs = page.marks.registration;
        write_page(
            &mut pdf,
            &refs,
            idx,
            media_box,
            bleed_box,
            trim_box,
            art_box,
            crop_box,
            &shadow_images_per_page[idx],
            images,
            &spot_paints,
            &overprint_pools_per_page[idx],
            &blend_groups_per_page[idx],
            blend_modes_used,
            needs_registration_cs,
            options.output_intent,
        );
        // Mark glyphs paint after all body content so nothing
        // occludes them. The mark-emission helper appends to a copy
        // of the per-page content stream when marks are enabled; the
        // 5 baseline fixtures hit `marks.any() == false` and the
        // append is skipped — byte-identical to pre-Issue-55.
        let stream = if page.marks.any() {
            append_printer_marks(
                &content_streams[idx],
                page.size.width(),
                page.size.height(),
                &page.bleed,
                &page.marks,
                options.output_intent,
            )
        } else {
            content_streams[idx].clone()
        };
        // Issue 90 (55.2) — `@page { background-color: ... }` paints
        // the resolved colour over the MediaBox before any body
        // content so it sits behind every other fragment AND extends
        // through the bleed area (not clipped to TrimBox). The
        // baseline fixtures never declare a page background, so the
        // prepend is skipped and the produced bytes stay byte-
        // identical to the pre-Issue-90 emit.
        //
        // Issue 124 — `Page::background_color` is now typed `Color`.
        // The prepend helper dispatches on the variant: `Color::Rgb`
        // keeps the legacy `r g b rg` byte sequence (the
        // `bleed_per_side` WASM-parity fixture relies on this),
        // while `Color::Cmyk` / `Color::Named` / `Color::Spot` route
        // through the Issue 97 rect-fill dispatcher so a
        // `@page { background-color: cmyk(...) }` declaration lands
        // verbatim as `c m y k k` in the content stream under a CMYK
        // output intent.
        let stream = if let Some(bg) = page.background_color.as_ref() {
            prepend_page_background(&stream, media_box, bg, options.output_intent)
        } else {
            stream
        };
        // Issue 128 — when the document writing-mode is `vertical-rl`
        // / `vertical-lr`, wrap the **entire** per-page content stream
        // in a `q <rotation+translation> cm ... Q` envelope so every
        // primitive (printer marks, page background, body fragments)
        // rotates as one unit. `HorizontalTb` (the initial value) is a
        // no-op — every fixture except `writing_mode_vertical_rl` hits
        // this branch and produces byte-identical bytes to the pre-
        // Issue-128 emit (the WASM-parity baseline keys off this
        // invariant).
        let stream = wrap_content_stream_with_writing_mode(
            &stream,
            options.writing_mode,
            page.size.width(),
            page.size.height(),
        );
        write_content_stream(&mut pdf, &refs, idx, &stream);
    }
    write_info(&mut pdf, &refs, options);
    write_xmp_metadata(&mut pdf, &refs, options);
    write_dest_output_profile(&mut pdf, &refs, options.output_intent);
    write_all_fonts(&mut pdf, &refs, fonts_used, subsets, codepoints);
    write_all_shadow_images(&mut pdf, &refs, shadow_images_per_page);
    // Issue 253 — `write_all_embedded_images` may extend the engine's
    // allocator via the SVG Form XObject splice path (each
    // `DecodedImage::Svg` carrier converts to a `pdf-writer` Chunk via
    // `svg2pdf::to_chunk`, whose internal refs are renumbered into
    // fresh bumps off the engine's `tail_alloc`). We clone the
    // snapshot `PageRefs::allocate` left on `refs.tail_alloc` so
    // the rest of `emit_inner` does not need to thread a mutable
    // borrow of `refs`; the cloned allocator simply bumps locally and
    // discards on return — every Ref it hands out has already been
    // serialised into `pdf` by the splice call.
    let mut svg_tail_alloc = refs.tail_alloc;
    write_all_embedded_images(
        &mut pdf,
        &refs,
        resources,
        options.output_intent,
        &mut svg_tail_alloc,
    );
    write_all_background_patterns(&mut pdf, &refs, &bg_patterns_per_page_meta);
    // Issue 439 — emit the axial shading patterns + their stitching /
    // exponential function trees for every `Fragment::Gradient`.
    write_all_gradient_shadings(&mut pdf, &refs, &gradients_per_page, options.output_intent);
    write_all_link_annotations(&mut pdf, &refs, document);
    write_all_image_icc_profiles(&mut pdf, &refs, icc_pool);
    write_all_soft_masks(&mut pdf, &refs, document, images);
    write_all_blend_groups(
        &mut pdf,
        &refs,
        document,
        shadow_images_per_page,
        images,
        blend_groups_per_page,
        &blend_modes_per_page,
        overprint_pools_per_page,
        options.output_intent,
    );
    // Issue 105 + Issue 282 — write the indirect Separation
    // colour-space object (`/All_registration`) referenced by every
    // page's resource dict. Emitted only when at least one page
    // declares `marks: registration`; otherwise the `Option` stays
    // `None`, the ref was never allocated, and zero bytes shift in
    // the rest of the document.
    if let Some(devicen_ref) = refs.registration_devicen_cs {
        write_registration_devicen_cs(&mut pdf, devicen_ref, options.output_intent);
    }

    pdf.set_file_id(deterministic_file_id_pair(&options.title));
    Ok(pdf.finish())
}

/// Issue 80 — return the encounter-order list of unique
/// [`BlendMode`]s referenced by the page's blend groups. The list
/// drives the resource-register pass: one `/ExtGState /BM_<mode>`
/// entry per unique mode, named after the mode's PDF `/BM` Name.
fn collect_blend_modes(streams: &[BlendGroupStream]) -> Vec<otisk_style::css::property::BlendMode> {
    let mut out: Vec<otisk_style::css::property::BlendMode> = Vec::new();
    for s in streams {
        // Issue 234 (M3) — a soft-masked group (or one with an `opacity`)
        // is invoked through the pooled `/GS_<n>` that carries its
        // `/SMask` and `/ca` (plus its `/BM`, if any), so it needs no
        // standalone `/BM_<mode>` entry; and a mask- or opacity-only
        // group's mode is `Normal`, which has no `/BM` at all. Both
        // exclusions keep the ExtGState dict free of entries nothing
        // references.
        if s.uses_pooled_gs() || s.mode == otisk_style::css::property::BlendMode::Normal {
            continue;
        }
        if !out.contains(&s.mode) {
            out.push(s.mode);
        }
    }
    out
}

/// Issue 80 — write one `/Type /XObject /Subtype /Form /Group /S
/// /Transparency /CS … /I true /K false` form XObject per blend
/// group, on every page. The form's content stream is the captured
/// `BlendGroupStream::bytes` (DEFLATE-compressed); the form's
/// `/BBox` is the resolved engine y-up rect; the form's `/Group`
/// dict is populated by [`populate_transparency_group`] with the
/// `[GroupColorSpace::for_output_intent]` policy (the WeasyPrint
/// bug fix).
///
/// When every per-page group vec is empty (the WASM-parity baseline
/// plus every pre-Issue-80 fixture), this function emits **zero**
/// objects and the PDF bytes stay byte-identical to the pre-Issue-80
/// layout.
///
/// Issue 428 — each form carries an explicit `/Resources` dict (one
/// indirect object per page, shared by the page's forms) that
/// mirrors the page's FULL registration via [`register_resources`]
/// (PDF/A-4 §6.2.2 testNumber 2 forbids inheriting named resources
/// from the page), which is why this function now needs the same
/// per-page inputs the page-dict writer uses (`document` for spot
/// paints + the registration-marks flag, `shadow_images_per_page`,
/// `images`).
#[allow(clippy::too_many_arguments)]
fn write_all_blend_groups(
    pdf: &mut Pdf,
    refs: &PageRefs,
    document: &Document,
    shadow_images_per_page: &[Vec<EncodedShadowImage>],
    images: &[DocumentImage],
    blend_groups_per_page: &[Vec<BlendGroupStream>],
    blend_modes_per_page: &[Vec<otisk_style::css::property::BlendMode>],
    overprint_pools_per_page: &[Vec<OverprintGState>],
    output_intent: OutputIntent,
) {
    let cs = GroupColorSpace::for_output_intent(output_intent);
    for (page_idx, streams) in blend_groups_per_page.iter().enumerate() {
        let Some(refs_for_page) = refs.blend_groups_per_page.get(page_idx) else {
            continue;
        };
        let modes_for_page: &[otisk_style::css::property::BlendMode] = blend_modes_per_page
            .get(page_idx)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let overprint_pool: &[OverprintGState] = overprint_pools_per_page
            .get(page_idx)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        // Issue 428 — the per-page inputs `register_resources` needs to
        // mirror the page's FULL resource registration into each form
        // XObject's explicit `/Resources` dict. Computed once per page
        // (identical to the values `emit_inner`'s page loop derives for
        // the page dict) and reused for every group on the page.
        let shadow_images: &[EncodedShadowImage] = shadow_images_per_page
            .get(page_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (spot_paints, needs_registration_cs) = match document.pages.get(page_idx) {
            Some(page) => (collect_spot_uses(page), page.marks.registration),
            None => (Vec::new(), false),
        };
        // The page's registration, written once as an indirect object
        // that every group form on the page names as its `/Resources`.
        // A copy per form listed every `/BG<n>` on the page in every form,
        // so the size grew with the square of the number of groups (300
        // sibling `opacity` blocks: 2 MB of locator dicts).
        let shared_resources = refs
            .group_resources_per_page
            .get(page_idx)
            .copied()
            .flatten();
        if let Some(shared) = shared_resources {
            let mut res = pdf.indirect(shared).start::<Resources>();
            register_resources(
                &mut res,
                refs,
                page_idx,
                shadow_images,
                images,
                &spot_paints,
                overprint_pool,
                streams,
                modes_for_page,
                needs_registration_cs,
                output_intent,
            );
            res.finish();
        }
        for (j, stream) in streams.iter().enumerate() {
            let Some(group_ref) = refs_for_page.get(j).copied() else {
                continue;
            };
            // pdf-writer treats `form_xobject(ref, bytes)` as the
            // simplest path; we then attach `/BBox` + `/Group` and
            // the content stream is `bytes` (deflate-encoded by
            // setting `/Filter /FlateDecode`). Issue 78's
            // `populate_transparency_group` writes the `/Group`
            // dict entries.
            let compressed = deflate::encode(&stream.bytes);
            let mut form = pdf.form_xobject(group_ref, &compressed);
            form.filter(Filter::FlateDecode);
            form.bbox(Rect::new(
                stream.bbox.0,
                stream.bbox.1,
                stream.bbox.2,
                stream.bbox.3,
            ));
            {
                let mut g = form.group();
                populate_transparency_group(&mut g, cs);
                g.finish();
            }
            // Issue 105 / 428 — emit an explicit `/Resources` dict
            // that mirrors EVERY named resource the inner content
            // stream is allowed to reference. PDF 1.7 §7.8.3 allows
            // form XObjects to inherit named resources from the
            // parent page, but PDF/A-4 §6.2.2 testNumber 2 forbids
            // the inheritance: the form's `/Resources` MUST list
            // every named resource its content stream uses. Without
            // this dict veraPDF flags one inherited-resource check
            // per blend-group form XObject.
            //
            // Issue 105 only mirrored `F<n>` fonts plus the
            // `GS_<n>`/`BM_<mode>` ExtGState entries — but a blend
            // group's content stream is built by the same fragment
            // emitters as the page and can also reference `/IM<n>`
            // images, `/SX<n>` blurred-shadow bitmaps, nested
            // `/BG<j>` sibling/child blend-group forms (nested
            // `mix-blend-mode` elements invoke the child group from
            // the PARENT GROUP's stream — see
            // `build_grouped_stream` in `pdf::content`),
            // `/BGP<n>` background patterns, and `/CS_<name>`
            // Separation colour spaces. Issue 428 makes the mirror
            // structural: the form calls the page's own
            // [`register_resources`] with the page's inputs, so the
            // resource families and the `GS_<n>` / `IM<n>` / `SX<n>`
            // encounter-order numbering can never drift from the
            // page dict by parallel maintenance. Listing the full
            // page set is conformant — unused entries are legal
            // (PDF 1.7 §7.8.3) and the values are the SAME shared
            // indirect refs the page registers, so only the locator
            // dicts grow. The registration is written once per page
            // (`shared_resources`, above) and each form names it by
            // reference: an indirect `/Resources` is still the form's
            // own explicit dict for PDF/A-4 §6.2.2.
            match shared_resources {
                Some(shared) => {
                    form.pair(Name(b"Resources"), shared);
                }
                None => {
                    let mut form_resources = form.resources();
                    register_resources(
                        &mut form_resources,
                        refs,
                        page_idx,
                        shadow_images,
                        images,
                        &spot_paints,
                        overprint_pool,
                        streams,
                        modes_for_page,
                        needs_registration_cs,
                        output_intent,
                    );
                    form_resources.finish();
                }
            }
            form.finish();
        }
    }
}

/// Issue 234 (M3) — write the two objects each CSS soft mask needs: the
/// `/DeviceGray` coverage plane and the luminosity transparency group that
/// paints it.
///
/// ## The exact shape, and why every key is the one it is
///
/// ```text
/// <plane> <<  /Type /XObject /Subtype /Image /Width w /Height h
///             /ColorSpace /DeviceGray /BitsPerComponent 8
///             /Filter /FlateDecode >>            % no /SMask, no /Interpolate
/// <form>  <<  /Type /XObject /Subtype /Form /BBox [llx lly urx ury]
///             /Group << /Type /Group /S /Transparency /CS /DeviceGray
///                       /I true /K false >>
///             /Resources << /XObject << /MSKP0 <plane> >> >> >>
///   stream: q <clip> re W n  q <cm> /MSKP0 Do Q … Q
/// ```
///
/// and the `/ExtGState` that invokes it (written by
/// [`register_resources`]) is
/// `<< /SMask << /Type /Mask /S /Luminosity /G <form> /BC [0] >> >>`.
///
/// * **`/S /Luminosity`, never `/S /Alpha`.** Measured (masking plan
///   §A1.4): PDF computes a group's alpha as the union of its sources
///   *regardless* of `/BM`, so inside an alpha group every
///   `mask-composite` operator silently degrades to `add` — `exclude` by
///   the full 255/255. The plane therefore carries each layer's coverage
///   already collapsed to an **opaque gray**, which also makes this path
///   cheaper: a PNG mask emits one gray plane instead of three colour
///   channels plus an alpha companion.
/// * **`/CS /DeviceGray`.** The only device space legal under every
///   conformance lane (veraPDF's `[6.2.4.3/4] PDDeviceGray` needs only
///   *an* output intent, while a DeviceRGB group is illegal under a CMYK
///   intent and vice versa), the only one the engine's own byte-grep
///   preflight can never flag (`check_rule_10_device_color_matches_output_intent`),
///   and the one that keeps the RGB→luminance coefficients in
///   `otisk_image::coverage_of` rather than in the RIP (Acrobat uses
///   ≈ Rec.601 for a DeviceRGB group; CSS wants Rec.709).
/// * **`/BC [0]`.** The luminosity backdrop. Black ⇒ unpainted area of
///   the group is fully masked out, which is what `mask-clip` means. It is
///   also DeviceGray's initial value, so this is explicit rather than
///   load-bearing — but it removes a class of RIP disagreement for two
///   bytes. (Trap recorded by the plan: under `/DeviceCMYK` it would have
///   to become `[0 0 0 1]`, since all-zero CMYK is *white*.)
/// * **No `/Interpolate`.** Measured (plan §A2.5): bilinear
///   reconstruction *doubles* the error band on a hard silhouette. The
///   engine only ever writes `/Interpolate` when `image-rendering` asks,
///   so a mask plane simply never opts in.
/// * **`/I true /K false`** and the adjacency of `/S` then `/CS` come from
///   [`populate_transparency_group`], reused rather than hand-rolled:
///   the engine's own preflight rule 5 requires `/CS` within ±256 bytes of
///   each `/S /Transparency`, and that helper is what guarantees it.
/// * **An explicit `/Resources`** listing only the plane — PDF/A-4 §6.2.2
///   testNumber 2 forbids inheriting named resources from the page, and
///   unlike a blend group (whose stream is built by the page's fragment
///   emitters and can name anything) a mask group's stream references
///   exactly one XObject.
///
/// Emits **zero** objects for a document that declares no paintable mask.
fn write_all_soft_masks(
    pdf: &mut Pdf,
    refs: &PageRefs,
    document: &Document,
    images: &[DocumentImage],
) {
    // Issue 234 (M7) — the one `y = 1 - x` the whole document shares.
    // `1 - x` IS a Type-2 exponential function (`C0 [1] C1 [0] N 1`); the
    // plan body's §1.5 claim that it needs a Type-0 sampled or Type-4
    // PostScript function is wrong, and the addendum's §A4 measured this
    // form working in mupdf, Ghostscript **and** pdfium, gate-clean under
    // PDF/X-4 and PDF/A-2b with the mask-free baseline's allow-list set.
    // veraPDF's `[6.2.5/1] PDExtGState containsTR == false` does not fire
    // because the `/TR` is a key of the `/SMask` sub-dictionary, not of the
    // ExtGState itself.
    if let Some(tr) = refs.mask_invert_transfer {
        let mut f = pdf.exponential_function(tr);
        f.domain([0.0, 1.0]);
        f.range([0.0, 1.0]);
        f.c0([1.0]);
        f.c1([0.0]);
        f.n(1.0);
        f.finish();
    }
    for (page_idx, page) in document.pages.iter().enumerate() {
        let Some(page_refs) = refs.mask_groups_per_page.get(page_idx) else {
            continue;
        };
        let page_h = page.size.height();
        for (mask_idx, (mask, mr)) in page.soft_masks.iter().zip(page_refs.iter()).enumerate() {
            write_one_soft_mask(pdf, refs, mask, mr, mask_idx, page_h, images);
        }
    }
}

/// Issue 234 (M7) — write the coverage planes and the (possibly nested)
/// luminosity groups of one resolved mask stack.
fn write_one_soft_mask(
    pdf: &mut Pdf,
    refs: &PageRefs,
    mask: &otisk_page::fragment::SoftMask,
    mr: &crate::pdf::refs::SoftMaskRefs,
    mask_idx: usize,
    page_h: f32,
    images: &[DocumentImage],
) {
    let layer_count = mask.layer_count();
    // One `/DeviceGray` plane per layer, in bottom-up order.
    let plane_refs: Vec<Ref> = std::iter::once(mr.plane)
        .chain(mr.extra_planes.iter().copied())
        .take(layer_count)
        .collect();
    for (index, plane_ref) in plane_refs.iter().enumerate() {
        let Some(layer) = mask.layer(index) else {
            continue;
        };
        // Issue 234 (M5) — a raster source collapses here through the
        // one shared `coverage_plane`; a gradient or an SVG arrives
        // pre-collapsed from the page assembler (same `coverage_of`, one
        // evaluation, both backends reading the identical bytes). The
        // question is asked per **layer**, so a stack may mix the kinds
        // freely.
        let plane = match layer.source {
            otisk_page::fragment::MaskCoverageSource::Image(idx) => images
                .get(idx.idx())
                .and_then(|img| otisk_image::coverage_plane(&img.decoded, layer.coverage))
                .map(std::borrow::Cow::Owned),
            otisk_page::fragment::MaskCoverageSource::Plane(plane) => {
                Some(std::borrow::Cow::Borrowed(&**plane))
            }
        };
        // A source that cannot be decoded leaves the group empty, so
        // its luminosity is the `/BC [0]` backdrop everywhere and the
        // masked content disappears. That would turn a decode failure
        // into a blank page, so write a fully-opaque 1×1 plane
        // instead: the element paints unmasked, matching what the
        // assembler does when it cannot resolve the source at all.
        let plane = plane.unwrap_or(std::borrow::Cow::Owned(otisk_image::GrayPlane {
            width: 1,
            height: 1,
            bytes: vec![255],
        }));
        let compressed = deflate::encode(&plane.bytes);
        let mut image = pdf.image_xobject(*plane_ref, &compressed);
        image.filter(Filter::FlateDecode);
        image.width(i32::try_from(plane.width).unwrap_or(i32::MAX));
        image.height(i32::try_from(plane.height).unwrap_or(i32::MAX));
        image.color_space().device_gray();
        image.bits_per_component(8);
    }

    let mut segments = mask_stack_segments(mask);
    // Unreachable: the allocator reserved these refs from
    // [`soft_mask_stack_shape`], which derives the same segmentation from
    // the same `mask` through the same pure function. The guard exists
    // because the failure it would prevent is not a wrong picture but a
    // *broken file* — the page's `/SMask /G` names `mr.form`, so the one
    // thing this function may never do is finish without writing it.
    // Collapsing to a single segment over the bottom layer is the shape
    // whose objects are guaranteed to exist.
    debug_assert_eq!(plane_refs.len(), layer_count, "mask plane refs");
    debug_assert_eq!(mr.nested_forms.len() + 1, segments.len(), "mask group refs");
    if plane_refs.len() != layer_count || mr.nested_forms.len() + 1 != segments.len() {
        segments.clear();
        segments.push(0..1);
    }
    for (seg_idx, segment) in segments.iter().enumerate() {
        let is_outermost = seg_idx + 1 == segments.len();
        let form_ref = if is_outermost {
            mr.form
        } else {
            // Guarded above: a non-outermost segment always has its ref.
            match mr.nested_forms.get(seg_idx) {
                Some(r) => *r,
                None => continue,
            }
        };
        // The group's content, in page user space (no `/Matrix`) —
        // the same convention `write_all_blend_groups` uses, so a
        // mask and the content it masks share one coordinate frame.
        let mut content = Content::new();
        let mut used_blend: Vec<otisk_style::css::property::BlendMode> = Vec::new();
        let mut painted: Vec<usize> = Vec::new();
        let mut bbox: Option<(f32, f32, f32, f32)> = None;
        for (pos, index) in segment.clone().enumerate() {
            let Some(layer) = mask.layer(index) else {
                continue;
            };
            let gs_name: Option<String> = if pos == 0 {
                if seg_idx == 0 {
                    // The bottom of the whole stack composites against
                    // transparent black: `add` / `exclude` / `subtract`
                    // all reduce to the layer itself, `intersect` reduces
                    // to nothing at all (`s x 0`), so it paints nothing
                    // and the group's `/BC [0]` backdrop is the answer.
                    if layer.composite == otisk_image::MaskComposite::Intersect {
                        continue;
                    }
                    None
                } else {
                    // The layer that opened this segment: its operator is
                    // `intersect` or `subtract`, both realised by painting
                    // it under a nested luminosity soft mask over the
                    // accumulated below-stack (masking plan §A4). Without
                    // a `/TR` the group's luminosity is `a_s * G_s * d`
                    // = `s * d` — an exact `intersect` for *any* layer
                    // alpha, unlike `/BM /Multiply`, which the addendum
                    // measured off by up to 255/255 and on which pdfium
                    // and the two RIPs disagree by 192/255. With the
                    // inverting `/TR` it is `s * (1 - d)` — `subtract`.
                    Some(mask_nested_smask_gs_name(mask_idx, seg_idx))
                }
            } else {
                // Everything above the segment's first layer accumulates
                // inside this group with a separable blend mode. Both are
                // algebraically exact for arbitrary layer alpha *and*
                // model-independent — the pdfium-vs-RIP divergence of §A5
                // is a `Multiply`-only artefact, and this engine never
                // emits `/BM /Multiply` inside a mask group.
                let mode = match layer.composite {
                    otisk_image::MaskComposite::Add => {
                        otisk_style::css::property::BlendMode::Screen
                    }
                    otisk_image::MaskComposite::Exclude => {
                        otisk_style::css::property::BlendMode::Exclusion
                    }
                    // `intersect` / `subtract` always start a segment, so
                    // this arm is unreachable by construction of
                    // `mask_stack_segments`; treating it as `add` keeps
                    // the emitter total rather than panicking on a future
                    // segmentation bug.
                    otisk_image::MaskComposite::Intersect
                    | otisk_image::MaskComposite::Subtract => {
                        otisk_style::css::property::BlendMode::Screen
                    }
                };
                if !used_blend.contains(&mode) {
                    used_blend.push(mode);
                }
                Some(crate::pdf::content::blend_mode_gs_name(mode))
            };
            let clip_pdf_y = page_h - layer.clip_y - layer.clip_h;
            content.save_state();
            if let Some(name) = &gs_name {
                content.set_parameters(Name(name.as_bytes()));
            }
            content.rect(layer.clip_x, clip_pdf_y, layer.clip_w, layer.clip_h);
            content.clip_nonzero();
            content.end_path();
            let plane_name = mask_plane_name(mask_idx, index);
            for tile in layer.tiles {
                let tile_pdf_y = page_h - tile.y - tile.h;
                content.save_state();
                content.transform([tile.w, 0.0, 0.0, tile.h, tile.x, tile_pdf_y]);
                content.x_object(Name(plane_name.as_bytes()));
                content.restore_state();
            }
            content.restore_state();
            painted.push(index);
            bbox = Some(match bbox {
                None => (
                    layer.clip_x,
                    clip_pdf_y,
                    layer.clip_x + layer.clip_w,
                    clip_pdf_y + layer.clip_h,
                ),
                Some((x0, y0, x1, y1)) => (
                    x0.min(layer.clip_x),
                    y0.min(clip_pdf_y),
                    x1.max(layer.clip_x + layer.clip_w),
                    y1.max(clip_pdf_y + layer.clip_h),
                ),
            });
        }
        // A segment that paints nothing (a bottom-most `intersect`) still
        // needs a `/BBox`; take the layer's painting area so the group is
        // well-formed and uniformly `/BC [0]`.
        let (bx0, by0, bx1, by1) = bbox.unwrap_or_else(|| {
            let (cx, cy, cw, ch) = mask.clip_union();
            let pdf_y = page_h - cy - ch;
            (cx, pdf_y, cx + cw, pdf_y + ch)
        });
        let compressed = deflate::encode(&content.finish());
        let mut form = pdf.form_xobject(form_ref, &compressed);
        form.filter(Filter::FlateDecode);
        form.bbox(Rect::new(bx0, by0, bx1, by1));
        {
            let mut g = form.group();
            populate_transparency_group(&mut g, GroupColorSpace::DeviceGray);
            g.finish();
        }
        {
            let mut resources = form.resources();
            {
                let mut xobjects = resources.x_objects();
                for index in &painted {
                    let name = mask_plane_name(mask_idx, *index);
                    xobjects.pair(Name(name.as_bytes()), plane_refs[*index]);
                }
                // The nested below-stack group is deliberately **not**
                // listed here: it is reached through the `/SMask /G`
                // indirect reference in this segment's own ExtGState, not
                // through a `Do`, and PDF/A-4 §6.2.2 wants `/Resources` to
                // name what the *stream* references.
                xobjects.finish();
            }
            // Only written when the segment actually uses one, so a
            // single-layer mask keeps a `/Resources` dict holding exactly
            // one `/XObject` entry — byte-identical to M3's.
            if seg_idx > 0 || !used_blend.is_empty() {
                let mut ext_gs = resources.ext_g_states();
                if seg_idx > 0 {
                    if let Some(inner) = mr.nested_forms.get(seg_idx - 1) {
                        let gs_name = mask_nested_smask_gs_name(mask_idx, seg_idx);
                        let mut g = ext_gs
                            .insert(Name(gs_name.as_bytes()))
                            .start::<pdf_writer::writers::ExtGraphicsState>();
                        let mut smask = g.insert(Name(b"SMask")).dict();
                        smask.pair(Name(b"Type"), Name(b"Mask"));
                        smask.pair(Name(b"S"), Name(b"Luminosity"));
                        smask.pair(Name(b"G"), *inner);
                        smask.insert(Name(b"BC")).array().item(0.0_f32);
                        if segment_opens_with_subtract(mask, segment.start) {
                            if let Some(tr) = refs.mask_invert_transfer {
                                smask.pair(Name(b"TR"), tr);
                            }
                        }
                        smask.finish();
                        g.finish();
                    }
                }
                // Issue 80's registry, reused rather than duplicated: the
                // same `/BM_<mode>` name the page's own ExtGState pool
                // uses, so there is one naming scheme for blend-mode
                // graphics states in the whole emitter.
                for mode in &used_blend {
                    let name = crate::pdf::content::blend_mode_gs_name(*mode);
                    let mut g = ext_gs
                        .insert(Name(name.as_bytes()))
                        .start::<pdf_writer::writers::ExtGraphicsState>();
                    g.pair(Name(b"BM"), Name(mode.to_pdf_name()));
                    g.finish();
                }
                ext_gs.finish();
            }
            resources.finish();
        }
        form.finish();
    }
}

/// Issue 234 (M7) — split a mask's layer stack, bottom-up, into the
/// nested luminosity groups the PDF construction needs.
///
/// `add` and `exclude` accumulate inside the current group with a
/// separable `/BM`. `intersect` and `subtract` **discard** the
/// accumulation below them (`s*d` and `s*(1-d)` are not reachable by
/// blending a source over that accumulation), so the layer list is cut at
/// every such boundary and everything below becomes a *nested* soft mask
/// over which the boundary layer is painted — masking plan §A4.3, one
/// extra level per boundary.
///
/// Returned innermost-first: `segments[0]` is the bottom of the stack and
/// the last entry is the group the page's own `/SMask /G` points at. A
/// stack with no boundary yields exactly one segment, which is what keeps
/// the single-layer case free of any new object.
fn mask_stack_segments(mask: &otisk_page::fragment::SoftMask) -> Vec<std::ops::Range<usize>> {
    let n = mask.layer_count();
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0_usize;
    for index in 1..n {
        if mask.layer(index).is_some_and(|l| {
            matches!(
                l.composite,
                otisk_image::MaskComposite::Intersect | otisk_image::MaskComposite::Subtract
            )
        }) {
            out.push(start..index);
            start = index;
        }
    }
    out.push(start..n);
    out
}

/// Whether the layer that opens a segment asks for `subtract`, i.e.
/// whether its nested soft mask needs the inverting `/TR`.
fn segment_opens_with_subtract(mask: &otisk_page::fragment::SoftMask, start: usize) -> bool {
    mask.layer(start)
        .is_some_and(|l| l.composite == otisk_image::MaskComposite::Subtract)
}

/// Issue 234 (M7) — the object counts one mask stack needs beyond the
/// form + plane pair the M3 allocator reserves.
///
/// The **single** description of a mask's object shape: the allocator
/// calls it to reserve refs and [`write_one_soft_mask`] re-derives the
/// same segmentation to write them. Two implementations of this would
/// desync resource indices exactly as Issue 424 did.
pub(crate) fn soft_mask_stack_shape(
    mask: &otisk_page::fragment::SoftMask,
) -> crate::pdf::refs::SoftMaskStackShape {
    let segments = mask_stack_segments(mask);
    crate::pdf::refs::SoftMaskStackShape {
        extra_planes: mask.layer_count() - 1,
        nested_groups: segments.len() - 1,
        needs_invert_transfer: segments
            .iter()
            .skip(1)
            .any(|seg| segment_opens_with_subtract(mask, seg.start)),
    }
}

/// Issue 234 (M3, widened by M7) — resource name of one layer's coverage
/// plane inside a soft-mask group's own `/Resources`.
///
/// Scoped to that group's dict, so the counter restarts per mask and never
/// collides with the page's `/IM<n>` numbering. The bottom-most layer
/// keeps M3's unsuffixed `MSKP<mask>` name so a single-layer mask's
/// content stream is byte-identical to what M3 and M4 emitted; layers
/// above it are suffixed with their bottom-up index.
fn mask_plane_name(mask_idx: usize, layer_idx: usize) -> String {
    if layer_idx == 0 {
        format!("MSKP{mask_idx}")
    } else {
        format!("MSKP{mask_idx}_{layer_idx}")
    }
}

/// Issue 234 (M7) — resource name of the `/ExtGState` that installs the
/// nested below-stack soft mask (and, for `subtract`, its inverting
/// `/TR`) inside segment `seg_idx`.
fn mask_nested_smask_gs_name(mask_idx: usize, seg_idx: usize) -> String {
    format!("MSKS{mask_idx}_{seg_idx}")
}

/// Issue 53 — emit one `/Type /Annot /Subtype /Link` indirect object
/// per [`Fragment::Link`] on every page.
///
/// For each link on each page:
///
/// * `/Rect [x1 y1 x2 y2]` — page-relative hit rectangle, flipped
///   from the engine's y-down to PDF's y-up at write time.
/// * `/Border [0 0 0]` — three-zero border array per PDF 1.7
///   §12.5.4 ("no border"). Phase 4 will surface `:active` /
///   `:hover` highlights via the `/H` key.
/// * For `LinkTarget::External(uri)` — `/A /S /URI /URI (<bytes>)`.
///   The URI is emitted as a byte string (PDF 1.7 §12.6.4.7
///   "URI Actions" treats `/URI` as a byte string, not a text
///   string).
/// * For `LinkTarget::Internal(id)` — resolve the id against
///   `document.element_positions`. Resolved → `/Dest [page /XYZ x
///   y null]` (PDF 1.7 §12.3.2.2). Unresolved id → log a
///   `tracing` warning and emit a degenerate `/Dest []` so the
///   annotation still produces a valid (no-op) destination. The
///   defensive path keeps the round-trip verifier happy on
///   malformed input.
///
/// Determinism: walks the per-page fragment vec in document order;
/// `document.element_positions` is a `BTreeMap` so internal-target
/// resolution is also deterministic.
fn write_all_link_annotations(pdf: &mut Pdf, refs: &PageRefs, document: &otisk_page::Document) {
    use pdf_writer::types::{ActionType, AnnotationFlags};

    for (page_idx, page) in document.pages.iter().enumerate() {
        let Some(page_link_refs) = refs.link_annots_per_page.get(page_idx) else {
            continue;
        };
        let mut emitted = 0_usize;
        let page_h = page.size.height();
        for fragment in &page.fragments {
            let Fragment::Link(lk) = fragment else {
                continue;
            };
            let Some(annot_ref) = page_link_refs.get(emitted).copied() else {
                break;
            };
            emitted += 1;

            // Flip engine y-down to PDF y-up. `Rect::new(x1, y1, x2, y2)`
            // is happy with either ordering, but the canonical layout
            // (LLY <= URY) keeps PDF tooling free of "reversed" warnings.
            let x1 = lk.x;
            let x2 = lk.x + lk.w;
            let y_top = page_h - lk.y;
            let y_bot = page_h - (lk.y + lk.h);
            let llx = x1.min(x2);
            let urx = x1.max(x2);
            let lly = y_top.min(y_bot);
            let ury = y_top.max(y_bot);

            // Issue 102 — emit-time defensive guard. The engine emits
            // only `/Link` annotations today (Issue 53); the predicate
            // is in the [`PDFX4_ALLOWED_ANNOTATION_SUBTYPES`] set so
            // this branch always takes the `is_allowed == true` path.
            // If a future custom `Fragment` producer ever smuggles a
            // non-Link subtype through, the guard DROPS the annotation
            // and logs a one-shot warning via
            // [`warn_dropped_forbidden_annotation_once`]; the PDF emit
            // path stays sound because the per-page `/Annots` array
            // already has a slot reserved by the allocator and the
            // skipped slot becomes a degenerate empty annotation
            // (pdf-writer's `Annotation` writer is `Drop`-finalised).
            const LINK_SUBTYPE: &[u8] = b"Link";
            if !annotation_subtype_is_pdfx4_allowed(LINK_SUBTYPE) {
                // Unreachable on today's emit path — `Link` is in the
                // allowed list by construction. The branch is wired in
                // to make the regression cost of a hypothetical
                // future broken `PDFX4_ALLOWED_ANNOTATION_SUBTYPES`
                // edit immediate + auditable.
                warn_dropped_forbidden_annotation_once(LINK_SUBTYPE);
                continue;
            }
            let mut annot = pdf.annotation(annot_ref);
            annot.subtype(pdf_writer::types::AnnotationType::Link);
            annot.rect(Rect::new(llx, lly, urx, ury));
            // Phase 3 audit FU3.1 — `/F 4` (Print). PDF 1.7 §12.5.3
            // makes the annotation flags integer optional, but
            // PDF/A-4 / PDF/X-4 preflight (veraPDF clause 6.3.2)
            // requires the `Print` bit on every visible annotation
            // in a print-oriented profile. The other flags
            // (`Hidden`, `NoView`, `Invisible`, `NoZoom`, `NoRotate`)
            // must stay clear for `/Link` in PDF/A.
            annot.flags(AnnotationFlags::PRINT);
            // `/Border [0 0 0]` — no visible border on the
            // annotation (the underline comes from the UA stylesheet's
            // `text-decoration: underline`; the annotation is
            // invisible itself).
            annot.border(0.0, 0.0, 0.0, None);
            match &lk.target {
                otisk_page::fragment::LinkTarget::External(uri) => {
                    // Issue 102 — PDF/X-4 §6.4 restricts Link `/A`
                    // actions to `/S /URI` (or `/Dest`, the
                    // Internal-target arm below). The
                    // [`LinkTarget::External`] variant pairs with
                    // `ActionType::Uri` *by construction* — there is
                    // no `LinkTarget::JavaScript(...)` /
                    // `LinkTarget::Launch(...)` variant on the enum,
                    // so the compiler proves at this seam that the
                    // emitted action is `/S /URI`. The
                    // `debug_assert_eq!` below pins the pdf-writer
                    // enum value so an accidental dispatch-table
                    // edit (e.g. dropping in `ActionType::JavaScript`
                    // by typo) fails loudly in debug builds.
                    let action_type = ActionType::Uri;
                    debug_assert_eq!(
                        action_type,
                        ActionType::Uri,
                        "Issue 102: PDF/X-4 §6.4 forbids non-URI Link actions; \
                         only ActionType::Uri may be emitted on the External arm",
                    );
                    let mut action = annot.action();
                    action.action_type(action_type);
                    action.uri(Str(uri.as_bytes()));
                    action.finish();
                }
                otisk_page::fragment::LinkTarget::Internal(id) => {
                    if let Some(pos) = document.element_positions.get(id) {
                        if let Some(target_page) = refs.pages.get(pos.page_idx) {
                            // Convert the target's engine y-down `y` to
                            // PDF y-up `top` for the `/XYZ` array.
                            let target_y = page_h - pos.y;
                            let mut dest: Array<'_> = annot.insert(Name(b"Dest")).start();
                            dest.item(target_page.page);
                            dest.item(Name(b"XYZ"));
                            dest.item(pos.x);
                            dest.item(target_y);
                            // PDF 1.7 §12.3.2.2 — `null` zoom retains
                            // the current zoom. pdf-writer's `Null`
                            // sentinel encodes the bare `null` token.
                            dest.item(Null);
                            dest.finish();
                        } else {
                            // Internal ref past `max_pages` — defensive
                            // drop. The annotation is still emitted
                            // (with no destination) so the round-trip
                            // verifier sees a valid object.
                        }
                    } else {
                        // Unresolved id — Phase 4 will surface a typed
                        // diagnostic via the existing
                        // [`otisk_diag::DiagCode`] channel; for now we
                        // log a `tracing`-flavoured stderr line and
                        // drop the destination silently.
                        eprintln!(
                            "warning: link annotation references unknown id `#{id}`; emitted without destination",
                        );
                    }
                }
            }
            annot.finish();
        }
    }
}

/// Issue 43 — emit one PDF tiling-pattern object per repeating
/// background-image fragment.
///
/// Each pattern is a `/Type /Pattern /PatternType 1` stream:
///
/// * `/BBox = [0 0 tile_w tile_h]` — the tile's own coordinate-space
///   bounds.
/// * `/XStep` / `/YStep` — `tile_w` / `tile_h` for `Repeat`;
///   `PATTERN_NO_REPEAT_STEP` for the non-repeating axis on
///   `RepeatX` / `RepeatY`.
/// * `/PaintType 1` (Colored) — the pattern carries its own colour
///   (the embedded image's RGB).
/// * `/TilingType 1` (ConstantSpacing).
/// * Content stream: `q tile_w 0 0 tile_h 0 0 cm /IM<n> Do Q`.
/// * `/Resources /XObject /IM<n>` — references the image XObject so
///   PDF readers can resolve the `Do` inside the pattern stream
///   (PDF 1.7 §8.7.3.3 requires the pattern carry its own resource
///   dictionary; the page's resources are NOT inherited into the
///   pattern's content stream).
fn write_all_background_patterns(
    pdf: &mut Pdf,
    refs: &PageRefs,
    per_page_meta: &[Vec<BackgroundPatternMeta>],
) {
    for (page_idx, page_meta) in per_page_meta.iter().enumerate() {
        let Some(page_pattern_refs) = refs.background_patterns_per_page.get(page_idx) else {
            continue;
        };
        for (meta, pat_ref) in page_meta.iter().zip(page_pattern_refs.iter()) {
            let image_xobject_ref = refs.embedded_images[meta.image_idx.idx()].image;
            let xname = format!("IM{}", meta.image_idx.0);
            // Build the pattern's content stream — `q [tile_w 0 0
            // tile_h 0 0] cm /IM<n> Do Q`. The image XObject is
            // unit-sized, so the `cm` matrix scales it to the tile's
            // dimensions.
            let mut content = Content::new();
            content.save_state();
            content.transform([meta.tile_w, 0.0, 0.0, meta.tile_h, 0.0, 0.0]);
            content.x_object(Name(xname.as_bytes()));
            content.restore_state();
            let stream_bytes = content.finish().to_vec();
            let compressed = deflate::encode(&stream_bytes);

            // Per-axis step. `Repeat` uses the tile dimensions
            // verbatim; `RepeatX` sets a huge sentinel on Y so the
            // tile pattern doesn't repeat vertically (and vice-versa
            // for `RepeatY`).
            use otisk_page::fragment::BackgroundTile;
            let (x_step, y_step) = match meta.mode {
                BackgroundTile::Repeat => (meta.tile_w, meta.tile_h),
                BackgroundTile::RepeatX => (meta.tile_w, PATTERN_NO_REPEAT_STEP),
                BackgroundTile::RepeatY => (PATTERN_NO_REPEAT_STEP, meta.tile_h),
                // Issue 387 — `round` / `space` / mixed 2-value forms
                // carry their per-axis pattern step already folded in by
                // the page assembler (`round` → rescaled tile; `space` →
                // tile + gap; a non-repeating axis → the same
                // `PATTERN_NO_REPEAT_STEP` sentinel via `NO_REPEAT_STEP`).
                BackgroundTile::Axes { step_x, step_y } => (step_x, step_y),
                BackgroundTile::NoRepeat => {
                    unreachable!("NoRepeat fragments do not allocate patterns")
                }
            };
            let mut p = pdf.tiling_pattern(*pat_ref, &compressed);
            p.paint_type(PaintType::Colored);
            p.tiling_type(TilingType::ConstantSpacing);
            p.bbox(Rect::new(0.0, 0.0, meta.tile_w, meta.tile_h));
            p.x_step(x_step);
            p.y_step(y_step);
            // Issue 274 — phase-shift the tile lattice by the
            // `background-position` offset (CSS Backgrounds 3 §3.7).
            // `pos_x` / `pos_y` are the position contribution
            // RELATIVE to the box origin, so the identity-matrix
            // case (`pos == (0, 0)`, the initial `0% 0%` value) keeps
            // every pre-Issue-274 fixture byte-identical. A non-zero
            // offset writes `/Matrix [1 0 0 1 pos_x -pos_y]` — engine
            // y-down → PDF y-up flips the sign of `pos_y` so a
            // positive engine offset moves the tile DOWN in PDF
            // space, matching the CSS semantics. Pinned by the unit
            // test `repeat_y_tile_origin_honours_x_offset` + the
            // synthetic repro under `.mine/issue_274/`. Under a CSS
            // transform the lattice also follows the CTM
            // (`pattern_matrix`).
            let phase = (meta.pos_x != 0.0 || meta.pos_y != 0.0).then_some([
                1.0,
                0.0,
                0.0,
                1.0,
                meta.pos_x,
                -meta.pos_y,
            ]);
            if let Some(m) = pattern_matrix(phase, meta.ctm) {
                p.matrix(m);
            }
            p.filter(Filter::FlateDecode);
            // The pattern must carry its own /XObject resource so the
            // `Do /IM<n>` inside the pattern stream resolves.
            {
                let mut resources = p.resources();
                let mut xobjects = resources.x_objects();
                xobjects.pair(Name(xname.as_bytes()), image_xobject_ref);
                xobjects.finish();
                resources.finish();
            }
            p.finish();
        }
    }
}

/// Issue 439 — emit the PDF object tree for every linear-gradient
/// background: a `/PatternType 2` shading pattern whose `/Shading` is a
/// `/ShadingType 2` axial shading, driven by a `/FunctionType 3`
/// stitching function over `/FunctionType 2` exponential sub-functions
/// (one per adjacent stop pair).
///
/// Geometry: the gradient line passes through the box centre at the CSS
/// angle; its endpoints are the projections of the box corners furthest
/// along the line (CSS Images 3 §3.4 — so `0%` sits at the start corner
/// and `100%` at the opposite one). Coordinates are emitted in the
/// page's PDF user space (y-up): the engine clip rect (y-down) is
/// flipped via `page_height`. The shading pattern's default `/Matrix`
/// is identity, so it lives in that same page space and the content
/// stream just fills the box rect with it (the rect is the clip).
///
/// `repeating-linear-gradient` is honoured by tiling the author's stop
/// cycle across the full gradient line inside [`gradient_color_stops`],
/// so a single axial shading reproduces the banding; `/Extend [true
/// true]` then pads the (boundary-coloured) ends. Non-repeating
/// gradients ramp once across the line with the same `/Extend`.
///
/// Colour space follows the output intent (sRGB → `/DeviceRGB`; CMYK →
/// `/DeviceCMYK`), matching how solid `background-color` is emitted.
/// Per-stop alpha is handled by the content-stream `/ca` ExtGState
/// (Issue 427 parity), NOT inside the shading — a shading dict has no
/// alpha channel; a uniform layer alpha covers the common
/// `transparent`-stop case the §439 fixtures exercise.
fn write_all_gradient_shadings(
    pdf: &mut Pdf,
    refs: &PageRefs,
    per_page_meta: &[Vec<GradientShadingMeta>],
    intent: OutputIntent,
) {
    use pdf_writer::types::FunctionShadingType;
    for (page_idx, page_meta) in per_page_meta.iter().enumerate() {
        let Some(page_grad_refs) = refs.gradient_shadings_per_page.get(page_idx) else {
            continue;
        };
        for (meta, grefs) in page_meta.iter().zip(page_grad_refs.iter()) {
            // `repeating` is consumed inside `gradient_color_stops`
            // (it tiles the cycle), so the function-tree emit below is
            // uniform across both gradient kinds; only the shading-type-
            // specific geometry (`/Coords` + the ellipse `/Matrix`)
            // differs (Issue 440).
            use otisk_style::computed::style::Gradient;
            let stops: &[otisk_style::computed::style::GradientStop] = match &meta.gradient {
                Gradient::Linear { stops, .. }
                | Gradient::Radial { stops, .. }
                | Gradient::Conic { stops, .. } => stops,
            };
            if stops.len() < 2 {
                continue;
            }
            // Issue 446 — `conic-gradient()` has no native PDF shading
            // type. It is emitted separately as a `/ShadingType 1`
            // function-based shading driven by a `/FunctionType 4`
            // PostScript calculator (`atan2(y−cy, x−cx)` → turn →
            // colour). It does NOT use the stitching/exponential function
            // tree the axial/radial path below builds, so it is handled
            // here in full and the loop continues. The `grefs.subfns`
            // ref(s) the allocator reserved stay unwritten and surface as
            // free xref entries (same established pattern as the CFF
            // `cid_to_gid` ref) — `grefs.stitching` carries the Type 4
            // function and `grefs.pattern` the shading pattern.
            if let Gradient::Conic {
                from_angle, center, ..
            } = &meta.gradient
            {
                write_conic_shading(
                    pdf,
                    grefs,
                    &meta.gradient,
                    *from_angle,
                    *center,
                    meta.clip_x,
                    meta.clip_y,
                    meta.clip_w,
                    meta.clip_h,
                    meta.page_height,
                    intent,
                    meta.ctm,
                );
                continue;
            }
            // Build the dense colour-stop list the function tree ramps
            // over, mapped onto the axial `/Coords` domain `[0, 1]`. For
            // a repeating gradient this tiles the author's stop cycle
            // across the whole gradient line; for a non-repeating one it
            // is just the author stops re-normalised so the first sits
            // at 0 and the last at 1.
            let dense = gradient_color_stops(&meta.gradient);
            let comps: Vec<Vec<f32>> = dense
                .iter()
                .map(|(_, c)| gradient_stop_components(c, intent))
                .collect();
            let positions: Vec<f32> = dense.iter().map(|(p, _)| *p).collect();
            let n_comp = comps.first().map(Vec::len).unwrap_or(3);
            let pair_count = dense.len() - 1;

            // One exponential sub-function per adjacent stop pair.
            for i in 0..pair_count {
                let sub_ref = grefs.subfns[i];
                let mut ef = pdf.exponential_function(sub_ref);
                ef.domain([0.0, 1.0]);
                ef.c0(comps[i].iter().copied());
                ef.c1(comps[i + 1].iter().copied());
                ef.n(1.0); // linear ramp between the two stop colours
                ef.finish();
            }

            // Stitching function over the sub-functions. `Bounds` are
            // the interior stop offsets; `Encode` maps each interval
            // back onto each sub-function's own `[0, 1]` domain.
            {
                let mut sf = pdf.stitching_function(grefs.stitching);
                sf.domain([0.0, 1.0]);
                sf.functions(grefs.subfns.iter().take(pair_count).copied());
                let bounds: Vec<f32> = positions[1..positions.len() - 1].to_vec();
                sf.bounds(bounds.iter().copied());
                let mut encode: Vec<f32> = Vec::with_capacity(pair_count * 2);
                for _ in 0..pair_count {
                    encode.push(0.0);
                    encode.push(1.0);
                }
                sf.encode(encode.iter().copied());
                sf.finish();
            }

            // Compute the shading-type-specific geometry. The function
            // tree above is identical for both kinds (Issue 439 reuse);
            // only `/Coords`, the `/ShadingType`, and the optional
            // ellipse `/Matrix` change.
            match &meta.gradient {
                Gradient::Linear { angle, .. } => {
                    // Axial shading coordinates in PDF user space.
                    let (x0, y0, x1, y1) = gradient_axial_coords(
                        *angle,
                        meta.clip_x,
                        meta.clip_y,
                        meta.clip_w,
                        meta.clip_h,
                        meta.page_height,
                    );
                    let mut sp = pdf.shading_pattern(grefs.pattern);
                    if let Some(m) = pattern_matrix(None, meta.ctm) {
                        sp.matrix(m);
                    }
                    {
                        let mut shading = sp.function_shading();
                        shading.shading_type(FunctionShadingType::Axial);
                        if n_comp == 4 {
                            shading.color_space().device_cmyk();
                        } else {
                            shading.color_space().device_rgb();
                        }
                        shading.coords([x0, y0, x1, y1]);
                        shading.function(grefs.stitching);
                        // `/Extend [true true]` pads the boundary colours
                        // beyond the gradient line so the whole box is
                        // covered. The dense stop list already reaches
                        // 0.0 and 1.0 (and, for repeating gradients,
                        // tiles the cycle), so the padding is just the
                        // end colours — matching CSS.
                        shading.extend([true, true]);
                        shading.finish();
                    }
                    sp.finish();
                }
                Gradient::Radial { shape, center, .. } => {
                    // Resolve the centre + the two axis radii against the
                    // painting area (Issue 440 — the substantive new
                    // geometry).
                    let geom = gradient_radial_geometry(
                        *shape,
                        *center,
                        meta.clip_x,
                        meta.clip_y,
                        meta.clip_w,
                        meta.clip_h,
                        meta.page_height,
                    );
                    let mut sp = pdf.shading_pattern(grefs.pattern);
                    // PDF Type 3 radial shading is CIRCULAR. An ellipse
                    // (`rx != ry`) is rendered by emitting a circular
                    // shading of radius `rx` and scaling the y axis by
                    // `ry / rx` about the centre via the pattern
                    // `/Matrix` — `cm`-equivalent, applied here so the
                    // content stream stays geometry-agnostic. The
                    // `/Matrix` MUST be written before `function_shading`
                    // opens the `/Shading` sub-dict (sequential writer).
                    let ellipse =
                        (geom.ry - geom.rx).abs() > f32::EPSILON && geom.rx > f32::EPSILON;
                    let own = ellipse.then(|| {
                        let sy = geom.ry / geom.rx;
                        // Scale y by `sy` about the centre `cy`:
                        // y' = sy*y + cy*(1 - sy).
                        [1.0, 0.0, 0.0, sy, 0.0, geom.cy * (1.0 - sy)]
                    });
                    if let Some(m) = pattern_matrix(own, meta.ctm) {
                        sp.matrix(m);
                    }
                    {
                        let mut shading = sp.function_shading();
                        shading.shading_type(FunctionShadingType::Radial);
                        if n_comp == 4 {
                            shading.color_space().device_cmyk();
                        } else {
                            shading.color_space().device_rgb();
                        }
                        // Two concentric circles: inner radius 0 at the
                        // centre (offset 0 = the first stop), outer
                        // radius `rx` (offset 1 = the last stop).
                        // `/Coords [x0 y0 r0 x1 y1 r1]`.
                        shading.coords([geom.cx, geom.cy, 0.0, geom.cx, geom.cy, geom.rx]);
                        shading.function(grefs.stitching);
                        // `/Extend [false true]`: do NOT extend inward
                        // past the centre (radius 0 — there is nothing
                        // inside), but DO pad the outer colour beyond the
                        // ending shape so the box corners are covered
                        // (CSS Images 3 — colour past 100% is the last
                        // stop's colour). A repeating gradient tiles the
                        // cycle inside `gradient_color_stops`, so the
                        // outer pad is still the cycle's end colour.
                        shading.extend([false, true]);
                        shading.finish();
                    }
                    sp.finish();
                }
                // Issue 446 — handled above via `write_conic_shading` +
                // `continue`; never reached here.
                Gradient::Conic { .. } => unreachable!("conic handled earlier"),
            }
        }
    }
}

/// Issue 446 — emit a `conic-gradient()` background as a `/ShadingType 1`
/// function-based shading driven by a `/FunctionType 4` PostScript
/// calculator, wrapped in the same `/PatternType 2` shading pattern the
/// axial/radial path uses (so the content-stream `/GRAD<n> scn` fill is
/// uniform).
///
/// Geometry. The shading `/Domain` is the clip rect in PDF user space
/// (y-up) and `/Matrix` is identity, so the PostScript function receives
/// real page-space `(x, y)` and computes the swept angle directly. The
/// CSS conic convention (`0` at 12 o'clock, increasing clockwise) maps
/// onto PostScript `atan(dx, dy)` measured from the +y (up) axis toward
/// +x (right): in the y-up user space that is exactly clockwise-from-top,
/// so no axis flip is needed. `from <angle>` rotates the sweep; the stop
/// list is sampled by linear interpolation between adjacent stops, with
/// the cycle tiled across the turn for `repeating-conic-gradient`.
///
/// Colour space follows the output intent (sRGB → `/DeviceRGB`, CMYK →
/// `/DeviceCMYK`), matching the axial/radial path and solid backgrounds.
/// Per-stop alpha is composited by the content-stream `/ca` ExtGState,
/// not the shading (a shading dict has no alpha channel).
#[allow(clippy::too_many_arguments)]
fn write_conic_shading(
    pdf: &mut Pdf,
    grefs: &super::refs::GradientShadingRefs,
    gradient: &otisk_style::computed::style::Gradient,
    from_angle: f32,
    center: otisk_style::computed::style::RadialPosition,
    clip_x: f32,
    clip_y: f32,
    clip_w: f32,
    clip_h: f32,
    page_height: f32,
    intent: OutputIntent,
    ctm: Option<[f32; 6]>,
) {
    use pdf_writer::types::FunctionShadingType;

    // Dense stop list (offset = turn fraction in [0, 1], typed colour);
    // tiles the cycle for `repeating-conic-gradient` (shared helper).
    let dense = gradient_color_stops(gradient);
    let comps: Vec<Vec<f32>> = dense
        .iter()
        .map(|(_, c)| gradient_stop_components(c, intent))
        .collect();
    let positions: Vec<f32> = dense.iter().map(|(p, _)| *p).collect();
    let n_comp = comps.first().map(Vec::len).unwrap_or(3);

    // Resolve the centre against the painting area (same axis carrier as
    // radial `at <position>`), in PDF user space (y-up).
    let cx = clip_x + gradient_axis_offset(center.x, clip_w);
    let cy_engine = clip_y + gradient_axis_offset(center.y, clip_h);
    let cy = page_height - cy_engine;

    // Clip rect in PDF user space (y-up) — the function-shading domain.
    let x0 = clip_x;
    let x1 = clip_x + clip_w;
    let y0 = page_height - (clip_y + clip_h);
    let y1 = page_height - clip_y;

    // Build + write the Type 4 PostScript colour function into the
    // `stitching` ref slot.
    let code = build_conic_postscript(cx, cy, from_angle, &positions, &comps);
    {
        let mut ps = pdf.post_script_function(grefs.stitching, code.as_bytes());
        // Two inputs (x, y); `n_comp` colour outputs. `/Range` clamps each
        // output channel to [0, 1] (PDF requires `/Range` for Type 4).
        ps.domain([x0, x1, y0, y1]);
        let mut range: Vec<f32> = Vec::with_capacity(n_comp * 2);
        for _ in 0..n_comp {
            range.push(0.0);
            range.push(1.0);
        }
        ps.range(range.iter().copied());
        ps.finish();
    }

    // Shading pattern wrapping the Type 1 function-based shading.
    let mut sp = pdf.shading_pattern(grefs.pattern);
    if let Some(m) = pattern_matrix(None, ctm) {
        sp.matrix(m);
    }
    {
        let mut shading = sp.function_shading();
        shading.shading_type(FunctionShadingType::Function);
        if n_comp == 4 {
            shading.color_space().device_cmyk();
        } else {
            shading.color_space().device_rgb();
        }
        // Domain = the clip rect in page space; identity `/Matrix` maps it
        // 1:1, so the function sees real page coordinates.
        shading.domain([x0, x1, y0, y1]);
        shading.matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        shading.function(grefs.stitching);
        shading.finish();
    }
    sp.finish();
}

/// Issue 446 — generate the `/FunctionType 4` PostScript calculator body
/// for a conic gradient: maps page-space `(x, y)` to the interpolated
/// stop colour.
///
/// Algorithm (all in the PostScript stack machine):
///   1. `t = (atan(x−cx, y−cy) − from_deg) / 360`, wrapped into `[0, 1)`.
///      PostScript `atan` returns degrees in `[0, 360)` measured from the
///      +y axis toward +x — i.e. clockwise from 12 o'clock in the y-up
///      user space, exactly the CSS conic convention.
///   2. For each adjacent stop pair `[p_i, p_{i+1}]`, if `t < p_{i+1}`
///      emit the per-channel linear interpolation
///      `c_i + (c_{i+1} − c_i)·(t − p_i)/(p_{i+1} − p_i)` and stop.
///      The final pair's colour is the fallthrough (covers `t == 1`).
///
/// The branch ladder is generated as a flat `t dup p1 lt { … }` chain
/// using a sentinel flag on the stack so exactly one segment paints. The
/// output is byte-deterministic (fixed-precision decimals, stable order).
fn build_conic_postscript(
    cx: f32,
    cy: f32,
    from_angle: f32,
    positions: &[f32],
    comps: &[Vec<f32>],
) -> String {
    use std::fmt::Write as _;
    // Fixed-precision formatter for byte-determinism.
    fn num(v: f32) -> String {
        // Normalise -0.0 to 0.0 and use 6 decimals.
        let v = if v == 0.0 { 0.0 } else { v };
        format!("{v:.6}")
    }
    // Normalise the start angle to [0, 360) so the single-turn wrap in the
    // generated PostScript (`… sub 360 add 360 mod`) holds for ANY finite
    // `from <angle>` — e.g. `from 540deg` / `from -90deg`, which would
    // otherwise leave `t` negative for part of the sweep (PostScript `mod`
    // keeps the dividend's sign). The turn fraction is taken mod a full turn,
    // so `rem_euclid(360)` is equivalence-preserving: angles already in
    // [0, 360) (every fixture) stay byte-identical.
    let from_deg = from_angle.to_degrees().rem_euclid(360.0);
    let pair_count = positions.len().saturating_sub(1);

    let mut s = String::new();
    s.push('{');
    // Stack on entry: x y. Compute dx, dy.
    // dy = y - cy ; dx = x - cx. PostScript: we need (dx dy) for atan
    // which computes atan(num/den) = atan(dx, dy).
    //   x y  ->  (x-cx) (y-cy)
    writeln!(s).ok();
    // x y exch? Order: stack is [x y]. Compute y-cy first using top.
    //   y-cy:  cy sub      (consumes y)            -> [x (y-cy)]
    //   x-cx:  exch cx sub                          -> [(y-cy) (x-cx)]
    // atan wants `num den atan` = atan(num/den); we want angle from +y to
    // +x = atan(dx/dy) → num=dx, den=dy. So push dx then dy:
    //   currently [(y-cy) (x-cx)] = [dy dx]; exch -> [dx dy]; atan.
    write!(s, "{} sub exch {} sub exch atan ", num(cy), num(cx)).ok();
    // angle (deg, [0,360)) on stack. Subtract from_deg, wrap to [0,360),
    // divide by 360 -> t in [0,1).
    write!(
        s,
        "{} sub 360.000000 add 360.000000 mod 360.000000 div ",
        num(from_deg)
    )
    .ok();
    // Stack: [t]. Build the interpolation ladder. Strategy: for each
    // segment except the last, `dup p_hi lt { <interp> } { } ifelse`
    // won't early-exit cleanly, so instead we use nested ifelse so exactly
    // one branch runs.
    s.push_str(&build_conic_segment_ladder(
        positions, comps, pair_count, &num,
    ));
    s.push('}');
    s
}

/// Issue 446 — recursive nested-`ifelse` ladder selecting the stop
/// segment containing `t` (on the stack) and emitting its per-channel
/// linear interpolation. Consumes `t`, leaves `n_comp` colour values.
fn build_conic_segment_ladder(
    positions: &[f32],
    comps: &[Vec<f32>],
    pair_count: usize,
    num: &dyn Fn(f32) -> String,
) -> String {
    // Emit the per-channel linear interpolation for segment `i` (between
    // stop i and i+1), consuming the `t` on the stack and leaving
    // `n_comp` colour values. Each channel recomputes `frac` from a
    // duplicated `t` (a few extra ops, but the stack shape is trivially
    // correct and byte-deterministic).
    let interp_safe = |i: usize| -> String {
        let p0 = positions[i];
        let p1 = positions[i + 1];
        let span = (p1 - p0).max(1e-6);
        let mut seg = String::new();
        // Stack: [t]. For each channel: dup t (keep original for next),
        // compute c0 + (c1-c0)*((t-p0)/span). After the last channel,
        // pop the surviving t.
        for (&c0, &c1) in comps[i].iter().zip(comps[i + 1].iter()) {
            seg.push_str("dup ");
            let delta = c1 - c0;
            // [.. t t] -> compute channel from top t
            seg.push_str(&format!(
                "{} sub {} div {} mul {} add ",
                num(p0),
                num(span),
                num(delta),
                num(c0)
            ));
            // Now stack: [.. t ch_k]; move ch_k below t so t stays on top
            // for the next channel: exch.
            seg.push_str("exch ");
        }
        // Stack: [ch0 ch1 .. ch_{n-1} t] with t on top; pop it.
        seg.push_str("pop ");
        seg
    };
    // Build nested ifelse: segment 0 covers t < p1, ..., last segment is
    // the fallthrough (covers t in [p_last_lo, 1]).
    fn build(
        i: usize,
        positions: &[f32],
        pair_count: usize,
        interp_safe: &dyn Fn(usize) -> String,
        num: &dyn Fn(f32) -> String,
    ) -> String {
        if i + 1 >= pair_count {
            // Last segment — fallthrough, no test.
            return interp_safe(i);
        }
        let p_hi = positions[i + 1];
        // [t] dup p_hi lt { interp(i) } { build(i+1) } ifelse
        format!(
            "dup {} lt {{ {}}} {{ {}}} ifelse ",
            num(p_hi),
            interp_safe(i),
            build(i + 1, positions, pair_count, interp_safe, num)
        )
    }
    if pair_count == 0 {
        // Degenerate (shouldn't happen — caller guards stops>=2).
        return String::new();
    }
    build(0, positions, pair_count, &interp_safe, num)
}

/// Issue 439 — resolve a gradient stop's typed [`Color`] into the device
/// colour components the shading function emits, under the active output
/// intent. sRGB intent → 3-channel `[r, g, b]` in `[0, 1]`; CMYK intent
/// → 4-channel `[c, m, y, k]` via the naïve GCR inverse (mirrors the
/// no-registry shadow path in `pdf::shadow`). Alpha is dropped here — it
/// is composited by the content-stream `/ca` ExtGState, not the shading.
fn gradient_stop_components(
    color: &otisk_style::css::value::Color,
    intent: OutputIntent,
) -> Vec<f32> {
    let rgb = color.to_rgb_fallback();
    let rf = f32::from(rgb.r) / 255.0;
    let gf = f32::from(rgb.g) / 255.0;
    let bf = f32::from(rgb.b) / 255.0;
    if intent.is_cmyk() {
        // Canonical EMIT-tier policy: exact `k >= 1.0` pure-black guard +
        // 0.001 rounding (which also clamps) on all four channels. Owned
        // by `otisk_color::naive_rgb_to_cmyk_pdf`. This stop path
        // previously clamped C/M/Y and passed **K raw** with no rounding;
        // adopting the shared policy now rounds all four onto the 0.001
        // grid — an intentional shading-dictionary byte change.
        let (c, m, y, k) = otisk_color::naive_rgb_to_cmyk_pdf(rf, gf, bf);
        vec![c, m, y, k]
    } else {
        vec![rf, gf, bf]
    }
}

/// Issue 439 — build the dense colour-stop list (offset in `[0, 1]`
/// along the axial shading domain, typed colour) that the function tree
/// ramps over.
///
/// Non-repeating: the author stops re-normalised so the first sits at 0
/// and the last at 1 (the gradient line already spans the box, and
/// `/Extend [true true]` pads the ends).
///
/// Repeating: the author's stop cycle (offsets `0%..p_last`, where
/// `p_last` is a fraction of the *full* gradient line) is tiled across
/// `[0, 1]` enough times to cover the line, so a single axial shading
/// reproduces `repeating-linear-gradient`'s banding. The cycle is
/// duplicated `ceil(1 / p_last)` times; a final partial cycle is
/// truncated at 1.0. A degenerate cycle (`p_last == 0`) collapses to the
/// non-repeating path.
fn gradient_color_stops(
    g: &otisk_style::computed::style::Gradient,
) -> Vec<(f32, otisk_style::css::value::Color)> {
    use otisk_style::computed::style::Gradient;
    // Both kinds share the same stop→domain tiling (Issue 440 reuse):
    // the radius axis of a radial shading maps onto `[0, 1]` exactly
    // like the linear gradient line.
    let (stops, repeating): (&[otisk_style::computed::style::GradientStop], &bool) = match g {
        Gradient::Linear {
            stops, repeating, ..
        }
        | Gradient::Radial {
            stops, repeating, ..
        }
        | Gradient::Conic {
            stops, repeating, ..
        } => (stops, repeating),
    };
    let n = stops.len();
    let raw: Vec<(f32, otisk_style::css::value::Color)> = stops
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let p = s.position.unwrap_or(if n > 1 {
                i as f32 / (n - 1) as f32
            } else {
                0.0
            });
            (p.clamp(0.0, 1.0), s.color.clone())
        })
        .collect();
    let lo = raw.first().map(|(p, _)| *p).unwrap_or(0.0);
    let hi = raw.last().map(|(p, _)| *p).unwrap_or(1.0);
    let cycle = hi - lo;
    if !repeating || cycle <= f32::EPSILON {
        // Re-normalise onto [0, 1].
        let span = cycle.max(f32::EPSILON);
        return raw
            .into_iter()
            .map(|(p, c)| (((p - lo) / span).clamp(0.0, 1.0), c))
            .collect();
    }
    // Tile the cycle (length `cycle` as a fraction of the full line)
    // across [0, 1]. The author offsets are relative to the line, so a
    // cycle of `cycle` fits `1 / cycle` times. Cap the repetition count
    // so a hostile micro-cycle (`repeating-linear-gradient(a 0%, b
    // 0.001%)`) can't explode the function tree — 256 bands is far past
    // anything visually resolvable at print densities.
    const MAX_CYCLES: usize = 256;
    let reps = ((1.0 / cycle).ceil() as usize).clamp(1, MAX_CYCLES);
    let mut out: Vec<(f32, otisk_style::css::value::Color)> = Vec::with_capacity(reps * n + 1);
    for r in 0..reps {
        let base = r as f32 * cycle;
        for (p, c) in &raw {
            let pos = base + (p - lo);
            if pos > 1.0 + 1e-4 {
                break;
            }
            // Avoid a duplicate boundary stop between adjacent cycles.
            if out.last().map(|(lp, _)| (lp - pos).abs() < 1e-5) == Some(true) {
                continue;
            }
            out.push((pos.clamp(0.0, 1.0), c.clone()));
        }
    }
    // Ensure the list reaches 1.0 so the shading covers the whole line.
    if out.last().map(|(p, _)| *p < 1.0 - 1e-4) == Some(true) {
        if let Some((_, c)) = raw.first() {
            out.push((1.0, c.clone()));
        }
    }
    out
}

/// Issue 439 — number of `/FunctionType 2` exponential sub-functions a
/// gradient's stitching function needs (= dense stop count − 1). Shared
/// by [`PageRefs::allocate_gradient_shadings`] (ref budget) and
/// [`write_all_gradient_shadings`] (emit) so the two never disagree.
///
/// Issue 446 — a `conic-gradient()` does not use the stitching /
/// exponential tree at all (it emits a single `/FunctionType 4`
/// PostScript function into the `stitching` ref slot), so it needs no
/// sub-function refs. Returning `0` keeps the allocator from reserving
/// any (the allocator still `max(1)`s its own count for the unconditional
/// uniform numbering, surfacing one free xref entry — the same pattern as
/// the CFF `cid_to_gid` ref).
fn gradient_subfunction_count(g: &otisk_style::computed::style::Gradient) -> usize {
    use otisk_style::computed::style::Gradient;
    if matches!(g, Gradient::Conic { .. }) {
        return 0;
    }
    gradient_color_stops(g).len().saturating_sub(1).max(1)
}

/// Issue 439 — compute the axial shading `/Coords [x0 y0 x1 y1]` in PDF
/// user space (y-up) from a CSS gradient angle (radians, `0` = to top,
/// clockwise) and the box clip rect (engine y-down).
///
/// The line spans the full extent the CSS endpoint rule prescribes
/// (centre ± projection of the box half-diagonal onto the gradient
/// direction). The function tree maps its `[0, 1]` domain onto that
/// physical span; for a repeating gradient the cycle has already been
/// tiled across `[0, 1]` by [`gradient_color_stops`], so a single
/// axial shading covers the whole line.
fn gradient_axial_coords(
    angle: f32,
    clip_x: f32,
    clip_y: f32,
    clip_w: f32,
    clip_h: f32,
    page_height: f32,
) -> (f32, f32, f32, f32) {
    // Box centre in engine y-down coords.
    let cx = clip_x + clip_w * 0.5;
    let cy_engine = clip_y + clip_h * 0.5;
    // Gradient direction (towards the end colour) in engine y-down
    // space: `to top` (angle 0) points up (−y), clockwise.
    let dir_x = angle.sin();
    let dir_y_engine = -angle.cos();
    // CSS §3.4 gradient-line half-length = projection of the box half-
    // diagonal onto the gradient direction.
    let half = (clip_w * 0.5 * dir_x.abs()) + (clip_h * 0.5 * dir_y_engine.abs());
    // Endpoints in engine space.
    let start_x = cx - dir_x * half;
    let start_y_engine = cy_engine - dir_y_engine * half;
    let end_x = cx + dir_x * half;
    let end_y_engine = cy_engine + dir_y_engine * half;
    // Flip Y into PDF user space (y-up).
    let y0 = page_height - start_y_engine;
    let y1 = page_height - end_y_engine;
    (start_x, y0, end_x, y1)
}

/// Issue 440 — the resolved geometry of a radial gradient in PDF user
/// space (y-up): centre `(cx, cy)` and the two ending-shape radii
/// (`rx` horizontal, `ry` vertical). For a `circle` the two radii are
/// equal; an `ellipse` keeps them distinct and the emit pass renders a
/// circular shading of radius `rx` scaled by `ry / rx` on the y axis.
#[derive(Clone, Copy, Debug)]
struct RadialGeometry {
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
}

/// One axis of a radial or conic gradient's centre or ellipse size, in
/// points: a computed length is already in points, a percentage is of
/// the painting-area `extent` on that axis.
fn gradient_axis_offset(len: otisk_style::css::value::LengthValue, extent: f32) -> f32 {
    match len.unit {
        otisk_style::css::value::LengthUnit::Percent => extent * len.value / 100.0,
        _ => len.value,
    }
}

/// Issue 440 — resolve a `radial-gradient()`'s ending shape + size +
/// centre against the box clip rect (CSS Images 3 §3.4.1), producing the
/// PDF Type 3 two-circle geometry in PDF user space (y-up).
///
/// Centre: `at <position>` resolves against the painting area exactly
/// like `background-position` (percent of `width`/`height`, default
/// `50% 50%`).
///
/// Size keywords (with `(dl, dr)` = distances from the centre to the
/// left/right sides and `(dt, db)` to the top/bottom):
///   * `closest-side`  — circle: `min(dl,dr,dt,db)`; ellipse: per axis
///     `rx = min(dl,dr)`, `ry = min(dt,db)`.
///   * `farthest-side` — circle: `max(...)`; ellipse: per axis the max.
///   * `closest-corner` — ellipse passes through the nearest corner,
///     keeping the `closest-side` axis ratio: `rx = csx · √2`-style; we
///     use the spec construction `rx = closest-side-x · √((cx²+cy²)/...)`
///     — implemented below via the exact ratio-preserving formula.
///   * `farthest-corner` (initial) — the farthest corner, analogous.
///
/// For a `circle` ending shape the radius to the nearest/farthest corner
/// is simply the Euclidean distance to that corner.
fn gradient_radial_geometry(
    shape: otisk_style::computed::style::RadialShape,
    center: otisk_style::computed::style::RadialPosition,
    clip_x: f32,
    clip_y: f32,
    clip_w: f32,
    clip_h: f32,
    page_height: f32,
) -> RadialGeometry {
    use otisk_style::computed::style::{RadialExtent, RadialShape};

    // Centre in engine y-down coords (offset from the box's top-left).
    let cx_engine = clip_x + gradient_axis_offset(center.x, clip_w);
    let cy_engine = clip_y + gradient_axis_offset(center.y, clip_h);

    // Distances from the centre to each side (always non-negative; a
    // centre outside the box clamps the near side to 0).
    let dl = (cx_engine - clip_x).max(0.0);
    let dr = (clip_x + clip_w - cx_engine).max(0.0);
    let dt = (cy_engine - clip_y).max(0.0);
    let db = (clip_y + clip_h - cy_engine).max(0.0);

    let (rx, ry) = match shape {
        RadialShape::CircleLength(r) => (r.value, r.value),
        RadialShape::EllipseLengths { x, y } => (
            gradient_axis_offset(x, clip_w),
            gradient_axis_offset(y, clip_h),
        ),
        RadialShape::Extent { circular, keyword } => {
            // Per-axis closest / farthest side distances.
            let closest_x = dl.min(dr);
            let farthest_x = dl.max(dr);
            let closest_y = dt.min(db);
            let farthest_y = dt.max(db);
            if circular {
                // A circle's radius is a single scalar.
                let r = match keyword {
                    RadialExtent::ClosestSide => closest_x.min(closest_y),
                    RadialExtent::FarthestSide => farthest_x.max(farthest_y),
                    RadialExtent::ClosestCorner => {
                        // Distance to the nearest corner.
                        (closest_x * closest_x + closest_y * closest_y).sqrt()
                    }
                    RadialExtent::FarthestCorner => {
                        (farthest_x * farthest_x + farthest_y * farthest_y).sqrt()
                    }
                };
                (r, r)
            } else {
                match keyword {
                    RadialExtent::ClosestSide => (closest_x, closest_y),
                    RadialExtent::FarthestSide => (farthest_x, farthest_y),
                    // Corner cases: the ellipse passes through the
                    // nearest / farthest corner while keeping the
                    // matching side-pair's aspect ratio (CSS Images 3
                    // §3.4.1). With side half-extents `(ax, ay)` and
                    // corner offsets equal to those same `(ax, ay)`, the
                    // ratio-preserving radii are
                    //   rx = ax · √2 · ... — the closed form simplifies
                    // to `rx = ax · k`, `ry = ay · k` where
                    // `k = √((cx/ax)² + (cy/ay)²)` evaluated at the
                    // corner `(ax, ay)`, i.e. `k = √2` ONLY when ax==ay.
                    // The general form keeps the side ratio:
                    //   rx = ax·√((ax² + ay²·(ax/ay)²)/...).
                    // We use the spec's exact construction: pick the
                    // side half-extents, then scale so the ellipse hits
                    // the corner.
                    RadialExtent::ClosestCorner => ellipse_through_corner(closest_x, closest_y),
                    RadialExtent::FarthestCorner => ellipse_through_corner(farthest_x, farthest_y),
                }
            }
        }
    };

    // Guard against a zero/NaN radius (degenerate box / centre on a
    // side) so the shading stays well-formed.
    let rx = if rx.is_finite() && rx > 0.0 { rx } else { 1.0 };
    let ry = if ry.is_finite() && ry > 0.0 { ry } else { rx };

    RadialGeometry {
        cx: cx_engine,
        // Flip Y into PDF user space (y-up).
        cy: page_height - cy_engine,
        rx,
        ry,
    }
}

/// Issue 440 — given the corner offsets `(ax, ay)` from the centre (the
/// closest-side or farthest-side distances on each axis), return the
/// ellipse radii `(rx, ry)` of the axis-aligned ellipse that passes
/// through the corner `(ax, ay)` while preserving the `ax : ay` aspect
/// ratio (CSS Images 3 §3.4.1 `closest-corner` / `farthest-corner`).
///
/// The ellipse `(x/rx)² + (y/ry)² = 1` with `rx = k·ax`, `ry = k·ay`
/// passing through `(ax, ay)` gives `(1/k²)(1 + 1) = 1` ⇒ `k = √2`.
/// (The CSS construction keeps the side-ratio `rx/ry = ax/ay`, so the
/// scalar `k = √2` is exact regardless of the box aspect ratio.)
fn ellipse_through_corner(ax: f32, ay: f32) -> (f32, f32) {
    let k = std::f32::consts::SQRT_2;
    (ax * k, ay * k)
}

/// Walk every page fragment and reject anything carrying a non-RGB
/// colour. Phase 1's [`Rgb`] type is RGB-only at the type level, so this
/// is currently always-OK. The check is documentary — Phase 4 will add
/// a CMYK variant to the colour enum, and this is the only place that
/// needs to fail-fast until ICC plumbing lands.
fn check_no_cmyk(page: &Page) -> Result<(), RenderError> {
    for f in &page.fragments {
        match f {
            Fragment::Rect(r) => {
                // Issue 97 — `RectFragment.fill` widened to typed
                // `Color`. The Phase 1 `check_rgb` is documentary; the
                // typed-`Color` dispatcher in
                // [`crate::pdf::content::set_fill_for_intent_color`]
                // is now the authoritative routing point for CMYK
                // background output.
                if let Some(c) = r.fill.as_ref() {
                    check_rgb(c.to_rgb_fallback())?;
                }
            }
            Fragment::Border(b) => {
                // Issue 98 — `BorderEdge.color` widened to typed `Color`.
                // The Phase 1 `check_rgb` stays documentary; the typed-
                // `Color` dispatcher in
                // [`crate::pdf::content::set_stroke_for_intent_color`]
                // is now the authoritative routing point for CMYK
                // stroke output. Collapse via the naïve fallback at
                // this seam so the call stays compile-tight.
                check_rgb(b.edges.top.color.to_rgb_fallback())?;
                check_rgb(b.edges.right.color.to_rgb_fallback())?;
                check_rgb(b.edges.bottom.color.to_rgb_fallback())?;
                check_rgb(b.edges.left.color.to_rgb_fallback())?;
            }
            // Issue 96 — `GlyphFragment.color` is now typed `Color`. The
            // Phase 1 `check_rgb` was a documentary no-op; the typed-`Color`
            // dispatcher in [`crate::pdf::content::set_fill_for_intent_color`]
            // is now the authoritative routing point for CMYK output.
            Fragment::Glyph(g) => check_rgb(g.glyph.color.to_rgb_fallback())?,
            // Issue 98 — `ShadowFragment.color` widened to typed `Color`.
            Fragment::Shadow(s) => check_rgb(s.color.to_rgb_fallback())?,
            // Issue 42 — image fragments carry no CMYK-able colour
            // (PNG / JPEG payload is always /DeviceRGB or DCT-decoded
            // YCbCr). Phase 4 will add CMYK-tagged images; the check
            // stays here for symmetry.
            Fragment::Image(_) => {}
            // Issue 43 — background-image fragments carry the same
            // RGB-only image payload as `Fragment::Image`; no colour
            // to vet.
            Fragment::BackgroundImage(_) => {}
            // Issue 53 — link fragments carry no colour (they emit
            // annotations, not paint primitives).
            Fragment::Link(_) => {}
            // Issue 192 — transform markers carry no colour.
            Fragment::TransformBegin { .. } | Fragment::TransformEnd => {}
            // Issue 196 — clip markers carry no colour.
            Fragment::ClipBegin { .. } | Fragment::ClipEnd => {}
            // Issue 229 — shape clip markers carry no colour.
            Fragment::ClipBeginInset { .. }
            | Fragment::ClipBeginPolygon { .. }
            | Fragment::ClipPathEnd => {}
            // Issue 199 — opacity markers carry no colour.
            Fragment::OpacityBegin { .. } | Fragment::OpacityEnd => {}
            // Issue 439 — gradient stops are resolved to device colour
            // components at shading-emit time; the typed `Color`
            // dispatcher there (`gradient_stop_components`) is the
            // authoritative routing point, so this documentary check
            // just collapses each stop via the naïve fallback.
            Fragment::Gradient(g) => {
                use otisk_style::computed::style::Gradient;
                let stops = match &g.gradient {
                    Gradient::Linear { stops, .. }
                    | Gradient::Radial { stops, .. }
                    | Gradient::Conic { stops, .. } => stops,
                };
                for s in stops {
                    check_rgb(s.color.to_rgb_fallback())?;
                }
            }
        }
    }
    Ok(())
}

/// Trivially OK for the Phase 1 RGB-only colour type. Kept as a named
/// function so a future Phase 4 patch only has to swap the body, not
/// hunt for every fragment-colour read site.
#[allow(clippy::unnecessary_wraps)] // intentional Phase 4 seam — see fn docs.
fn check_rgb(_: otisk_style::css::value::Rgb) -> Result<(), RenderError> {
    Ok(())
}

/// Catalog with conformance plumbing: `/Pages`, `/Metadata` (the XMP
/// stream carrying the identification schema — `pdfxid:GTS_PDFXVersion`
/// or `pdfaid:part`/`pdfaid:conformance`, see [`super::xmp::build_xmp`])
/// and `/OutputIntents` (a single intent whose `DestOutputProfile` is
/// the embedded sRGB or CMYK ICC, depending on
/// [`EmitOptions::output_intent`]).
///
/// Both PDF/X-4 (ISO 15930-7:2010) and PDF/A-2b (ISO 19005-2) want every
/// Catalog to identify the document's intended output condition;
/// without it the content-stream's colour operators have no defined
/// colour interpretation. Issue 74 (Phase 4) added the CMYK variants —
/// the PDF emit pass selects `FOGRA39` (Coated FOGRA39, ISO
/// 12647-2:2004 / Amd 1) or `CGATS21_CRPC6` (SWOP v2 substitute) when
/// the caller requests a CMYK output intent.
///
/// # Issue 448 — the `/S` subtype is conformance-keyed
///
/// The two standards spell the intent's subtype differently, and the
/// spelling is load-bearing: veraPDF's PDF/A colour-space walk only
/// honours an OutputIntent whose `/S` is `/GTS_PDFA1`, so an A-2b file
/// carrying `/S /GTS_PDFX` is reported as using DeviceCMYK/DeviceRGB
/// "without an output intent profile" (ISO 19005-2 §6.2.4.3) even
/// though the profile is right there. `output_intent` and
/// `conformance` stay orthogonal — every (target × intent) pair is
/// valid.
///
/// `OutputIntentSubtype::PDFA` writes the name `/GTS_PDFA1`, which is
/// correct for PDF/A-2: ISO 19005-2 §6.2.2 retains the PDF/A-1 subtype
/// value rather than minting a `GTS_PDFA2`.
///
/// The `OutputConditionIdentifier` / `OutputCondition` / `RegistryName`
/// / `Info` strings below are **not** conformance-keyed. ISO 19005-2
/// §6.2.2 only requires `OutputConditionIdentifier` to be present, and
/// (when it is not a name registered with the ICC) a
/// `DestOutputProfile` to be present too — which it always is here. The
/// existing strings (`FOGRA39` / `sRGB IEC61966-2.1` / `CGATS21_CRPC6`
/// against the `http://www.color.org` registry) already satisfy that
/// reading, and the 2026-08-04 veraPDF probe confirmed A-2b passes with
/// them verbatim, so they are shared by both arms.
fn write_catalog(
    pdf: &mut Pdf,
    refs: &PageRefs,
    output_intent: OutputIntent,
    conformance: ConformanceTarget,
) {
    let mut cat = pdf.catalog(refs.catalog);
    cat.pages(refs.page_tree);
    cat.metadata(refs.metadata);
    // Issue 54 — wire the optional `/Outlines` entry. Documents
    // without any `<h1>`–`<h6>` heading carry
    // `refs.outline_root == None` and the catalog stays byte-
    // identical to the pre-Issue-54 baseline (the WASM-parity
    // SHA-256 gate keys off this invariant). When the entry is
    // present we deliberately do **not** set `/PageMode
    // /UseOutlines` — the spec calls the hint "optional", and
    // emitting it would surface as a behavioural difference in
    // viewers regardless of whether the user opens the
    // bookmarks pane; Phase 4 can opt in if designers ask for
    // it.
    if let Some(root) = refs.outline_root {
        cat.outlines(root);
    }
    let mut intents = cat.output_intents();
    let mut intent = intents.push();
    // Issue 448 — `/S /GTS_PDFX` for PDF/X-4, `/S /GTS_PDFA1` for
    // PDF/A-2b. See the fn docs for why the spelling matters.
    intent.subtype(match conformance {
        ConformanceTarget::PdfX4 => OutputIntentSubtype::PDFX,
        ConformanceTarget::PdfA2b => OutputIntentSubtype::PDFA,
    });
    // Output condition is informational. We tag the actual colorimetric
    // condition the profile implements rather than the abstract output
    // device.
    let (cond_id, cond_label, registry, info_text) = match output_intent {
        OutputIntent::Srgb => (
            "sRGB IEC61966-2.1",
            "sRGB IEC61966-2.1",
            "http://www.color.org",
            "sRGB IEC 61966-2.1; HP/Microsoft 1998 reference profile",
        ),
        OutputIntent::Fogra39 => (
            "FOGRA39",
            "Coated FOGRA39 (ISO 12647-2:2004 / Amd 1)",
            "http://www.color.org",
            "Coated FOGRA39 — basICColor ISO Coated v2 300% (Issue 74)",
        ),
        OutputIntent::SwopV2 => (
            "CGATS21_CRPC6",
            "U.S. Web Coated SWOP v2 substitute (CGATS001)",
            "http://www.color.org",
            "CGATS001 / SWOP v2 substitute (Issue 74)",
        ),
    };
    intent.output_condition_identifier(TextStr(cond_id));
    intent.output_condition(TextStr(cond_label));
    intent.registry_name(TextStr(registry));
    intent.info(TextStr(info_text));
    intent.dest_output_profile(refs.icc_stream);
    intent.finish();
    intents.finish();
}

/// Issue 54 — emit the `/Outlines` root dictionary + one
/// `OutlineItem` per resolved heading entry.
///
/// The tree shape is built by a stack walk on
/// [`otisk_page::OutlineEntry::level`]: a heading at level `L`
/// is the parent of every following heading at level `L' > L`
/// until another heading at level `<= L` closes the scope. Items
/// chain via `/First` / `/Last` (parent → children range) and
/// `/Prev` / `/Next` (sibling links); each item also writes a
/// `/Count` of its descendants (positive — Phase 3 ships
/// open-by-default) and a `/Dest [page /XYZ x y null]` array.
///
/// The function is a no-op when `refs.outline_root` is `None` —
/// matches the byte-identical pre-Issue-54 path.
fn write_outline(pdf: &mut Pdf, refs: &PageRefs, document: &otisk_page::Document) {
    let Some(root_ref) = refs.outline_root else {
        return;
    };
    if refs.outline_items.is_empty() {
        // Defensive: an allocated root without any items would be
        // a malformed tree. Skip the write entirely (the allocator
        // already short-circuits on `outline_item_count == 0`, so
        // this branch is unreachable in practice — defence in
        // depth against a future allocator bug).
        return;
    }

    // Build the tree shape from the flat document-order list.
    // We compute, for each item index, the indices of its
    // parent (or `None` for top-level), previous sibling, next
    // sibling, first / last child, and the total descendant
    // count. All five derive from one stack walk on `level`.
    let n = refs.outline_items.len();
    let mut parent: Vec<Option<usize>> = vec![None; n];
    let mut first_child: Vec<Option<usize>> = vec![None; n];
    let mut last_child: Vec<Option<usize>> = vec![None; n];
    let mut prev_sibling: Vec<Option<usize>> = vec![None; n];
    let mut next_sibling: Vec<Option<usize>> = vec![None; n];
    let mut descendant_count: Vec<i32> = vec![0; n];
    // Top-level (root's direct children) item indices.
    let mut top_level: Vec<usize> = Vec::new();
    // Stack of currently-open ancestor entry indices.
    let mut stack: Vec<usize> = Vec::new();

    for (i, entry) in document.outline.iter().enumerate() {
        // Pop the stack until the top has a strictly lower level
        // than this entry. (Same level closes the scope.)
        while let Some(&top) = stack.last() {
            let top_level_val = document.outline[top].level;
            if top_level_val < entry.level {
                break;
            }
            stack.pop();
        }
        if let Some(&p) = stack.last() {
            parent[i] = Some(p);
            // Sibling chain: previous sibling is `last_child[p]`
            // if set; we then update `last_child[p]` to `i`.
            if let Some(prev) = last_child[p] {
                prev_sibling[i] = Some(prev);
                next_sibling[prev] = Some(i);
            } else {
                first_child[p] = Some(i);
            }
            last_child[p] = Some(i);
        } else {
            // Top-level entry. The root's first / last child
            // range is computed from `top_level` after the walk.
            if let Some(&prev) = top_level.last() {
                prev_sibling[i] = Some(prev);
                next_sibling[prev] = Some(i);
            }
            top_level.push(i);
        }
        // Push this entry; future deeper entries will attach
        // under it.
        stack.push(i);
    }

    // Descendant counts — bottom-up. A node's descendant count
    // is the sum of (1 + descendant_count[child]) for every
    // direct child.
    //
    // We compute by walking entries in reverse document order
    // and accumulating into the parent. The reverse walk is
    // load-bearing: a child is visited *before* its parent (its
    // own descendant count is already final by the time we add
    // its contribution to the parent).
    for i in (0..n).rev() {
        let inc = 1 + descendant_count[i];
        if let Some(p) = parent[i] {
            descendant_count[p] += inc;
        }
    }

    // 1. Write the root `/Outlines` dictionary.
    {
        let total = i32::try_from(n).unwrap_or(i32::MAX);
        let mut root = pdf.outline(root_ref);
        if let Some(first) = top_level.first().copied() {
            root.first(refs.outline_items[first]);
        }
        if let Some(last) = top_level.last().copied() {
            root.last(refs.outline_items[last]);
        }
        // Phase 3 ships the tree fully expanded — the count is
        // the total visible descendant count. `Outline::count`
        // asserts non-negative; `total` is the entry count
        // which is always `>= 0`.
        root.count(total);
        root.finish();
    }

    // 2. Write each `OutlineItem` dictionary. We iterate in
    // document order so the indirect-object writes follow the
    // ref-allocation order (each `outline_items[i]` was bumped
    // in order).
    for (i, entry) in document.outline.iter().enumerate() {
        let item_ref = refs.outline_items[i];
        let parent_ref = parent[i].map(|p| refs.outline_items[p]).unwrap_or(root_ref);

        let mut item = pdf.outline_item(item_ref);
        item.title(TextStr(&entry.title));
        item.parent(parent_ref);
        if let Some(p) = prev_sibling[i] {
            item.prev(refs.outline_items[p]);
        }
        if let Some(n) = next_sibling[i] {
            item.next(refs.outline_items[n]);
        }
        if let Some(fc) = first_child[i] {
            item.first(refs.outline_items[fc]);
        }
        if let Some(lc) = last_child[i] {
            item.last(refs.outline_items[lc]);
        }
        // Positive count → open by default (PDF 1.7 §12.3.3,
        // "If the item is open, [Count] is positive"). Phase 4
        // may flip this negative for a `bookmark-state:
        // closed` analogue.
        if descendant_count[i] > 0 {
            item.count(descendant_count[i]);
        }
        // `/Dest [page /XYZ x top null]` — flip engine y-down
        // to PDF y-up. Skip the destination if the heading's
        // page is past the allocated page range (defensive —
        // the page-flow loop already filters dropped
        // headings, but a future change could regress the
        // invariant).
        if let Some(target_page) = refs.pages.get(entry.page_idx) {
            // The heading's own page: with named pages (GH #188) pages
            // differ in size from `document.page_size`, the layout strip.
            let page_h = document
                .pages
                .get(entry.page_idx)
                .map_or_else(|| document.page_size.height(), |page| page.size.height());
            let top = page_h - entry.y;
            let dest = item.dest();
            dest.page(target_page.page).xyz(entry.x, top, None);
        }
        item.finish();
    }
}

/// `/Pages` root: one kid per page, count = pages.len(), inherited
/// `/MediaBox` from the document's shared [`PageSize`].
///
/// Phase 2 documents share a single page size across every page; the
/// inherited `/MediaBox` on the page-tree node keeps the per-page
/// `/Page` dict free of a duplicate `/MediaBox` entry (each page still
/// emits its own `/MediaBox` + `/TrimBox` for PDF/X-4 conformance, but
/// readers that walk the tree from the top see a consistent inherited
/// value). When per-page page sizes become a thing (Phase 3+, e.g. a
/// landscape first page), the inherited box becomes the *default* and
/// the per-page boxes override it — the same shape PDF 1.7 §7.7.3.4
/// already specifies.
fn write_page_tree(pdf: &mut Pdf, refs: &PageRefs, document: &Document) {
    let media_box = Rect::new(
        0.0,
        0.0,
        document.page_size.width(),
        document.page_size.height(),
    );
    let kids: Vec<pdf_writer::Ref> = refs.pages.iter().map(|p| p.page).collect();
    let count = i32::try_from(refs.pages.len()).unwrap_or(i32::MAX);
    let mut pages = pdf.pages(refs.page_tree);
    pages.kids(kids);
    pages.count(count);
    pages.media_box(media_box);
}

/// Emit one `/Page` dict for the i-th page in `refs.pages`. PDF/X-4
/// (ISO 15930-7:2010 §8.6.5) requires every page to declare a
/// `/TrimBox` (or `/ArtBox`); without one veraPDF flags the page as
/// non-conformant.
///
/// Issue 55 introduced an explicit `trim_box` argument that may
/// differ from `media_box`: when the page declares non-zero bleed,
/// the MediaBox is expanded outward by the per-side bleed amounts
/// while the TrimBox stays at the layout extents. When bleed is
/// zero (the WASM-parity baseline) `trim_box == media_box` and the
/// emitted bytes match pre-Issue-55. BleedBox is emitted as a copy
/// of MediaBox per PDF 1.7 §14.11.2 — Phase 4 follow-up 55.2 may
/// shrink it to expose only the bleed area. CropBox stays implicit
/// (PDF readers default it to MediaBox).
///
/// Issue 100 (Phase 5 Section B) — the per-page `/ArtBox` is now
/// written unconditionally per PDF/X-4 §6.3. When the author
/// declares no `art-box: <length>` on `@page`, the resolved
/// `art_inset` is `0.0` and the `/ArtBox` entry carries the TrimBox
/// extents verbatim (the safest-content default a PDF reader infers
/// when only `/TrimBox` is present). The full containment chain
/// `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox` is asserted by
/// [`validate_box_invariants`] before this function is called.
#[allow(clippy::too_many_arguments)]
fn write_page(
    pdf: &mut Pdf,
    refs: &PageRefs,
    idx: usize,
    media_box: Rect,
    bleed_box: Rect,
    trim_box: Rect,
    art_box: Rect,
    crop_box: Option<Rect>,
    shadow_images: &[EncodedShadowImage],
    images: &[DocumentImage],
    spot_paints: &[otisk_page::fragment::SpotPaint],
    overprint_pool: &[OverprintGState],
    blend_groups: &[BlendGroupStream],
    blend_modes: &[otisk_style::css::property::BlendMode],
    needs_registration_cs: bool,
    output_intent: OutputIntent,
) {
    let per = refs.pages[idx];
    let mut page = pdf.page(per.page);
    page.parent(refs.page_tree);
    page.media_box(media_box);
    // Issue 127 / 284 — `/CropBox` is written only when the author
    // declared a `crop-box` (or `crop-box-*` longhand) on `@page`.
    // `None` means the descriptor was absent; PDF readers default
    // `/CropBox` to MediaBox per PDF 32000-1 §14.11.2, which is what
    // every existing WASM-parity fixture relies on (no fixture
    // declares `crop-box`, so the `/CropBox` dict entry stays
    // absent and the produced bytes match pre-Issue-127 byte-for-
    // byte). The containment relation `MediaBox ⊇ CropBox` has
    // already been asserted at the per-page emit boundary by
    // [`validate_box_invariants`].
    if let Some(crop) = crop_box {
        page.crop_box(crop);
    }
    // Issue 55 / 289 — BleedBox = TrimBox + bleed (distinct from the
    // MediaBox, which may be larger to hold the printer's marks).
    // BleedBox must contain TrimBox per PDF 1.7 §14.11.2. Emit only
    // when it differs from the TrimBox; if they coincide (zero-bleed
    // case), an explicit BleedBox would just duplicate bytes the
    // WASM-parity baseline pinned to absent.
    if bleed_box != trim_box {
        page.bleed_box(bleed_box);
    }
    page.trim_box(trim_box);
    // Issue 100 — emit the explicit `/ArtBox` per PDF/X-4 §6.3. The
    // containment chain `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox` has
    // already been asserted at the per-page emit boundary by
    // [`validate_box_invariants`]; veraPDF preflight reads the four
    // boxes here and verifies the same chain. When `art_inset == 0`
    // (the default) the emitted ArtBox carries the TrimBox extents
    // verbatim — readers see `ArtBox == TrimBox`, which matches the
    // PDF 1.7 §14.11.2 fallback for pages that only declare TrimBox.
    page.art_box(art_box);
    page.contents(per.contents);

    // Issue 53 — write the `/Annots` array referencing every link
    // annotation allocated for this page. Empty page → no `/Annots`
    // entry (the pdf-writer surface returns `&mut Self` so we can
    // condition on the slice being non-empty without breaking the
    // builder pattern).
    if let Some(link_refs) = refs.link_annots_per_page.get(idx) {
        if !link_refs.is_empty() {
            page.annotations(link_refs.iter().copied());
        }
    }

    // Issue 105 — emit a page-level `/Group << /S /Transparency /CS
    // [/ICCBased <icc-stream>] /I true /K false >>` so PDF/A-4 §6.2.9
    // (`every page that contains transparency shall include a Group
    // key with a CS entry`) finds a blending colour space without
    // walking back to the document OutputIntent. PDF/X-4 has no such
    // walk requirement — but emitting the dict resolves the rule
    // unconditionally for veraPDF's PDF/A-4 lane (DEVIATIONS 55.4).
    //
    // The `/CS` value:
    //  * for sRGB output → `[/ICCBased <refs.icc_stream>]` matching
    //    the document's sRGB DestOutputProfile. This is the
    //    device-independent RGB blending space PDF/A-4 §6.2.4.3
    //    testNumber 2 asks for, and sRGB documents have no
    //    PDICCBasedCMYK objects so rule 6.2.4.2 testNumber 3 does
    //    not apply.
    //  * for CMYK output → `/DeviceCMYK`. Pointing at the document
    //    ICC stream would trip PDF/A-4 §6.2.4.2 testNumber 3
    //    ("ICCBased CMYK shall not be identical to the OutputIntent
    //    profile"); a `/DeviceCMYK` Group satisfies §6.2.9 (Group
    //    has a `/CS` entry) and leaves §6.2.4.3 testNumber 3
    //    flagged as the one PDF/X-vs-A-4 contradiction the spec's
    //    Phase 5 acceptance allows in `brand_brochure`'s
    //    final 5-rule baseline.
    {
        let mut group = page.group();
        group.transparency();
        match output_intent {
            OutputIntent::Srgb => {
                group.color_space().icc_based(refs.icc_stream);
            }
            OutputIntent::Fogra39 | OutputIntent::SwopV2 => {
                group.color_space().device_cmyk();
            }
        }
        group.isolated(true);
        group.knockout(false);
        group.finish();
    }

    let mut resources = page.resources();
    register_resources(
        &mut resources,
        refs,
        idx,
        shadow_images,
        images,
        spot_paints,
        overprint_pool,
        blend_groups,
        blend_modes,
        needs_registration_cs,
        output_intent,
    );
    resources.finish();
    page.finish();
}

/// `/Resources /Font` + `/Resources /XObject` dictionaries.
///
/// One `/F<index>` entry per embedded face. Issue 41 adds one
/// `/SX<index>` XObject entry per blurred shadow on the page —
/// `shadow_images[i].name` keys the entry, and the matching
/// `refs.shadow_images_per_page[page_idx][i].image` ref is the value.
/// Sharp shadows (`blur_radius == 0`) don't appear in either slice.
///
/// Issue 42 adds one `/IM<index>` XObject entry per document-wide
/// embedded image; the index matches the image's slot in `images`
/// (and the same index the content stream's `Do /IM<index>` op
/// references). Every page registers every image — there's no
/// per-page filtering — because computing the per-page image set
/// would cost more than the few bytes the duplicate-name entries
/// save in the resource dictionary. PDF readers handle the
/// document-wide registration without complaint.
///
/// Issue 428 — this function is the SINGLE shared resource-dict
/// writer: the page dict ([`write_page`]) and every blend-group form
/// XObject ([`write_all_blend_groups`]) call it with the same
/// per-page inputs, so the resource families and the encounter-order
/// numbering (`GS_<n>`, `IM<n>`, `SX<n>`, `BG<j>`, `BGP<n>`,
/// `CS_<name>`) are structurally identical between the page and the
/// forms — PDF/A-4 §6.2.2's no-inheritance rule resolves every name
/// a blend-group content stream can use through the form's own
/// `/Resources`. Do not fork a parallel copy of this logic.
#[allow(clippy::too_many_arguments)]
fn register_resources(
    resources: &mut Resources<'_>,
    refs: &PageRefs,
    page_idx: usize,
    shadow_images: &[EncodedShadowImage],
    images: &[DocumentImage],
    spot_paints: &[otisk_page::fragment::SpotPaint],
    overprint_pool: &[OverprintGState],
    blend_groups: &[BlendGroupStream],
    blend_modes: &[otisk_style::css::property::BlendMode],
    needs_registration_cs: bool,
    output_intent: OutputIntent,
) {
    {
        let mut fonts = resources.fonts();
        for (idx, fr) in refs.fonts.iter().enumerate() {
            let name = format!("F{idx}");
            fonts.pair(Name(name.as_bytes()), fr.type0);
        }
        fonts.finish();
    }
    let has_shadows = !shadow_images.is_empty();
    let has_images = !images.is_empty();
    let has_blend_groups = !blend_groups.is_empty();
    if has_shadows || has_images || has_blend_groups {
        let page_shadow_refs = refs
            .shadow_images_per_page
            .get(page_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let page_blend_refs = refs
            .blend_groups_per_page
            .get(page_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut xobjects = resources.x_objects();
        for (img, refs) in shadow_images.iter().zip(page_shadow_refs.iter()) {
            xobjects.pair(Name(img.name.as_bytes()), refs.image);
        }
        for (idx, image_refs) in refs.embedded_images.iter().enumerate() {
            let _ = &images[idx]; // bounds check / docstring contract
            let name = format!("IM{idx}");
            xobjects.pair(Name(name.as_bytes()), image_refs.image);
        }
        // Issue 80 — register one `/BG<j>` entry per blend-group form
        // XObject. The content stream invokes them via `/BG<j> Do`
        // wrapped in `q /BM_<mode> gs ... Q`.
        for (j, group_ref) in page_blend_refs.iter().enumerate() {
            let name = format!("BG{j}");
            xobjects.pair(Name(name.as_bytes()), *group_ref);
        }
        xobjects.finish();
    }
    // Issue 43 — register `/Pattern /BGP<n>` for every repeating
    // background-image on this page. The dictionary is omitted
    // entirely when the page has no patterns so non-Issue-43 pages
    // remain byte-identical to the pre-Issue-43 layout.
    let page_bg_pattern_refs = refs
        .background_patterns_per_page
        .get(page_idx)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    // Issue 439 — register `/Pattern /GRAD<n>` for every linear-gradient
    // on this page (shading patterns share the page's single `/Pattern`
    // sub-dict with the `/BGP<n>` tiling patterns). The `/Pattern` dict
    // is omitted entirely when the page has neither, so non-gradient
    // pages stay byte-identical to the pre-Issue-439 layout.
    let page_gradient_refs = refs
        .gradient_shadings_per_page
        .get(page_idx)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if !page_bg_pattern_refs.is_empty() || !page_gradient_refs.is_empty() {
        let mut patterns = resources.patterns();
        for (idx, pat_ref) in page_bg_pattern_refs.iter().enumerate() {
            let name = format!("BGP{idx}");
            patterns.pair(Name(name.as_bytes()), *pat_ref);
        }
        for (idx, grefs) in page_gradient_refs.iter().enumerate() {
            let name = format!("GRAD{idx}");
            patterns.pair(Name(name.as_bytes()), grefs.pattern);
        }
        patterns.finish();
    }
    // Issue 76 — register one `/CS_<name>` Separation color space per
    // unique spot ink referenced by content on this page. Each
    // Separation array carries:
    //
    //   [/Separation /<ink-name> /DeviceCMYK
    //    <<
    //      /FunctionType 2
    //      /Domain [0 1]
    //      /Range  [0 1 0 1 0 1 0 1]
    //      /C0     [0 0 0 0]
    //      /C1     [c m y k]   (fallback CMYK)
    //      /N      1
    //    >>]
    //
    // The fallback CMYK is what the `/Separation` tint transform
    // produces at tint=1 (the ink's "full coverage"); at tint=0 the
    // function lands on `[0 0 0 0]` (no ink on any plate). PDF
    // `Name` automatically escapes spaces / special characters in
    // the ink name per PDF 1.7 §7.3.5.
    //
    // The dictionary is omitted when the page references no spot
    // inks — the WASM-parity baseline + every pre-Issue-76 fixture
    // hit this branch, leaving the bytes byte-identical.
    //
    // Issue 81 + Issue 282 — when the page's `marks: registration`
    // flag is set, also register `/All_registration` here: a
    // Separation colour space whose colorant is the PDF special name
    // `/All` (PDF 32000-1:2008 §8.6.6.4 — `/All` paints every plate
    // at the supplied tint, the canonical "registration colour" used
    // by print shops; §8.6.6.5 explicitly forbids `/All` in DeviceN).
    // The mark-emission helper writes `/All_registration CS 1 SCN` to
    // stroke the register-cross marks at full coverage on every plate.
    //
    // Issue 451 — the alternate space follows the document's
    // `OutputIntent`. A `/Separation` whose alternate is `/DeviceCMYK`
    // is a DeviceCMYK *usage* as far as ISO 15930-7 §6.2.4 / ISO
    // 19005-2 §6.2.4.3 are concerned (veraPDF reports it at
    // `…/colorSpace[0]/alternate[0]`), so under a non-CMYK intent the
    // four unbacked plates are exactly the leak this issue closes. See
    // [`separation_alternate_c1`] for the tint-transform end points.
    if !spot_paints.is_empty() || needs_registration_cs {
        let mut color_spaces = resources.color_spaces();
        for spot in spot_paints {
            let cs_name = format!("CS_{}", spot.name);
            let mut sep = color_spaces
                .insert(Name(cs_name.as_bytes()))
                .start::<pdf_writer::writers::ColorSpace>()
                .separation(Name(spot.ink_name.as_bytes()));
            // Phase 4 alternate is `/DeviceCMYK` — wrapping via
            // `alternate_color_space()` is the platform-portable route
            // (pdf-writer 0.14 doesn't re-export `DeviceColorSpace`
            // through `crate::types`). Issue 451 adds the `/DeviceRGB`
            // arm for non-CMYK output intents.
            if output_intent.is_cmyk() {
                sep.alternate_color_space().device_cmyk();
                let mut tf = sep.tint_exponential();
                tf.domain([0.0, 1.0]);
                tf.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
                tf.c0([0.0_f32, 0.0, 0.0, 0.0]);
                tf.c1(spot.fallback_cmyk);
                tf.n(1.0);
                tf.finish();
            } else {
                sep.alternate_color_space().device_rgb();
                let mut tf = sep.tint_exponential();
                tf.domain([0.0, 1.0]);
                tf.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
                // tint = 0 → no ink → paper white, which in RGB is
                // `[1 1 1]` (the CMYK arm's `[0 0 0 0]` is the same
                // point expressed as "no ink on any plate").
                tf.c0([1.0_f32, 1.0, 1.0]);
                tf.c1(separation_alternate_c1(spot.fallback_cmyk));
                tf.n(1.0);
                tf.finish();
            }
        }
        if needs_registration_cs {
            // Issue 105 + Issue 282 — point the `/All_registration`
            // resource name at the indirect Separation colour-space
            // object emitted by [`write_registration_devicen_cs`].
            // The indirect object carries `[/Separation /All
            // /DeviceCMYK <tint-transform>]` (PDF 32000-1:2008
            // §8.6.6.4). The pre-Issue-282 DeviceN `[/All]` form
            // tripped §8.6.6.5 (which forbids `/All` in DeviceN
            // names arrays) and was rejected by Acrobat 2025 with
            // an "Invalid color space" dialog. See
            // [`write_registration_devicen_cs`] for the full
            // rationale.
            if let Some(devicen_ref) = refs.registration_devicen_cs {
                color_spaces.pair(Name(b"All_registration"), devicen_ref);
            }
        }
        color_spaces.finish();
    }

    // Issue 77 — register `/ExtGState /GS_<n>` per unique overprint
    // tuple referenced by this page's content stream. The pool is
    // populated by [`crate::pdf::content::build_content_stream`]
    // in encounter order; index `n` ↔ resource name `GS_<n>` matches
    // the `gs` operator emitted in the stream. Empty pool ⇒ no dict
    // entry at all, so fixtures without overprint declarations stay
    // byte-identical to the pre-Issue-77 baseline (the WASM-parity
    // SHA-256 gate keys off this invariant).
    if !overprint_pool.is_empty() || !blend_modes.is_empty() {
        use otisk_style::css::property::OverprintModeValue;
        let mut ext_gs = resources.ext_g_states();
        for (idx, key) in overprint_pool.iter().enumerate() {
            let name = format!("GS_{idx}");
            let mut g = ext_gs
                .insert(Name(name.as_bytes()))
                .start::<pdf_writer::writers::ExtGraphicsState>();
            if let Some(op) = key.op_fill {
                g.overprint_fill(op);
            }
            if let Some(op) = key.op_stroke {
                g.overprint(op);
            }
            if matches!(key.opm, OverprintModeValue::One) {
                g.overprint_mode(pdf_writer::types::OverprintMode::IgnoreZeroChannel);
            }
            // Issue 199 — `/ca` + `/CA` for CSS opacity.
            if let Some(a) = key.alpha_u8 {
                let af = a as f32 / 255.0;
                g.non_stroking_alpha(af);
                g.stroking_alpha(af);
            }
            // Issue 234 (M3) — `/BM` on the combined dictionary a masked
            // group's single `Do` references. A mask-free
            // `mix-blend-mode` group keeps its own `/BM_<mode>` entry
            // below, so this only ever fires for mask + blend together.
            if let Some(mode) = key.blend {
                g.pair(Name(b"BM"), Name(mode.to_pdf_name()));
            }
            // Issue 234 (M3) — the CSS soft mask:
            // `/SMask << /Type /Mask /S /Luminosity /G <form> /BC [0] >>`.
            // See `write_all_soft_masks` for why every key is what it is;
            // the `/G` is the luminosity group written there.
            if let Some(mask_idx) = key.smask {
                if let Some(mask_refs) = refs
                    .mask_groups_per_page
                    .get(page_idx)
                    .and_then(|page_masks| page_masks.get(mask_idx))
                {
                    let mut smask = g.insert(Name(b"SMask")).dict();
                    smask.pair(Name(b"Type"), Name(b"Mask"));
                    smask.pair(Name(b"S"), Name(b"Luminosity"));
                    smask.pair(Name(b"G"), mask_refs.form);
                    smask.insert(Name(b"BC")).array().item(0.0_f32);
                    smask.finish();
                }
            }
            g.finish();
        }
        // Issue 80 — register `/ExtGState /BM_<mode>` per unique
        // [`BlendMode`] on this page. Each entry carries a single
        // `/BM <Name>` pair; the content stream's `q /BM_<mode> gs`
        // op references it before invoking the matching form
        // XObject. The pdf-writer surface doesn't expose `/BM`
        // directly on `ExtGraphicsState`; we drop down to `insert`
        // and the lower-level dict writer (PDF 1.7 §11.3.5 — `/BM`
        // takes a Name or an Array of Names).
        for mode in blend_modes {
            let name = crate::pdf::content::blend_mode_gs_name(*mode);
            let mut g = ext_gs
                .insert(Name(name.as_bytes()))
                .start::<pdf_writer::writers::ExtGraphicsState>();
            g.pair(Name(b"BM"), Name(mode.to_pdf_name()));
            g.finish();
        }
        ext_gs.finish();
    }
}

/// Issue 76 — collect every unique [`SpotPaint`] referenced by content
/// on a single page, deduplicated by `name`. Walked in document
/// order: the first occurrence of a name wins (subsequent uses with a
/// different tint reference the same `/Separation` color space with
/// their per-fragment `<tint> scn`).
///
/// Returns an empty vec for pages that reference no spot inks — the
/// WASM-parity baseline hits this branch and the produced PDF bytes
/// stay byte-identical to the pre-Issue-76 layout.
fn collect_spot_uses(page: &otisk_page::Page) -> Vec<otisk_page::fragment::SpotPaint> {
    use otisk_page::fragment::Fragment;
    let mut out: Vec<otisk_page::fragment::SpotPaint> = Vec::new();
    for fragment in &page.fragments {
        if let Fragment::Rect(r) = fragment {
            if let Some(spot) = &r.spot {
                if !out.iter().any(|s| s.name == spot.name) {
                    out.push(spot.clone());
                }
            }
        }
    }
    out
}

/// Issue 55 — millimetre-to-point conversion. The crop / cross
/// mark geometry is defined in mm by the trade convention (the
/// PDF/X-4 §6.3 examples use 5 mm trim ticks, 3 mm into the bleed,
/// 0.25 pt strokes). `× 72 / 25.4 ≈ 2.834645` — the f32 rounding of
/// this conversion is what every mm-derived constant below resolves
/// to. Pinning it as a `const fn` would change the bit pattern; we
/// use the literal so the result matches the engine-wide
/// [`otisk_style::computed::compute::MM_TO_PT`].
const MARKS_MM_TO_PT: f32 = 72.0 / 25.4;
/// Length of the L-shaped crop-mark tick, measured outward from the
/// TrimBox corner, in mm. 5 mm is the print-industry default.
const CROP_MARK_LEN_MM: f32 = 5.0;
/// Offset between the TrimBox edge and the closer end of the crop-
/// mark tick, in mm. 3 mm leaves room for the mark to sit *inside*
/// the bleed area rather than touching the trim line.
const CROP_MARK_INSET_MM: f32 = 3.0;
/// Stroke width for both crop and cross marks, in PDF points. 0.25 pt
/// is the standard hairline that print drivers use without bumping it
/// to a half-pixel.
const MARK_STROKE_PT: f32 = 0.25;
/// Radius of the cross-mark circle, in mm.
const CROSS_MARK_RADIUS_MM: f32 = 1.5;
/// Distance from each TrimBox edge midpoint to the centre of the
/// cross mark, in mm — the trade default when the bleed is smaller.
const CROSS_MARK_OFFSET_MM: f32 = 3.0;
/// Issue 289 — slug margin (in mm) between the outermost printer's
/// mark and the MediaBox (sheet) edge, so a hairline mark stroke is
/// not clipped flush against the physical sheet boundary.
const MARK_MEDIA_MARGIN_MM: f32 = 1.0;

/// Issue 289 — distance (in points) from the TrimBox edge to the
/// inner end of a crop tick on a side carrying `bleed_side` points of
/// bleed. Crop ticks must clear the bleed area (where artwork runs
/// off the trim) so they land in the trim-waste margin; the inset is
/// the larger of the trade default and the actual bleed. Shared by
/// the mark-emission walk and the MediaBox sizing so the two never
/// disagree. On a side whose bleed equals the 3 mm default the result
/// is byte-identical to the pre-Issue-289 fixed inset.
fn crop_inset_pt(bleed_side: f32) -> f32 {
    (CROP_MARK_INSET_MM * MARKS_MM_TO_PT).max(bleed_side)
}

/// Issue 289 — distance (in points) from a TrimBox edge midpoint to
/// the centre of the register cross on a side carrying `bleed_side`
/// points of bleed. Larger of the trade default and the bleed, so the
/// cross clears the bleed area.
fn cross_offset_pt(bleed_side: f32) -> f32 {
    (CROSS_MARK_OFFSET_MM * MARKS_MM_TO_PT).max(bleed_side)
}

/// Issue 289 — furthest any enabled printer's mark reaches beyond the
/// TrimBox edge on a side carrying `bleed_side` points of bleed, in
/// points. Zero when no marks are enabled. The MediaBox must extend
/// at least this far (plus a slug margin) so the marks are not clipped
/// at the sheet edge.
fn mark_reach_pt(bleed_side: f32, marks: &otisk_page::MarksSpec) -> f32 {
    let mut reach = 0.0_f32;
    if marks.crop {
        reach = reach.max(crop_inset_pt(bleed_side) + CROP_MARK_LEN_MM * MARKS_MM_TO_PT);
    }
    if marks.any_cross() {
        reach = reach.max(cross_offset_pt(bleed_side) + CROSS_MARK_RADIUS_MM * MARKS_MM_TO_PT);
    }
    reach
}

/// Issue 55 / 289 — derive `(MediaBox, BleedBox)` for a page from its
/// trim size, per-side bleed, and printer's-mark flags. The PDF
/// coordinate system is y-up with the TrimBox anchored at `(0, 0)`.
///
/// BleedBox is always the TrimBox expanded outward by the per-side
/// bleed. MediaBox equals the BleedBox when no marks are present (the
/// pre-Issue-289 byte invariant the WASM-parity baseline keys off);
/// when marks are enabled it expands further on each side so the crop
/// / cross / registration marks — which paint in the trim-waste margin
/// beyond the bleed — land inside the sheet rather than being clipped
/// at the MediaBox edge.
fn page_media_and_bleed_boxes(
    trim_w: f32,
    trim_h: f32,
    bleed: &otisk_page::Bleed,
    marks: &otisk_page::MarksSpec,
) -> (Rect, Rect) {
    let bleed_box = Rect::new(
        -bleed.left,
        -bleed.bottom,
        trim_w + bleed.right,
        trim_h + bleed.top,
    );
    if !marks.any() {
        return (bleed_box, bleed_box);
    }
    let slug = MARK_MEDIA_MARGIN_MM * MARKS_MM_TO_PT;
    let side = |bleed_side: f32| bleed_side.max(mark_reach_pt(bleed_side, marks) + slug);
    let media_box = Rect::new(
        -side(bleed.left),
        -side(bleed.bottom),
        trim_w + side(bleed.right),
        trim_h + side(bleed.top),
    );
    (media_box, bleed_box)
}

/// Issue 55 — append the printer's-mark operators to the per-page
/// content stream and return the merged bytes. Called only when
/// `page.marks.any()`; the zero-marks branch reuses the original
/// bytes verbatim so the WASM-parity baseline is byte-identical.
///
/// The marks live in the bleed area outside the TrimBox. The content
/// stream coordinate system is PDF-canonical (y-up, origin at the
/// page's bottom-left). The TrimBox covers `(0, 0)` to `(trim_w,
/// trim_h)`; the MediaBox extends past those edges by the per-side
/// bleed amounts. Marks paint into the strip between the two boxes.
///
/// All operators are written as raw PDF byte sequences so the
/// function doesn't have to spin up a new `pdf_writer::Content` and
/// pull in its mutable-state surface. The operators used are a
/// subset of PDF 1.7 §8.5:
///
///   * `q` / `Q` — save / restore graphics state.
///   * `w` — set stroke line width.
///   * `RG` — set stroke colour (RGB, 0..=1).
///   * `m` / `l` — move-to / line-to.
///   * `c` — cubic Bézier curve-to (4 cubic Béziers approximate a
///     full circle; magic constant `4(√2 - 1)/3 ≈ 0.5523`).
///   * `h` — close path.
///   * `S` — stroke path.
///
/// Coordinates are emitted to six fractional digits — enough
/// precision that the resulting f32 round-trips identically and the
/// PDF stays deterministic across runs and platforms.
fn append_printer_marks(
    base_content: &[u8],
    trim_w: f32,
    trim_h: f32,
    bleed: &otisk_page::Bleed,
    marks: &otisk_page::MarksSpec,
    output_intent: OutputIntent,
) -> Vec<u8> {
    use std::fmt::Write as _;

    let mut out = Vec::with_capacity(base_content.len() + 512);
    out.extend_from_slice(base_content);
    if !base_content.is_empty() && !base_content.ends_with(b"\n") {
        out.push(b'\n');
    }

    // Open a fresh graphics-state scope so we don't leak the stroke
    // width / colour into anything downstream might paint (nothing
    // does today, but the scope is cheap and future-proof).
    let mut buf = String::with_capacity(512);
    buf.push_str("q\n");
    writeln!(buf, "{MARK_STROKE_PT} w").ok();

    let len_pt = CROP_MARK_LEN_MM * MARKS_MM_TO_PT;
    // Issue 289 — per-side crop insets. Each is `max(3mm default,
    // bleed_side)` so the tick clears the bleed area (never paints
    // over artwork that runs off the trim) and asymmetric bleed
    // offsets the horizontal vs vertical legs independently. On a
    // 3mm-bleed page these collapse to the historical fixed 3mm inset
    // — byte-identical mark operators.
    let inset_left = crop_inset_pt(bleed.left);
    let inset_right = crop_inset_pt(bleed.right);
    let inset_top = crop_inset_pt(bleed.top);
    let inset_bottom = crop_inset_pt(bleed.bottom);

    // Issue 105 — the stroke-black operator depends on the page's
    // output intent. For sRGB output, the historical `0 0 0 RG`
    // (DeviceRGB) form keeps WASM-parity baseline bytes unchanged.
    // For a CMYK intent (FOGRA39 / SwopV2), emitting DeviceRGB into
    // a CMYK document trips PDF/A-4 §6.2.4.3 testNumber 2 (and is
    // semantically wrong — the page's blending space is CMYK, so
    // an explicit `0 0 0 1 K` keeps the marks on the K plate only,
    // which is what print shops actually want).
    let black_stroke_op: &str = match output_intent {
        OutputIntent::Srgb => "0 0 0 RG\n",
        OutputIntent::Fogra39 | OutputIntent::SwopV2 => "0 0 0 1 K\n",
    };

    if marks.crop {
        // Crop marks paint in DeviceRGB black for sRGB output and in
        // DeviceCMYK pure-K black for CMYK output — see Issue 105
        // comment on `black_stroke_op` above. The explicit colour
        // operator is required even when no other stroke colour was
        // set, because the register-cross block below may flip to a
        // DeviceN colour space and we don't want leakage between
        // mark families if both flags are set.
        buf.push_str(black_stroke_op);
        // Each TrimBox corner gets two ticks (one along each axis).
        // Ticks sit just outside the bleed: each leg's inner end is
        // `inset` away from the TrimBox edge on that axis (Issue 289:
        // `max(3mm, bleed_side)`, so the tick never overprints bleed
        // artwork); the outer end is another `len_pt` further out. The
        // four corners are top-left, top-right, bottom-right,
        // bottom-left in PDF coordinate space; each passes the inset
        // for its x-side (left/right bleed) and y-side (top/bottom).
        emit_corner_ticks(
            &mut buf, 0.0, trim_h, -1.0, 1.0, inset_left, inset_top, len_pt,
        );
        emit_corner_ticks(
            &mut buf,
            trim_w,
            trim_h,
            1.0,
            1.0,
            inset_right,
            inset_top,
            len_pt,
        );
        emit_corner_ticks(
            &mut buf,
            trim_w,
            0.0,
            1.0,
            -1.0,
            inset_right,
            inset_bottom,
            len_pt,
        );
        emit_corner_ticks(
            &mut buf,
            0.0,
            0.0,
            -1.0,
            -1.0,
            inset_left,
            inset_bottom,
            len_pt,
        );
    }

    // Issue 55 + Issue 81 + Issue 282 — register-cross marks. Painted
    // in either pure DeviceRGB black (the Issue 55 path, `marks:
    // cross`) or in the Separation "All" plates colour space (`marks:
    // registration`, alone or combined). The `registration` flag
    // implies a register-cross even when `cross` is `false`: the
    // typical print-shop alignment cue is a full-tint cross on every
    // ink plate, and CSS Paged Media 3 §3.2 frames `registration` as
    // the colour-space variant of the cross mark.
    if marks.any_cross() {
        if marks.registration {
            // Switch to the `/All` Separation space (PDF 32000-1
            // §8.6.6.4) and full tint. `/All_registration` is the
            // resource name written by [`register_resources`] when
            // `marks.registration` is set on any page.
            buf.push_str("/All_registration CS\n");
            buf.push_str("1 SCN\n");
        } else {
            // Issue 105 — pure black, in the family that matches the
            // page's output intent. Explicit so graphics state stays
            // predictable inside the q/Q scope.
            buf.push_str(black_stroke_op);
        }
        // Register-cross marks live at the midpoint of each TrimBox
        // edge, offset outward just past the bleed area by
        // `cross_offset_pt` (Issue 289: `max(3mm, bleed_side)` per
        // edge, so the cross clears bleed artwork). Each is a small
        // circle (radius `CROSS_MARK_RADIUS_MM`) with a `+` through it.
        let r = CROSS_MARK_RADIUS_MM * MARKS_MM_TO_PT;
        // Top edge midpoint — the cross sits above the TrimBox.
        emit_cross_mark(
            &mut buf,
            trim_w * 0.5,
            trim_h + cross_offset_pt(bleed.top),
            r,
        );
        // Bottom edge midpoint.
        emit_cross_mark(&mut buf, trim_w * 0.5, -cross_offset_pt(bleed.bottom), r);
        // Left edge midpoint.
        emit_cross_mark(&mut buf, -cross_offset_pt(bleed.left), trim_h * 0.5, r);
        // Right edge midpoint.
        emit_cross_mark(
            &mut buf,
            trim_w + cross_offset_pt(bleed.right),
            trim_h * 0.5,
            r,
        );
    }

    buf.push_str("Q\n");
    out.extend_from_slice(buf.as_bytes());
    out
}

/// Issue 90 (55.2) — prepend a MediaBox-spanning fill rectangle to
/// `base_content` so a `@page { background-color: ... }` declaration
/// paints behind every body fragment AND extends through the bleed
/// area (rather than being clipped to the TrimBox).
///
/// The prepend is wrapped in `q ... Q` to confine the graphics-state
/// mutation (set fill colour) and the geometry is taken from
/// `media_box` so per-side bleed values widen the painted rectangle
/// on every axis.
///
/// The function is only invoked when [`otisk_page::Page::background_color`]
/// is `Some`; documents without `@page { background-color }` never
/// reach this branch and the produced PDF stays byte-identical to the
/// pre-Issue-90 emit — the WASM-parity baseline keys off that
/// invariant.
///
/// Issue 124 — `color` widened from `Rgb` to typed `Color`. The
/// dispatch keys off the variant:
///
/// * `Color::Rgb` keeps the legacy hand-rolled byte sequence
///   (`r g b rg <x> <y> <w> <h> re f`) at the historical 6-fractional-
///   digit float formatting so the `bleed_per_side` WASM-parity
///   fixture stays byte-identical. The Issue 97 dispatcher would
///   produce the same operators but `pdf_writer::Content` formats
///   floats via `ryu` (trailing-zero-stripped) — different bytes.
/// * `Color::Cmyk` / `Color::Named` / `Color::Spot` route through
///   the Issue 97 rect-fill dispatcher
///   ([`crate::pdf::content::set_fill_for_intent_color`]) so a
///   `@page { background-color: cmyk(0.1, 0, 0.05, 0) }` declaration
///   under a CMYK output intent lands verbatim as `0.1 0 0.05 0 k`
///   in the content stream. The defensive `Color::CurrentColor` /
///   `Color::Mix` variants are unreachable in well-formed cascade
///   output; they collapse to the `to_rgb_fallback` triple so the
///   prepend stays visible.
///
/// The `intent` argument is plumbed verbatim from the active
/// [`EmitOptions::output_intent`] so the dispatcher knows whether to
/// emit `rg` or `k`. The icc registry argument is `None` here — the
/// Phase 5 dispatcher only consults it for `Color::Named`
/// resolution + fine-grained CMYK conversion refinements; under a
/// CMYK intent both `Cmyk { Managed }` and `Cmyk { Device }` pass
/// through verbatim, which is what the Issue 124 acceptance bullet
/// requires (`0.1 0 0.05 0 k`).
fn prepend_page_background(
    base_content: &[u8],
    media_box: Rect,
    color: &otisk_style::css::value::Color,
    intent: OutputIntent,
) -> Vec<u8> {
    use otisk_style::css::value::Color;

    let prepend: Vec<u8> = match color {
        // Legacy byte-stable path — preserves the pre-Issue-124 bytes
        // for the `bleed_per_side` WASM-parity fixture (and every
        // other RGB `@page { background-color: ... }` author).
        Color::Rgb(rgb) => render_rgb_page_background_prepend(media_box, *rgb),
        // Typed-`Color` path — routes through the Issue 97 rect-fill
        // dispatcher.
        _ => render_typed_page_background_prepend(media_box, color, intent),
    };

    let mut out = Vec::with_capacity(base_content.len() + prepend.len());
    out.extend_from_slice(&prepend);
    out.extend_from_slice(base_content);
    out
}

/// Legacy RGB prepend — six-fractional-digit `r g b rg ... re f`
/// byte sequence preserved for byte-identical WASM-parity output.
fn render_rgb_page_background_prepend(
    media_box: Rect,
    color: otisk_style::css::value::Rgb,
) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut buf = String::with_capacity(96);
    let r = f32::from(color.r) / 255.0;
    let g = f32::from(color.g) / 255.0;
    let b = f32::from(color.b) / 255.0;
    buf.push_str("q\n");
    writeln!(buf, "{r:.6} {g:.6} {b:.6} rg").ok();
    let x = media_box.x1;
    let y = media_box.y1;
    let w = media_box.x2 - media_box.x1;
    let h = media_box.y2 - media_box.y1;
    writeln!(buf, "{x:.6} {y:.6} {w:.6} {h:.6} re").ok();
    buf.push_str("f\nQ\n");
    buf.into_bytes()
}

/// Issue 124 — typed-`Color` prepend. Builds a tiny `pdf_writer::Content`
/// buffer, routes the fill operator through the Issue 97 rect-fill
/// dispatcher (`set_fill_for_intent_color`), and re-emits the same
/// `q ... <fill-op> ... re f Q` envelope as the legacy RGB path so the
/// graphics-state mutation stays scoped to the prepend.
fn render_typed_page_background_prepend(
    media_box: Rect,
    color: &otisk_style::css::value::Color,
    intent: OutputIntent,
) -> Vec<u8> {
    let mut content = Content::new();
    content.save_state();
    // `is_text = false` — this is a fill on a rect, not a glyph run.
    // `BlackPolicy::True` is the engine default (Issue 75); the
    // pure-black bypass only fires on text fragments unless the
    // policy is `True`, which keeps the `@page { background-color:
    // cmyk(0,0,0,1) }` path consistent with the rect dispatcher.
    // `registry = None` — the Issue 124 acceptance bullet does not
    // require named-profile resolution at the page-background seam;
    // a future plumb-through can widen this without changing the
    // emit contract.
    crate::pdf::content::set_fill_for_intent_color(
        color,
        intent,
        crate::pdf::content::BlackPolicy::True,
        /* is_text = */ false,
        /* registry = */ None,
        &mut content,
    );
    let x = media_box.x1;
    let y = media_box.y1;
    let w = media_box.x2 - media_box.x1;
    let h = media_box.y2 - media_box.y1;
    content.rect(x, y, w, h);
    content.fill_nonzero();
    content.restore_state();
    content.finish().to_vec()
}

/// Emit a pair of L-shaped tick lines at one TrimBox corner.
///
/// `(corner_x, corner_y)` is the TrimBox corner in PDF coordinates.
/// `(sign_x, sign_y)` points outward along each axis (`±1.0`):
/// `(-1.0, 1.0)` is the top-left corner, `(1.0, 1.0)` is the
/// top-right, `(1.0, -1.0)` is the bottom-right, `(-1.0, -1.0)` is
/// the bottom-left. `inset_x` / `inset_y` are the distances from the
/// trim edge to the inner end of the horizontal / vertical tick
/// respectively (Issue 289: independent so an asymmetric per-side
/// bleed offsets each leg by its own side's inset); `len` is the tick
/// length.
#[allow(clippy::too_many_arguments)]
fn emit_corner_ticks(
    buf: &mut String,
    corner_x: f32,
    corner_y: f32,
    sign_x: f32,
    sign_y: f32,
    inset_x: f32,
    inset_y: f32,
    len: f32,
) {
    use std::fmt::Write as _;
    // Horizontal tick — extends along x, inset by the x-side bleed.
    let h_x1 = corner_x + sign_x * inset_x;
    let h_x2 = corner_x + sign_x * (inset_x + len);
    let h_y = corner_y;
    writeln!(buf, "{h_x1:.6} {h_y:.6} m").ok();
    writeln!(buf, "{h_x2:.6} {h_y:.6} l").ok();
    buf.push_str("S\n");
    // Vertical tick — extends along y, inset by the y-side bleed.
    let v_x = corner_x;
    let v_y1 = corner_y + sign_y * inset_y;
    let v_y2 = corner_y + sign_y * (inset_y + len);
    writeln!(buf, "{v_x:.6} {v_y1:.6} m").ok();
    writeln!(buf, "{v_x:.6} {v_y2:.6} l").ok();
    buf.push_str("S\n");
}

/// Emit a register-cross mark at `(cx, cy)`: a stroked circle of
/// radius `r` with a `+` through it. The circle is approximated by
/// four cubic Béziers using the canonical magic constant `4(√2-1)/3
/// ≈ 0.5523` (the same f32 projection the rounded-rect emitter
/// uses in Issue 40).
fn emit_cross_mark(buf: &mut String, cx: f32, cy: f32, r: f32) {
    use std::fmt::Write as _;
    // Magic constant `k = 4(√2 - 1)/3` — same f32 projection as the
    // Issue 40 rounded-rect emitter. Pinning it keeps the byte
    // representation stable across runs.
    const KAPPA: f32 = 0.552_284_8;
    let k = r * KAPPA;
    // Circle traced counter-clockwise starting at the right (3
    // o'clock) — same order Issue 40 uses.
    let x_right = cx + r;
    let x_left = cx - r;
    let y_top = cy + r;
    let y_bot = cy - r;
    writeln!(buf, "{x_right:.6} {cy:.6} m").ok();
    // Right → top.
    writeln!(
        buf,
        "{:.6} {:.6} {:.6} {:.6} {:.6} {:.6} c",
        x_right,
        cy + k,
        cx + k,
        y_top,
        cx,
        y_top,
    )
    .ok();
    // Top → left.
    writeln!(
        buf,
        "{:.6} {:.6} {:.6} {:.6} {:.6} {:.6} c",
        cx - k,
        y_top,
        x_left,
        cy + k,
        x_left,
        cy,
    )
    .ok();
    // Left → bottom.
    writeln!(
        buf,
        "{:.6} {:.6} {:.6} {:.6} {:.6} {:.6} c",
        x_left,
        cy - k,
        cx - k,
        y_bot,
        cx,
        y_bot,
    )
    .ok();
    // Bottom → right.
    writeln!(
        buf,
        "{:.6} {:.6} {:.6} {:.6} {:.6} {:.6} c",
        cx + k,
        y_bot,
        x_right,
        cy - k,
        x_right,
        cy,
    )
    .ok();
    buf.push_str("h\n");
    buf.push_str("S\n");
    // Horizontal cross arm — extends past the circle by `r` on each
    // side so the `+` is visible against the stroke.
    let arm_x1 = cx - r * 1.5;
    let arm_x2 = cx + r * 1.5;
    writeln!(buf, "{arm_x1:.6} {cy:.6} m").ok();
    writeln!(buf, "{arm_x2:.6} {cy:.6} l").ok();
    buf.push_str("S\n");
    // Vertical cross arm.
    let arm_y1 = cy - r * 1.5;
    let arm_y2 = cy + r * 1.5;
    writeln!(buf, "{cx:.6} {arm_y1:.6} m").ok();
    writeln!(buf, "{cx:.6} {arm_y2:.6} l").ok();
    buf.push_str("S\n");
}

/// Issue 128 — wrap the per-page content stream in a `q <CTM> cm ... Q`
/// envelope when the document-level writing-mode is `vertical-rl` or
/// `vertical-lr`. Closes DEVIATIONS 111.A (Issue 111 deferred the PDF
/// emit-side rotation to Phase 6).
///
/// ## Coordinate math (visually-derived for portrait pages)
///
/// PDF uses a y-up coordinate system anchored at the page's bottom-left;
/// the page rect is `[0, 0, W, H]` in points. The CSS Writing Modes 3
/// §3.1 contract for `vertical-rl` is "lines flow top-to-bottom,
/// columns stack right-to-left"; `vertical-lr` is the mirror (columns
/// stack left-to-right). The PDF `cm` operator composes a 2D affine
/// transform `[a b c d e f]` mapping
/// `(x, y) → (a·x + c·y + e, b·x + d·y + f)`.
///
/// Phase 5 Issue 111 deferred the layout-engine side of vertical
/// writing modes: the box tree is still laid out for the unrotated
/// horizontal frame (engine x ∈ [0, W], engine y ∈ [0, H]), so Issue
/// 128 has to rotate the **already-laid-out** content to land in the
/// visible page rect. The acceptance bullet is "shows text top-to-
/// bottom with columns flowing right-to-left" (resp. left-to-right)
/// — i.e. the first paragraph's first glyph must land at the visible
/// top-right (resp. top-left) corner of the page, with successive
/// glyphs of that paragraph flowing downward and successive
/// paragraphs stacked horizontally in the spec's direction.
///
/// To put the engine top-left (PDF coords `(0, H)` — the post-flip
/// position of the first paragraph's first glyph) at the visible
/// **top-right** corner `(W, H)` for `vertical-rl`:
///
/// * 90° **CW** rotation maps `(0, H) → (H, 0)` (PDF y-up).
/// * Post-translating by `(W − H, H)` shifts that landing point to
///   `(W, H)` — the visible top-right corner.
/// * Composed CTM: `[0, -1, 1, 0, W - H, H]` → operator
///   `0 -1 1 0 <W-H> <H> cm`.
///
/// For `vertical-lr`, the mirror: put engine top-left at the visible
/// **top-left** corner `(0, H)`. The acceptance is "columns stack
/// left-to-right" — the FIRST paragraph (engine y near `H` in PDF
/// coords, i.e. engine top) should land in the visible LEFT column
/// with its first glyph at the visible TOP (high PDF y in y-up).
///
/// * 90° **CCW** rotation maps `(0, H) → (-H, 0)`.
/// * Post-translating by `(H, H)` shifts that landing point to
///   `(0, H)` — the visible top-left corner.
/// * Composed CTM: `[0, 1, -1, 0, H, H]` → operator
///   `0 1 -1 0 <H> <H> cm`.
///
/// Caveat: engine top-right `(W, H)` maps under this CTM to `(-H, W)`
/// then `(0, W + H)`, which is off the top of the page (y > H) for
/// any `W > 0` — i.e. for portrait pages the first paragraph's tail
/// extends past the top edge. This is the documented limitation of
/// rotating already-horizontally-laid-out content; full vertical
/// layout (Issue 129's per-element width/height swap) lifts it. The
/// Issue 128 acceptance bullet ("text top-to-bottom with columns
/// flowing left-to-right") is met for fixtures whose content fits in
/// the leftmost column of the rotated frame.
///
/// ## Box invariants (rotation is content-only)
///
/// `MediaBox` / `TrimBox` / `BleedBox` / `ArtBox` are deliberately
/// **not** rotated — they stay in the unrotated engine frame so the
/// PDF/X-4 box hierarchy (`MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`)
/// keeps its byte-stable layout and preflight tools see the same
/// dimensions on disk regardless of writing-mode.
///
/// We also deliberately do **not** add a `/Rotate` entry to the page
/// dict: PDF 1.7 §14.11.1's `/Rotate` is a *viewer-orientation* hint
/// (rotates the displayed page by 90°/180°/270° before painting), so
/// combining it with a content-stream rotation produces double-rotated
/// output in some readers.
///
/// ## Byte-identity for the non-vertical path
///
/// When `writing_mode` is [`WritingModeValue::HorizontalTb`] (the
/// initial value), the helper returns `base_content.to_vec()`
/// verbatim — the produced PDF bytes stay byte-identical to the pre-
/// Issue-128 emit. Every WASM-parity fixture except
/// `writing_mode_vertical_rl` (and every fixture that does not declare
/// `writing-mode`) hits this branch.
fn wrap_content_stream_with_writing_mode(
    base_content: &[u8],
    writing_mode: WritingModeValue,
    page_w: f32,
    page_h: f32,
) -> Vec<u8> {
    use std::fmt::Write as _;

    // Issue 128 — fast no-op for the initial `horizontal-tb` value so
    // the byte sequence is identical to the pre-Issue-128 emit.
    if !writing_mode.is_vertical() {
        return base_content.to_vec();
    }

    // Build the `q <CTM> cm\n` prefix and the `Q\n` suffix. Six-
    // fractional-digit formatting matches the rest of the emit pass
    // (printer marks, page background) so the produced bytes are
    // deterministic across f32-precision-sensitive runs.
    let mut prefix = String::with_capacity(64);
    prefix.push_str("q\n");
    match writing_mode {
        // Issue 130 — `sideways-rl` shares the page-CTM with
        // `vertical-rl` because the engine does not (yet) implement a
        // per-glyph upright/sideways orientation seam. The CSS-spec
        // distinction is glyph-orientation policy (always-sideways for
        // `sideways-*` vs upright-for-CJK for `vertical-*`); without
        // `text-orientation` support that distinction collapses at the
        // page-CTM level. See `WritingModeValue` type-level docstring.
        WritingModeValue::VerticalRl | WritingModeValue::SidewaysRl => {
            // CTM: rotate 90° CW about origin + translate by
            // `(W - H, H)`. Engine top-left `(0, H)` → page top-right
            // `(W, H)` so the first paragraph's first glyph lands at
            // the visible top-right and the first column reads
            // top-to-bottom; subsequent paragraphs land in columns to
            // the LEFT — i.e. columns flow right-to-left. See the
            // module-level math above for the derivation.
            let dx = page_w - page_h;
            writeln!(prefix, "0 -1 1 0 {dx:.6} {page_h:.6} cm").ok();
        }
        WritingModeValue::VerticalLr | WritingModeValue::SidewaysLr => {
            // CTM: rotate 90° CCW about origin + translate by
            // `(H, H)`. Engine top-left `(0, H)` → page top-left
            // `(0, H)` so the first paragraph's first glyph lands at
            // the visible top-left and the first column reads
            // top-to-bottom; subsequent paragraphs land in columns to
            // the RIGHT — i.e. columns flow left-to-right.
            //
            // Issue 130 — `sideways-lr` shares this CTM with
            // `vertical-lr`; see the `VerticalRl | SidewaysRl` arm
            // above for the equivalence rationale.
            writeln!(prefix, "0 1 -1 0 {page_h:.6} {page_h:.6} cm").ok();
        }
        // Unreachable: the early-return above gates `is_vertical()`.
        // The `_` arm keeps the match exhaustive without re-listing
        // the horizontal variants.
        _ => return base_content.to_vec(),
    }
    let suffix = "Q\n";

    let mut out = Vec::with_capacity(base_content.len() + prefix.len() + suffix.len() + 1);
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(base_content);
    if !base_content.is_empty() && !base_content.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(suffix.as_bytes());
    out
}

/// `/Contents` stream for the i-th page, flate-compressed via
/// [`super::deflate::encode`].
fn write_content_stream(pdf: &mut Pdf, refs: &PageRefs, idx: usize, content_bytes: &[u8]) {
    let compressed = deflate::encode(content_bytes);
    pdf.stream(refs.pages[idx].contents, &compressed)
        .filter(Filter::FlateDecode);
}

/// `/Info` dict — `/Title`, `/Creator`, `/Producer`, `/CreationDate`,
/// `/ModDate`, `/Trapped`. PDF/X-4 requires `/Trapped` to be
/// `/True` or `/False` (never `/Unknown` — the default); we always
/// emit `/False` because the engine never trapping-overprints its
/// own output.
fn write_info(pdf: &mut Pdf, refs: &PageRefs, options: &EmitOptions) {
    let date = pdf_writer_date(options.source_date_epoch);
    let mut info = pdf.document_info(refs.info);
    info.title(TextStr(&options.title));
    info.creator(TextStr(&options.creator));
    info.producer(TextStr(&options.producer));
    info.creation_date(date);
    info.modified_date(date);
    info.trapped(TrappingStatus::NotTrapped);
}

/// Emit the XMP metadata stream PDF/X-4 (and, under Issue 448's
/// `ConformanceTarget::PdfA2b`, PDF/A-2b) requires.
///
/// `pdfxid:GTS_PDFXVersion` (X-4) / `pdfaid:part` + `pdfaid:conformance`
/// (A-2b) are the load-bearing entries — preflight tools key on them to
/// recognise which standard the file claims. The XMP packet also
/// restates the Info dict's
/// dates / title / creator so both surfaces agree (the spec lets them
/// disagree, but doing so trips a `MetadataDate vs ModDate` warning in
/// Acrobat). Dates use the same `EmitOptions::source_date_epoch` the
/// Info dict consumes, so the whole metadata surface is byte-stable
/// across runs.
fn write_xmp_metadata(pdf: &mut Pdf, refs: &PageRefs, options: &EmitOptions) {
    let xmp = super::xmp::build_xmp(options);
    pdf.metadata(refs.metadata, xmp.as_bytes());
}

/// Emit the `DestOutputProfile` ICC stream the Output Intent points at.
///
/// Flate-compressed via [`super::deflate::encode`]. `/N` is `3` for sRGB
/// and `4` for the CMYK profiles: PDF readers cross-check this against
/// the profile header and reject the document if they disagree.
fn write_dest_output_profile(pdf: &mut Pdf, refs: &PageRefs, output_intent: OutputIntent) {
    // Read the compressed bytes from the OnceLock cache. The first call
    // per process for each profile pays the `deflate::encode` cost
    // (notably FOGRA39, ~5 ms for 1 MiB of ICC data); every later call
    // is a `&[u8]` reference, no allocation, no work.
    let (compressed, n_components): (&[u8], i32) = match output_intent {
        OutputIntent::Srgb => (
            SRGB_ICC_COMPRESSED
                .get_or_init(|| deflate::encode(otisk_color::IccProfile::srgb().bytes()))
                .as_slice(),
            3,
        ),
        OutputIntent::Fogra39 => (
            FOGRA39_ICC_COMPRESSED
                .get_or_init(|| deflate::encode(otisk_color::IccProfile::fogra39().bytes()))
                .as_slice(),
            4,
        ),
        OutputIntent::SwopV2 => (
            SWOP_V2_ICC_COMPRESSED
                .get_or_init(|| deflate::encode(otisk_color::IccProfile::swop_v2().bytes()))
                .as_slice(),
            4,
        ),
    };
    let mut icc = pdf.icc_profile(refs.icc_stream, compressed);
    icc.n(n_components);
    match n_components {
        3 => {
            icc.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        }
        4 => {
            icc.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        }
        _ => {}
    }
    icc.filter(Filter::FlateDecode);
}

// Issue 105 — `build_xmp` + `xmp_iso_timestamp` + `epoch_to_ymdhms` +
// `xml_escape` moved to [`super::xmp`]. The XMP packet's audit against
// ISO 15930-7:2010 §6.2.4 (`pdfx:GTS_PDFXConformance` removed,
// `xmpMM:DocumentID` / `xmpMM:InstanceID` added as deterministic
// content-derived UUIDs) lives there.

/// Issue 282 — write the indirect Separation colour-space object
/// (`/All_registration`) used by every page that declares `marks:
/// registration`. Form per PDF 32000-1:2008 §8.6.6.4 (Separation
/// Colour Spaces):
///
///   `[/Separation /All /DeviceCMYK <tint-fn>]`
///
/// The pre-Issue-282 form was `[/DeviceN [/All] /DeviceCMYK <fn>
/// <attrs>]` (Issue 105 added the `/Colorants` attrs sub-dict for
/// PDF/A-4 §6.2.4.4 testNumber 1). PDF 32000-1:2008 §8.6.6.5
/// explicitly forbids the special colorant name `/All` from
/// appearing in the names array of a DeviceN colour space:
///
///   > The special colorant name `All` shall not appear in the names
///   > array of a DeviceN colour space.
///
/// `/All` is reserved for the Separation family (§8.6.6.4), where it
/// means "paint every available colorant on the output device at the
/// supplied tint" — the canonical registration-mark colour. Acrobat
/// 2025 enforces §8.6.6.5 strictly: a DeviceN `[/All]` colour space
/// trips an "Invalid color space" dialog and the page fails to
/// render. veraPDF + pdftotext + `qpdf --check` do not enforce this
/// rule, which is why the Issue-105 DeviceN form passed every gate
/// the engine had until Acrobat opened `examples/brand-brochure/
/// output.pdf` during the examples-gallery audit.
///
/// Switching to the Separation form removes the `/Colorants` attrs
/// dict entirely (Separation has no equivalent attribute — the
/// alternate-space + tint-transform pair fully specifies the
/// colorant) so PDF/A-4 §6.2.4.4 testNumber 1 no longer applies
/// (the rule is specific to DeviceN). Visual rendering is
/// identical — every conformant viewer resolves `/Separation /All`
/// to full coverage on every plate via the `/DeviceCMYK` alternate
/// at tint=1.
///
/// The tint function is the same `<c0=[0,0,0,0], c1=[1,1,1,1], n=1>`
/// exponential — at t=0 no ink on any plate, at t=1 full ink on
/// every plate.
///
/// Issue 451 — the alternate space follows the document's
/// [`OutputIntent`]. Under a non-CMYK intent the array becomes
/// `[/Separation /All /DeviceRGB <c0=[1,1,1], c1=[0,0,0], n=1>]`: the
/// same ramp from paper-white at t=0 to full coverage at t=1, expressed
/// in the device space the OutputIntent actually backs. A `/DeviceCMYK`
/// alternate under an sRGB intent is an unbacked DeviceCMYK usage —
/// ISO 19005-2 §6.2.4.3 testNumber 3 and ISO 15930-7 §6.2.4 both reject
/// it, and veraPDF reports it at `…/colorSpace[0]/alternate[0]`.
///
/// Determinism: every field is written in fixed order (no hash-
/// iteration, no system time), so the indirect object's bytes are
/// stable across runs and platforms (WASM-parity invariant).
fn write_registration_devicen_cs(pdf: &mut Pdf, devicen_ref: Ref, output_intent: OutputIntent) {
    let obj = pdf.indirect(devicen_ref);
    let mut arr = obj.array();
    // Element 0 — colour-space-family name.
    arr.item(Name(b"Separation"));
    // Element 1 — colorant name. `/All` is the PDF 32000-1 §8.6.6.4
    // special name that means "every available colorant on the output
    // device" — the standard idiom for registration marks.
    arr.item(Name(b"All"));
    if output_intent.is_cmyk() {
        // Element 2 — alternate device colour space (CMYK). PDF readers
        // that don't resolve `/All` natively fall back to painting the
        // tint-transformed CMYK quad on the four process plates.
        arr.item(Name(b"DeviceCMYK"));
        // Element 3 — tint transform exponential function:
        //   f(t) = c0 + (c1 - c0) * t^n, with c0=[0 0 0 0], c1=[1 1 1 1],
        //   n=1 — a straight ramp from "no ink on any plate" at t=0 to
        //   "full ink on every plate" at t=1.
        let tf_obj = arr.push();
        let mut tf = tf_obj.start::<pdf_writer::writers::ExponentialFunction>();
        tf.domain([0.0, 1.0]);
        tf.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        tf.c0([0.0_f32, 0.0, 0.0, 0.0]);
        tf.c1([1.0_f32, 1.0, 1.0, 1.0]);
        tf.n(1.0);
        tf.finish();
    } else {
        // Issue 451 — non-CMYK intent. `/DeviceRGB` is the alternate the
        // document's OutputIntent backs; the ramp runs from paper white
        // to black, which is what "full coverage on every plate" looks
        // like once composited into an RGB space.
        arr.item(Name(b"DeviceRGB"));
        let tf_obj = arr.push();
        let mut tf = tf_obj.start::<pdf_writer::writers::ExponentialFunction>();
        tf.domain([0.0, 1.0]);
        tf.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        tf.c0([1.0_f32, 1.0, 1.0]);
        tf.c1(separation_alternate_c1([1.0, 1.0, 1.0, 1.0]));
        tf.n(1.0);
        tf.finish();
    }
    arr.finish();
}

/// Issue 451 — the `C1` end point of a `/Separation` tint transform
/// whose alternate space is `/DeviceRGB`.
///
/// `fallback_cmyk` is the ink's full-coverage CMYK quadruple — the value
/// the `/DeviceCMYK`-alternate form writes verbatim as `C1`. Under a
/// non-CMYK OutputIntent the engine has no CMYK space to hand it to, so
/// it goes through the same unmanaged `(1-c)·(1-k)` inversion every
/// other `device-cmyk(…)`-under-sRGB path uses
/// ([`otisk_color::naive_cmyk_to_rgb_pdf`]) — one shared owner for the
/// arithmetic, so a spot ink's alternate and a `device-cmyk(…)` fill of
/// the same quadruple land on the same colour up to the EMIT tier's
/// 0.001 quantisation (the fill operators in `crate::pdf::content` clamp
/// but do not round; the tint-transform end point does, which keeps the
/// colour-space array's numerals short and platform-stable).
///
/// The matching `C0` is `[1 1 1]` (paper white = tint 0), the RGB
/// spelling of the CMYK arm's `[0 0 0 0]`.
///
/// Conversion quality is DEVIATIONS Issue 73's problem, not this
/// helper's; Issue 451 only decides *which* device space is declared.
fn separation_alternate_c1(fallback_cmyk: [f32; 4]) -> [f32; 3] {
    let [c, m, y, k] = fallback_cmyk;
    let (r, g, b) = otisk_color::naive_cmyk_to_rgb_pdf(c, m, y, k);
    [r, g, b]
}

/// Issue 41 — emit every blurred box-shadow image XObject + its alpha
/// `/SMask` companion. Walks every page's image list in order; the
/// allocated refs in [`PageRefs::shadow_images_per_page`] line up by
/// `(page_idx, j)` with `shadow_images_per_page[page_idx][j]`.
///
/// Each image is `width × height` pixels, `/BitsPerComponent 8`,
/// flate-compressed. The accompanying SMask has the same dimensions
/// and `/ColorSpace /DeviceGray` for an alpha-only stream. The PDF
/// reader composites the colour plane with the SMask's alpha at draw
/// time — this is how the Gaussian-blurred shadow gets its soft edge
/// into the document.
///
/// Issue 120 — `/ColorSpace` is `/DeviceRGB` by default (3-channel
/// bitmap) but switches to `/DeviceCMYK` (4-channel bitmap) when the
/// rasteriser tagged the image as CMYK because the shadow's resolved
/// `Color` is CMYK AND the document's output intent is CMYK. The
/// switch is driven by [`EncodedShadowImage::color_space`]; the
/// pre-Issue-120 sRGB path is byte-identical (every existing fixture
/// reaches this site with `ShadowColorSpace::DeviceRgb`).
fn write_all_shadow_images(
    pdf: &mut Pdf,
    refs: &PageRefs,
    shadow_images_per_page: &[Vec<EncodedShadowImage>],
) {
    for (page_idx, page_imgs) in shadow_images_per_page.iter().enumerate() {
        let Some(page_refs) = refs.shadow_images_per_page.get(page_idx) else {
            continue;
        };
        for (img, ir) in page_imgs.iter().zip(page_refs.iter()) {
            // Colour-plane image XObject. References its SMask via the
            // `/SMask` field so PDF readers know to composite alpha at
            // draw time.
            {
                let mut image = pdf.image_xobject(ir.image, &img.image_bytes);
                image.filter(Filter::FlateDecode);
                image.width(i32::try_from(img.width).unwrap_or(i32::MAX));
                image.height(i32::try_from(img.height).unwrap_or(i32::MAX));
                match img.color_space {
                    ShadowColorSpace::DeviceRgb => {
                        image.color_space().device_rgb();
                    }
                    ShadowColorSpace::DeviceCmyk => {
                        // Issue 120 — `/DeviceCMYK` tags the 4-channel
                        // bitmap. The document's output-intent CMYK
                        // profile applies; PDF readers honour it
                        // without any per-image ICC lookup.
                        image.color_space().device_cmyk();
                    }
                }
                image.bits_per_component(8);
                image.s_mask(ir.smask);
            }
            // Alpha-only soft mask. Single component (gray), 8 bits.
            {
                let mut s_mask = pdf.image_xobject(ir.smask, &img.smask_bytes);
                s_mask.filter(Filter::FlateDecode);
                s_mask.width(i32::try_from(img.width).unwrap_or(i32::MAX));
                s_mask.height(i32::try_from(img.height).unwrap_or(i32::MAX));
                s_mask.color_space().device_gray();
                s_mask.bits_per_component(8);
            }
        }
    }
}

/// Issue 42 — write every document-wide embedded image XObject.
///
/// Each [`DocumentImage`] becomes one PDF object:
///
/// * **JPEG passthrough** — the raw JPEG bytes are streamed verbatim
///   with `/Filter /DCTDecode`. The PDF reader does the actual decode
///   at draw time. We extract the intrinsic width / height from the
///   JPEG SOF marker (done at decode time) and emit them as `/Width`
///   / `/Height`. PDF's DCT-decoded images default to `/ColorSpace
///   /DeviceRGB` and `/BitsPerComponent 8` — both match the YCbCr-
///   to-RGB conversion every JPEG conformant reader performs.
/// * **PNG (RGB or RGBA)** — the decoded RGB plane is emitted as a
///   `/Filter /FlateDecode` stream with `/ColorSpace /DeviceRGB` and
///   `/BitsPerComponent 8`. Translucent PNGs also emit a sibling
///   `/SMask` stream (alpha-only `/DeviceGray`) referenced from the
///   parent's `/SMask` field — the same pattern as the blurred-shadow
///   path.
/// * **PNG (paletted, Issue 360)** — the packed index plane streams
///   with `/ColorSpace [/Indexed <base> <hival> <palette>]` at the
///   source `/BitsPerComponent` (1/2/4/8); `<base>` is the pooled
///   `/ICCBased` profile (embedded `iCCP` or bundled sRGB).
/// * **PNG (1/2/4-bit gray, Issue 360)** — the packed gray plane
///   streams as `/DeviceGray` at the source `/BitsPerComponent`.
///
/// SVG and placed-PDF carriers are spliced in as Form XObjects; both
/// take `output_intent` so the colour spaces they write are ones the
/// intent backs, and the SVG splice also reads the spot registry and the
/// shared-font table from `resources`.
fn write_all_embedded_images(
    pdf: &mut Pdf,
    refs: &PageRefs,
    resources: &EmitResources<'_>,
    output_intent: OutputIntent,
    svg_tail_alloc: &mut super::refs::Allocator,
) {
    let EmitResources {
        images, icc_pool, ..
    } = *resources;
    for (idx, img) in images.iter().enumerate() {
        let image_ref = refs.embedded_images[idx];
        // Issue 79 + Issue 103 — look up the per-image ICC profile
        // ref + the matching pool entry's `/N` so the colour-space
        // writer can pick between `/ICCBased` (≥ Issue 79; with
        // **embedded source profile** when present per Issue 103)
        // and the pre-Issue-79 `/DeviceRGB` / `/DeviceGray` fallback.
        // When the pool is empty (older call paths) every image stays
        // on the device colour space, which keeps the pre-Issue-79
        // byte output verbatim.
        //
        // Issue 103 closes the loop on wide-gamut preservation —
        // Display-P3 / Adobe-RGB / Photoshop-CMYK profiles parsed
        // by `image::icc_detect::sniff_{png,jpeg}` flow into the
        // pool verbatim (see `box_tree::build::assign_icc_pool_slot`)
        // and reach this site as a `Some((ref, n))` with `n` matching
        // the embedded profile's `/N`. The PDF reader honours the
        // embedded transform independently of the document's
        // OutputIntent; veraPDF accepts the mixed-profile result.
        let icc_for_image: Option<(pdf_writer::Ref, i32)> =
            icc_pool.get(img.icc_pool_idx).and_then(|entry| {
                refs.image_icc_profiles
                    .get(img.icc_pool_idx)
                    .map(|r| (*r, entry.n_components))
            });
        // Issue 224 — `image-rendering` lowers to a `/Interpolate`
        // boolean on the XObject dict. We only write the entry when
        // the author asked for something other than the initial value
        // (`auto`); for `auto` the PDF reader's default applies, which
        // keeps the byte output identical for every pre-Issue-224
        // fixture (wasm_parity gate stays at 9/9 byte-identical).
        use otisk_style::css::property::ImageRenderingValue;
        let interpolate_override: Option<bool> = match img.image_rendering {
            ImageRenderingValue::Auto => None,
            ImageRenderingValue::Smooth | ImageRenderingValue::HighQuality => Some(true),
            ImageRenderingValue::CrispEdges | ImageRenderingValue::Pixelated => Some(false),
        };
        match &img.decoded {
            DecodedImage::Jpeg {
                bytes,
                width,
                height,
                // Issue 367 — orientation drives the placement CTM
                // (folded in at page-assembly time), NOT the XObject
                // descriptor. The XObject always declares the *stored*
                // sample dimensions so the DCTDecode passthrough stays
                // byte-for-byte faithful to the source raster.
                orientation: _,
            } => {
                let mut x = pdf.image_xobject(image_ref.image, bytes);
                x.filter(Filter::DctDecode);
                x.width(i32::try_from(*width).unwrap_or(i32::MAX));
                x.height(i32::try_from(*height).unwrap_or(i32::MAX));
                let cmyk = otisk_jpeg::cmyk_samples(bytes);
                match icc_for_image {
                    // The samples stay in the source's own colour space
                    // (YCbCr decoded to RGB, gray, or YCCK decoded to
                    // CMYK). For CMYK the pooled profile always has four
                    // components.
                    Some((icc_ref, _)) => {
                        x.color_space().icc_based(icc_ref);
                    }
                    None if cmyk.is_some() => {
                        x.color_space().device_cmyk();
                    }
                    None => {
                        x.color_space().device_rgb();
                    }
                }
                // The DCT filter hands over inverted ink values as they
                // are stored (ISO 32000-1 §7.4.8), so `/Decode` has to
                // turn them back. The stream itself stays as it was.
                if cmyk == Some(otisk_jpeg::CmykSamples::Inverted) {
                    x.decode([1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
                }
                x.bits_per_component(8);
                if let Some(b) = interpolate_override {
                    x.interpolate(b);
                }
            }
            DecodedImage::RgbDeviceRgb {
                width,
                height,
                rgb_bytes,
                smask_bytes,
            } => {
                {
                    let mut x = pdf.image_xobject(image_ref.image, rgb_bytes);
                    x.filter(Filter::FlateDecode);
                    x.width(i32::try_from(*width).unwrap_or(i32::MAX));
                    x.height(i32::try_from(*height).unwrap_or(i32::MAX));
                    // The PNG decode path always produces 3-channel
                    // pixels, so only an `/N 3` ICC profile is valid
                    // here. Pool entries with `/N != 3` (Gray or CMYK
                    // — defensive guard for malformed bundles) drop
                    // through to the legacy `/DeviceRGB` tagging.
                    match icc_for_image {
                        Some((icc_ref, 3)) => {
                            x.color_space().icc_based(icc_ref);
                        }
                        _ => {
                            x.color_space().device_rgb();
                        }
                    }
                    x.bits_per_component(8);
                    if let Some(smask_ref) = image_ref.smask {
                        x.s_mask(smask_ref);
                    }
                    if let Some(b) = interpolate_override {
                        x.interpolate(b);
                    }
                }
                if let (Some(smask_bytes), Some(smask_ref)) = (smask_bytes, image_ref.smask) {
                    let mut s = pdf.image_xobject(smask_ref, smask_bytes);
                    s.filter(Filter::FlateDecode);
                    s.width(i32::try_from(*width).unwrap_or(i32::MAX));
                    s.height(i32::try_from(*height).unwrap_or(i32::MAX));
                    // SMask is always single-channel alpha — stays
                    // on /DeviceGray regardless of the parent's ICC
                    // tagging. The alpha plane is colour-data-free
                    // by construction.
                    s.color_space().device_gray();
                    s.bits_per_component(8);
                }
            }
            DecodedImage::Indexed {
                width,
                height,
                bits_per_component,
                palette,
                index_bytes,
            } => {
                // Issue 360 — paletted PNG embedded as /Indexed: the
                // stream body is the source's packed index plane
                // (1/2/4/8 bits per pixel, rows byte-aligned — the
                // PNG scanline layout matches the PDF image-XObject
                // row contract exactly) and the PLTE palette becomes
                // the lookup string. An 8-bit paletted logo therefore
                // costs 1 byte/pixel pre-flate instead of the 3 the
                // pre-360 RGB expansion paid.
                let mut x = pdf.image_xobject(image_ref.image, index_bytes);
                x.filter(Filter::FlateDecode);
                x.width(i32::try_from(*width).unwrap_or(i32::MAX));
                x.height(i32::try_from(*height).unwrap_or(i32::MAX));
                // hival = number of palette entries − 1 (PDF 32000-1
                // §8.6.6.3; ≤ 255 by the decoder's 768-byte PLTE cap).
                let hival = i32::try_from(palette.len() / 3).unwrap_or(256) - 1;
                match icc_for_image {
                    Some((icc_ref, 3)) => {
                        // `[/Indexed [/ICCBased <ref>] hival (palette)]`
                        // — the base is the pooled profile: the
                        // embedded source iCCP when present (the
                        // issue's "ICC-based base" case), else the
                        // bundled sRGB fallback — the same tagging the
                        // expanded path gives its RGB plane. pdf-writer's
                        // `ColorSpace::indexed` helper only takes a
                        // Name base, so the array is written manually.
                        let mut cs = x.insert(Name(b"ColorSpace")).array();
                        cs.item(Name(b"Indexed"));
                        {
                            let mut base = cs.push().array();
                            base.item(Name(b"ICCBased"));
                            base.item(icc_ref);
                        }
                        cs.item(hival);
                        cs.item(Str(palette));
                        cs.finish();
                    }
                    _ => {
                        // Defensive mirror of the RgbDeviceRgb arm's
                        // `/N != 3` guard: fall back to a /DeviceRGB
                        // base rather than mis-tag the palette.
                        x.color_space().indexed(Name(b"DeviceRGB"), hival, palette);
                    }
                }
                x.bits_per_component(i32::from(*bits_per_component));
                if let Some(b) = interpolate_override {
                    x.interpolate(b);
                }
            }
            DecodedImage::LowBitGray {
                width,
                height,
                bits_per_component,
                gray_bytes,
            } => {
                // Issue 360 — 1/2/4-bit grayscale embedded at source
                // depth: a 1-bit scan stays 1 bit/pixel instead of
                // the 24 bpp the RGB expansion paid. /DeviceGray is
                // the only truthful tag available — the ICC pool's
                // gray fallback is the 3-component sRGB profile
                // (no bundled sGray; see `assign_icc_pool_slot`'s
                // documented deviation), which cannot tag a
                // single-component image — mirroring the SMask
                // streams' /DeviceGray precedent.
                let _ = icc_for_image;
                let mut x = pdf.image_xobject(image_ref.image, gray_bytes);
                x.filter(Filter::FlateDecode);
                x.width(i32::try_from(*width).unwrap_or(i32::MAX));
                x.height(i32::try_from(*height).unwrap_or(i32::MAX));
                x.color_space().device_gray();
                x.bits_per_component(i32::from(*bits_per_component));
                if let Some(b) = interpolate_override {
                    x.interpolate(b);
                }
            }
            DecodedImage::Svg(doc) => {
                // Issue 253 (Phase 8) — splice the SVG into the PDF as
                // a Form XObject via [`svg2pdf::to_chunk`]. The
                // engine-pre-allocated `image_ref.image` becomes the
                // chunk's renumbered root (the Form XObject the
                // page's `/Resources /XObject /IM<idx>` already
                // points at). The chunk's internal refs (resources,
                // fonts, gradients, raster fallbacks for un-
                // vectorisable constructs) are renumbered into fresh
                // bumps off `svg_tail_alloc` so they land strictly
                // past every other engine-allocated Ref.
                //
                // svg2pdf sets the Form XObject's internal `/Matrix`
                // to `[1/w 0 0 1/h 0 0]`, so the external user-space
                // size is `(1, 1)` — identical to the unit-sized
                // Image XObject convention `emit_image` already
                // assumes. The content-stream `cm` matrix
                // `[w 0 0 h x y]` therefore renders SVGs at the
                // requested rectangle without any per-carrier
                // emit-path divergence.
                //
                // `icc_for_image` / `interpolate_override` are
                // raster-only knobs; SVG carriers ignore them. A CMYK
                // JPEG inside the SVG finds its own pool entry. The
                // svg2pdf chunk embeds its own sRGB profile via
                // `write_global_objects`; the engine's outer
                // OutputIntent declaration covers PDF/X-4 conformance
                // for the document's overall colour-management
                // surface.
                let _ = icc_for_image;
                let _ = interpolate_override;
                if let Err(e) = crate::svg_emit::emit::emit_svg_with_profiles(
                    doc,
                    image_ref.image,
                    svg_tail_alloc,
                    pdf,
                    output_intent,
                    resources,
                    &refs.image_icc_profiles,
                ) {
                    // Hot-path emit failure — the SVG was already
                    // successfully decoded by [`otisk_svg::decode`]
                    // upstream, so reaching this arm is a regression
                    // in svg2pdf (or an out-of-memory at allocation
                    // time). Surface to stderr; the engine cannot
                    // recover the slot at this point (the Ref was
                    // pre-allocated). A future Issue 253 follow-up
                    // could promote this to an engine-level
                    // `RenderError` if needed.
                    eprintln!("otisk Issue 253: svg2pdf::to_chunk failed for image {idx}: {e}",);
                }
            }
            DecodedImage::Pdf(carrier) => {
                // GH #79 — splice the source page in as a Form XObject:
                // its content stream copied, its resource graph copied
                // transitively, every copied object renumbered off the
                // same tail allocator the SVG splice bumps.
                //
                // Resource *names* need no rewriting. A Form XObject
                // carries its own `/Resources` (ISO 32000-1 §8.10.2) and
                // names resolve in the dictionary of the stream being
                // executed, so the placed page's `/F1` and ours are in
                // different namespaces by construction. Only object
                // NUMBERS collide, and those are renumbered.
                //
                // `otisk_pdfsrc::PlacedPage::matrix` normalises the
                // chosen page box onto the unit square, so — exactly as
                // for the SVG carrier — the external size is (1, 1) and
                // `emit_image`'s `q [w 0 0 h x y] cm /IM<n> Do Q` places
                // it with no per-carrier divergence.
                //
                // `icc_for_image` / `interpolate_override` are raster-only
                // knobs; a placed page brings its own colour spaces.
                let _ = icc_for_image;
                let _ = interpolate_override;
                crate::pdfimg_emit::emit_pdf_form_xobject(
                    &carrier.placed,
                    image_ref.image,
                    svg_tail_alloc,
                    pdf,
                    output_intent,
                );
            }
        }
    }
}

/// Issue 79 — emit one `/Filter /FlateDecode` ICC profile stream per
/// unique entry in [`otisk_box_tree::tree::BoxArena::icc_pool`].
///
/// Each stream's dict declares:
/// * `/N` — component count (1, 3, or 4) the image XObject's
///   `/ICCBased` array references.
/// * `/Range` — `[0 1]^N` (the PDF default; we emit it for clarity
///   on the 4-component CMYK case where some preflight tools warn
///   when it's absent).
/// * `/Filter /FlateDecode` — the profile bytes are flate-compressed
///   to keep the PDF small (the bundled FOGRA39 profile is ~1 MB
///   raw).
///
/// Pool dedup means the same source bytes always yield one stream;
/// multiple images sharing the bundled-sRGB fallback reference the
/// same indirect object.
fn write_all_image_icc_profiles(
    pdf: &mut Pdf,
    refs: &PageRefs,
    icc_pool: &[otisk_box_tree::tree::IccPoolEntry],
) {
    for (entry, &ref_id) in icc_pool.iter().zip(refs.image_icc_profiles.iter()) {
        let compressed = deflate::encode(&entry.bytes);
        let mut s = pdf.icc_profile(ref_id, &compressed);
        s.n(entry.n_components);
        match entry.n_components {
            1 => {
                s.range([0.0, 1.0]);
            }
            3 => {
                s.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
            }
            4 => {
                s.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
            }
            _ => {}
        }
        s.filter(Filter::FlateDecode);
    }
}

/// Embed every face in `fonts` as a subsetted Type0 composite font —
/// `/CIDFontType2` + `/FontFile2` for TrueType (`glyf`) faces,
/// `/CIDFontType0` + `/FontFile3` for CFF-outline (`.otf`) faces
/// (Issue 348).
fn write_all_fonts(
    pdf: &mut Pdf,
    refs: &PageRefs,
    fonts: &[Arc<FontFace>],
    subsets: &[SubsetResult],
    codepoints: &[BTreeMap<u16, Vec<u32>>],
) {
    // Empty fallback so a font without a recorded codepoint map (a test
    // path, or a face that never produced a glyph with a known
    // codepoint) still gets a structurally valid — if U+FFFD-filled —
    // ToUnicode CMap.
    let empty: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for (idx, ((face, sub), fr)) in fonts
        .iter()
        .zip(subsets.iter())
        .zip(refs.fonts.iter())
        .enumerate()
    {
        let cp = codepoints.get(idx).unwrap_or(&empty);
        write_one_font(pdf, fr, face, sub, cp);
    }
}

/// Emit the objects making up one Type0 composite font: `/Type0`, the
/// descendant CID font, `/FontDescriptor`, the font program stream,
/// `/CIDToGIDMap` (TrueType only), `/ToUnicode`, `/CIDSet`. Mirrors
/// spike-pdfx4's `write_font`, stripped of any PDF/X-4 specifics
/// (there were none — the block ports unchanged).
///
/// ## Issue 348 — CFF-outline (`.otf`) branch
///
/// PDF 32000-1 §9.7.4.2 ties the descendant subtype to the embedded
/// font program's outline flavour: TrueType (`glyf`) programs must be
/// `/CIDFontType2` + `/FontFile2`; CFF programs must be
/// `/CIDFontType0` + `/FontFile3`. Pre-348 the emitter wrote the
/// TrueType variant unconditionally — poppler flagged every embedded
/// `.otf` with "Mismatch between font type and embedded font file"
/// and printer preflights reject the combination outright.
///
/// The CFF branch ([`SubsetResult::is_cff`] — `subsetter` 0.2.3 emits
/// the `OTTO` sfnt magic iff it took its CFF path):
///
/// * descendant `/Subtype /CIDFontType0`;
/// * FontDescriptor `/FontFile3` with stream `/Subtype /OpenType` —
///   the full `OTTO` wrapper is embedded (PDF 1.6+, Table 126), NOT a
///   bare-CFF `/CIDFontType0C` extraction, because
///   `subset::inject_layout_tables` splices the original GSUB/GPOS
///   onto the sfnt container and stripping to the bare `CFF ` table
///   would discard that Issue 58/69 work;
/// * no `/Length1` (TrueType-only key) and no `/CIDToGIDMap`
///   (Type2-only key — `refs.cid_to_gid` stays unwritten; pdf-writer
///   emits a free xref entry for the gap). CID → glyph mapping comes
///   from the CFF charset instead: `subsetter` 0.2.3 always converts
///   the CFF to **CID-keyed** (ROS Adobe-Identity-0) and rewrites the
///   charset to the identity mapping over the new dense GID space
///   (its `cff/charset.rs::rewrite_charset` writes one format-2 range
///   `CID 1..nGlyphs-1`), so the Identity-H CID == new GID == charset
///   CID invariant holds and `/W` + ToUnicode (both keyed by new GID)
///   apply unchanged on this branch;
/// * the Type0 `/BaseFont` appends `-Identity-H` per §9.7.6.2 ("should
///   be the concatenation of the CIDFont's BaseFont name, a hyphen,
///   and the CMap name" when the descendant is CIDFontType0) — the
///   descendant `/BaseFont` and descriptor `/FontName` stay the bare
///   Issue 347 `TAG+RealPSName` (the subset.rs `MAX_PS_NAME_LEN`
///   budget already reserves the 11 bytes).
///
/// The TrueType path is byte-identical to pre-Issue-348 output — the
/// branch only activates on `OTTO` subsets.
fn write_one_font(
    pdf: &mut Pdf,
    refs: &FontRefs,
    face: &FontFace,
    sub: &SubsetResult,
    codepoints: &BTreeMap<u16, Vec<u32>>,
) {
    // Issue 347 — `{TAG}+{RealPSName}` per PDF 1.7 §9.6.4 (e.g.
    // `ABCDEF+NotoSans-Regular`). The tag folds the face's byte
    // identity (no cross-face clashes); the PS name is the face's
    // sanitized `name` ID 6, falling back to `EmbeddedFont` only when
    // absent. The same string feeds the Type0 `/BaseFont` (with the
    // `-Identity-H` suffix on the CFF branch, see above), the
    // descendant `/BaseFont`, and the FontDescriptor `/FontName`.
    let base_font = sub.base_font_name();
    let base_font_name = Name(base_font.as_bytes());
    let is_cff = sub.is_cff();

    // 1. Type0 composite font.
    {
        let type0_base = if is_cff {
            format!("{base_font}-Identity-H")
        } else {
            base_font.clone()
        };
        let mut t0 = pdf.type0_font(refs.type0);
        t0.base_font(Name(type0_base.as_bytes()));
        t0.encoding_predefined(Name(b"Identity-H"));
        t0.descendant_font(refs.cid);
        t0.to_unicode(refs.to_unicode);
    }

    // 2. CIDFontType2 (TrueType) / CIDFontType0 (CFF, Issue 348) —
    //    descendant of the Type0.
    {
        let mut cid = pdf.cid_font(refs.cid);
        cid.subtype(if is_cff {
            CidFontType::Type0
        } else {
            CidFontType::Type2
        });
        cid.base_font(base_font_name);
        cid.system_info(SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        });
        cid.font_descriptor(refs.descriptor);
        if !is_cff {
            // `/CIDToGIDMap` is defined for Type2 descendants only
            // (PDF 1.7 Table 117); the CFF branch maps CID → glyph
            // through the (identity) CFF charset instead.
            cid.cid_to_gid_map_stream(refs.cid_to_gid);
        }
        cid.default_width(0.0);
        // Per-glyph widths in PDF font space (1000-unit grid). Walk
        // every retained glyph in remap order.
        //
        // Issue 429 — read each advance from the **embedded subset
        // program itself** (`sub.bytes`), not from the loader's
        // `face.face`. For a variable font the subset is *instanced*
        // (`subset::subset_with_axes` bakes the axis tuple into the
        // emitted `hmtx` via skrifa), while `face.face` is the
        // unvaried default instance — reading the latter made `/W`
        // disagree with the embedded font program (PDF 32000-1
        // §9.7.4.3: drifting selection rectangles, wrong extraction
        // geometry, Acrobat width-consistency preflight warnings).
        // Parsing the subset's own `hmtx` matches the embedded
        // program *by construction* — unlike re-evaluating HVAR on a
        // `set_variation`'d clone of the original face, which can
        // round differently from skrifa's instancer (and silently
        // falls back to default advances when the face has no HVAR
        // table at all, where skrifa computes varied advances from
        // `gvar` phantom points).
        //
        // Non-variable path: `subsetter` copies the retained glyphs'
        // advances verbatim into the subset `hmtx`, so the values —
        // and therefore the `/W` bytes — are identical to the
        // pre-429 default-instance read (the wasm-parity SHA-256
        // corpus keys off this). The subset face is indexed by NEW
        // gid (dense 0..n in remap order); units-per-em is invariant
        // under instancing and subsetting, so the original face's
        // value is the same scale either way.
        let sub_face = ttf_parser::Face::parse(&sub.bytes, 0).ok();
        let upem = f32::from(face.face.units_per_em());
        let mut widths = cid.widths();
        // `remapped_gids()` yields original GIDs in new-GID order
        // (0, 1, 2, …), so the enumerate index *is* the new GID.
        for (new_gid, orig_gid) in sub.remapper.remapped_gids().enumerate() {
            let new_gid_u16 = u16::try_from(new_gid).unwrap_or(u16::MAX);
            let adv = sub_face
                .as_ref()
                .and_then(|f| f.glyph_hor_advance(ttf_parser::GlyphId(new_gid_u16)))
                // Defensive: if the subset bytes ever fail to parse
                // (unreachable — they were just produced by
                // `subsetter` and feed the `/FontFile2|3` stream
                // below), fall back to the legacy default-instance
                // read rather than emitting a zero width.
                .or_else(|| face.face.glyph_hor_advance(ttf_parser::GlyphId(orig_gid)))
                .map_or(0.0, f32::from);
            let scaled = adv * 1000.0 / upem;
            widths.consecutive(new_gid_u16, [scaled]);
        }
        widths.finish();
    }

    // 3. FontDescriptor.
    //
    // Issue 429 note — ascent/descent/bbox/cap-height below still read
    // the loader's default-instance face. For an instanced variable
    // font these *can* drift from the varied instance (MVAR `hasc`/
    // `hdsc` deltas; recomputed outline bbox), but unlike `/W` they
    // are advisory metrics — no reader derives glyph geometry from
    // them — and fixing them is NOT free on the subset-hmtx route
    // taken for `/W` (`subsetter` copies `hhea`/`head` verbatim from
    // the default instance, so the subset face carries the same
    // values; an MVAR fix needs the axis tuple threaded here plus a
    // `set_variation`'d clone). Deliberately out of scope for 429.
    {
        let mut fd = pdf.font_descriptor(refs.descriptor);
        fd.name(base_font_name);
        fd.flags(FontFlags::SYMBOLIC);
        let upem = face.face.units_per_em();
        let bbox = face.face.global_bounding_box();
        fd.bbox(Rect::new(
            scale_units(bbox.x_min, upem),
            scale_units(bbox.y_min, upem),
            scale_units(bbox.x_max, upem),
            scale_units(bbox.y_max, upem),
        ));
        fd.italic_angle(face.face.italic_angle());
        fd.ascent(scale_units(face.face.ascender(), upem));
        fd.descent(scale_units(face.face.descender(), upem));
        fd.cap_height(scale_units(face.face.ascender(), upem));
        // Required for embedded CID fonts (both Type0 and Type2
        // descendants); a fixed estimate, same as the spike.
        fd.stem_v(80.0);
        if is_cff {
            // Issue 348 — CFF programs ride `/FontFile3`; `/FontFile2`
            // is defined for TrueType programs only (PDF 1.7 §9.9
            // Table 126).
            fd.font_file3(refs.font_file);
        } else {
            fd.font_file2(refs.font_file);
        }
        fd.cid_set(refs.cid_set);
    }

    // 4. Font program stream — subsetted bytes, flate-compressed.
    //    TrueType → `/FontFile2` with `/Length1` (decoded length, a
    //    TrueType-only requirement); CFF → `/FontFile3` with
    //    `/Subtype /OpenType` (the `OTTO` wrapper keeps the spliced
    //    GSUB/GPOS tables; no `/Length1` — Table 126 defines it for
    //    FontFile/FontFile2 flavours only).
    {
        let compressed = deflate::encode(&sub.bytes);
        let mut s = pdf.stream(refs.font_file, &compressed);
        s.filter(Filter::FlateDecode);
        if is_cff {
            s.pair(Name(b"Subtype"), Name(b"OpenType"));
        } else {
            let original_len = i32::try_from(sub.bytes.len()).unwrap_or(i32::MAX);
            s.pair(Name(b"Length1"), original_len);
        }
    }

    // 5. CIDToGIDMap — identity. We remap glyphs ourselves; the CID
    // stream uses the new GIDs directly. TrueType branch only: the
    // key is /CIDFontType2-specific, and the CFF branch's descendant
    // resolves CID → glyph via the identity charset inside the CFF
    // itself (see the function doc). `refs.cid_to_gid` stays
    // unwritten there — pdf-writer marks the gap as a free xref
    // entry, which the objstm post-pass simply omits from its
    // /Index ranges.
    if !is_cff {
        let num_retained = sub.remapper.num_gids();
        let mut map_bytes: Vec<u8> = Vec::with_capacity(usize::from(num_retained) * 2);
        for cid in 0..num_retained {
            map_bytes.push((cid >> 8) as u8);
            map_bytes.push((cid & 0xff) as u8);
        }
        let compressed = deflate::encode(&map_bytes);
        pdf.stream(refs.cid_to_gid, &compressed)
            .filter(Filter::FlateDecode);
    }

    // 6. ToUnicode CMap. `codepoints` maps original GIDs → source
    // codepoints (gathered by `pdf::content::collect_used_glyphs` from
    // the shaper's `info.cluster` annotations). We translate to
    // (new GID → codepoint) using the subsetter's remapper and emit
    // a real bfchar table — `pdftotext` and any other ToUnicode-driven
    // extractor now recovers the actual text instead of U+FFFD
    // placeholders.
    {
        let cmap = build_to_unicode_cmap(sub, codepoints);
        let compressed = deflate::encode(cmap.as_bytes());
        pdf.stream(refs.to_unicode, &compressed)
            .filter(Filter::FlateDecode);
    }

    // 7. CIDSet — bitfield marking which CIDs are present in the
    // subset. Required by PDF/A-1, common preflight tools key on it,
    // and cheap to emit.
    {
        let num_retained = sub.remapper.num_gids();
        let max_gid = num_retained.saturating_sub(1);
        let n_bytes = usize::from(max_gid) / 8 + 1;
        let mut bits = vec![0u8; n_bytes];
        for cid in 0..num_retained {
            let byte = usize::from(cid) / 8;
            let bit = 7 - (usize::from(cid) % 8);
            bits[byte] |= 1 << bit;
        }
        let compressed = deflate::encode(&bits);
        pdf.stream(refs.cid_set, &compressed)
            .filter(Filter::FlateDecode);
    }
}

/// Real ToUnicode CMap covering the subset.
///
/// For each retained new GID we look up the original GID via
/// `remapper.remapped_gids()` (the iterator yields old GIDs in new-GID
/// order), then look that up in `codepoints` to find the source
/// character **sequence** recorded at shape time. GIDs without a
/// recorded sequence fall back to U+FFFD so the table is still
/// structurally valid; Phase 1's mostly-ASCII content fills every
/// entry in practice.
///
/// The CMap uses PDF 1.7's `bfchar` form — one line per retained GID
/// mapping the 2-byte CID to one or more UTF-16BE code units. We emit
/// surrogate pairs for codepoints outside the BMP so future emoji or
/// CJK extension content extracts correctly without changing the
/// emitter.
///
/// Issue 281 — a glyph whose source sequence has more than one
/// codepoint (an OpenType ligature like `fl`, `fi`, `ffi`, `ffl`,
/// or any Arabic ligature) emits the concatenated UTF-16BE units in
/// the same `<>` value, per PDF 32000-1 §9.10.3:
///
/// > Each `<srccode>` may be mapped to either a single `<dst>` value
/// > or to an array `[<dst1> <dst2> ...]`. The array form indicates
/// > that the source character represents a sequence of Unicode
/// > characters.
///
/// We use the concatenated single-string form (legal per the spec
/// when the destination is a string of multiple UTF-16BE units —
/// every byte in the angle-bracket-delimited hex string is treated
/// as part of one UTF-16BE byte sequence). The array form
/// `[<0066> <006C>]` is also legal; this form is more compact and
/// is what `pdftotext` / Acrobat / Chrome all consume identically.
///
/// Issue 330 — the synthesized line-end break hyphen deliberately
/// stays mapped to U+002D here. The same GID serves genuine
/// author-typed hyphens, so a ToUnicode-level soft-hyphen remap is
/// impossible (one GID → one bfchar entry). The break hyphen's
/// soft-hyphen identity is instead carried by a per-glyph
/// `/Span << /ActualText <FEFF00AD> >>` marked-content span in the
/// content stream (see `content::emit_glyph_run`), which extractors
/// give precedence over this CMap for the wrapped glyph.
///
/// Issue 346 — the Adobe CMap spec (referenced by PDF 32000-1
/// §9.10.3) caps each `beginbfchar`/`beginbfrange` operator block at
/// 100 entries, so the entries are emitted in chunks of at most 100
/// per block ([`BFCHAR_BLOCK_MAX`]). Entry order stays deterministic
/// (ascending new GID — `remapped_gids()` yields old GIDs in new-GID
/// order), so chunking changes only where the block delimiters fall,
/// never which `<src> <dst>` pairs appear or in what sequence.
fn build_to_unicode_cmap(sub: &SubsetResult, codepoints: &BTreeMap<u16, Vec<u32>>) -> String {
    /// Maximum entries per `beginbfchar` block, per the Adobe CMap
    /// spec ("not more than 100 entries may appear in a single
    /// `begin...char` / `begin...range` block").
    const BFCHAR_BLOCK_MAX: usize = 100;
    let mut s = String::new();
    s.push_str("/CIDInit /ProcSet findresource begin\n");
    s.push_str("12 dict begin\nbegincmap\n");
    s.push_str("/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n");
    s.push_str("/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n");
    s.push_str("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
    let entries: Vec<String> = sub
        .remapper
        .remapped_gids()
        .enumerate()
        .map(|(new_gid, orig_gid)| {
            let seq = codepoints.get(&orig_gid);
            let hex = match seq {
                None => "FFFD".to_owned(),
                Some(v) if v.is_empty() => "FFFD".to_owned(),
                Some(v) => {
                    let mut out = String::with_capacity(v.len() * 4);
                    for &cp in v {
                        out.push_str(&utf16be_hex(cp));
                    }
                    out
                }
            };
            format!("<{new_gid:04X}> <{hex}>\n")
        })
        .collect();
    for chunk in entries.chunks(BFCHAR_BLOCK_MAX) {
        s.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for entry in chunk {
            s.push_str(entry);
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    s
}

/// Encode `codepoint` as UTF-16BE hex digits (uppercase, no
/// separator). BMP codepoints land as a single 4-digit unit; supplementary
/// codepoints split into a surrogate pair per Unicode §3.9. Invalid
/// codepoints (≥ 0x110000 or in the surrogate range) fall back to
/// `FFFD` rather than producing malformed UTF-16.
fn utf16be_hex(codepoint: u32) -> String {
    if codepoint <= 0xFFFF {
        // BMP — guard against surrogates and use REPLACEMENT instead.
        if (0xD800..=0xDFFF).contains(&codepoint) {
            return "FFFD".to_owned();
        }
        format!("{codepoint:04X}")
    } else if codepoint <= 0x0010_FFFF {
        let v = codepoint - 0x1_0000;
        let high = 0xD800 + (v >> 10);
        let low = 0xDC00 + (v & 0x3FF);
        format!("{high:04X}{low:04X}")
    } else {
        "FFFD".to_owned()
    }
}

/// Scale a font-unit value (`i16`, signed) onto PDF's 1000-unit font
/// space.
fn scale_units(v: i16, upem: u16) -> f32 {
    f32::from(v) * 1000.0 / f32::from(upem)
}

/// 16-byte deterministic file ID derived from `seed` via FNV-1a-128
/// (a 128-bit FNV-1a built by treating the seed as two halves). The
/// PDF spec wants `[ID0, ID1]`; for a freshly-emitted document both
/// halves are equal.
#[must_use]
fn deterministic_file_id(seed: &str) -> Vec<u8> {
    let mut h: u128 = 0xa3b1_c0a7_e5d4_2f93_a3b1_c0a7_e5d4_2f93;
    for b in seed.bytes() {
        h ^= u128::from(b);
        h = h.wrapping_mul(0x0000_0001_0000_0193_0000_0001_0000_0193);
    }
    h.to_be_bytes().to_vec()
}

/// Convenience: produce the `(ID0, ID1)` tuple `pdf-writer` expects.
/// Both halves are the same for a fresh emit (PDF 1.7 §14.4 — ID1
/// changes only on update).
fn deterministic_file_id_pair(seed: &str) -> (Vec<u8>, Vec<u8>) {
    let id = deterministic_file_id(seed);
    (id.clone(), id)
}

/// Issue 78 — color space tag for a PDF transparency group's `/CS`
/// entry ("the WeasyPrint bug").
///
/// PDF/X-4 §6.4 + ISO 32000-1 §11.6.6 require every transparency
/// group (a form XObject with `/Group /S /Transparency`) to declare
/// an explicit `/CS` color space, naming the blending space in which
/// the group's children composite. Without `/CS`, conforming readers
/// fall back to the parent group's color space — which is typically
/// the page's. WeasyPrint historically omitted `/CS` on its
/// transparency groups, so an RGB-content group on a CMYK page would
/// blend in CMYK with visibly-shifted colours. Hence the colloquial
/// name.
///
/// Today otisk does not emit transparency groups (no `opacity:
/// <1>` or `mix-blend-mode` lowering — Issue 80 wires those in). This
/// type + the [`populate_transparency_group`] helper ship the
/// infrastructure Issue 80 will plug into the moment the box-tree
/// produces a group-triggering element. The five WASM-parity
/// baseline fixtures don't use opacity or blend modes, so their
/// SHA-256 baselines remain pinned post Issue 78.
///
/// ## Policy
///
/// Issue 78's spec offers a content-detection policy ("RGB-only
/// content → `/DeviceRGB`, CMYK-only → `/DeviceCMYK`, mixed → output
/// intent's space"). otisk adopts the conservative variant: the
/// group's `/CS` always matches the page's output-intent space —
/// [`OutputIntent::Srgb`] → DeviceRGB; [`OutputIntent::Fogra39`] /
/// [`OutputIntent::SwopV2`] → DeviceCMYK. The colour-pipeline (Issues
/// 71–76) already coerces every fragment colour to the output-intent
/// space before it hits the content stream, so "the group's content"
/// is already homogeneous by the time PDF emit runs. A future
/// per-group content-detection pass can refine this without an API
/// break — [`GroupColorSpace::for_output_intent`] becomes one
/// possible source of [`GroupColorSpace`] values among several.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupColorSpace {
    /// `/CS /DeviceRGB`. Pick this when the page's output intent is
    /// sRGB (or any other RGB intent) — the group blends in the same
    /// 3-component RGB space the content stream is already emitting.
    DeviceRgb,
    /// `/CS /DeviceCMYK`. Pick this when the page's output intent is
    /// a CMYK intent (FOGRA39 / SWOP v2 today). The group blends in
    /// 4-component CMYK, matching the `k` / `K` operators the
    /// content stream emits under [`OutputIntent::is_cmyk`].
    DeviceCmyk,
    /// `/CS /DeviceGray`. Reserved — not currently produced by any
    /// caller; included so the policy enum is exhaustive over the
    /// three PDF device color spaces. A future grayscale output
    /// intent (Issue ?) could route through here.
    DeviceGray,
}

impl GroupColorSpace {
    /// Pick the group color space that matches the page's output
    /// intent — the conservative "always use the output intent's
    /// space" policy from [`GroupColorSpace`]'s doc.
    ///
    /// * [`OutputIntent::Srgb`] → [`Self::DeviceRgb`].
    /// * [`OutputIntent::Fogra39`] / [`OutputIntent::SwopV2`] →
    ///   [`Self::DeviceCmyk`] (both trip
    ///   [`OutputIntent::is_cmyk`]).
    #[must_use]
    pub fn for_output_intent(intent: OutputIntent) -> Self {
        if intent.is_cmyk() {
            Self::DeviceCmyk
        } else {
            Self::DeviceRgb
        }
    }
}

/// Issue 78 — populate a [`pdf_writer::writers::Group`] dict with the
/// four entries every transparency group must carry:
///
/// * `/Type /Group` — set automatically by pdf-writer's `Group`
///   writer.
/// * `/S /Transparency` — marks the group as a transparency group
///   (vs. the placeholder "no-subtype" form). Without `/S` the
///   `/CS` / `/I` / `/K` entries are meaningless.
/// * `/CS <space>` — the blending color space. Required by PDF/X-4
///   §6.4 + always present here (see [`GroupColorSpace`] for the
///   policy).
/// * `/I true` — isolated group. Children composite against a clear
///   backdrop rather than the enclosing group's backdrop. Required
///   for `opacity` + `mix-blend-mode` lowering to behave like CSS
///   compositing (which is itself isolated per CSS Compositing &
///   Blending Level 1 §5).
/// * `/K false` — non-knockout. Children composite normally on top
///   of each other inside the group, matching the default CSS
///   painting order.
///
/// This is a utility called by the eventual `opacity` /
/// `mix-blend-mode` lowering (Issue 80). It does **not** itself
/// allocate a form XObject — the caller wires it into a
/// [`pdf_writer::writers::FormXObject::group`] or
/// [`pdf_writer::writers::Page::group`] builder.
///
/// ## Determinism
///
/// pdf-writer writes dict entries in insertion order; the four
/// `pair`/`color_space` calls below run unconditionally, so the
/// emitted byte sequence for a given [`GroupColorSpace`] is fixed
/// across runs (and across native vs. WASM — Issue 31's parity
/// gate).
pub fn populate_transparency_group(group: &mut Group<'_>, cs: GroupColorSpace) {
    group.transparency();
    let cs_writer = group.color_space();
    match cs {
        GroupColorSpace::DeviceRgb => cs_writer.device_rgb(),
        GroupColorSpace::DeviceCmyk => cs_writer.device_cmyk(),
        GroupColorSpace::DeviceGray => cs_writer.device_gray(),
    }
    group.isolated(true);
    group.knockout(false);
}

#[cfg(test)]
mod transparency_group_tests {
    //! Issue 78 — tests for the [`populate_transparency_group`]
    //! helper + [`GroupColorSpace`] policy.
    //!
    //! These tests do not yet exercise an end-to-end pipeline path
    //! — otisk doesn't emit transparency groups today (Issue 80
    //! lowers `opacity` / `mix-blend-mode`). Instead they pin the
    //! helper's byte output so when Issue 80 plugs it in, the resulting
    //! `/Group` dict is already known-correct and PDF/X-4 §6.4
    //! compliant. The byte sequences asserted below are the canonical
    //! "WeasyPrint bug fix" output: every group carries an explicit
    //! `/CS`, `/I true`, `/K false`.
    use super::{populate_transparency_group, GroupColorSpace, OutputIntent};
    use pdf_writer::{Finish, Pdf, Ref};

    /// Build a one-form-XObject PDF chunk and return its bytes. The
    /// form has an empty content stream; only the `/Group` dict
    /// matters for these tests.
    fn emit_form_with_group(cs: GroupColorSpace) -> Vec<u8> {
        let mut pdf = Pdf::new();
        let mut form = pdf.form_xobject(Ref::new(1), &[]);
        form.bbox(pdf_writer::Rect::new(0.0, 0.0, 100.0, 100.0));
        let mut group = form.group();
        populate_transparency_group(&mut group, cs);
        group.finish();
        form.finish();
        pdf.finish()
    }

    #[test]
    fn policy_maps_srgb_intent_to_device_rgb() {
        // Conservative policy: the group `/CS` follows the page's
        // output intent. sRGB → DeviceRGB.
        assert_eq!(
            GroupColorSpace::for_output_intent(OutputIntent::Srgb),
            GroupColorSpace::DeviceRgb,
        );
    }

    #[test]
    fn policy_maps_cmyk_intents_to_device_cmyk() {
        // Both CMYK intents (FOGRA39 + SWOP v2) trip the
        // `is_cmyk()` predicate, so both pick DeviceCMYK.
        assert_eq!(
            GroupColorSpace::for_output_intent(OutputIntent::Fogra39),
            GroupColorSpace::DeviceCmyk,
        );
        assert_eq!(
            GroupColorSpace::for_output_intent(OutputIntent::SwopV2),
            GroupColorSpace::DeviceCmyk,
        );
    }

    #[test]
    fn rgb_group_dict_contains_required_entries() {
        // Path B (infrastructure) — the helper must emit every key
        // PDF/X-4 §6.4 requires for a transparency group:
        //   /Type /Group  /S /Transparency  /CS /DeviceRGB
        //   /I true       /K false
        // pdf-writer writes the `/Type` automatically; we assert
        // the remaining four.
        let bytes = emit_form_with_group(GroupColorSpace::DeviceRgb);
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("/Type /Group"),
            "transparency group dict must declare /Type /Group:\n{text}",
        );
        assert!(
            text.contains("/S /Transparency"),
            "transparency group dict must declare /S /Transparency:\n{text}",
        );
        assert!(
            text.contains("/CS /DeviceRGB"),
            "RGB transparency group must declare /CS /DeviceRGB \
             (the WeasyPrint bug fix):\n{text}",
        );
        assert!(
            text.contains("/I true"),
            "transparency group must be isolated (/I true) so it \
             matches CSS compositing semantics:\n{text}",
        );
        assert!(
            text.contains("/K false"),
            "transparency group must be non-knockout (/K false):\n\
             {text}",
        );
    }

    #[test]
    fn cmyk_group_dict_uses_device_cmyk_cs() {
        // CMYK output-intent path — the same helper must write
        // /CS /DeviceCMYK so a CMYK page's transparency groups
        // blend in the page's color space (the original WeasyPrint
        // failure mode was an RGB group on a CMYK page).
        let bytes = emit_form_with_group(GroupColorSpace::DeviceCmyk);
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("/CS /DeviceCMYK"),
            "CMYK transparency group must declare /CS /DeviceCMYK:\n{text}",
        );
        // The other three required entries must still be present.
        assert!(
            text.contains("/S /Transparency"),
            "/S must persist:\n{text}"
        );
        assert!(text.contains("/I true"), "/I true must persist:\n{text}");
        assert!(text.contains("/K false"), "/K false must persist:\n{text}");
    }

    #[test]
    fn gray_group_dict_uses_device_gray_cs() {
        // Reserved third arm of the policy enum. No caller uses
        // grayscale output intents today, but the helper must
        // route the variant through correctly so a future intent
        // doesn't silently fall back to DeviceRGB.
        let bytes = emit_form_with_group(GroupColorSpace::DeviceGray);
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("/CS /DeviceGray"),
            "DeviceGray policy must emit /CS /DeviceGray:\n{text}",
        );
    }

    #[test]
    fn group_dict_is_deterministic() {
        // The helper makes four unconditional builder calls in a
        // fixed order, so two invocations with the same inputs must
        // produce byte-identical PDFs. This pins the WASM-parity
        // contract for Issue 80's eventual lowering — when an
        // opacity-driven group is emitted, the WASM build and the
        // native build will write the same `/Group` dict bytes.
        let a = emit_form_with_group(GroupColorSpace::DeviceRgb);
        let b = emit_form_with_group(GroupColorSpace::DeviceRgb);
        assert_eq!(
            a, b,
            "populate_transparency_group must produce byte-identical \
             output for byte-identical inputs",
        );

        let c = emit_form_with_group(GroupColorSpace::DeviceCmyk);
        let d = emit_form_with_group(GroupColorSpace::DeviceCmyk);
        assert_eq!(c, d, "CMYK path must be deterministic too");
    }
}

#[cfg(test)]
mod cmap_tests {
    use super::*;
    use crate::pdf::subset::subset;
    use otisk_text::FontFace;

    fn default_face() -> FontFace {
        FontFace::from_static(otisk_text::cache::DEFAULT_FONT_BYTES).expect("bundled font parses")
    }

    #[test]
    fn cmap_maps_real_codepoints_when_supplied() {
        // Subset the bundled font keeping GIDs {0 (.notdef), 43, 72, 79}
        // — the pre-subset GIDs for `+ H O` in Noto Sans, used by the
        // Phase 1 "Hello World" deliverable.
        let face = default_face();
        let sub = subset(&face, &[0, 43, 72, 79]);
        // Map original GIDs to the codepoints the shaper recorded.
        let mut cp: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
        cp.insert(43, vec![u32::from('+')]);
        cp.insert(72, vec![u32::from('H')]);
        cp.insert(79, vec![u32::from('O')]);
        let cmap = build_to_unicode_cmap(&sub, &cp);

        // Each retained GID should appear as a `<NNNN> <CCCC>` bfchar
        // entry. The subsetter assigns new GIDs in the order they were
        // registered (sorted because `subset` sorts internally): so
        // 0→0 (.notdef, FFFD), 43→1 ('+', 002B), 72→2 ('H', 0048),
        // 79→3 ('O', 004F).
        assert!(
            cmap.contains("4 beginbfchar"),
            "missing bfchar count:\n{cmap}"
        );
        assert!(
            cmap.contains("<0000> <FFFD>"),
            "notdef must fall back to FFFD:\n{cmap}"
        );
        assert!(cmap.contains("<0001> <002B>"), "GID 1 → '+':\n{cmap}");
        assert!(cmap.contains("<0002> <0048>"), "GID 2 → 'H':\n{cmap}");
        assert!(cmap.contains("<0003> <004F>"), "GID 3 → 'O':\n{cmap}");
        assert!(cmap.contains("endbfchar"), "must close the bfchar block");
    }

    #[test]
    fn cmap_falls_back_to_fffd_when_codepoints_missing() {
        // No codepoints supplied — every retained GID should fall back
        // to U+FFFD, same shape as the pre-Issue-31 stub cmap.
        let face = default_face();
        let sub = subset(&face, &[0, 1, 2]);
        let cmap = build_to_unicode_cmap(&sub, &BTreeMap::new());
        assert!(cmap.contains("3 beginbfchar"));
        for gid in 0..3 {
            let line = format!("<{gid:04X}> <FFFD>");
            assert!(
                cmap.contains(&line),
                "missing fallback for GID {gid}:\n{cmap}",
            );
        }
    }

    /// Issue 281 — a glyph whose source codepoint sequence has more
    /// than one element (an OpenType ligature like `fl` mapping to one
    /// output glyph) must emit the multi-codepoint `bfchar` form per
    /// PDF 32000-1 §9.10.3: the destination string concatenates every
    /// UTF-16BE unit (`<XXXX> <0066006C>`).
    ///
    /// Pre-Issue-281 the entry value was `u32` (single codepoint), so
    /// the `l` was silently dropped at extraction time
    /// (`pdftotext` of `flyer` → `fyer`).
    #[test]
    fn cmap_emits_multi_codepoint_form_for_ligature_sequence() {
        let face = default_face();
        let sub = subset(&face, &[0, 72, 79]);
        let mut cp: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
        // GID 72 maps to a two-codepoint sequence ('f'+'l') — the
        // ligature shape. GID 79 stays single-codepoint ('H').
        cp.insert(72, vec![u32::from('f'), u32::from('l')]);
        cp.insert(79, vec![u32::from('H')]);
        let cmap = build_to_unicode_cmap(&sub, &cp);
        // Multi-codepoint entry: destination is two concatenated UTF-16BE
        // units (`0066` + `006C`).
        assert!(
            cmap.contains("<0001> <0066006C>"),
            "GID 72 (ligature) must emit the multi-codepoint form:\n{cmap}",
        );
        // Single-codepoint entry stays compact (`<0048>`, not `<00480048>`).
        assert!(
            cmap.contains("<0002> <0048>"),
            "GID 79 (single codepoint) must keep the single form:\n{cmap}",
        );
        // notdef still falls back to FFFD.
        assert!(
            cmap.contains("<0000> <FFFD>"),
            "GID 0 must fall back to FFFD:\n{cmap}",
        );
    }

    /// Issue 346 — the Adobe CMap spec caps `beginbfchar` blocks at
    /// 100 entries. A subset retaining more than 100 GIDs must emit
    /// multiple blocks, each holding at most 100 entries, with the
    /// deterministic ascending-CID entry order preserved across the
    /// block boundary.
    #[test]
    fn cmap_chunks_bfchar_blocks_at_100_entries() {
        let face = default_face();
        // Retain 150 glyphs (.notdef + 149 more) — well past the
        // 100-entry block cap, not an exact multiple so the tail
        // block has a distinctive count.
        let gids: Vec<u16> = (0..150).collect();
        let sub = subset(&face, &gids);
        let cmap = build_to_unicode_cmap(&sub, &BTreeMap::new());

        // Exactly two blocks: 100 + 50.
        assert_eq!(
            cmap.matches("beginbfchar").count(),
            2,
            "150 entries must split into two bfchar blocks:\n{cmap}",
        );
        assert_eq!(
            cmap.matches("endbfchar").count(),
            2,
            "every bfchar block must be closed:\n{cmap}",
        );
        assert!(
            cmap.contains("100 beginbfchar"),
            "first block must hold the 100-entry maximum:\n{cmap}",
        );
        assert!(
            cmap.contains("50 beginbfchar"),
            "tail block must hold the 50 remaining entries:\n{cmap}",
        );

        // No declared block count may exceed the spec's 100 cap.
        for line in cmap.lines() {
            if let Some(count) = line.strip_suffix(" beginbfchar") {
                let n: usize = count.parse().expect("bfchar count parses");
                assert!(n <= 100, "bfchar block of {n} entries exceeds the cap");
            }
        }

        // Deterministic order across the boundary: entry 99 (last of
        // block 1) still precedes entry 100 (first of block 2), and
        // both are present exactly once.
        let pos_99 = cmap.find("<0063> <FFFD>").expect("entry for CID 99");
        let pos_100 = cmap.find("<0064> <FFFD>").expect("entry for CID 100");
        assert!(pos_99 < pos_100, "CID order must survive chunking");
        // All 150 entries present (none dropped or duplicated by the
        // chunked emission).
        for gid in 0..150 {
            let line = format!("<{gid:04X}> <FFFD>");
            assert_eq!(
                cmap.matches(&line).count(),
                1,
                "entry for CID {gid} must appear exactly once:\n{cmap}",
            );
        }
    }

    #[test]
    fn utf16be_hex_encodes_bmp_and_supplementary() {
        // BMP: single 4-digit unit.
        assert_eq!(utf16be_hex(0x0048), "0048"); // 'H'
        assert_eq!(utf16be_hex(0x00E9), "00E9"); // 'é'
                                                 // Supplementary: surrogate pair. `🦀` (U+1F980) → D83E DD80.
        assert_eq!(utf16be_hex(0x1F980), "D83EDD80");
        // Out-of-range: REPLACEMENT.
        assert_eq!(utf16be_hex(0x11_0000), "FFFD");
        // Surrogate input: REPLACEMENT (must not pass through).
        assert_eq!(utf16be_hex(0xD800), "FFFD");
        assert_eq!(utf16be_hex(0xDFFF), "FFFD");
    }
}

#[cfg(test)]
mod box_invariant_tests {
    //! Issue 100 — unit tests for [`validate_box_invariants`].
    //!
    //! Each containment relation in the PDF 1.7 §14.11.2 / PDF/X-4
    //! §6.3 chain gets one positive case (everything nested
    //! correctly → no panic) and one negative case
    //! (the named pair violated → descriptive panic). The CropBox
    //! arms (`MediaBox ⊇ CropBox` from Issue 284 + `CropBox ⊇
    //! TrimBox` from Issue 100) are exercised by passing
    //! `Some(crop_box)`; the engine plumbs `crop-box: <length>`
    //! end-to-end via Issue 127 + Issue 284.
    use super::validate_box_invariants;
    use pdf_writer::Rect;

    /// A4 trim box (the engine's default page size) used as the
    /// inner reference rect in every test. Coordinates are in
    /// points, y-up — `(0, 0)` is the page's bottom-left.
    fn a4_trim() -> Rect {
        Rect::new(0.0, 0.0, 595.2756, 841.8898)
    }

    /// A4 + 3 mm uniform bleed: `≈ 8.5 pt` past every edge of the
    /// trim. The exact bit pattern matches the resolver's output for
    /// `@page { bleed: 3mm }` so the test exercises the same
    /// constant the production path emits.
    fn a4_media_with_3mm_bleed() -> Rect {
        let b = 3.0_f32 * 72.0 / 25.4;
        Rect::new(-b, -b, 595.2756 + b, 841.8898 + b)
    }

    /// The canonical full-chain happy path: MediaBox ⊃ BleedBox ⊃
    /// TrimBox ⊃ ArtBox, with a uniform 5 mm `art-box` inset
    /// (≈ 14.17 pt). No panic.
    #[test]
    fn happy_path_full_containment_chain_does_not_panic() {
        let media = a4_media_with_3mm_bleed();
        let bleed = media;
        let trim = a4_trim();
        let inset = 5.0_f32 * 72.0 / 25.4;
        let art = Rect::new(inset, inset, 595.2756 - inset, 841.8898 - inset);
        validate_box_invariants(0, media, bleed, trim, art, None);
    }

    /// Default WASM-parity baseline: zero bleed, zero art-inset. All
    /// four rects coincide with the trim box — every containment
    /// relation degenerates to `==`. No panic.
    #[test]
    fn zero_bleed_zero_art_inset_coincident_rects_do_not_panic() {
        let trim = a4_trim();
        validate_box_invariants(0, trim, trim, trim, trim, None);
    }

    /// MediaBox smaller than BleedBox on the left edge → panic
    /// naming the violating relation + side.
    #[test]
    #[should_panic(expected = "MediaBox ⊇ BleedBox")]
    fn media_box_smaller_than_bleed_box_panics() {
        let trim = a4_trim();
        // BleedBox extends left of MediaBox — the violation case
        // PDF/X-4 §6.3 traps.
        let media = a4_trim();
        let bleed = Rect::new(-10.0, 0.0, trim.x2, trim.y2);
        validate_box_invariants(0, media, bleed, trim, trim, None);
    }

    /// BleedBox smaller than TrimBox on the right edge → panic
    /// naming the violating relation.
    #[test]
    #[should_panic(expected = "BleedBox ⊇ TrimBox")]
    fn bleed_box_smaller_than_trim_box_panics() {
        let trim = a4_trim();
        // BleedBox is contained inside TrimBox — the inversion of
        // the PDF 1.7 §14.11.2 chain.
        let media = trim;
        let bleed = Rect::new(0.0, 0.0, trim.x2 - 10.0, trim.y2);
        validate_box_invariants(0, media, bleed, trim, trim, None);
    }

    /// TrimBox smaller than ArtBox on the top edge → panic (the
    /// headline Issue 100 invariant: `art-box` inset larger than the
    /// trim itself flips the containment).
    #[test]
    #[should_panic(expected = "TrimBox ⊇ ArtBox")]
    fn trim_box_smaller_than_art_box_panics() {
        let trim = a4_trim();
        // Negative art-inset (ArtBox grows past TrimBox top edge) —
        // exactly the failure case the parser's
        // `pt < 0.0 → ParseError` rule keeps out of the cascade, but
        // the validator is a belt-and-brace runtime trap.
        let art = Rect::new(0.0, 0.0, trim.x2, trim.y2 + 5.0);
        validate_box_invariants(0, trim, trim, trim, art, None);
    }

    /// Issue 284 — CropBox smaller than TrimBox is now spec-legal
    /// (PDF 32000-1:2008 §14.11.2 only requires `CropBox ⊆ MediaBox`;
    /// the engine no longer asserts `CropBox ⊇ TrimBox`). With
    /// MediaBox ⊇ CropBox holding, this configuration is accepted.
    #[test]
    fn crop_box_smaller_than_trim_box_is_accepted() {
        let trim = a4_trim();
        // CropBox lifts off the page's bottom edge — TrimBox extends
        // below it. Under the Option A semantic this is allowed
        // because the spec only constrains CropBox vs MediaBox.
        let crop = Rect::new(0.0, 5.0, trim.x2, trim.y2);
        validate_box_invariants(0, trim, trim, trim, trim, Some(crop));
    }

    /// Issue 284 — CropBox protruding past MediaBox on every side
    /// (the headline pre-Issue-284 bug shape: the outward-from-
    /// TrimBox CropBox semantic produced exactly this rectangle for
    /// `@page { crop-box: 3mm }` with no bleed). PDF 32000-1:2008
    /// §14.11.2 requires `CropBox ⊆ MediaBox`; the validator must
    /// panic naming the violating relation + side. The validator
    /// walks (left, bottom, right, top) and reports the first failing
    /// side — here, "left".
    #[test]
    #[should_panic(expected = "MediaBox ⊇ CropBox")]
    fn crop_box_outside_media_box_panics() {
        let trim = a4_trim();
        let media = trim;
        let bleed_pt = 3.0_f32 * 72.0 / 25.4;
        // CropBox extends past MediaBox by 3 mm on every side — the
        // exact shape the pre-Issue-284 emit code produced.
        let crop = Rect::new(-bleed_pt, -bleed_pt, trim.x2 + bleed_pt, trim.y2 + bleed_pt);
        validate_box_invariants(0, media, media, trim, trim, Some(crop));
    }

    /// CropBox argument `None` (the today-pipeline path) means the
    /// validator silently skips the CropBox arm even if the other
    /// rects are tight against each other. Pinned so a future Phase 6
    /// edit that plumbs CropBox doesn't accidentally start panicking
    /// on legacy callers.
    #[test]
    fn crop_box_none_skips_the_arm() {
        let trim = a4_trim();
        // Identical rects → every other arm is satisfied trivially;
        // the missing `crop_box` argument must not flip a false
        // positive.
        validate_box_invariants(0, trim, trim, trim, trim, None);
    }
}

#[cfg(test)]
mod forbidden_annotation_tests {
    //! Issue 102 — unit tests for the PDF/X-4 forbidden-annotation
    //! defensive surfaces: the
    //! [`annotation_subtype_is_pdfx4_allowed`] predicate, the
    //! [`PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES`] constant, and the
    //! byte-level [`validate_no_forbidden_annotations`] scanner.
    use super::{
        annotation_subtype_is_pdfx4_allowed, validate_no_forbidden_annotations,
        PDFX4_ALLOWED_ANNOTATION_SUBTYPES, PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES,
    };

    /// PDF/X-4 §6.4 enumerates exactly seven forbidden annotation
    /// subtypes. Pin the constant's shape so an accidental edit
    /// (e.g. dropping `TrapNet`) trips this test rather than silently
    /// loosening the gate.
    #[test]
    fn forbidden_subtype_set_pins_pdfx4_section_6_4() {
        let names: Vec<&[u8]> = PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES.to_vec();
        assert_eq!(
            names,
            vec![
                b"Movie" as &[u8],
                b"Sound",
                b"FileAttachment",
                b"Widget",
                b"Screen",
                b"PrinterMark",
                b"TrapNet",
            ],
            "PDF/X-4 §6.4 lists exactly seven forbidden annotation \
             subtypes — Issue 102 must not silently widen or shrink \
             the set",
        );
    }

    /// `Link` (Issue 53) is the only annotation subtype the engine
    /// is allowed to emit today; the [`PDFX4_ALLOWED_ANNOTATION_SUBTYPES`]
    /// constant carries exactly that entry.
    #[test]
    fn allowed_subtype_set_is_exactly_link() {
        let names: Vec<&[u8]> = PDFX4_ALLOWED_ANNOTATION_SUBTYPES.to_vec();
        assert_eq!(
            names,
            vec![b"Link" as &[u8]],
            "Issue 102: the only annotation subtype the engine emits \
             is /Link — Outline destinations (Issue 54) are /Outlines \
             dict entries, not /Annot objects",
        );
    }

    /// The emit-time predicate accepts `Link` and rejects each of
    /// the seven forbidden Names. Exercises the predicate against
    /// every entry in the forbidden table so the gate stays
    /// total over the closed set.
    #[test]
    fn predicate_accepts_link_and_rejects_every_forbidden_subtype() {
        assert!(annotation_subtype_is_pdfx4_allowed(b"Link"));
        for forbidden in PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES {
            assert!(
                !annotation_subtype_is_pdfx4_allowed(forbidden),
                "predicate must reject /Subtype /{}",
                String::from_utf8_lossy(forbidden),
            );
        }
        // Defensive: also rejects subtypes that aren't in the
        // forbidden list but aren't in the allowed list either
        // (e.g. PDF/A-permitted `Stamp` annotations). The engine's
        // policy is "only Link emits", not "anything not on the
        // forbidden list".
        assert!(!annotation_subtype_is_pdfx4_allowed(b"Stamp"));
        assert!(!annotation_subtype_is_pdfx4_allowed(b"Highlight"));
    }

    /// Scanner happy path — a byte buffer with no annotation Names
    /// returns `Ok(())`. Pinned because the scanner walks the whole
    /// buffer regardless of where annotations might be; a buffer
    /// with no annotations at all must not trip a false positive.
    #[test]
    fn scanner_returns_ok_on_a_pdf_without_annotations() {
        let bytes = b"%PDF-1.7\n1 0 obj\n<</Type /Catalog>>\nendobj\n%%EOF\n";
        assert_eq!(validate_no_forbidden_annotations(bytes), Ok(()));
    }

    /// Scanner happy path — a buffer with one `/Subtype /Link`
    /// annotation (the engine's actual emit) returns `Ok(())`. The
    /// scanner only flags forbidden Names, not "any non-Link Name".
    #[test]
    fn scanner_returns_ok_on_a_link_annotation() {
        let bytes = b"<</Type /Annot /Subtype /Link /Rect [0 0 100 20]>>";
        assert_eq!(validate_no_forbidden_annotations(bytes), Ok(()));
    }

    /// Scanner negative path — each forbidden Name on its own
    /// produces one violation. The error message names the offending
    /// subtype + byte offset.
    #[test]
    fn scanner_flags_each_forbidden_subtype_individually() {
        for forbidden in PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES {
            let mut bytes: Vec<u8> = Vec::new();
            bytes.extend_from_slice(b"<</Type /Annot /Subtype /");
            bytes.extend_from_slice(forbidden);
            bytes.extend_from_slice(b">>");
            let err = validate_no_forbidden_annotations(&bytes)
                .expect_err("scanner must flag forbidden subtype");
            assert_eq!(err.len(), 1);
            assert!(
                err[0].contains(&String::from_utf8_lossy(forbidden).to_string()),
                "diagnostic must name the offending subtype; got {:?}",
                err[0],
            );
        }
    }

    /// Scanner aggregates multiple violations in one pass. Two
    /// forbidden subtypes in the same buffer → two diagnostics.
    #[test]
    fn scanner_collects_multiple_violations_in_one_pass() {
        let bytes = b"\
            <</Type /Annot /Subtype /Movie>>\n\
            <</Type /Annot /Subtype /Sound>>\n\
            <</Type /Annot /Subtype /Widget>>\n";
        let err = validate_no_forbidden_annotations(bytes)
            .expect_err("scanner must flag the three forbidden subtypes");
        assert_eq!(err.len(), 3);
        assert!(err[0].contains("Movie"));
        assert!(err[1].contains("Sound"));
        assert!(err[2].contains("Widget"));
    }

    /// Word-boundary guard — `/Subtype /MovieLite` MUST NOT trip the
    /// `Movie` violation. Names that are longer than the forbidden
    /// entry but happen to share a prefix are not matches per
    /// PDF 1.7 §7.3.5 (Names are atomic, delimited tokens).
    #[test]
    fn scanner_does_not_false_match_on_name_prefix() {
        let bytes = b"<</Type /Annot /Subtype /MovieLite>>";
        assert_eq!(
            validate_no_forbidden_annotations(bytes),
            Ok(()),
            "scanner must respect PDF Name boundaries — /MovieLite \
             is a distinct Name from /Movie",
        );
        // Sanity: trimmed to the exact forbidden Name, it does match.
        let bytes_exact = b"<</Type /Annot /Subtype /Movie>>";
        assert!(validate_no_forbidden_annotations(bytes_exact).is_err());
    }

    /// Whitespace tolerance — `/Subtype  /Movie` (two spaces between
    /// the key and value Names) still matches. PDF 1.7 §7.3.5
    /// permits any non-zero run of whitespace between tokens.
    #[test]
    fn scanner_tolerates_runs_of_whitespace_between_name_and_value() {
        let bytes = b"<</Type /Annot /Subtype  \t/Movie>>";
        assert!(
            validate_no_forbidden_annotations(bytes).is_err(),
            "scanner must tolerate any whitespace run between \
             /Subtype and the value Name",
        );
    }

    /// End-of-buffer counts as a word boundary — a buffer that ends
    /// exactly at the forbidden Name (no trailing delimiter byte)
    /// still flags the violation. Caps off the boundary-detection
    /// logic.
    #[test]
    fn scanner_matches_forbidden_subtype_at_end_of_buffer() {
        let bytes = b"<</Subtype /Sound";
        assert!(validate_no_forbidden_annotations(bytes).is_err());
    }

    /// Scanner runs to completion on a non-trivial fixture — pin
    /// that two `/Link` annotations (the `hyperlinks` fixture
    /// shape) do NOT trip the gate. This is the unit-level
    /// rehearsal for the integration test in
    /// `tests/pdfx4_forbidden_annotations.rs`.
    #[test]
    fn scanner_passes_a_pdf_with_only_link_annotations() {
        let bytes = b"\
            %PDF-1.7\n\
            5 0 obj\n\
            <</Type /Annot /Subtype /Link /Rect [0 0 100 20] /A << /S /URI /URI (https://example.com/) >>>>\n\
            endobj\n\
            6 0 obj\n\
            <</Type /Annot /Subtype /Link /Rect [0 30 100 50] /Dest [3 0 R /XYZ 100 700 null]>>\n\
            endobj\n\
            %%EOF\n";
        assert_eq!(validate_no_forbidden_annotations(bytes), Ok(()));
    }
}
