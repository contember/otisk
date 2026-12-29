//! Issue 20: PDF 1.7 RGB emitter.
//!
//! Produces the **structural skeleton** of a single-page PDF — header,
//! catalog, page tree, one page with `/MediaBox`, embedded subsetted
//! fonts, info dict, deterministic file ID, trailer. The content stream
//! (`/Contents`) is supplied by the caller as a pre-built `&[u8]`; Issue
//! 21 produces the real fragment-to-operators encoding on top of this
//! seam. The split lets Issue 22 wire the two passes together cleanly.
//!
//! Scope (per `SPECIFICATION.md` §7 Fáze 1):
//!
//! * PDF 1.7, RGB colour only. No `/OutputIntent`, no ICC, no XMP
//!   `pdfxid:`, no `/Trapped`, no Trim/Bleed boxes — those are Phase 4/5.
//! * Font embedding **and** subsetting via the `subsetter` crate, pulled
//!   forward against §7's "basic font embedding (no subsetting yet)" —
//!   Phase 0's `spike-pdfx4` already proved it (logged in DEVIATIONS.md).
//! * Deterministic byte output: identical input → byte-identical PDF.
//!   File ID is FNV-1a over the title; dates come from a configured
//!   epoch (`EmitOptions::source_date_epoch`), not the system clock;
//!   stream compression goes through one encoder at one pinned level
//!   (`otisk-deflate`), so the output bytes are the same on every target.
//!
//! Reference implementation: `archive/phase0-spikes/spike-pdfx4/src/main.rs`. The
//! Phase 1 emitter is a strict subset — same determinism patterns, same
//! font writing, with the PDF/X-4 specifics (OutputIntent, ICC stream,
//! Separation colour space, XMP) stripped out.

pub mod content;
pub mod date;
// The zlib encoder lives in the `otisk-deflate` leaf crate so the image
// decode tier can compress without depending upward on `pdf`.
// Re-exported here so `crate::pdf::deflate::encode` reference sites across
// the emitter resolve unchanged.
pub use otisk_deflate as deflate;
pub mod emit;
#[cfg(feature = "compressed-objstm")]
pub mod objstm_post;
pub mod preflight;
pub mod refs;
pub mod shadow;
pub mod subset;
pub mod subset_rewriter;
pub mod xmp;

#[cfg(test)]
mod tests;

pub use content::{
    blend_group_xobject_name, blend_mode_gs_name, build_content_stream, collect_used_glyphs,
    BlackPolicy, BlendGroupStream, ContentStreamOptions, OverprintGState, PageContentStream,
    WritingModeSubtree,
};
pub use emit::{
    annotation_subtype_is_pdfx4_allowed, emit, populate_transparency_group,
    validate_no_forbidden_annotations, ConformanceTarget, EmitOptions, EmitResources,
    GroupColorSpace, OutputIntent, PDFX4_ALLOWED_ANNOTATION_SUBTYPES,
    PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES,
};
pub use preflight::{
    run_preflight, run_preflight_with_conformance, PreflightLevel, PreflightPageGeometry,
    PreflightReport, Rule as PreflightRule, Warning as PreflightWarning,
};
pub use shadow::{
    build_shadow_images, build_shadow_images_with_intent, shadow_padded_dims, shadow_rasterises,
    EncodedShadowImage, ShadowColorSpace,
};
pub use subset::{
    subset, subset_all_fonts, subset_all_fonts_with_axes, subset_with_axes, SubsetResult,
};

#[cfg(feature = "compressed-objstm")]
pub use objstm_post::rebuild_with_objstm;
