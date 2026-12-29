//! Fuzz target: `otisk_text::woff2::decode_woff2` (GH #62).
//!
//! WOFF2 is an *untrusted input path*: the bytes arrive from a
//! `@font-face src: url(...)`, from a caller's font directory, or from
//! a JS `registerFont` call, and none of those are the engine's own.
//! The decoder is also the widest binary parser the text crate owns —
//! a varint table directory, a brotli stream, seven parallel
//! sub-streams read one glyph at a time, and a `loca` rebuilt from
//! lengths the input chose. Every offset in it derives from a
//! length the input supplied, which is exactly the shape a
//! coverage-guided fuzzer is for.
//!
//! Sibling of the `font_parser` target, and the same acceptance
//! (§11.1): no panic. The two are complementary rather than
//! overlapping — `font_parser` fuzzes `ttf-parser` on sfnt bytes, this
//! one fuzzes *our* code on container bytes, and it then hands the
//! reconstruction to `ttf-parser` so a reconstruction that is
//! internally consistent but not a readable font still gets walked.
//!
//! Input shape: arbitrary bytes. A random buffer almost never gets
//! past the `wOF2` signature, so the corpus should be seeded with real
//! containers — `crates/otisk-text/src/test_woff2.rs` builds them from
//! the bundled faces, and `cargo test -p otisk-text` leaves fixtures in
//! the temp directory the reference gate uses.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(sfnt) = otisk::text::woff2::decode_woff2(data) {
        // A reconstruction that came back `Ok` claims to be a font.
        // Walk it: a decoder that produces a directory pointing at
        // nothing is a bug this target should surface, and it is
        // cheaper to find here than on a press.
        if let Ok(face) = ttf_parser::Face::parse(&sfnt, 0) {
            let _ = face.tables();
            let _ = face.units_per_em();
            let _ = face.global_bounding_box();
            // Touch the tables the transforms rebuild.
            for gid in 0..face.number_of_glyphs().min(64) {
                let id = ttf_parser::GlyphId(gid);
                let _ = face.glyph_bounding_box(id);
                let _ = face.glyph_hor_advance(id);
                let _ = face.glyph_hor_side_bearing(id);
            }
        }
    }
});
