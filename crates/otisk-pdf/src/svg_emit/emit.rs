//! Issue 253 (Phase 8) — splice each [`SvgDocument`] into the engine's
//! PDF as a Form XObject via [`svg2pdf::to_chunk`].
//!
//! svg2pdf's `to_chunk` returns a self-contained [`pdf_writer::Chunk`]
//! whose refs start at `Ref::new(1)` and never collide with anything
//! outside the chunk. The engine's PDF emit pass has already allocated
//! a single `image_root_ref` for the SVG `<img>` (the same slot a
//! raster image XObject would occupy — `refs.embedded_images[idx].image`).
//! The job of [`emit_svg_form_xobject`] is to:
//!
//! 1. Call `svg2pdf::to_chunk(&doc.tree, opts)` → `(local_chunk, local_root)`.
//! 2. Build a mapping `local_root → image_root_ref`; every OTHER ref in
//!    the chunk maps to a fresh ref bumped from the engine's tail
//!    allocator (the [`crate::pdf::refs::Allocator`] that owns the
//!    "next free indirect object id" cursor after [`crate::pdf::refs::PageRefs`]
//!    finishes its own allocations).
//! 3. Call [`pdf_writer::Chunk::renumber`] with the mapping to produce
//!    an engine-numbered chunk.
//! 4. `pdf.extend(&renumbered_chunk)` — splices every renumbered
//!    indirect object into the engine's pending PDF body.
//!
//! After this call the engine's content stream can paint the SVG via
//! the same `q [w 0 0 h x y] cm /IM<n> Do Q` sequence raster `<img>`s
//! use — svg2pdf sets the Form XObject's internal `/Matrix` to
//! `[1/w 0 0 1/h 0 0]` so the external user-space size is `(1, 1)`,
//! matching the unit-sized Image XObject convention the existing
//! [`crate::pdf::content::emit_image`] assumes.
//!
//! ## Determinism
//!
//! svg2pdf is a pure function of `(usvg::Tree, ConversionOptions)`. The
//! engine's tail [`crate::pdf::refs::Allocator`] is a deterministic
//! integer counter. `Chunk::renumber` walks the chunk's refs in their
//! stored order and emits a HashMap lookup per Ref — the resulting
//! ref-graph is identical across runs for identical inputs, and the
//! serialised PDF bytes are byte-identical. The Issue 31 native ↔
//! WASM byte-parity gate keys off this.
//!
//! ## Why a fresh ConversionOptions
//!
//! - `compress: true` — every other engine-owned stream uses
//!   `/Filter /FlateDecode`; matching the policy keeps the PDF size
//!   reasonable.
//! - `raster_scale: 1.5` — svg2pdf rasterises constructs it can't
//!   express as PDF vectors (e.g. filter primitives) at this DPI
//!   multiplier; 1.5 is the upstream default.
//! - `embed_text: true` — emit `<text>` as PDF text operators (not
//!   as filled glyph paths) so the result is searchable + selectable
//!   in PDF readers. This is the load-bearing reason vector SVG +
//!   svg2pdf beats a 300dpi raster on file size + quality.
//! - `pdfa: false` — svg2pdf's PDF/A constraint mode is a sibling to
//!   PDF/X-4 but not identical; the engine applies its own X-4
//!   constraints at the outer emit level (sRGB OutputIntent, no
//!   transparency in metadata, no JS, no embedded files, etc.).
//!   Issue 253's risk row in the spec acknowledges a future veraPDF
//!   preflight pass may surface PDF/X-4 violations specific to
//!   svg2pdf's emitted constructs; those are Phase 9 follow-ups.

use std::collections::HashMap;

use pdf_writer::{Chunk, Pdf, Ref};
use svg2pdf::ConversionOptions;

use crate::pdf::emit::{EmitResources, OutputIntent};
use crate::pdf::refs::Allocator;
use otisk_color::round_milli;
use otisk_style::css::value::Color;
use otisk_svg::cmyk_recovery::{
    cmyk_components, role_indexed_overrides, CmykRecoveryPlan, PaintRole,
};
use otisk_svg::{SvgDocument, SvgError};

/// Issue 452 — the `/Separation` alternate space that `intent` backs.
/// One-line adapter so every SVG-side Separation builder spells the
/// mapping the same way.
fn separation_alternate_for(intent: OutputIntent) -> otisk_color::SeparationAlternate {
    if intent.is_cmyk() {
        otisk_color::SeparationAlternate::DeviceCmyk
    } else {
        otisk_color::SeparationAlternate::DeviceRgb
    }
}

/// Issue 452 — the gradient-shading recovery target that `intent` backs.
/// The `DeviceRgb` arm hands `otisk-svg` the shared inversion
/// (`otisk_color::naive_cmyk_to_rgb_pdf`) as a function pointer, since
/// `otisk-svg` does not link `otisk-color`.
fn gradient_cmyk_target_for(intent: OutputIntent) -> otisk_svg::cmyk_recovery::GradientCmykTarget {
    if intent.is_cmyk() {
        otisk_svg::cmyk_recovery::GradientCmykTarget::DeviceCmyk
    } else {
        otisk_svg::cmyk_recovery::GradientCmykTarget::DeviceRgb(otisk_color::naive_cmyk_to_rgb_pdf)
    }
}

/// Issue 264 — `Clone`-able variant of [`svg2pdf::ExternalFont`].
///
/// `svg2pdf::ExternalFont` owns a `Box<dyn Fn(u16) -> Option<u16>>`
/// (the gid_remap closure), which makes the struct non-`Clone`, and
/// `svg2pdf::to_chunk_with_ext` takes its table by value. The emit pass
/// splices every SVG image against the same borrowed table
/// ([`crate::pdf::EmitResources::svg_external_fonts`]), so this newtype
/// carries the same data via an `Arc<dyn Fn + Send + Sync>` and
/// reinflates a fresh `svg2pdf::ExternalFont` (with a fresh `Box`) per
/// call.
#[derive(Clone)]
pub struct ExternalFontEntry {
    /// The engine-allocated `/Type0` indirect ref — forwarded into
    /// `svg2pdf::ExternalFont::type0_ref`.
    pub type0_ref: pdf_writer::Ref,
    /// Shared GID-remap closure. Stored behind `Arc` so the entry
    /// is `Clone`; per-call `svg2pdf::ExternalFont` wraps a fresh
    /// `Box` around an `Arc::clone` of this.
    pub gid_remap: std::sync::Arc<dyn Fn(u16) -> Option<u16> + Send + Sync>,
}

impl std::fmt::Debug for ExternalFontEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalFontEntry")
            .field("type0_ref", &self.type0_ref)
            .finish_non_exhaustive()
    }
}

/// Issue 432 — adapter exposing the engine's `otisk-color`
/// [`otisk_color::SpotColorRegistry`] to the gradient shading
/// post-process in `otisk-svg`, which cannot depend on `otisk-color`.
///
/// Implements [`otisk_svg::cmyk_recovery::GradientSpotResolver`] by
/// looking the ink up in the registry and formatting its `/Separation`
/// colour-space array via `otisk-color`'s
/// [`otisk_color::spot::separation_colorspace_array`] (the same array
/// the solid-spot `/CS_<name>` injection uses — Issue 452 collapsed both
/// SVG-side callers onto that one builder), with the colorant name
/// `#xx`-escaped through this module's [`escape_pdf_name`] so the
/// gradient and a solid spot fill resolve to identical ink.
///
/// Issue 452 — the array's **alternate** space follows `alternate`, the
/// document's OutputIntent as resolved by
/// [`separation_alternate_for`]. Because both the gradient and the solid
/// path take the same `alternate` from the same output intent, Issue
/// 262's "spot gradient and spot solid fill resolve to identical ink"
/// guarantee survives at both intents.
struct GradientSpotRegistry<'a> {
    registry: &'a otisk_color::SpotColorRegistry,
    alternate: otisk_color::SeparationAlternate,
}

impl otisk_svg::cmyk_recovery::GradientSpotResolver for GradientSpotRegistry<'_> {
    fn resolve(&self, name: &str) -> Option<(Vec<u8>, f32)> {
        let ink = self.registry.get(name)?;
        let escaped = escape_pdf_name(&ink.ink_name);
        let array = otisk_color::spot::separation_colorspace_array(ink, &escaped, self.alternate);
        Some((array, ink.tint))
    }
}

/// Issue 262 (Phase 9) — outcome of one CMYK / spot-colour recovery
/// pass. The pipeline calls
/// [`crate::pdf::emit::write_all_embedded_images`] to consume it; the
/// counts feed `W0022 SvgCmykColorDropped` suppression at the
/// document-level diagnostic surface.
#[derive(Clone, Debug, Default)]
pub struct RecoveryOutcome {
    /// Number of declared CMYK / spot overrides this SVG carried in
    /// total. When > 0 the document had CMYK / spot content; the
    /// pipeline can decide to suppress the placeholder W0022 surface.
    pub overrides_declared: usize,
    /// Number of overrides that were successfully rewritten into the
    /// emitted Form XObject content stream. `< overrides_declared`
    /// when the rewriter could not pair an override with a paint
    /// operator (e.g. an element nested in a gradient that didn't emit
    /// a top-level paint op; Phase 9.1 widens the recovery to cover
    /// gradient stops). Each unmatched override still surfaces as a
    /// `W0022` informational diagnostic with the element path.
    pub overrides_applied: usize,
    /// `unsupported_count` from the parse plan plus any later
    /// recovery failures (e.g. spot reference to an unregistered ink).
    /// The pipeline emits one `W0022` per `unsupported_count` so
    /// authors learn which declaration was dropped.
    pub unsupported_count: usize,
    /// True when the parallel-XML pre-parse itself failed
    /// (non-UTF-8 / unparsable XML). The recovery pass is skipped;
    /// the document is emitted byte-for-byte from svg2pdf's output and
    /// the pipeline surfaces the legacy W0022 informational diagnostic.
    pub parse_failed: bool,
}

