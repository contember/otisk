//! GH #29 — registering a font the engine cannot use must not be silent.
//!
//! `with_font(family, bytes)` — and its WASM sibling `registerFont` —
//! stored whatever bytes they were handed. A WOFF or WOFF2 file, which
//! is what a font service delivers and what `@font-face` wants, and so
//! the file a web project actually has, went in without complaint: the
//! face count went up, nothing failed, and the render fell back to the
//! bundled Noto Sans. The reporter shipped a banner renderer on the
//! strength of that count and noticed the wrong typeface by eye, on the
//! output.
//!
//! Two things close it, and both are pinned here:
//!
//! * **WOFF 1.0 is used.** The container is a per-table zlib wrapper
//!   around an sfnt; the engine reconstructs the sfnt and draws with the
//!   face the caller actually handed over. A WOFF of a face must render
//!   *byte-identically* to the same face as a raw `.ttf` — anything else
//!   would mean the reconstruction changed the outlines or the metrics.
//! * **What the engine cannot draw with is refused, loudly.** In
//!   v2.2.0 that included every WOFF2; GH #62 taught the engine the
//!   format, so the input that stands in for it here is a container
//!   with a `wOF2` signature and a payload no decoder can read
//!   (`otisk_text::test_woff::malformed_woff2_bytes`). The behaviour
//!   under test is unchanged and is the point of the file: an error at
//!   registration (the checked doors —
//!   [`otisk::EngineBuilder::try_with_font`] and the WASM
//!   `tryRegisterFont`) or a diagnostic on the render (`with_font` and
//!   `registerFont`, which keep their signatures and so have nowhere to
//!   put an error). Never the third thing, which is what was happening:
//!   nothing at all.
//!
//! The WOFF2-is-*used* half lives in `gh62_woff2_container.rs`.
//!
//! The tests compare **rendered bytes**, the same evidence the issue
//! used, because two different faces cannot produce an identical
//! render — which sidesteps any argument about how one would *see* the
//! difference.

use otisk::{DiagCode, Engine};

/// The bundled Hebrew face. Hebrew is deliberate: no bundled *Latin*
/// face covers these codepoints, so where the test asks whether the
/// registered face was used, ink on the page can only have come from it.
fn hebrew_ttf() -> Vec<u8> {
    otisk::text::HEBREW_FONT_BYTES.to_vec()
}

/// The same face wrapped in a WOFF 1.0 container, built at test time
/// (see `otisk_text::test_woff`) so no binary fixture is committed and
/// the bytes are a pure function of a font the repo already carries.
fn hebrew_woff() -> Vec<u8> {
    otisk::text::test_woff::encode_woff(&hebrew_ttf())
}

/// The same face as a WOFF 2.0 container, `glyf` and `hmtx` both
/// transformed — what a font service actually ships (GH #62).
fn hebrew_woff2() -> Vec<u8> {
    otisk::text::test_woff2::encode_woff2(
        &hebrew_ttf(),
        otisk::text::test_woff2::Woff2Options::fully_transformed(),
    )
}

/// Bytes that sniff as WOFF 2.0 over a payload no decoder can read.
///
/// GH #62 made a well-formed WOFF2 a face the engine draws with, so
/// the "unusable container" this file is about is now the broken one —
/// which is the input that still has to fail loudly on every door.
fn broken_woff2() -> Vec<u8> {
    otisk::text::test_woff::malformed_woff2_bytes(&hebrew_ttf())
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

fn document() -> String {
    format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:Brand;font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    )
}

fn render_with(font: Option<Vec<u8>>) -> otisk::RenderResult {
    let mut builder = Engine::builder();
    if let Some(bytes) = font {
        builder = builder.with_font("Brand", bytes);
    }
    builder
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("a font that cannot be loaded is non-fatal — the render still succeeds")
}

