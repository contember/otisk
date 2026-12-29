//! Fuzz target: `otisk::dom::parse_html`.
//!
//! SPECIFICATION.md §9.10 calls for coverage-guided fuzzing of every parser
//! that touches untrusted input. The HTML parser is the widest external
//! surface — `html5ever` itself is hardened, but we drive it through a
//! custom `TreeSink` (`crates/otisk/src/dom/parse.rs`) that owns an arena
//! `Vec<Node>`; bugs at that boundary (arena indexing, namespace handling,
//! reparented adoption-agency nodes) are exactly what coverage-guided
//! fuzzing finds best.
//!
//! Acceptance: no panic on well-formed input over 10M+ iterations (see
//! §11.1). Phase 1 stands the target up; the iteration count accumulates
//! over the project lifetime in the `fuzz-short` CI job plus a future
//! nightly long-run job (TODO — Issue 28+).
//!
//! Input shape: `parse_html` takes `&str`. Non-UTF8 inputs are dropped
//! early — they are not an interesting fuzz axis for an HTML parser whose
//! contract is "string in, DOM out" (the byte-level decoder lives further
//! out, behind the asset resolver in spec §3.7). Dropping early also gives
//! the fuzzer a clean signal: every retained input has actually exercised
//! the parser.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    // `parse_html` returns a `Document` and must never panic. We discard
    // the result; coverage feedback comes from libFuzzer instrumenting
    // the parser itself.
    let _ = otisk::dom::parse_html(input);
});