/// Issue 253 — convert `doc` to a PDF Form XObject and splice it into
/// `pdf`, then recover the SVG's CMYK and spot paints in the spliced
/// chunk (see below).
///
/// `image_root_ref` is the engine-pre-allocated Ref that
/// [`crate::pdf::refs::PageRefs::embedded_images[idx].image`] reserved
/// for this image. After the splice, this Ref resolves to the SVG's
/// root Form XObject — exactly the slot the page's
/// `/Resources /XObject /IM<idx>` entry already points at, so the
/// existing content-stream emit path (`emit_image`) needs no change.
///
/// `alloc` is the engine's tail allocator — its `next` cursor must
/// already be > every other Ref written or pre-allocated. Each
/// internal ref the svg2pdf chunk carries (the Form XObject's
/// `/Resources /XObject` children, embedded fonts, gradients, raster
/// fallbacks for un-vectorisable constructs, …) consumes one bump.
///
/// # Errors
///
/// Returns [`SvgError::Emit`] when `svg2pdf::to_chunk` fails. The only
/// upstream failure mode today is `UnknownError` raised from
/// [`svg2pdf::usvg::Tree`]'s render-time invariants — well-formed
/// trees produced via [`otisk_svg::decode`] don't trip it in practice;
/// the variant exists to surface a future regression loudly.
///
/// ## CMYK and spot recovery (Issue 262)
///
/// After the splice, the parallel-XML CMYK / spot recovery pass runs
/// against the Form XObject's content stream and resource dictionary.
/// When [`SvgDocument::cmyk_recovery`] and
/// [`SvgDocument::gradient_recovery`] are both empty (the common case:
/// no CMYK or spot declarations in the SVG) the chunk is spliced as
/// svg2pdf wrote it.
///
/// `output_intent` decides which colour spaces the recovery writes: a
/// recovered `device-cmyk()` paint and a spot ink's `/Separation`
/// alternate are DeviceCMYK under a CMYK intent and DeviceRGB otherwise
/// (Issue 452).
///
/// From `resources` the splice reads two fields and ignores the rest:
///
/// - [`EmitResources::spot_registry`]: a spot override whose ink is in
///   the registry is rewritten to `/CS_<name> cs <tint> scn` against an
///   inline `/Separation` colour space registered in the Form XObject's
///   `/Resources /ColorSpace` dict. A spot override against an unknown
///   ink (or with no registry) falls through to its declared fallback.
/// - [`EmitResources::svg_external_fonts`] (Issue 264): when non-empty,
///   the conversion goes through `svg2pdf::to_chunk_with_ext` so SVG
///   faces shared with the engine reuse the engine's font dict and GID
///   remap. Faces not in the table are embedded by svg2pdf as usual.
///
/// Returns the [`RecoveryOutcome`] counts the pipeline turns into
/// `W0022 SvgCmykColorDropped` diagnostics. Content-stream
/// post-process failures (e.g. a `/Length` entry that doesn't parse as
/// a non-negative integer) also surface as [`SvgError::Emit`]; they
/// would indicate an svg2pdf regression.
pub fn emit_svg_form_xobject(
    doc: &SvgDocument,
    image_root_ref: Ref,
    alloc: &mut Allocator,
    pdf: &mut Pdf,
    output_intent: OutputIntent,
    resources: &EmitResources<'_>,
) -> Result<RecoveryOutcome, SvgError> {
    emit_svg_with_profiles(
        doc,
        image_root_ref,
        alloc,
        pdf,
        output_intent,
        resources,
        &[],
    )
}

/// [`emit_svg_form_xobject`] for a document whose ICC pool is written too:
/// `image_icc_profiles` holds the ref of each [`EmitResources::icc_pool`]
/// entry. A CMYK JPEG inside the SVG is tagged with its entry of the pool;
/// without the refs it is `/DeviceCMYK`.
pub(crate) fn emit_svg_with_profiles(
    doc: &SvgDocument,
    image_root_ref: Ref,
    alloc: &mut Allocator,
    pdf: &mut Pdf,
    output_intent: OutputIntent,
    resources: &EmitResources<'_>,
    image_icc_profiles: &[Ref],
) -> Result<RecoveryOutcome, SvgError> {
    let spot_registry = resources.spot_registry;
    // Issue 253 spec — fixed ConversionOptions. See module docstring
    // for the rationale on each field.
    let opts = ConversionOptions {
        compress: true,
        raster_scale: 1.5,
        embed_text: true,
        pdfa: false,
    };

    // A non-empty external-font table makes SVG-side faces shared with the
    // engine reuse the engine's font dict + GID remap. Faces NOT in the
    // table fall through svg2pdf's upstream emit.
    let external_fonts = resources
        .svg_external_fonts
        .filter(|table| !table.is_empty())
        .map(|table| {
            let mut external_fonts: std::collections::BTreeMap<fontdb::ID, svg2pdf::ExternalFont> =
                std::collections::BTreeMap::new();
            for (face_id, entry) in table.iter() {
                let remap_arc = std::sync::Arc::clone(&entry.gid_remap);
                let remap_box: Box<dyn Fn(u16) -> Option<u16>> =
                    Box::new(move |gid: u16| remap_arc(gid));
                external_fonts.insert(
                    *face_id,
                    svg2pdf::ExternalFont {
                        type0_ref: entry.type0_ref,
                        gid_remap: remap_box,
                    },
                );
            }
            external_fonts
        });

    // A CMYK JPEG in the SVG is tagged with the profile the box tree pooled
    // for it, as an `<img>` is. In the chunk the profile goes by a stand-in
    // ref, counted down from the top where svg2pdf's own refs never reach.
    let mut profile_refs: HashMap<Ref, Ref> = HashMap::new();
    let mut cmyk_jpeg_profiles = Vec::new();
    for jpeg in otisk_box_tree::cmyk_jpeg::cmyk_jpegs_in_svg(doc) {
        let profile = otisk_box_tree::cmyk_jpeg::cmyk_jpeg_profile(&jpeg);
        let pooled = resources
            .icc_pool
            .iter()
            .position(|entry| entry.n_components == 4 && entry.bytes == profile);
        let Some((slot, &pooled_ref)) =
            pooled.and_then(|slot| Some((slot, image_icc_profiles.get(slot)?)))
        else {
            continue;
        };
        let stand_in = Ref::new(i32::MAX - i32::try_from(slot).unwrap_or(0));
        profile_refs.insert(stand_in, pooled_ref);
        cmyk_jpeg_profiles.push((jpeg, stand_in));
    }

    let ext = svg2pdf::ConversionOptionsExt {
        base: opts,
        external_fonts,
        cmyk_jpeg_profiles,
    };
    let (local_chunk, local_root) =
        svg2pdf::to_chunk_with_ext(&doc.tree, ext).map_err(|e| SvgError::Emit(e.to_string()))?;

    // Build the renumber map. The chunk's local root maps to the
    // engine-pre-allocated `image_root_ref`, a stand-in for a pooled ICC
    // profile to that profile's ref, and every OTHER ref maps to a
    // fresh tail-allocated Ref. `Chunk::renumber` calls the closure
    // once per unique source Ref it encounters; we memoize via the
    // HashMap so a Ref referenced from multiple places stays
    // consistent.
    let mut map = profile_refs;
    map.insert(local_root, image_root_ref);
    let renumbered: Chunk =
        local_chunk.renumber(|old| *map.entry(old).or_insert_with(|| alloc.bump()));

    // Issue 262 (Phase 9) — content-stream + resources rewrite. Short-
    // circuit when the plan is empty so the WASM-parity SHA-256
    // baseline stays byte-identical for the 9 existing SVG fixtures
    // (none of which declare CMYK / spot fills).
    //
    // Issue 432 — the gradient shading-dictionary recovery is a SECOND,
    // independent post-process: it rewrites svg2pdf's emitted sRGB
    // shading objects to `/DeviceCMYK` (or single-spot `/Separation`)
    // for gradients whose stops declared `device-cmyk()` / `spot-color()`
    // colours. It reads `doc.gradient_recovery` (NOT the solid-paint
    // `plan.overrides`), so the short-circuit below must also fall
    // through when there are recoverable gradients even if the solid
    // plan is empty.
    let plan: &CmykRecoveryPlan = doc.cmyk_recovery.as_ref();
    let gradients = doc.gradient_recovery.as_ref();
    let mut outcome = RecoveryOutcome {
        overrides_declared: plan.overrides.len(),
        overrides_applied: 0,
        unsupported_count: plan.unsupported_count,
        parse_failed: plan.parse_failed,
    };
    if plan.is_empty() && gradients.is_empty() {
        // No solid CMYK/spot paints AND no recoverable gradients — the
        // emit is byte-identical to the pre-recovery baseline. This is
        // the pure-sRGB short-circuit (gradient byte-identity invariant).
        pdf.extend(&renumbered);
        return Ok(outcome);
    }

    // The renumbered chunk's serialised form is a `Vec<u8>` we can
    // post-process. `pdf-writer` 0.14's `Chunk` exposes `.as_bytes()`
    // which returns the raw indirect-object stream — exactly what the
    // post-process needs.
    let mut chunk_bytes = renumbered.as_bytes().to_vec();
    if !plan.is_empty() {
        let outcome_count = rewrite_form_xobject(
            &mut chunk_bytes,
            image_root_ref,
            plan,
            spot_registry,
            alloc,
            output_intent,
        )
        .map_err(SvgError::Emit)?;
        outcome.overrides_applied = outcome_count;
    }

    // Issue 432 — rewrite the gradient shading dictionaries. Matches
    // each emitted shading's function `C0`/`C1` arrays against a
    // recovered gradient's deterministic sRGB approximations and
    // rewrites the colour space + endpoint arrays to true ink. A no-op
    // (leaves `chunk_bytes` untouched) when no gradient matches.
    if !gradients.is_empty() {
        let resolver = spot_registry.map(|registry| GradientSpotRegistry {
            registry,
            alternate: separation_alternate_for(output_intent),
        });
        let resolver_ref: Option<&dyn otisk_svg::cmyk_recovery::GradientSpotResolver> =
            match &resolver {
                Some(r) => Some(r),
                None => None,
            };
        let _ = otisk_svg::cmyk_recovery::rewrite_gradient_shadings(
            &mut chunk_bytes,
            gradients,
            resolver_ref,
            gradient_cmyk_target_for(output_intent),
        );
    }

    // Splice the (possibly rewritten) chunk bytes into the engine's
    // pending PDF body. See [`splice_chunk_bytes`] for the byte-level
    // splice that round-trips pdf-writer's `Pdf::indirect` API per
    // indirect object — required because pdf-writer 0.14 does not
    // expose `Chunk::from_bytes` (`pdf.extend(&chunk)` is the only
    // public surface that adds bytes + xref offsets in one shot, and
    // it consumes a `Chunk` we can't reconstruct from raw bytes
    // outside the crate).
    splice_chunk_bytes(pdf, &chunk_bytes, &renumbered);
    Ok(outcome)
}

