//! Fuzz target: `ttf_parser::Face::parse`.
//!
//! SPECIFICATION.md §9.10 names the font parser as one of the three
//! coverage-guided fuzz targets. Unlike the HTML and CSS targets, the
//! engine itself just hands raw bytes to `ttf-parser` (see
//! `crates/otisk/src/text/loader.rs`); the upstream crate IS the fuzz
//! subject. Pinning the same version the engine compiles against
//! (`ttf-parser = 0.25`) ensures any crash we find is reproducible
//! against the shipped binary.
//!
//! Input shape: arbitrary bytes — no UTF-8 conversion. Font files are
//! binary; the whole point of the target is to feed garbage tables, bogus
//! offsets, and overflowing length fields and check that parsing them
//! returns `Err` rather than panicking.
//!
//! If `Face::parse` succeeds we widen coverage by touching a handful of
//! cheap methods (`tables`, `glyph_index`) so the fuzzer keeps inputs
//! that reach deeper into the table parsers, not just the header.
//!
//! Acceptance per §11.1: no panic over 10M+ iterations. Phase 1 stands the
//! target up; iterations accumulate via the `fuzz-short` CI job + future
//! nightly long-run.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(face) = ttf_parser::Face::parse(data, 0) {
        // Touch a few cheap accessors to keep inputs that exercise the
        // table parsers, not just the directory header. We deliberately
        // ignore every return value — the goal is reachable code, not
        // assertable output.
        let _ = face.tables();
        let _ = face.glyph_index('A');
        let _ = face.units_per_em();
        let _ = face.global_bounding_box();
    }
});
