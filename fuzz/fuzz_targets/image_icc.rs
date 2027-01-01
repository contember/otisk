//! Fuzz target: `otisk::image::icc_detect::sniff_{png,jpeg,webp}`.
//!
//! SPECIFICATION.md §9.10 fuzzing scope. These three are container walkers
//! over bytes that arrive from a CMS media library — i.e. from nobody the
//! engine controls — and unlike the HTML / CSS / font targets they are the
//! engine's *own* parsers end to end, with no upstream crate absorbing the
//! malformed input first. Each walks a chunk stream with attacker-supplied
//! lengths:
//!
//! * **PNG `iCCP`** — big-endian chunk lengths plus a zlib stream that is
//!   inflated under an explicit 16 MiB cap (the decompression-bomb guard).
//! * **JPEG APP2** — segment lengths plus a multi-segment reassembly that
//!   sorts and concatenates `seq_no`-tagged slices.
//! * **WebP `ICCP`** (GH #50) — a RIFF walk with little-endian chunk sizes
//!   and even-length padding, where one missing pad byte desynchronises
//!   every subsequent header.
//!
//! Contract under fuzz: **never panic, never allocate before the payload's
//! bounds are proven.** Malformed input must return `None` (or a sniff with
//! `embedded_icc: None`), which is the same answer the callers already
//! handle by falling back to the bundled profile.
//!
//! Acceptance: no panic on any input over 10M+ iterations (§11.1).
//!
//! Input shape: raw `&[u8]`. All three sniffers are fed every input rather
//! than dispatched on the magic bytes — the signature check is itself part
//! of what must not misbehave, and a PNG walker fed WebP bytes is exactly
//! the shape `assign_icc_pool_slot` produced before GH #50.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    use otisk::image::icc_detect::{sniff_jpeg, sniff_png, sniff_webp};

    // The format sniffs the asset boundary uses to pick a decoder — pure
    // slice comparisons, but they run on every input the engine sees.
    let _ = otisk::image::is_png(data);
    let _ = otisk::image::is_jpeg(data);
    let _ = otisk::image::is_webp(data);

    // The segment walk that tells how a CMYK JPEG stores its ink.
    let _ = otisk_jpeg::cmyk_samples(data);

    // Each sniffer on every input, not just its own container: the
    // signature rejection path carries as much of the safety burden as the
    // walk does.
    for sniff in [sniff_png(data), sniff_jpeg(data), sniff_webp(data)] {
        if let Some(s) = sniff {
            // Touch every field so the walks above cannot be optimised
            // away. No assertion on the *content*: the sniffers make no
            // promise beyond "did not panic, did not read out of bounds"
            // — a zero-length profile is a legal thing for a hostile PNG
            // to declare, and the caller's `IccProfile::load` is what
            // rejects it.
            let _ = s.class.n_components();
            let _ = s.embedded_icc.map(|icc| icc.len());
            let _ = (s.gama, s.chrm, s.srgb);
        }
    }
});