/// Issue 262 (Phase 9) — splice a possibly-rewritten chunk into the
/// engine's PDF body.
///
/// When the recovery pass did NOT mutate the chunk's bytes
/// (`chunk_bytes == renumbered.as_bytes()`), the call is byte-
/// identical to `pdf.extend(&renumbered)` — the wasm_parity baseline
/// invariant relies on this for the existing 9-fixture corpus.
///
/// When the recovery pass DID mutate the bytes (length delta or in-
/// place byte rewrite), we splice the new bytes via the `chunk_clone`
/// path:
///
/// 1. Walk `chunk_bytes` to find every `<id> 0 obj` boundary and
///    rebuild a `BTreeMap<Ref, (start, end)>` of indirect-object byte
///    ranges.
/// 2. Emit each indirect object into `pdf` via the public
///    [`pdf_writer::Pdf`] indirect-object API by re-routing through
///    a helper that consumes the body bytes via the [`Primitive`]
///    trait — `pdf-writer`'s `Obj::primitive` is the public surface
///    we use to inject custom-formatted bytes.
///
/// pdf-writer's `Chunk::extend` requires another `Chunk` as input,
/// not raw bytes. We work around this by building a fresh chunk via
/// `chunk.indirect(id).primitive(RawObjectBody { bytes })` for each
/// indirect object. `RawObjectBody` implements `Primitive` and dumps
/// the body bytes verbatim into the chunk's buf — the only piece of
/// the chunk's structure we add ourselves is the `<id> 0 obj\n` and
/// `\nendobj\n\n` framing.
fn splice_chunk_bytes(pdf: &mut Pdf, chunk_bytes: &[u8], renumbered: &Chunk) {
    // Fast path: bytes are byte-identical to the original chunk's
    // bytes. Take the existing extend path — keeps wasm_parity SHA
    // stable for the no-override case.
    if chunk_bytes == renumbered.as_bytes() {
        pdf.extend(renumbered);
        return;
    }

    // Slow path: walk the rewritten bytes, emit each indirect object
    // through pdf-writer's public API.
    let entries = scan_indirect_objects(chunk_bytes);
    for (id, body) in entries {
        // The `body` slice is the indirect-object's content between
        // the `<id> 0 obj\n` header and the `\nendobj` footer (or
        // between `<id> 0 obj\n` and the file's end if footer is
        // missing). We dump it verbatim through `RawIndirectBody`,
        // a `Primitive` impl that pushes the bytes onto pdf-writer's
        // buffer and skips the `\nendobj\n\n` framing pdf-writer's
        // `Obj::primitive(...)` would append (we suppress that with
        // the trailing `\n` trick below).
        pdf.indirect(id).primitive(RawIndirectBody { bytes: body });
    }
}

/// Walk `chunk_bytes` looking for `<id> 0 obj\n` headers and
/// `\nendobj` footers; return `(id, body_bytes)` tuples in document
/// order. `body_bytes` is the slice between the header's trailing
/// newline and the start of the `\nendobj` marker — i.e. exactly what
/// pdf-writer's `Obj::primitive` would have written for that object.
///
/// The scan is forgiving but strict: every header MUST be followed by
/// a matching footer. Pathological inputs (e.g. an `<id> 0 obj` token
/// inside a stream payload) would confuse the scan; we rely on
/// pdf-writer's own header format (a leading newline + the canonical
/// `\n<id> 0 obj\n` form) which makes false positives in compressed
/// stream payloads effectively impossible.
fn scan_indirect_objects(chunk_bytes: &[u8]) -> Vec<(Ref, Vec<u8>)> {
    let mut out: Vec<(Ref, Vec<u8>)> = Vec::new();
    let mut i = 0;
    while i < chunk_bytes.len() {
        // Look for ` 0 obj\n` — anchored by the trailing space + `0`
        // so we don't false-match on `10 R` references inside object
        // bodies. The id is the integer immediately preceding.
        let Some(rel) = find_subslice(&chunk_bytes[i..], b" 0 obj\n") else {
            break;
        };
        let abs = i + rel;
        // Walk backward from `abs` to find the start of the integer.
        let mut id_start = abs;
        while id_start > 0 && chunk_bytes[id_start - 1].is_ascii_digit() {
            id_start -= 1;
        }
        if id_start == abs {
            // No digits before — false hit. Advance past this token.
            i = abs + b" 0 obj\n".len();
            continue;
        }
        let id_str = std::str::from_utf8(&chunk_bytes[id_start..abs]).unwrap_or("");
        let id: i32 = id_str.parse().unwrap_or(0);
        if id <= 0 {
            i = abs + b" 0 obj\n".len();
            continue;
        }
        let body_start = abs + b" 0 obj\n".len();
        // Find `\nendobj` — the canonical pdf-writer footer.
        let Some(footer_rel) = find_subslice(&chunk_bytes[body_start..], b"\nendobj") else {
            break;
        };
        let footer_abs = body_start + footer_rel;
        let body = chunk_bytes[body_start..footer_abs].to_vec();
        out.push((Ref::new(id), body));
        i = footer_abs + b"\nendobj".len();
    }
    out
}

/// Newtype wrapping an indirect-object body byte slice so we can
/// implement [`pdf_writer::Primitive`] for it and inject the bytes
/// verbatim via `Obj::primitive(...)`. `pdf-writer`'s `Obj::primitive`
/// is the only public surface that pushes arbitrary bytes through the
/// chunk's `Buf` — every other writer hard-codes a specific PDF
/// object shape.
struct RawIndirectBody {
    bytes: Vec<u8>,
}

impl pdf_writer::Primitive for RawIndirectBody {
    fn write(self, buf: &mut pdf_writer::Buf) {
        // pdf-writer's `Buf` impls `Extend<u8>`, so we can push raw
        // bytes onto it through the public `extend` impl.
        buf.extend(self.bytes.iter().copied());
    }
}