/// The working path must keep working: a plain `.ttf` still registers
/// and is still *used*, which is only provable by the output differing
/// from the same document with nothing registered.
///
/// Without this, "reject what you cannot parse" could be satisfied by
/// rejecting everything.
#[test]
fn gh29_a_plain_ttf_still_registers_and_is_used() {
    let with = render_with(Some(hebrew_ttf()));
    let without = render_with(None);
    assert_ne!(
        with.bytes, without.bytes,
        "a registered TTF must change the output — otherwise it was never used",
    );
    assert!(
        !with
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "a face the engine can use must raise no font diagnostic; got {:?}",
        with.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );
}

/// GH #29's second option, implemented: a WOFF 1.0 of a face renders
/// **byte-identically** to the same face as a raw sfnt.
///
/// Byte-identity is the right assertion because the reconstruction has
/// to reproduce the original tables exactly — a subsetter fed a
/// slightly-different `glyf` or `loca` would emit a
/// slightly-different, and silently wrong, font program.
#[test]
fn gh29_a_woff1_renders_byte_identically_to_the_same_face_as_sfnt() {
    let from_ttf = render_with(Some(hebrew_ttf()));
    let from_woff = render_with(Some(hebrew_woff()));
    assert_eq!(
        from_woff.bytes, from_ttf.bytes,
        "a WOFF1 must reconstruct to the very same face — identical PDF bytes",
    );
    assert!(
        !from_woff
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "a WOFF1 the engine decompresses must raise no font diagnostic; got {:?}",
        from_woff
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
    // And the control: it is not merely *equal to itself* — the face is
    // genuinely in the output, so it differs from registering nothing.
    assert_ne!(
        from_woff.bytes,
        render_with(None).bytes,
        "the WOFF-registered face must be used, not fallen back from",
    );
}

/// GH #29's first option, for the road that cannot throw: bytes
/// `with_font` cannot turn into a face produce a `W0004 FontNotFound`
/// diagnostic on the render.
///
/// This is the exact silence the issue reported. The render still
/// succeeds and still falls back to the bundled face — that part is
/// correct and deliberate, a missing font is not a reason to refuse to
/// produce a page — but it now *says so*.
#[test]
fn gh29_a_registered_broken_woff2_is_diagnosed_not_silently_dropped() {
    let out = render_with(Some(broken_woff2()));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "a registered broken WOFF2 must raise W0004 FontNotFound; got {:?}",
        out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );
    // The fallback is still what gets drawn, exactly as before — the
    // change is the diagnostic, not the pixels.
    assert_eq!(
        out.bytes,
        render_with(None).bytes,
        "an unusable face must fall back, byte-for-byte, to the bundled one",
    );
}

/// Bytes that are not a font in any container are diagnosed on the same
/// road. GH #29 is about WOFF because that is the file people have, but
/// the silence covered every unparseable input.
#[test]
fn gh29_registered_garbage_is_diagnosed_too() {
    let out = render_with(Some(b"<!doctype html> definitely not a font".to_vec()));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "unparseable registered bytes must raise W0004; got {:?}",
        out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );
}

/// `try_with_font` is the loud door: it answers at the *call*, so a host
/// can fail its own provisioning instead of printing a page in the
/// fallback face. It must agree with the render on every container.
#[test]
fn gh29_try_with_font_rejects_at_the_call_what_with_font_defers() {
    // `EngineBuilder` is `#[must_use]` (it is inert until `.build()`),
    // so bind the accepted builders rather than dropping them.
    let _accepted_ttf = Engine::builder()
        .try_with_font("Brand", hebrew_ttf())
        .expect("a plain TTF must be accepted");
    let _accepted_woff = Engine::builder()
        .try_with_font("Brand", hebrew_woff())
        .expect("a WOFF1 must be accepted — the engine decompresses it");

    // `EngineBuilder` is not `Debug`, so unwrap the arms by hand
    // rather than through `expect_err`.
    let Err(err) = Engine::builder().try_with_font("Brand", broken_woff2()) else {
        panic!("a broken WOFF2 must be rejected at the call");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("Brand") && msg.contains("WOFF2"),
        "the rejection must name the family and the container; got {msg}",
    );
    assert!(
        !msg.contains("woff2_decompress"),
        "the engine reads WOFF2 since GH #62 — no message may still tell a \
         caller to convert the file; got {msg}",
    );

    assert!(
        Engine::builder()
            .try_with_font("Brand", Vec::new())
            .is_err(),
        "empty bytes must be rejected at the call",
    );
}

