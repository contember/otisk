//! Issue 159 — AAT `morx` substitution pin.
//!
//! The Apple Advanced Typography `morx` (Extended Glyph Metamorphosis)
//! table is an alternative to OpenType GSUB for glyph substitution in
//! Apple-shipped fonts. Most modern Apple system fonts (SF Pro,
//! Hiragino, …) ship both `morx` AND `GSUB` so cross-platform shapers
//! get correct substitutions via `GSUB`. **Pure-`morx` fonts** (no
//! `GSUB` equivalent) miss substitutions on shapers that lack a
//! `morx` implementation.
//!
//! `rustybuzz` 0.20.1 carries a full AAT-`morx` implementation (the
//! port of HarfBuzz's `hb-aat-layout-morx-table`). It activates
//! automatically whenever a face exposes a `morx` table and the
//! direction is horizontal (or there is no `GSUB`) — see
//! `rustybuzz/src/hb/ot_shape.rs::hb_ot_shape_planner_t::new`:
//!
//! ```ignore
//! let apply_morx =
//!     face.tables().morx.is_some()
//!         && (direction.is_horizontal() || face.gsub.is_none());
//! ```
//!
//! The engine's existing inline-shape pipeline
//! ([`otisk::layout::inline::shape_with_fallback_chain`]) calls
//! `rustybuzz::shape(&rb_face, &features, buf)` for every segment, so
//! the `morx` application path is reachable through *unchanged* engine
//! code — Issue 159 is a **dep-bump-style** issue, not a new code
//! path.
//!
//! This test file ships two pins:
//!
//! 1. [`issue_159_bundled_morx_font_has_morx_and_no_gsub`] — parser
//!    availability. The bundled synthetic test face
//!    ([`otisk::text::cache::MORX_TEST_FONT_BYTES`]) parses through
//!    `ttf_parser::Face::parse`, exposes a `morx` table, and has *no*
//!    `GSUB` table. Without this property the second pin would be a
//!    false positive (a `GSUB` substitution on the same `A` -> `C`
//!    pair would shape identically).
//! 2. [`issue_159_rustybuzz_applies_morx_through_engine_shape_path`]
//!    — shape-time application. Shape the string `"ABC"` against the
//!    bundled face through the exact same `rustybuzz::Face::from_slice`
//!    and `rustybuzz::shape` call sequence the engine's inline pipeline
//!    uses, and assert the output glyph stream is `[gid 3, gid 2,
//!    gid 3]` — i.e. cluster 0 (`A`) was rewritten to glyph `C`
//!    (gid 3) by the `morx` Noncontextual subtable.
//!
//! The bundled test face is hand-synthesised — see
//! `crates/otisk/assets/synth/morx_test_font.py` for the
//! deterministic builder script. It has exactly four glyphs
//! (`.notdef`, `A`, `B`, `C`), a `cmap` (`'A'`->1, `'B'`->2, `'C'`->3),
//! and one `morx` chain with a Noncontextual (format-4) subtable
//! mapping gid 1 -> gid 3. No `GSUB`, no `kern`, no `GPOS`.

use otisk::text::cache::{MORX_TEST_FAMILY, MORX_TEST_FONT_BYTES};

/// Issue 159 §Acceptance pin #1 — the bundled synthetic morx test
/// face actually carries a `morx` table and no `GSUB`.
///
/// This is the precondition for pin #2: if the font carried `GSUB`
/// (or no `morx`), the shape-time assertion below could pass for the
/// wrong reason. We pin both halves so the pair is unambiguous.
#[test]
fn issue_159_bundled_morx_font_has_morx_and_no_gsub() {
    let face = ttf_parser::Face::parse(MORX_TEST_FONT_BYTES, 0)
        .expect("bundled MorxTest-Regular.ttf must parse via ttf_parser");
    let tables = face.tables();
    assert!(
        tables.morx.is_some(),
        "bundled MorxTest-Regular.ttf must expose a `morx` table — \
         without it rustybuzz's AAT path cannot fire and the Issue 159 \
         pin below would be testing the wrong thing",
    );
    assert!(
        tables.gsub.is_none(),
        "bundled MorxTest-Regular.ttf must NOT expose a `GSUB` table — \
         a `GSUB` on the same A->C substitution would produce an \
         identical glyph stream and rob the Issue 159 pin of its \
         load-bearing signal",
    );
    // The font carries exactly four glyphs — keeping the count small
    // makes the shape-time assertion below cheap to read.
    assert_eq!(
        face.number_of_glyphs(),
        4,
        "bundled MorxTest-Regular.ttf must contain exactly four glyphs \
         (.notdef, A, B, C) — the synthesis script in \
         crates/otisk/assets/synth/morx_test_font.py emits this set",
    );
}

