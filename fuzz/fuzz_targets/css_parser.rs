//! Fuzz target: `otisk::style::parse_stylesheet`.
//!
//! SPECIFICATION.md §9.10 fuzzing scope. The CSS parser is built on top of
//! Servo's `cssparser` (`crates/otisk/src/style/css/parse.rs`); like the
//! HTML target, the upstream tokenizer is well-tested but our property
//! parsers, declaration block handling, and `@font-face` source list
//! resolution are not — they're prime fuzz territory.
//!
//! Acceptance: no panic on well-formed input over 10M+ iterations (§11.1).
//! Phase 1 scaffolds the target; long-run accumulates over project lifetime.
//!
//! Input shape: `parse_stylesheet` takes `&str`. Non-UTF8 inputs are
//! dropped (CSS specs assume UTF-8 unless a `@charset` says otherwise;
//! the bytes-to-text decoder isn't part of this engine's surface).

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    // `parse_stylesheet` returns a `Stylesheet`; like the HTML parser, it
    // must never panic on any input. The cascade / selector matching
    // layers are exercised indirectly when malformed selectors fall back
    // to the upstream error path.
    let _ = otisk::style::parse_stylesheet(input);
});