/// Issue 262 — rewrite the Form XObject in `chunk_bytes` in place
/// according to `plan` (and optional `spot_registry`).
///
/// Steps:
/// 1. Locate the `<image_root_ref> 0 obj` block.
/// 2. Parse out the `/Length` value + the `/Resources /ColorSpace`
///    subdict opening + the `stream\n` / `\nendstream` boundaries.
/// 3. Decompress the stream payload (zlib).
/// 4. Walk operators; for each `cs ... scn` (fill) or `CS ... SCN`
///    (stroke) operator pair, check the role-indexed override table
///    and rewrite to a `k` / `K` (DeviceCMYK) or `<cs_name> cs <tint>
///    scn` (Separation) op sequence.
/// 5. Recompress.
/// 6. Patch the stream payload + `/Length` value back into
///    `chunk_bytes`. Adjust the rest of the chunk for any size delta.
///
/// Returns the number of overrides successfully matched + rewritten.
///
/// Errors are returned as `Err(reason: String)` and surfaced as
/// [`SvgError::Emit`] — these indicate a regression in svg2pdf's
/// emitted byte layout (the parser is strict; new upstream features
/// that change the dict structure would surface a parse failure
/// here loudly).
fn rewrite_form_xobject(
    chunk_bytes: &mut Vec<u8>,
    image_root_ref: Ref,
    plan: &CmykRecoveryPlan,
    spot_registry: Option<&otisk_color::SpotColorRegistry>,
    _alloc: &mut Allocator,
    output_intent: OutputIntent,
) -> Result<usize, String> {
    // The Form XObject indirect-object header is `<id> 0 obj` on a
    // line by itself. Locate it.
    let header_pattern = format!("{} 0 obj", image_root_ref_to_int(image_root_ref));
    let obj_start = find_subslice(chunk_bytes, header_pattern.as_bytes())
        .ok_or_else(|| format!("Issue 262: Form XObject {header_pattern} not found in chunk"))?;
    // After `obj_start` comes the dict + stream. Find `stream\n`.
    let dict_start = obj_start + header_pattern.len();
    let stream_marker = find_subslice(&chunk_bytes[dict_start..], b"stream\n")
        .ok_or_else(|| "Issue 262: Form XObject `stream\\n` marker not found".to_owned())?
        + dict_start;
    let endstream_marker = find_subslice(&chunk_bytes[stream_marker..], b"\nendstream")
        .ok_or_else(|| "Issue 262: Form XObject `\\nendstream` marker not found".to_owned())?
        + stream_marker;
    let stream_payload_start = stream_marker + b"stream\n".len();
    let stream_payload_end = endstream_marker;
    let original_payload = &chunk_bytes[stream_payload_start..stream_payload_end];

    // Decompress the stream payload (Form XObject is zlib-wrapped per
    // `/Filter /FlateDecode`, which svg2pdf always emits at our
    // `ConversionOptions::compress = true` setting).
    let decompressed = miniz_oxide::inflate::decompress_to_vec_zlib(original_payload)
        .map_err(|e| format!("Issue 262: zlib decompress failed: {e:?}"))?;

    // Issue 262 Stage 2 — collect the set of spot-colour inks we'll
    // need to register as `/CS_<name>` Separation entries in the
    // Form XObject's `/Resources /ColorSpace` dict. The walker below
    // emits one direct-inline `[/Separation /<ink> /DeviceCMYK <fn>]`
    // per unique spot name; the content-stream rewriter then
    // references them by name via `<cs_name> cs <tint> scn`.
    let mut spot_uses: std::collections::BTreeMap<String, otisk_color::SpotInk> =
        std::collections::BTreeMap::new();
    if let Some(reg) = spot_registry {
        for ov in &plan.overrides {
            if let Color::Spot { name, .. } = &ov.color {
                if let Some(ink) = reg.get(name) {
                    spot_uses.entry(name.clone()).or_insert_with(|| ink.clone());
                }
            }
        }
    }

    // Walk the decompressed bytes, looking for the paint operator
    // pairs svg2pdf emits via pdf-writer's `set_fill_color_space` +
    // `set_fill_color` (fill side) and the stroke counterparts.
    // svg2pdf goes through pdf-writer's `cs`/`CS` then `scn`/`SCN`
    // operators with 3-component sRGB operands.
    let role_overrides = role_indexed_overrides(plan);
    let (rewritten, applied) =
        rewrite_content_stream(&decompressed, &role_overrides, spot_registry, output_intent);

    // Recompress + splice back. We always emit a fresh zlib stream so
    // the `/Length` value updates consistently; the alternative
    // (keep the original compressed bytes when no override applies)
    // is the empty-plan short-circuit handled by the caller.
    let new_payload = crate::pdf::deflate::encode(&rewritten);
    let new_payload_len = new_payload.len();

    // Patch the `/Length` value in the dict. Find the `/Length` token
    // between `dict_start` and `stream_marker`.
    let dict_slice_end = stream_marker;
    let dict_slice = &chunk_bytes[dict_start..dict_slice_end];
    let length_token_off = find_subslice(dict_slice, b"/Length")
        .ok_or_else(|| "Issue 262: `/Length` entry not found in Form XObject dict".to_owned())?
        + dict_start
        + b"/Length".len();
    // After `/Length`, skip whitespace, then read the integer.
    let mut p = length_token_off;
    while p < chunk_bytes.len() && matches!(chunk_bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    let length_num_start = p;
    while p < chunk_bytes.len() && chunk_bytes[p].is_ascii_digit() {
        p += 1;
    }
    let length_num_end = p;

    let new_length_str = new_payload_len.to_string();

    // Issue 262 Stage 2 — inject `/CS_<name>` Separation entries into
    // the Form XObject's `/Resources /ColorSpace` dict. We find the
    // existing `/ColorSpace <<` opening (always present today;
    // svg2pdf registers its sRGB CS by name in the same dict) and
    // inject the new entries just before its closing `>>`. The
    // entries are direct-inline (`[/Separation /<ink> /DeviceCMYK
    // <inline-tint-fn>]`) so we don't need to allocate new indirect
    // objects.
    let separation_injection: Vec<u8> = if spot_uses.is_empty() {
        Vec::new()
    } else {
        let alternate = separation_alternate_for(output_intent);
        let mut out = Vec::new();
        for (name, ink) in &spot_uses {
            let ink_escaped = escape_pdf_name(&ink.ink_name);
            // Issue 430 — the `/CS_<name>` dict KEY must use the same
            // `#xx` escaping as the content-stream operand emitted by
            // `emit_paint_operator` (both go through
            // `escape_pdf_name`), otherwise a spot name with a PDF
            // delimiter (space, `/`, `(`, `#`…) corrupts the dict or
            // fails to resolve against the operand.
            let key_escaped = escape_pdf_name(name);
            // Issue 452 — the array itself now comes from
            // `otisk_color::spot::separation_colorspace_array`, the same
            // builder the gradient path (`GradientSpotRegistry`) uses.
            // Before 452 this site had its own hand-rolled copy that
            // agreed with it only by convention; sharing the builder is
            // what makes "a spot gradient and a spot solid fill resolve
            // to identical ink" (Issue 262) a structural guarantee at
            // BOTH output intents rather than a comment. The CMYK arm's
            // bytes are unchanged, character for character.
            let entry = format!(
                "/CS_{name} {array}\n",
                name = std::str::from_utf8(&key_escaped).unwrap_or(name),
                array = String::from_utf8_lossy(&otisk_color::spot::separation_colorspace_array(
                    ink,
                    &ink_escaped,
                    alternate,
                )),
            );
            out.extend_from_slice(entry.as_bytes());
        }
        out
    };

    // Find the `/ColorSpace <<` opening + the matching `>>` close
    // inside the Form XObject's dict (between obj_start and
    // stream_marker). svg2pdf today always emits at least the sRGB
    // CS entry in this subdict; the depth-1 scan below is robust
    // against nested dicts in other resource entries.
    let mut color_space_close: Option<usize> = None;
    if !separation_injection.is_empty() {
        if let Some(cs_open_rel) =
            find_subslice(&chunk_bytes[dict_start..stream_marker], b"/ColorSpace")
        {
            let cs_open_abs = dict_start + cs_open_rel;
            let mut q = cs_open_abs + b"/ColorSpace".len();
            while q < chunk_bytes.len() && matches!(chunk_bytes[q], b' ' | b'\t' | b'\r' | b'\n') {
                q += 1;
            }
            if q + 2 <= chunk_bytes.len() && &chunk_bytes[q..q + 2] == b"<<" {
                let mut depth = 1_i32;
                let mut r = q + 2;
                while r + 1 < chunk_bytes.len() && depth > 0 {
                    if &chunk_bytes[r..r + 2] == b"<<" {
                        depth += 1;
                        r += 2;
                    } else if &chunk_bytes[r..r + 2] == b">>" {
                        depth -= 1;
                        if depth == 0 {
                            color_space_close = Some(r);
                            break;
                        }
                        r += 2;
                    } else {
                        r += 1;
                    }
                }
            }
        }
    }

    // Build the new chunk bytes by splicing — three potential
    // modifications:
    // 1. Inject Separation entries just before `/ColorSpace`'s `>>`.
    // 2. Replace the `/Length` integer with the new payload length.
    // 3. Replace the stream payload with the recompressed bytes.
    //
    // Apply in low-to-high offset order, tracking a running copy
    // cursor.
    // Build a list of splice operations sorted by offset, then apply
    // them left-to-right with a single pass. Each splice is
    // `(start, end, replacement_bytes)` — the chunk_bytes[start..end]
    // region is replaced by the replacement bytes. Offsets are
    // chunk-absolute and refer to the pre-rewrite buffer.
    let mut splices: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    if let (Some(cs_close), false) = (color_space_close, separation_injection.is_empty()) {
        // Zero-width splice: insert the separation entries at
        // `cs_close` without removing any existing bytes.
        splices.push((cs_close, cs_close, separation_injection.clone()));
    }
    splices.push((
        length_num_start,
        length_num_end,
        new_length_str.into_bytes(),
    ));
    splices.push((stream_payload_start, stream_payload_end, new_payload));
    splices.sort_by_key(|s| s.0);

    let mut new_bytes = Vec::with_capacity(chunk_bytes.len() + 256);
    let mut cursor = 0_usize;
    for (start, end, replacement) in splices {
        if start < cursor {
            return Err(format!(
                "Issue 262: overlapping splice at {start} (cursor={cursor})"
            ));
        }
        new_bytes.extend_from_slice(&chunk_bytes[cursor..start]);
        new_bytes.extend_from_slice(&replacement);
        cursor = end;
    }
    new_bytes.extend_from_slice(&chunk_bytes[cursor..]);
    *chunk_bytes = new_bytes;

    Ok(applied)
}

/// PDF Name byte escaping per PDF 1.7 §7.3.5. Bytes outside the
/// printable ASCII range (or in the special set `()<>[]{}/%#`) are
/// emitted as `#NN` hex pairs. Used by [`rewrite_form_xobject`]'s
/// inline `/Separation /<ink>` injection so authors-supplied ink
/// names like `"PANTONE 185 C"` survive verbatim into the PDF.
fn escape_pdf_name(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    for &b in name.as_bytes() {
        let needs_escape = !(0x21..=0x7E).contains(&b)
            || matches!(
                b,
                b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%' | b'#'
            );
        if needs_escape {
            out.push(b'#');
            out.push(hex_digit(b >> 4));
            out.push(hex_digit(b & 0x0F));
        } else {
            out.push(b);
        }
    }
    out
}

fn hex_digit(nibble: u8) -> u8 {
    match nibble {
        0..=9 => b'0' + nibble,
        10..=15 => b'A' + (nibble - 10),
        _ => b'0',
    }
}

/// Walk a decompressed PDF content stream looking for sRGB paint
/// operator pairs that svg2pdf emits via pdf-writer:
///
/// * Fill: `<srgb_cs_name> cs\n<r> <g> <b> scn\n`
/// * Stroke: `<srgb_cs_name> CS\n<r> <g> <b> SCN\n`
///
/// For each pair found, advance the role-specific paint counter and
/// — when the counter matches a recorded override's
/// `paint_event_ordinal` (Issue 425: the plan precomputes document-
/// order ordinals that count EVERY solid paint svg2pdf emits, sRGB
/// ones included — see `role_indexed_overrides` for the mirroring
/// contract) — rewrite the pair to a DeviceCMYK `k` / `K` operator
/// with the override's CMYK quadruple. Spot overrides (when
/// `spot_registry` is `Some` AND the ink is registered) emit the
/// `/CS_<name> cs <tint> scn` Separation form; the colour-space
/// registration is handled at the `/Resources` injection step in
/// [`rewrite_form_xobject`].
///
/// Two safety valves (Issue 425):
///
/// * **Black-carrier guard.** Every recoverable override rides usvg's
///   "Failed to parse fill value … Fallback to black" degradation, so
///   the operator at the paired ordinal must read `0 0 0 scn`. If the
///   operands are anything else, the analyzer's ordinal mirror has
///   diverged from svg2pdf's actual emission (e.g. `<use>` /
///   multi-span `<text>` divergences documented on
///   `role_indexed_overrides`) — keep the original line untouched
///   rather than recolour the wrong element.
/// * **Empty rewrite = keep.** [`emit_paint_operator`] returns an
///   empty `Vec` when the override's colour degrades to plain sRGB
///   (unregistered spot with an RGB fallback, `CurrentColor`, `Mix`);
///   the original `scn` line is copied through verbatim and `applied`
///   is NOT incremented.
///
/// Returns `(rewritten_bytes, applied_count)`.
fn rewrite_content_stream(
    stream: &[u8],
    role_overrides: &[(PaintRole, usize, Color)],
    spot_registry: Option<&otisk_color::SpotColorRegistry>,
    output_intent: OutputIntent,
) -> (Vec<u8>, usize) {
    // Per-role override lookup. `fill_overrides[i]` is the Color to
    // substitute for the i-th fill paint event, when present.
    let mut fill_overrides: std::collections::BTreeMap<usize, Color> =
        std::collections::BTreeMap::new();
    let mut stroke_overrides: std::collections::BTreeMap<usize, Color> =
        std::collections::BTreeMap::new();
    for (role, idx, color) in role_overrides {
        match role {
            PaintRole::Fill => {
                fill_overrides.insert(*idx, color.clone());
            }
            PaintRole::Stroke => {
                stroke_overrides.insert(*idx, color.clone());
            }
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(stream.len());
    let mut fill_count: usize = 0;
    let mut stroke_count: usize = 0;
    let mut applied: usize = 0;

    // Sequential operator walk. `i` is the current cursor; we
    // identify operator boundaries by tokenising forward.
    let mut i = 0;
    while i < stream.len() {
        // Find the next token end ("\n" delimits operations from
        // pdf-writer's `op` emitter; the entire operation's bytes
        // span [start, end] where `stream[end] == b'\n'`).
        let op_start = i;
        let nl = stream[op_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| op_start + p);
        let op_end = match nl {
            Some(p) => p,
            None => stream.len(),
        };
        let op_line = &stream[op_start..op_end];

        // Identify operator (last whitespace-delimited token).
        let op = last_token(op_line);
        match op {
            // Fill scn — three operands + `scn` operator. pdf-writer
            // emits `<r> <g> <b> scn` with one space between tokens.
            // The preceding `<cs> cs` operation set the colour space
            // to svg2pdf's sRGB; we leave it in place (harmless) and
            // overwrite the scn with a `k` op.
            b"scn" => {
                // Only treat as a paint event if there are exactly 3
                // numeric operands (sRGB). Patterns + spots in svg2pdf
                // emit `scn` with a name operand at the end, but we
                // already filtered by the `cs <srgb_name>` predecessor
                // check below.
                let operands = count_numeric_tokens(op_line, b"scn");
                if operands == 3 {
                    let idx = fill_count;
                    fill_count += 1;
                    // Issue 425 — only rewrite when the operands are
                    // the `0 0 0` black carrier usvg substitutes for
                    // the (unparseable-to-svgtypes) non-sRGB value;
                    // anything else means the ordinal mirror diverged
                    // and the safe move is to leave the paint alone.
                    if operands_are_black_carrier(op_line, b"scn") {
                        if let Some(color) = fill_overrides.get(&idx) {
                            let rewritten = emit_paint_operator(
                                color,
                                PaintRole::Fill,
                                spot_registry,
                                output_intent,
                            );
                            // Issue 425 — an empty rewrite means the
                            // colour degraded to plain sRGB: keep the
                            // original line per emit_paint_operator's
                            // contract (and don't count it as applied).
                            if !rewritten.is_empty() {
                                out.extend_from_slice(&rewritten);
                                applied += 1;
                                i = op_end + 1;
                                continue;
                            }
                        }
                    }
                }
                out.extend_from_slice(op_line);
                out.push(b'\n');
                i = op_end + 1;
                continue;
            }
            b"SCN" => {
                let operands = count_numeric_tokens(op_line, b"SCN");
                if operands == 3 {
                    let idx = stroke_count;
                    stroke_count += 1;
                    // Issue 425 — same black-carrier + empty-rewrite
                    // guards as the fill arm. (In practice stroke
                    // overrides no longer reach the plan — usvg drops
                    // non-sRGB strokes entirely — but the guards keep
                    // this arm safe should that ever change.)
                    if operands_are_black_carrier(op_line, b"SCN") {
                        if let Some(color) = stroke_overrides.get(&idx) {
                            let rewritten = emit_paint_operator(
                                color,
                                PaintRole::Stroke,
                                spot_registry,
                                output_intent,
                            );
                            if !rewritten.is_empty() {
                                out.extend_from_slice(&rewritten);
                                applied += 1;
                                i = op_end + 1;
                                continue;
                            }
                        }
                    }
                }
                out.extend_from_slice(op_line);
                out.push(b'\n');
                i = op_end + 1;
                continue;
            }
            _ => {
                out.extend_from_slice(op_line);
                if op_end < stream.len() {
                    out.push(b'\n');
                }
                i = op_end + 1;
            }
        }
    }

    (out, applied)
}

/// Format a single paint operator line for one CMYK / spot override.
///
/// * `Color::Cmyk` (either mode) → `<c> <m> <y> <k> k\n` (fill) or
///   `<c> <m> <y> <k> K\n` (stroke). svg2pdf does not emit `k` / `K`
///   itself; introducing it here overrides the prior `<srgb> cs` so
///   the final state at this point in the stream is `DeviceCMYK`
///   colour space with the operator-supplied components.
///
///   **Issue 452** — only under a CMYK `output_intent`. Under a
///   non-CMYK one there is no CMYK destination profile to interpret
///   those four inks against, so the quadruple goes through the shared
///   [`otisk_color::naive_cmyk_to_rgb_pdf`] inversion and is emitted as
///   `<r> <g> <b> scn` / `SCN` — a three-operand replacement for the
///   black carrier that leaves the preceding svg2pdf `<srgb_cs> cs`
///   operator's colour space in force. This is the SVG-side counterpart
///   of the `is_cmyk` branch every `crate::pdf::content` dispatcher
///   already takes, and it is *not* a degradation of the visual result:
///   the alternative is the black carrier usvg left behind.
///
/// * `Color::Spot` → resolves against the optional `spot_registry`:
///   * Registered ink: emit `<c> <m> <y> <k> k` using the ink's
///     declared `fallback_cmyk` quadruple scaled by the tint. This
///     preserves the spot's intended CMYK identity even though we
///     don't (yet) emit the `/Separation` colour space inside the
///     Form XObject (a follow-up issue widens this to inject a
///     `/CS_<name>` entry into the Form's `/Resources /ColorSpace`
///     dict and emit `<cs> cs <tint> scn` here instead — at which
///     point veraPDF preflight sees the literal Separation entry).
///   * Unregistered ink / no registry: fall back to the spot's
///     declared fallback colour (which itself recurses through this
///     function; `Color::Rgb` falls all the way back to the original
///     scn line because we only generate `k` / `K` operators here).
///
/// * `Color::Named` (unresolved `color(--name ...)`): same fallback
///   logic as Spot. The output-intent ICC registry COULD resolve the
///   named profile to a CMYK target but the SpotColorRegistry isn't
///   the right scope for that lookup; the IccProfileRegistry would
///   need to thread through. Phase 9.1 widens this.
fn emit_paint_operator(
    color: &Color,
    role: PaintRole,
    spot_registry: Option<&otisk_color::SpotColorRegistry>,
    output_intent: OutputIntent,
) -> Vec<u8> {
    let (op, cs_op, scn_op) = match role {
        PaintRole::Fill => ("k", "cs", "scn"),
        PaintRole::Stroke => ("K", "CS", "SCN"),
    };
    if let Some((c, m, y, k, _mode)) = cmyk_components(color) {
        if output_intent.is_cmyk() {
            return format_cmyk_op(c, m, y, k, op);
        }
        // Issue 452 — non-CMYK intent: emit the naive inversion as a
        // three-operand `scn` / `SCN` against svg2pdf's already-active
        // sRGB colour space, rather than an unbacked `k` / `K`.
        let (r, g, b) = otisk_color::naive_cmyk_to_rgb_pdf(c, m, y, k);
        return format!("{r} {g} {b} {scn_op}\n").into_bytes();
    }
    if let Color::Spot {
        name,
        tint,
        fallback,
    } = color
    {
        if let Some(reg) = spot_registry {
            if let Some(ink) = reg.get(name) {
                // Spot resolved. Compute the effective tint (use-site
                // override → ink default → full 1.0) and emit the
                // `/Separation` form: `/CS_<name> cs <tint> scn` for
                // fill, `/CS_<name> CS <tint> SCN` for stroke. The
                // Form XObject's `/Resources /ColorSpace` dict will
                // have the matching `/CS_<name>` Separation array
                // injected by [`rewrite_form_xobject`] so the name
                // resolves at PDF-reader time.
                let tint_rounded = round_milli(tint.unwrap_or(ink.tint));
                // Issue 430 — escape the spot name exactly like the
                // `/CS_<name>` dict key injected by
                // `rewrite_form_xobject` (same `escape_pdf_name`
                // helper) so the content-stream operand resolves
                // against the Resources entry even for names with
                // PDF-delimiter bytes.
                let name_escaped = escape_pdf_name(name);
                return format!(
                    "/CS_{name} {cs}\n{tint} {scn}\n",
                    name = std::str::from_utf8(&name_escaped).unwrap_or(name),
                    cs = cs_op,
                    tint = tint_rounded,
                    scn = scn_op,
                )
                .into_bytes();
            }
        }
        // Unregistered spot — recurse into the parser-supplied
        // fallback. Most fallbacks are `Color::Rgb(...)` which
        // doesn't have CMYK semantics here; the caller (rewriter)
        // sees this as an empty bytes value and keeps the original
        // sRGB scn line, which is the safe degradation path
        // (Issue 425 fixed the caller to actually honour this — it
        // previously deleted the line).
        return emit_paint_operator(fallback, role, spot_registry, output_intent);
    }
    if let Color::Named { fallback, .. } = color {
        // Unresolved `color(--name ...)` — recurse into the declared
        // fallback. Same logic as Spot.
        return emit_paint_operator(fallback, role, spot_registry, output_intent);
    }
    // Color::Rgb / CurrentColor / Mix — no CMYK transformation
    // applies here. Return an empty Vec so the caller falls through
    // to keeping the original sRGB scn line (and does not count the
    // override as applied).
    Vec::new()
}

/// Format the four CMYK components + the `k` / `K` operator into a
/// PDF content-stream byte line. Formatting matches pdf-writer's
/// number emit (which uses `ryu` for floats); for byte-stable output
/// we round to three decimals before formatting so the rewrite is
/// deterministic across runs + cross-runtime (native ↔ WASM).
fn format_cmyk_op(c: f32, m: f32, y: f32, k: f32, op: &str) -> Vec<u8> {
    let (c, m, y, k) = (
        round_milli(c),
        round_milli(m),
        round_milli(y),
        round_milli(k),
    );
    format!("{c} {m} {y} {k} {op}\n").into_bytes()
}

/// Issue 425 — true when every numeric operand on the operator line
/// is exactly `0`, i.e. the line is the degraded **black carrier**
/// (`0 0 0 scn` / `0 0 0 SCN`) usvg emits for paint values svgtypes
/// cannot parse ("Failed to parse fill value: … Fallback to black").
/// Every recoverable non-sRGB declaration (`device-cmyk()` / `cmyk()`
/// / `color()` / `spot-color()`) rides this carrier, so an override
/// whose paired operator carries any other operands is evidence of an
/// analyzer/emitter ordinal divergence — the rewriter then keeps the
/// original line instead of recolouring the wrong element.
fn operands_are_black_carrier(line: &[u8], op_name: &[u8]) -> bool {
    let mut saw_operand = false;
    for tok in line.split(|&b| matches!(b, b' ' | b'\t' | b'\r')) {
        if tok.is_empty() || tok == op_name {
            continue;
        }
        let Some(value) = std::str::from_utf8(tok)
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
        else {
            return false;
        };
        if value != 0.0 {
            return false;
        }
        saw_operand = true;
    }
    saw_operand
}

/// Count the numeric operands preceding `op_name` on the operator
/// line. Used to disambiguate the 3-operand sRGB scn (which we
/// rewrite) from the pattern / spot scn with a name operand (which
/// we leave alone).
fn count_numeric_tokens(line: &[u8], op_name: &[u8]) -> usize {
    let mut count = 0_usize;
    for tok in line.split(|&b| matches!(b, b' ' | b'\t' | b'\r')) {
        if tok.is_empty() {
            continue;
        }
        if tok == op_name {
            continue;
        }
        // Numeric operand: starts with `-` or `0-9` or `.`.
        if let Some(first) = tok.first() {
            if matches!(first, b'-' | b'0'..=b'9' | b'.') {
                count += 1;
                continue;
            }
        }
        // Non-numeric token (e.g. a `/Pattern` name) breaks the
        // count — the line isn't a pure-numeric scn.
        return 0;
    }
    count
}

/// Return the last whitespace-delimited token of a content-stream
/// operation line. PDF operators are always trailing (operands
/// first); this is the operator's name.
fn last_token(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && matches!(line[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !matches!(line[start - 1], b' ' | b'\t' | b'\r' | b'\n') {
        start -= 1;
    }
    &line[start..end]
}

/// Search for a subslice. Returns the offset of the first occurrence.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Render a `Ref` as its underlying integer. pdf-writer 0.14 doesn't
/// expose `Ref::get`; we go through `Debug` to extract it (the format
/// is `Ref(N)` — see [`emit_logo_svg_form_xobject_no_collisions`] which
/// uses the same trick).
fn image_root_ref_to_int(r: Ref) -> i32 {
    let s = format!("{r:?}");
    s.strip_prefix("Ref(")
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_svg::{decode, SvgCascade};
    use pdf_writer::Pdf;

    /// Minimal well-formed SVG — 10×10 viewport, single rectangle.
    const TINY_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10" fill="red"/>
    </svg>"##;

    /// Slightly larger SVG with a path + multiple fills — mimics a
    /// logo. Exercises path emit + ResourceContainer init in svg2pdf,
    /// surfaces any chunk-internal ref the renumberer would miss.
    const LOGO_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <rect x="0" y="0" width="100" height="100" fill="#1e3a8a"/>
        <path d="M 20 50 L 50 20 L 80 50 L 50 80 Z" fill="#fbbf24"/>
        <circle cx="50" cy="50" r="10" fill="#dc2626"/>
    </svg>"##;

    fn decode_helper(bytes: &[u8]) -> SvgDocument {
        let cascade = SvgCascade::default();
        let fontdb = fontdb::Database::new();
        decode(bytes, &cascade, fontdb).expect("SVG must parse")
    }

    /// Form XObject splice doesn't crash on a minimal SVG. After the
    /// splice the engine's PDF chunk carries at least one indirect
    /// object (the Form XObject itself), and the pre-allocated image
    /// ref now resolves to one of those objects.
    #[test]
    fn emit_minimal_svg_form_xobject() {
        let doc = decode_helper(TINY_SVG);
        // Simulate the engine's allocator state: catalog/page tree/
        // page/contents/info/metadata/icc + one image ref consumed.
        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources::default(),
        )
        .expect("Form XObject splice must succeed");
        // After the splice the chunk must contain at least one ref —
        // the Form XObject root. svg2pdf always emits >= 2 (root + an
        // ICC profile for sRGB) so this is a loose lower bound.
        let refs: Vec<_> = pdf.refs().collect();
        assert!(
            !refs.is_empty(),
            "splice must produce at least one indirect object"
        );
        // The engine's pre-allocated image_root ref must appear in
        // the chunk's ref list — that's the proof the renumber map
        // landed the root on the engine slot.
        assert!(
            refs.iter().any(|r| r == &image_root),
            "renumbered root Ref must appear in the spliced chunk; refs={refs:?}, want={image_root:?}",
        );
    }

    /// Form XObject splice on a more complex SVG with multiple paths
    /// and a circle. Tests that the renumber map handles many internal
    /// refs without collisions.
    #[test]
    fn emit_logo_svg_form_xobject_no_collisions() {
        let doc = decode_helper(LOGO_SVG);
        let mut alloc = Allocator::new();
        for _ in 0..15 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let alloc_next_before = alloc.next;
        let mut pdf = Pdf::new();
        emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources::default(),
        )
        .expect("logo Form XObject splice must succeed");
        // Refs in the spliced chunk must all be >= image_root.0
        // (the engine pre-allocated all lower numbers; collision
        // would corrupt the xref table).
        let refs: Vec<_> = pdf.refs().collect();
        assert!(
            refs.iter().all(|r| {
                // Ref's inner is private; format-Debug to compare.
                let s = format!("{r:?}");
                let num: i32 = s
                    .strip_prefix("Ref(")
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                num >= 16
            }),
            "all spliced refs must be in the engine tail allocator range; \
             refs={refs:?}",
        );
        // The allocator must have bumped — svg2pdf always allocates at
        // least one extra ref (the sRGB ICC profile written via
        // `write_global_objects`).
        assert!(
            alloc.next > alloc_next_before,
            "allocator must bump past pre-emit cursor; was {alloc_next_before}, now {next}",
            next = alloc.next,
        );
    }

    /// Issue 262 (Phase 9) — an SVG with `device-cmyk(...)` fill
    /// produces a Form XObject whose decompressed content stream
    /// contains a literal `k` operator (DeviceCMYK fill). The
    /// pre-Issue-262 baseline emitted `scn` against an sRGB color
    /// space — the rewrite path replaces that with the engine's
    /// CMYK quadruple verbatim.
    ///
    /// Issue 452 — pinned under a **FOGRA39** intent, the only one that
    /// backs a `k` operator; the sRGB arm is
    /// [`issue452_fill_override_under_srgb_emits_scn_not_k`].
    #[test]
    fn issue262_device_cmyk_fill_emits_k_operator() {
        let cmyk_svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let doc = decode_helper(cmyk_svg);
        assert!(
            !doc.cmyk_recovery.is_empty(),
            "decode must capture the device-cmyk override; got plan={:?}",
            doc.cmyk_recovery
        );
        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Fogra39,
            &EmitResources::default(),
        )
        .expect("Form XObject splice with CMYK recovery must succeed");
        let bytes = pdf.finish();
        // Find the rewritten Form XObject's stream — the chunk lives
        // inside `bytes`. Locate the `<image_root> 0 obj` header, then
        // the `stream\n` boundary, then decompress.
        let header_int = image_root_ref_to_int(image_root);
        let header = format!("{header_int} 0 obj");
        let obj_off = find_subslice(&bytes, header.as_bytes())
            .expect("Form XObject indirect must exist after splice");
        let stream_off = find_subslice(&bytes[obj_off..], b"stream\n")
            .expect("Form XObject must carry a stream")
            + obj_off;
        let endstream_off = find_subslice(&bytes[stream_off..], b"\nendstream")
            .expect("Form XObject stream must terminate")
            + stream_off;
        let payload_start = stream_off + b"stream\n".len();
        let payload_end = endstream_off;
        let compressed = &bytes[payload_start..payload_end];
        let decompressed = miniz_oxide::inflate::decompress_to_vec_zlib(compressed)
            .expect("Form XObject stream is zlib-compressed");
        // The decompressed content stream must contain a `k` operator
        // — the proof that Approach A's content-stream rewrite ran.
        // We grep for `\nk\n` / ` k\n` (space-prefixed) because PDF
        // operator lines end with `\n` per pdf-writer's emit and
        // operators are always preceded by at least one operand.
        let contains_k = decompressed
            .windows(3)
            .any(|w| w == b" k\n" || w == b"\nk\n")
            || decompressed.ends_with(b" k");
        assert!(
            contains_k,
            "Form XObject content stream missing `k` operator after recovery; \
             decompressed bytes (lossy): {:?}",
            String::from_utf8_lossy(&decompressed)
        );
    }

    /// Locate + decompress the root Form XObject's content stream
    /// after a splice. Shared by the Issue 262/425 rewrite tests.
    fn extract_form_stream(bytes: &[u8], image_root: Ref) -> Vec<u8> {
        let header_int = image_root_ref_to_int(image_root);
        let header = format!("{header_int} 0 obj");
        let obj_off = find_subslice(bytes, header.as_bytes())
            .expect("Form XObject indirect must exist after splice");
        let stream_off = find_subslice(&bytes[obj_off..], b"stream\n")
            .expect("Form XObject must carry a stream")
            + obj_off;
        let endstream_off = find_subslice(&bytes[stream_off..], b"\nendstream")
            .expect("Form XObject stream must terminate")
            + stream_off;
        let payload_start = stream_off + b"stream\n".len();
        miniz_oxide::inflate::decompress_to_vec_zlib(&bytes[payload_start..endstream_off])
            .expect("Form XObject stream is zlib-compressed")
    }

    /// Issue 425 (a) — the inverted-pairing repro end-to-end. An SVG
    /// mixing plain sRGB fills with device-cmyk + spot fills must
    /// rewrite exactly paint events 1 and 3 (document order): the
    /// `red` / `blue` scn lines survive byte-identical, the cmyk rect
    /// becomes a `k` operator, the registered spot becomes the
    /// `/CS_<name> cs <tint> scn` Separation form — in that order.
    ///
    /// Issue 452 — pinned under an explicit **FOGRA39** intent, which is
    /// the condition under which a `k` operator is backed. The sRGB
    /// counterpart is
    /// [`issue452_mixed_srgb_and_cmyk_under_srgb_emits_no_cmyk`].
    #[test]
    fn issue425_mixed_srgb_and_cmyk_rewrites_correct_paint_events() {
        let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 10">
            <rect width="10" height="10" fill="red"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
            <rect x="20" width="10" height="10" fill="blue"/>
            <rect x="30" width="10" height="10" fill="spot-color(--accent)"/>
        </svg>"##;
        let doc = decode_helper(svg);
        assert_eq!(doc.cmyk_recovery.overrides.len(), 2);

        let mut inks = std::collections::BTreeMap::new();
        inks.insert(
            "accent".to_owned(),
            otisk_color::SpotInk {
                name: "accent".to_owned(),
                ink_name: "Accent Ink".to_owned(),
                tint: 1.0,
                fallback_rgb: otisk_color::Rgb::new(228, 0, 43),
                fallback_cmyk: [0.0, 1.0, 0.81, 0.11],
            },
        );
        let registry = otisk_color::SpotColorRegistry::from_btree_inks(inks);

        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        let outcome = emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Fogra39,
            &EmitResources {
                spot_registry: Some(&registry),
                ..EmitResources::default()
            },
        )
        .expect("splice with recovery must succeed");
        assert_eq!(outcome.overrides_applied, 2, "both fills must rewrite");

        let pdf_bytes = pdf.finish();
        let stream = extract_form_stream(&pdf_bytes, image_root);
        let text = String::from_utf8_lossy(&stream);

        // The plain sRGB paints survive byte-identical.
        let red = find_subslice(&stream, b"1 0 0 scn\n").expect("red scn must survive");
        let blue = find_subslice(&stream, b"0 0 1 scn\n").expect("blue scn must survive");
        // The device-cmyk rect becomes a DeviceCMYK `k` operator…
        let cmyk = find_subslice(&stream, b"0 1 1 0 k\n").expect("cmyk k operator missing");
        // …and the spot rect the Separation form.
        let spot =
            find_subslice(&stream, b"/CS_accent cs\n1 scn\n").expect("spot Separation scn missing");
        // No black carrier remains (both carriers were rewritten).
        assert!(
            find_subslice(&stream, b"0 0 0 scn").is_none(),
            "no degraded black carrier may remain; stream: {text}"
        );
        // Document order: red < cmyk < blue < spot.
        assert!(
            red < cmyk && cmyk < blue && blue < spot,
            "paint events out of document order: red={red} cmyk={cmyk} blue={blue} spot={spot}\n{text}"
        );
        // The Separation alternate is the CMYK one at this intent.
        assert!(
            find_subslice(
                &pdf_bytes,
                b"/CS_accent [/Separation /Accent#20Ink /DeviceCMYK"
            )
            .is_some(),
            "FOGRA39: the injected Separation must keep its /DeviceCMYK alternate; pdf: {}",
            String::from_utf8_lossy(&pdf_bytes),
        );
    }

    /// Issue 452 — the same SVG under the **default sRGB** intent. The
    /// `device-cmyk()` rect must NOT become a `k` operator (nothing
    /// backs those four plates) and the spot ink's injected
    /// `/Separation` must take a `/DeviceRGB` alternate. Ordering, the
    /// surviving sRGB paints and the black-carrier elimination are all
    /// unchanged — only the device space moves.
    #[test]
    fn issue452_mixed_srgb_and_cmyk_under_srgb_emits_no_cmyk() {
        let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 10">
            <rect width="10" height="10" fill="red"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
            <rect x="20" width="10" height="10" fill="blue"/>
            <rect x="30" width="10" height="10" fill="spot-color(--accent)"/>
        </svg>"##;
        let doc = decode_helper(svg);

        let mut inks = std::collections::BTreeMap::new();
        inks.insert(
            "accent".to_owned(),
            otisk_color::SpotInk {
                name: "accent".to_owned(),
                ink_name: "Accent Ink".to_owned(),
                tint: 1.0,
                fallback_rgb: otisk_color::Rgb::new(228, 0, 43),
                fallback_cmyk: [0.0, 1.0, 0.81, 0.11],
            },
        );
        let registry = otisk_color::SpotColorRegistry::from_btree_inks(inks);

        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        let outcome = emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources {
                spot_registry: Some(&registry),
                ..EmitResources::default()
            },
        )
        .expect("splice with recovery must succeed");
        assert_eq!(
            outcome.overrides_applied, 2,
            "both fills must still rewrite"
        );

        let pdf_bytes = pdf.finish();
        let stream = extract_form_stream(&pdf_bytes, image_root);
        let text = String::from_utf8_lossy(&stream);

        // device-cmyk(0 1 1 0) → (1-0)(1-0)=1, (1-1)(1-0)=0, (1-1)(1-0)=0.
        let rgb = find_subslice(&stream, b"1 0 0 scn\n");
        assert!(
            rgb.is_some(),
            "the cmyk rect must become the inverted sRGB scn; stream: {text}"
        );
        assert!(
            find_subslice(&stream, b" k\n").is_none() && find_subslice(&stream, b"\nk\n").is_none(),
            "no DeviceCMYK `k` operator may survive under an sRGB intent; stream: {text}"
        );
        assert!(
            find_subslice(&stream, b"0 0 0 scn").is_none(),
            "no degraded black carrier may remain; stream: {text}"
        );
        assert!(
            find_subslice(&stream, b"/CS_accent cs\n1 scn\n").is_some(),
            "the spot fill must still take the Separation form; stream: {text}"
        );
        assert!(
            find_subslice(
                &pdf_bytes,
                b"/CS_accent [/Separation /Accent#20Ink /DeviceRGB"
            )
            .is_some(),
            "sRGB: the injected Separation alternate must be /DeviceRGB; pdf: {}",
            String::from_utf8_lossy(&pdf_bytes),
        );
        assert!(
            find_subslice(&pdf_bytes, b"/DeviceCMYK").is_none(),
            "no /DeviceCMYK colour-space object may survive; pdf: {}",
            String::from_utf8_lossy(&pdf_bytes),
        );
    }

    /// Issue 430 — a spot name carrying a PDF delimiter byte (space)
    /// must be `#xx`-escaped identically in the Form XObject's
    /// `/Resources /ColorSpace` dict KEY and in the content-stream
    /// `cs` operand, so the name resolves at PDF-reader time and the
    /// raw delimiter never corrupts the dict / stream.
    #[test]
    fn issue430_spot_name_with_space_escapes_key_and_operand() {
        // Issue 452 — pinned at FOGRA39 so the asserted `/Separation`
        // prefix keeps its historic `/DeviceCMYK` alternate; the
        // escaping contract this test owns is intent-independent.
        let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="spot-color(--accent)"/>
        </svg>"##;
        let mut doc = decode_helper(svg);

        // Rewrite the plan's spot override to a registry key with a
        // space — CSS escaped idents (`--accent\ ink`) can carry one,
        // and the registry key is an arbitrary author string.
        let mut plan = (*doc.cmyk_recovery).clone();
        for ov in &mut plan.overrides {
            if let Color::Spot { name, .. } = &mut ov.color {
                *name = "accent ink".to_owned();
            }
        }
        doc.cmyk_recovery = std::sync::Arc::new(plan);

        let mut inks = std::collections::BTreeMap::new();
        inks.insert(
            "accent ink".to_owned(),
            otisk_color::SpotInk {
                name: "accent ink".to_owned(),
                ink_name: "Accent Ink".to_owned(),
                tint: 1.0,
                fallback_rgb: otisk_color::Rgb::new(228, 0, 43),
                fallback_cmyk: [0.0, 1.0, 0.81, 0.11],
            },
        );
        let registry = otisk_color::SpotColorRegistry::from_btree_inks(inks);

        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        let outcome = emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Fogra39,
            &EmitResources {
                spot_registry: Some(&registry),
                ..EmitResources::default()
            },
        )
        .expect("splice with recovery must succeed");
        assert_eq!(outcome.overrides_applied, 1, "spot fill must rewrite");

        let bytes = pdf.finish();
        // Dict key — `#20`-escaped, with the ink colorant escaped the
        // same way.
        assert!(
            find_subslice(&bytes, b"/CS_accent#20ink [/Separation /Accent#20Ink").is_some(),
            "Separation dict key must be #xx-escaped; pdf (lossy): {}",
            String::from_utf8_lossy(&bytes)
        );
        // Content-stream operand — identical escaping, so key ==
        // operand and the name resolves.
        let stream = extract_form_stream(&bytes, image_root);
        assert!(
            find_subslice(&stream, b"/CS_accent#20ink cs\n1 scn\n").is_some(),
            "cs operand must use the same #xx escaping; stream: {}",
            String::from_utf8_lossy(&stream)
        );
        // The raw (unescaped) name must appear nowhere — a literal
        // space inside a Name token terminates it.
        assert!(
            find_subslice(&bytes, b"/CS_accent ink").is_none(),
            "raw spot name must not leak into the dict"
        );
        assert!(
            find_subslice(&stream, b"/CS_accent ink").is_none(),
            "raw spot name must not leak into the content stream"
        );
    }

    /// Issue 425 (b) — fill + stroke on the same element with only
    /// the fill overridden: the sRGB stroke's `SCN` survives
    /// byte-identical while the fill is rewritten to `k` (Issue 452:
    /// under a CMYK intent; see the sRGB sibling below).
    #[test]
    fn issue425_fill_override_leaves_srgb_stroke_untouched() {
        let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12">
            <rect x="1" y="1" width="10" height="10"
                  fill="device-cmyk(0 1 1 0)" stroke="blue" stroke-width="2"/>
        </svg>"##;
        let doc = decode_helper(svg);
        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        let outcome = emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Fogra39,
            &EmitResources::default(),
        )
        .expect("splice with recovery must succeed");
        assert_eq!(outcome.overrides_applied, 1);

        let stream = extract_form_stream(&pdf.finish(), image_root);
        assert!(
            find_subslice(&stream, b"0 0 1 SCN\n").is_some(),
            "blue stroke SCN must survive; stream: {}",
            String::from_utf8_lossy(&stream)
        );
        assert!(
            find_subslice(&stream, b"0 1 1 0 k\n").is_some(),
            "fill must rewrite to k; stream: {}",
            String::from_utf8_lossy(&stream)
        );
    }

    /// Issue 452 — the sRGB sibling of the test above. The stroke still
    /// survives byte-identical; the fill becomes the inverted sRGB
    /// `scn` rather than an unbacked `k`.
    #[test]
    fn issue452_fill_override_under_srgb_emits_scn_not_k() {
        let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12">
            <rect x="1" y="1" width="10" height="10"
                  fill="device-cmyk(0 1 1 0)" stroke="blue" stroke-width="2"/>
        </svg>"##;
        let doc = decode_helper(svg);
        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let image_root = alloc.bump();
        let mut pdf = Pdf::new();
        let outcome = emit_svg_form_xobject(
            &doc,
            image_root,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources::default(),
        )
        .expect("splice with recovery must succeed");
        assert_eq!(outcome.overrides_applied, 1);

        let stream = extract_form_stream(&pdf.finish(), image_root);
        let text = String::from_utf8_lossy(&stream);
        assert!(
            find_subslice(&stream, b"0 0 1 SCN\n").is_some(),
            "blue stroke SCN must survive; stream: {text}"
        );
        assert!(
            find_subslice(&stream, b"1 0 0 scn\n").is_some(),
            "fill must rewrite to the inverted sRGB scn; stream: {text}"
        );
        assert!(
            find_subslice(&stream, b" k\n").is_none(),
            "no `k` operator under an sRGB intent; stream: {text}"
        );
    }

    /// Issue 425 (c) — an unregistered spot whose fallback is plain
    /// RGB degrades to an EMPTY rewrite; the rewriter must keep the
    /// original `scn` line and must NOT count the override as
    /// applied. (Pre-425 the caller deleted the line and bumped
    /// `applied`, leaving the element painted with stale colour
    /// state.)
    #[test]
    fn issue425_rgb_degraded_override_keeps_original_scn_line() {
        let stream: &[u8] = b"q\n/cs0 cs\n0 0 0 scn\n0 0 m\n10 0 l\nf\nQ\n";
        let overrides = vec![(
            PaintRole::Fill,
            0_usize,
            Color::Spot {
                name: "nope".to_owned(),
                tint: None,
                fallback: Box::new(Color::Rgb(otisk_color::Rgb::new(228, 0, 43))),
            },
        )];
        // No registry → the spot cannot resolve → fallback Rgb →
        // empty rewrite → keep the line. Issue 452: at BOTH intents —
        // the degradation path never had a CMYK identity to gate.
        for intent in [OutputIntent::Fogra39, OutputIntent::Srgb] {
            let (rewritten, applied) = rewrite_content_stream(stream, &overrides, None, intent);
            assert_eq!(
                applied, 0,
                "{intent:?}: RGB-degraded override must not count as applied"
            );
            assert_eq!(
                rewritten,
                stream,
                "{intent:?}: stream must be byte-identical; got: {}",
                String::from_utf8_lossy(&rewritten)
            );
        }
    }

    /// Issue 425 — the black-carrier guard: an override whose paired
    /// paint event does NOT carry the `0 0 0` degraded-black operands
    /// signals an ordinal mismatch; the rewriter keeps the original
    /// line instead of recolouring the wrong element.
    #[test]
    fn issue425_non_black_carrier_is_left_untouched() {
        let stream: &[u8] = b"q\n/cs0 cs\n1 0 0 scn\n0 0 m\n10 0 l\nf\nQ\n";
        let overrides = vec![(
            PaintRole::Fill,
            0_usize,
            Color::Cmyk {
                c: 0.0,
                m: 1.0,
                y: 1.0,
                k: 0.0,
                mode: otisk_style::css::value::CmykMode::Device,
            },
        )];
        // Issue 452 — the guard is intent-independent: neither the CMYK
        // nor the RGB rewrite may fire on a mispaired ordinal.
        for intent in [OutputIntent::Fogra39, OutputIntent::Srgb] {
            let (rewritten, applied) = rewrite_content_stream(stream, &overrides, None, intent);
            assert_eq!(applied, 0, "{intent:?}: mispaired override must not apply");
            assert_eq!(
                rewritten, stream,
                "{intent:?}: red scn must survive byte-identical"
            );
        }
    }

    /// Two splices into the same Pdf produce independent ref sets —
    /// the renumber map is rebuilt per call, so an internal ref the
    /// chunk happens to reuse doesn't collide with the first splice.
    #[test]
    fn two_splices_share_no_refs() {
        let doc_a = decode_helper(TINY_SVG);
        let doc_b = decode_helper(LOGO_SVG);
        let mut alloc = Allocator::new();
        for _ in 0..7 {
            let _ = alloc.bump();
        }
        let root_a = alloc.bump();
        let mut pdf = Pdf::new();
        emit_svg_form_xobject(
            &doc_a,
            root_a,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources::default(),
        )
        .expect("first splice must succeed");
        let after_first = alloc.next;
        let root_b = alloc.bump();
        emit_svg_form_xobject(
            &doc_b,
            root_b,
            &mut alloc,
            &mut pdf,
            OutputIntent::Srgb,
            &EmitResources::default(),
        )
        .expect("second splice must succeed");
        // Both root Refs must appear in the chunk's ref list.
        let refs: Vec<_> = pdf.refs().collect();
        assert!(refs.iter().any(|r| r == &root_a));
        assert!(refs.iter().any(|r| r == &root_b));
        // And no duplicate Ref appeared — pdf-writer would refuse the
        // duplicate write, so this is a sanity check on our renumber
        // logic. (We sort + walk vs. a Set because Ref doesn't impl
        // Hash in pdf-writer 0.14.)
        let mut nums: Vec<i32> = refs
            .iter()
            .map(|r| {
                let s = format!("{r:?}");
                s.strip_prefix("Ref(")
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
            })
            .collect();
        nums.sort_unstable();
        let original_len = nums.len();
        nums.dedup();
        assert_eq!(
            nums.len(),
            original_len,
            "duplicate Refs after two-splice — renumber map collision",
        );
        // Bumped past second-splice cursor too.
        assert!(alloc.next > after_first);
    }
}