/// Issue 159 §Acceptance pin #2 — rustybuzz applies the `morx`
/// Noncontextual subtable through the engine's existing
/// `rustybuzz::shape(...)` call.
///
/// Input: `"ABC"`, three ASCII codepoints. The bundled font's `cmap`
/// maps U+0041 -> gid 1 (A), U+0042 -> gid 2 (B), U+0043 -> gid 3 (C).
/// The `morx` Noncontextual subtable maps gid 1 -> gid 3 unconditionally.
/// So a shaper that applies `morx` returns `[gid 3, gid 2, gid 3]`; a
/// shaper that ignores `morx` returns `[gid 1, gid 2, gid 3]`.
///
/// We call the *exact same* `rustybuzz::Face::from_slice` +
/// `rustybuzz::shape(&face, &[], buf)` sequence the engine's
/// `crate::layout::inline::shape_slice_with_face` uses, with the
/// segment-properties guess that the engine's `pick_rustybuzz_script`
/// would land on for plain ASCII (Latin, LTR). If this assertion
/// regresses, every engine font path that goes through the inline
/// shaper has lost AAT-`morx` substitution support.
#[test]
fn issue_159_rustybuzz_applies_morx_through_engine_shape_path() {
    let face = rustybuzz::Face::from_slice(MORX_TEST_FONT_BYTES, 0)
        .expect("rustybuzz must accept the bundled MorxTest-Regular.ttf");
    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str("ABC");
    buf.guess_segment_properties();
    let out = rustybuzz::shape(&face, &[], buf);
    let infos = out.glyph_infos();
    assert_eq!(
        infos.len(),
        3,
        "shaping `ABC` against the morx test font must produce exactly \
         three glyphs (one per input codepoint); got {}",
        infos.len(),
    );
    let glyph_ids: Vec<u32> = infos.iter().map(|g| g.glyph_id).collect();
    assert_eq!(
        glyph_ids,
        vec![3, 2, 3],
        "rustybuzz must apply the morx Noncontextual subtable: input \
         A (cmap -> gid 1) must be rewritten to gid 3 (the C glyph). \
         Got glyph stream {:?} — if this regresses, the engine has \
         lost AAT-morx substitution support and pure-morx Apple fonts \
         will render with the wrong glyphs.",
        glyph_ids,
    );
    // Cluster indices preserve byte offsets through the substitution
    // — load-bearing for the engine's per-cluster `.notdef` re-shape
    // path that walks the fallback chain by `info.cluster`.
    let clusters: Vec<u32> = infos.iter().map(|g| g.cluster).collect();
    assert_eq!(
        clusters,
        vec![0, 1, 2],
        "morx Noncontextual substitution must preserve cluster indices",
    );
}

/// Issue 159 §Acceptance pin #3 — the synthetic face is reachable
/// through the engine's [`otisk::Engine::render`] surface under its
/// public family name [`MORX_TEST_FAMILY`].
///
/// This is the smoke half of the acceptance: it doesn't assert the
/// substituted glyph IDs (the PDF content stream after subsetting +
/// `ToUnicode` re-tagging is a separate concern); it pins that a
/// CSS `font-family: "Morx Test"` declaration resolves to the
/// registered face and produces a structurally valid PDF, end-to-end.
/// Combined with pins #1 and #2 above, the trio proves that the
/// engine's inline shaping pass actually exercises the AAT-morx code
/// path for this font.
#[test]
fn issue_159_morx_test_family_renders_end_to_end() {
    let html = r#"<!doctype html><html><body><p class="morx">ABC</p></body></html>"#;
    let css = r#"
        @page { size: A4; margin: 1cm; }
        body { font-size: 24pt; }
        .morx { font-family: "Morx Test"; }
    "#;
    let engine = otisk::Engine::builder()
        .build()
        .expect("default builder must succeed");
    let result = engine
        .render(html, css)
        .expect("morx test family render must succeed");
    let pdf = result.bytes;
    assert!(
        pdf.starts_with(b"%PDF-1.7"),
        "PDF must start with %PDF-1.7 header",
    );
    assert!(pdf.ends_with(b"%%EOF"), "PDF must end with %%EOF trailer",);
    // The morx test font's PostScript name is "MorxTest-Regular" —
    // Issue 347 makes the subsetter emit a
    // `<6-letter-prefix>+MorxTest-Regular` BaseFont entry. A byte grep
    // for `+MorxTest-Regular` pins both that the engine embedded a
    // subsetted face (no system-path fallback) AND that the face the
    // cascade resolved for the paragraph is our registered one.
    let marker = b"+MorxTest-Regular";
    assert!(
        pdf.windows(marker.len()).any(|w| w == marker),
        "PDF must carry a `+MorxTest-Regular` BaseFont entry — without \
         it the .morx paragraph never got past the cascade and the morx \
         code path was never exercised",
    );
}

/// Compile-time pin: the public constants stay exported under their
/// committed names. This is independent of the public-api snapshot
/// (`tests/public_api.rs`) and serves as a finger-trap if someone
/// renames the family or font bytes constant without realising the
/// Issue 159 acceptance pins consume them.
#[test]
fn issue_159_public_constants_are_committed() {
    assert_eq!(MORX_TEST_FAMILY, "Morx Test");
    assert!(
        !MORX_TEST_FONT_BYTES.is_empty(),
        "bundled morx test font bytes must be non-empty",
    );
    // The font is intentionally tiny (~850 bytes) — it carries four
    // glyphs and one morx chain. A surprise size bump would mean the
    // synthesis script drifted; the WASM bundle budget (§4.2) is 5 MB
    // compressed so this is far from the limit, but a 100× bump would
    // be worth investigating.
    assert!(
        MORX_TEST_FONT_BYTES.len() < 4096,
        "bundled morx test font must stay under 4 KiB; got {} bytes",
        MORX_TEST_FONT_BYTES.len(),
    );
}

/// Release builds do not bundle the face, so the `aat_morx_substitutions`
/// fixture declares it with `@font-face` from its own copy. That copy has
/// to stay the same font the tests above pin.
#[test]
fn issue_159_fixture_copy_matches_the_test_font() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/visual/assets/MorxTest-Regular.ttf"
    );
    let copy = std::fs::read(path).expect("read the fixture's MorxTest-Regular.ttf");
    assert!(
        copy == MORX_TEST_FONT_BYTES,
        "{path} differs from otisk-text's assets/MorxTest-Regular.ttf; re-copy it"
    );
}