/// `try_with_font` accepting a face means the render will use it — a
/// registration gate that said yes where the render says no would be
/// GH #29 inverted, and just as misleading.
#[test]
fn gh29_try_with_font_acceptance_means_the_render_uses_the_face() {
    let engine = Engine::builder()
        .try_with_font("Brand", hebrew_woff())
        .expect("WOFF1 accepted")
        .build()
        .expect("engine builds");
    let out = engine.render(&document(), "").expect("renders");
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "a face accepted by try_with_font must not fail at render; got {:?}",
        out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );
    assert_eq!(
        out.bytes,
        render_with(Some(hebrew_ttf())).bytes,
        "the accepted WOFF must be the face the render draws with",
    );
}

/// `with_font_dir` documents which extensions it registers, so the list
/// has to be true: `.woff` and `.woff2` are both picked up (GH #62),
/// and a file whose bytes are not a font is skipped whatever it is
/// called.
#[test]
fn gh29_with_font_dir_takes_both_woff_containers_and_skips_broken_ones() {
    let dir = std::env::temp_dir().join(format!(
        "otisk-gh29-fontdir-{}",
        std::process::id().wrapping_mul(2_654_435_761)
    ));
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    std::fs::write(dir.join("face.woff"), hebrew_woff()).expect("write woff");
    std::fs::write(dir.join("face.woff2"), hebrew_woff2()).expect("write woff2");
    std::fs::write(dir.join("broken.woff2"), broken_woff2()).expect("write broken woff2");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let families: Vec<&str> = builder
        .registered_fonts()
        .iter()
        .map(|f| f.family.as_str())
        .collect();
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(
        families.len(),
        2,
        "both WOFF containers must register and the broken one must not; got {families:?}",
    );
    assert!(
        families.iter().all(|f| f.contains("Noto")),
        "each registered family must come from the face's own name table; got {families:?}",
    );
}

/// The raster preview — the surface GH #29 was reported against — must
/// tell the same story, in the medium the issue used to prove it:
/// pixels.
#[cfg(feature = "raster-preview")]
#[test]
fn gh29_the_preview_pixels_agree_with_the_pdf() {
    let raster = |font: Option<Vec<u8>>| {
        let mut builder = Engine::builder();
        if let Some(bytes) = font {
            builder = builder.with_font("Brand", bytes);
        }
        builder
            .build()
            .expect("engine builds")
            .render_page_rgba_bounded_with_failure_diagnostics(&document(), "", 0, 1.0, u64::MAX)
            .expect("raster render")
    };

    let bare = raster(None);
    let ttf = raster(Some(hebrew_ttf()));
    let woff = raster(Some(hebrew_woff()));
    let broken = raster(Some(broken_woff2()));

    // The issue's own evidence, inverted: the registered face must NOT
    // render identically to registering nothing.
    assert_ne!(
        ttf.page.rgba, bare.page.rgba,
        "a registered TTF must change the pixels",
    );
    // WOFF1 is now indistinguishable from the sfnt it wraps.
    assert_eq!(
        woff.page.rgba, ttf.page.rgba,
        "a WOFF1 must rasterise identically to the same face as a TTF",
    );
    // A container the engine cannot read still falls back — and now
    // says so, where GH #35's work carries the diagnostic across to a
    // JS caller.
    assert_eq!(
        broken.page.rgba, bare.page.rgba,
        "an unusable face falls back to the bundled one",
    );
    assert!(
        broken
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "the preview must raise W0004 for a registered broken WOFF2; got {:?}",
        broken
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
}
