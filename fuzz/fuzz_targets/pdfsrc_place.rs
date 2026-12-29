//! Fuzz target: `otisk_pdfsrc` — the source-PDF reader behind
//! `<img src="logo.pdf">`.
//!
//! SPECIFICATION.md §9.10 fuzzing scope. This is the engine's newest and
//! largest untrusted-input parser, and unlike the HTML / CSS / font
//! targets there is no upstream crate absorbing the malformed bytes
//! first: `lopdf` cannot be built for `wasm32-unknown-unknown`, so the
//! reader is the engine's own, top to bottom. Everything an attacker
//! controls flows through it:
//!
//! * **The object scan** — `N G obj … endobj` located by a byte search,
//!   with the object and generation numbers read *backwards* from the
//!   keyword. Every index there is an attacker-chosen offset.
//! * **Stream extents** — a `/Length` that is absent, indirect, negative
//!   or a lie, recovered by an `endstream` search that must not run off
//!   the buffer or hand back an out-of-order range.
//! * **The COS lexer** — nested arrays and dictionaries (depth-capped),
//!   literal strings with `\` escapes and unbalanced parentheses, hex
//!   strings with odd digit counts, and numbers like `--3.4.5`.
//! * **Object streams** — a Flate payload whose `/N` and `/First` are
//!   attacker-chosen, decompressed under an explicit ceiling, then
//!   re-parsed as a header of offsets that may point anywhere.
//! * **Filters** — Flate, LZW (a variable-code-width table walk),
//!   RunLength, ASCIIHex, ASCII85, and the PNG/TIFF predictors, all with
//!   attacker-chosen `/Colors`, `/BitsPerComponent` and `/Columns`.
//! * **The page tree** — `/Kids` graphs with cycles, `/Parent` chains
//!   with cycles, inherited attributes resolved by walking upward.
//! * **The reachability walk** — an arbitrary object graph, possibly
//!   cyclic, copied into the output.
//!
//! Contract under fuzz: **never panic, never recurse without a depth cap,
//! never allocate before the bounds are proven.** Malformed input must
//! come back as `Err(PdfSourceError)`, which is what the caller already
//! handles by dropping the image and raising `W0039 PdfImageRejected`.
//!
//! `place(0)` is driven as well as `parse`, because the box/matrix
//! arithmetic, the content-stream concatenation, the audit's content
//! tokeniser (including its inline-image skip) and the resource-graph
//! walk all live behind it and none of them run during `parse`.
//!
//! Acceptance: no panic on any input over 10M+ iterations (§11.1).

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The sniff runs on every asset the engine fetches, PDF or not, so it
    // is part of what must not misbehave.
    let _ = otisk_pdfsrc::is_pdf(data);

    let Ok(source) = otisk_pdfsrc::PdfSource::parse(data) else {
        return;
    };
    // A document that parsed must report a page count that `place` agrees
    // with: page 0 resolves or errors, and one past the end always errors.
    let count = source.page_count();
    if let Ok(placed) = source.place(0) {
        // The invariants the emitter relies on. A violated one here is a
        // wrong-output bug the emitter would turn into a broken PDF.
        assert!(placed.bbox[2] > placed.bbox[0]);
        assert!(placed.bbox[3] > placed.bbox[1]);
        assert!(placed.width_pt > 0.0 && placed.width_pt.is_finite());
        assert!(placed.height_pt > 0.0 && placed.height_pt.is_finite());
        assert!(matches!(placed.rotate, 0 | 90 | 180 | 270));
        assert!(placed.matrix.iter().all(|v| v.is_finite()));
        let _ = placed.audit.summary();
    }
    assert!(source.place(count).is_err());
});
