//! PDF/X-4 emitter for otisk.
//!
//! The top of the rendering stack below the engine pipeline: serialises
//! assembled pages into a deterministic PDF. Two sibling module trees,
//! kept in one crate because they are mutually dependent (the emitter
//! splices SVG Form XObjects; the SVG tier reuses the emitter's ref
//! allocator + font subsetter):
//!
//! * [`mod@pdf`] — the core emitter (content streams, font subsetting,
//!   ICC/OutputIntent, preflight, optional compressed object streams).
//! * [`mod@svg_emit`] — the SVG -> PDF Form-XObject splice + cross-pipeline
//!   font subset dedup.
//! * [`mod@pdfimg_emit`] — the source-PDF -> Form-XObject splice for
//!   `<img src="logo.pdf">`, the writing half of `otisk-pdfsrc`.

pub mod pdf;
pub mod pdfimg_emit;
pub mod svg_emit;
