//! Engine configuration + error surface (RenderOptions, ColorProfile,
//! ResourceLimits, PreflightLevel, RenderError).
//!
//! A low-tier crate: the pdf emitter, pagination, and pipeline all consume
//! these config/error types, so they live below those layers. Re-exported
//! from the engine root as `otisk::{options, error}` (and the flattened
//! `otisk::{RenderOptions, ColorProfile, RenderError, …}`).

pub mod error;
pub mod options;
