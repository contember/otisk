//! SVG → PDF emit tier.
//!
//! These two modules are the *high-tier* half of SVG handling: unlike
//! the `svg` decode core (parse bytes → `SvgDocument`, which depends only
//! on the leaf crates), they consume the PDF emitter (`crate::pdf`), the
//! box tree (`crate::box_tree`), and per-thread pipeline state — so they
//! live above the box tree, not beside the decoder. Keeping them out of
//! the `svg` module is what lets the decode core become the standalone
//! `otisk-svg` crate.
//!
//! * [`mod@emit`] — Issue 253 (Phase 8) Form-XObject splice: turn each
//!   `SvgDocument` carrier into a renumbered Form XObject in the engine's
//!   PDF (`to_chunk` → `Pdf::extend`).
//! * [`mod@font_dedup`] — Issue 264 (Phase 9) cross-pipeline font subset
//!   dedup for svg2pdf's `embed_text:true` emit path: the glyph-collection
//!   pre-pass + the per-face external-handoff map used at emit time.

pub mod emit;
pub mod font_dedup;
