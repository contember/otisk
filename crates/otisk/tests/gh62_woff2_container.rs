//! GH #62 — a WOFF2 of a face and the face itself must produce the
//! **same PDF bytes**.
//!
//! GH #29 established this gate for WOFF 1.0 (`gh29_font_container.rs`)
//! and it is load-bearing beyond "the page looks right":
//! `otisk-pdf`'s subset tag is an FNV-1a digest over the whole face
//! byte-string, so a face that reconstructs to different bytes is a
//! *different font* in the emitted artifact — same glyphs, same
//! metrics, a different six-letter tag and a different file. Two
//! renders of one brand's typeface that differ because of which
//! container it arrived in is exactly the kind of drift a print
//! pipeline cannot see and cannot afford.
//!
//! ## Where the claim is made
//!
//! The decoder core landed ahead of the registration doors, and the
//! doors are wired now: `with_font(family, woff2_bytes)` hands the
//! container to `otisk_text::woff::to_sfnt` and draws with the face
//! inside it. Every assertion below therefore feeds the engine the
//! **container**, not a pre-decoded face — the reconstruction under
//! test is the engine's own.
//!
//! `gh29_font_container.rs` holds the other half: bytes that sniff as
//! `wOF2` but cannot be reconstructed must still fail loudly at the
//! checked doors and raise `W0004` at the open ones.
//!
//! ## Why the container is synthesised here
//!
//! `otisk_text::test_woff2` writes a container whose table directory
//! keeps the source font's **physical order** — the one thing a WOFF2
//! *can* preserve about a font's layout, and which `fontTools`' writer
//! discards by normalising the directory into tag order. A container
//! that has already thrown the layout away cannot be reconstructed into
//! the original file by any decoder, so it could not carry this gate.
//! See `crates/otisk-text/src/test_woff2.rs`.

use otisk::text::test_woff2::{encode_woff2, Woff2Options};
use otisk::text::woff2::decode_woff2;
use otisk::{DiagCode, Engine};

/// The bundled Hebrew face. Hebrew is deliberate, exactly as in
/// GH #29: no bundled *Latin* face covers these codepoints, so ink on
/// the page can only have come from the registered face.
fn hebrew_ttf() -> Vec<u8> {
    otisk::text::HEBREW_FONT_BYTES.to_vec()
}

/// The same face as a WOFF2, `glyf` and `hmtx` both transformed — what
/// a font service actually ships.
fn hebrew_woff2() -> Vec<u8> {
    encode_woff2(&hebrew_ttf(), Woff2Options::fully_transformed())
}

/// The face the engine gets *out* of that container, decoded here so a
/// test can compare against it directly.
fn woff2_face() -> Vec<u8> {
    decode_woff2(&hebrew_woff2()).expect("the WOFF2 must reconstruct")
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

fn document() -> String {
    document_for("Brand")
}

/// The same document, asking for `family` — used by the
/// `with_font_dir` arm, where the face registers under the name its own
/// `name` table declares rather than under a caller-chosen alias.
fn document_for(family: &str) -> String {
    format!(
        r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:300px;height:100px;font-family:{family};font-size:40px;color:#FF0000">{HEB}</div>
    </body></html>"##
    )
}

fn render_with(font: Option<Vec<u8>>) -> otisk::RenderResult {
    render_with_family("Brand", font)
}

/// [`render_with`], but the face is registered under `family` and the
/// document asks for that same family.
fn render_with_family(family: &str, font: Option<Vec<u8>>) -> otisk::RenderResult {
    let mut builder = Engine::builder();
    if let Some(bytes) = font {
        builder = builder.with_font(family, bytes);
    }
    builder
        .build()
        .expect("engine builds")
        .render(&document_for(family), "")
        .expect("a font that cannot be loaded is non-fatal — the render still succeeds")
}

/// GATE 2 — the same face, supplied as WOFF2 and as raw `.ttf`,
/// produces identical PDF bytes.
#[test]
fn gh62_a_woff2_renders_byte_identically_to_the_same_face_as_sfnt() {
    let from_ttf = render_with(Some(hebrew_ttf()));
    let from_woff2 = render_with(Some(hebrew_woff2()));
    assert_eq!(
        from_woff2.bytes, from_ttf.bytes,
        "a WOFF2 must reconstruct to the very same face — identical PDF bytes",
    );
    assert!(
        !from_woff2
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "the reconstructed face must raise no font diagnostic; got {:?}",
        from_woff2
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
    // The control: not merely equal to itself. The face is genuinely in
    // the output, so it differs from registering nothing.
    assert_ne!(
        from_woff2.bytes,
        render_with(None).bytes,
        "the reconstructed face must be used, not fallen back from",
    );
}

/// The reconstruction is *lossless*, restated at the engine boundary:
/// the bytes `with_font` is handed are the bytes of the original file.
///
/// This is the mechanism behind the gate above, and worth its own
/// assertion because it is what makes the byte-identity robust rather
/// than a coincidence of this particular document.
#[test]
fn gh62_the_reconstruction_is_the_original_file_byte_for_byte() {
    let ttf = hebrew_ttf();
    assert_eq!(
        woff2_face(),
        ttf,
        "the reconstructed sfnt must be the original file, byte for byte",
    );
}

/// Every transform configuration reaches the same PDF. A WOFF2 may ship
/// `glyf` untransformed (transform version 3), and an encoder may or
/// may not elide the side bearings; none of that can be visible in the
/// artifact.
#[test]
fn gh62_every_transform_variant_reaches_the_same_pdf() {
    let baseline = render_with(Some(hebrew_ttf())).bytes;
    for (label, options) in [
        ("null transform", Woff2Options::null()),
        ("glyf transform", Woff2Options::transformed()),
        ("glyf + hmtx transform", Woff2Options::fully_transformed()),
    ] {
        let container = encode_woff2(&hebrew_ttf(), options);
        // Sanity: the container really does reconstruct, so a failure
        // below is about the *door*, not about the decoder.
        decode_woff2(&container).unwrap_or_else(|e| panic!("{label}: reconstruct: {e}"));
        assert_eq!(
            render_with(Some(container)).bytes,
            baseline,
            "{label}: must reach the same PDF as the raw sfnt",
        );
    }
}

/// Every *native* registration door takes a WOFF2 and **uses** it.
///
/// "Accepts" is not the claim — a door that merely stored the bytes
/// would have passed this test before GH #29 too. Each arm below is
/// asserted against the PDF the same face produces as a raw `.ttf`,
/// which two different faces cannot both produce.
///
/// The WASM siblings (`registerFont` / `tryRegisterFont`) are pinned in
/// `crates/otisk-wasm/tests/gh29_register_font_doors.rs`, and the
/// `@font-face` road in `gh62_woff2_font_face.rs`.
#[test]
fn gh62_every_registration_door_uses_a_woff2() {
    let baseline = render_with(Some(hebrew_ttf())).bytes;
    let bare = render_with(None).bytes;
    assert_ne!(
        baseline, bare,
        "the fixture is only meaningful if the registered face changes the output",
    );

    // `with_font` — the open door. No error to check: the evidence is
    // that the face is in the artifact and no diagnostic was raised.
    let open = render_with(Some(hebrew_woff2()));
    assert_eq!(
        open.bytes, baseline,
        "with_font must draw with the face inside the WOFF2",
    );
    assert!(
        !open
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "with_font must raise no font diagnostic for a WOFF2; got {:?}",
        open.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
    );

    // `try_with_font` — the checked door. It must accept, and the
    // acceptance must mean the render uses the face.
    let checked = Engine::builder()
        .try_with_font("Brand", hebrew_woff2())
        .unwrap_or_else(|e| panic!("try_with_font must accept a WOFF2: {e}"))
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("renders");
    assert_eq!(
        checked.bytes, baseline,
        "a WOFF2 accepted by try_with_font must be the face the render draws with",
    );

    // `with_font_dir` — the extension list, and the face behind it.
    let dir = std::env::temp_dir().join(format!(
        "otisk-gh62-fontdir-{}",
        std::process::id().wrapping_mul(2_654_435_761)
    ));
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    std::fs::write(dir.join("brand.woff2"), hebrew_woff2()).expect("write woff2");
    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let families: Vec<String> = builder
        .registered_fonts()
        .iter()
        .map(|f| f.family.clone())
        .collect();
    assert_eq!(
        families.len(),
        1,
        "with_font_dir must pick up a .woff2; got {families:?}",
    );
    // The family comes from the face's own `name` table, which is only
    // readable if `with_font_dir` reconstructed the container.
    assert!(
        families[0].contains("Noto"),
        "the family must come from the reconstructed face's name table; got {families:?}",
    );
    // …and it is *used*: the page that asks for that family renders
    // exactly as it does when the same face is registered from a raw
    // `.ttf`, and differently from a page with no face at all.
    let from_dir = builder
        .build()
        .expect("engine builds")
        .render(&document_for(&families[0]), "")
        .expect("renders");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(
        from_dir.bytes,
        render_with_family(&families[0], Some(hebrew_ttf())).bytes,
        "the face registered from the directory must draw the same page as the raw sfnt",
    );
    assert!(
        !from_dir
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "a directory-registered .woff2 must raise no font diagnostic; got {:?}",
        from_dir
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
    // No "differs from registering nothing" control on this arm, and it
    // is worth saying why rather than leaving a weaker assertion looking
    // like an oversight: `with_font_dir` registers each face under the
    // family its own `name` table declares, and this face — Noto Sans
    // Hebrew — is one the engine already bundles under that family, so
    // the two renders are identical whether or not the directory was
    // read. The control that the *container* was reconstructed is the
    // family name itself (unparseable bytes are skipped, and `.woff2`
    // bytes are unparseable unless `with_font_dir` decoded them), and
    // the `Brand`-aliased arms above carry the differs-from-nothing
    // control.
}

/// `OTISK_FONT_DIR` and `otisk --font-dir` are `with_font_dir` under
/// another name — the CLI and the HTTP server both call it — so the
/// extension list above is the whole of their WOFF2 support. Pinned
/// here rather than asserted twice: what the two share is the function,
/// and the function is tested above.
#[test]
fn gh62_the_font_dir_extension_list_is_what_the_cli_and_server_read() {
    // A directory holding only a `.woff2` must produce a non-empty
    // registry — which is exactly what `otisk-cli`'s `--font-dir` and
    // `otisk-server`'s `OTISK_FONT_DIR` hand to every render.
    let dir = std::env::temp_dir().join(format!(
        "otisk-gh62-fontdir-env-{}",
        std::process::id().wrapping_mul(40_503)
    ));
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    std::fs::write(dir.join("only.woff2"), hebrew_woff2()).expect("write woff2");
    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let count = builder.registered_fonts().len();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(count, 1, "a directory of .woff2 files must provision faces");
}

/// The raster preview must tell the same story as the PDF — the
/// `@otisk/preview` bundle is the surface a design team actually looks
/// at, and a face that is right in one and wrong in the other is worse
/// than a face that is wrong in both.
#[cfg(feature = "raster-preview")]
#[test]
fn gh62_the_preview_pixels_agree_with_the_pdf() {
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
    let woff2 = raster(Some(hebrew_woff2()));
    assert_ne!(
        ttf.page.rgba, bare.page.rgba,
        "a registered TTF must change the pixels",
    );
    assert_eq!(
        woff2.page.rgba, ttf.page.rgba,
        "a reconstructed WOFF2 must rasterise identically to the same face as a TTF",
    );
}

/// The **limit** of GATE 2, asserted rather than left to the reader.
///
/// "Registering `Brand.woff2` and registering the `Brand.ttf` it was
/// made from produce byte-identical PDFs" is true, and it is true
/// *because the source font was greedy-packed* — not because a WOFF2
/// carries a font's bytes. It does not: the `glyf` transform stores
/// point deltas, so the reconstruction re-encodes every simple glyph's
/// flag stream, and a run of exactly two identical flags has two legal
/// encodings of the same length. `fontTools`' `compileDeltasGreedy`
/// writes two plain bytes and this decoder reproduces that; an encoder
/// that wrote `flag | REPEAT, 1` instead produces a face that comes
/// back with the same outlines, the same metrics and different bytes —
/// and because both encodings are two bytes long, no length check in
/// the format can tell.
///
/// Measured over 205 macOS system faces: 132 byte-identical, 58
/// differing in `glyf` glyph records, 14 differing only in
/// `head.checkSumAdjustment`. Zero differed semantically across 11 000+
/// glyphs.
///
/// The consequence at *this* boundary is sharp, because `otisk-pdf`'s
/// subset tag is an FNV-1a digest over the whole face byte-string: a
/// different byte-string is a different six-letter tag and therefore a
/// different PDF. So for such a face the two registrations produce the
/// same page and **not** the same file, and this test says so out loud.
/// Without it the doc comment could go on promising the unscoped
/// version indefinitely.
#[test]
fn gh62_a_non_greedy_packed_face_renders_the_same_page_but_not_the_same_pdf() {
    let mut face = hebrew_ttf();
    let folded = otisk::text::test_woff2::patch_glyf_in_place(&mut face, |_, record| {
        otisk::text::test_woff2::fold_a_flag_pair_into_repeat(record)
    });
    assert!(
        folded >= 20,
        "only {folded} glyphs could be re-packed; the fixture stopped exercising the case",
    );
    assert_eq!(
        face.len(),
        hebrew_ttf().len(),
        "the re-packing must not resize"
    );

    let container = encode_woff2(&face, Woff2Options::fully_transformed());
    let rebuilt = decode_woff2(&container).expect("the container must reconstruct");

    // The mechanism: same length, same outlines, different bytes.
    assert_eq!(
        rebuilt.len(),
        face.len(),
        "the re-encoding must not change the face's length — that is why `origLength` \
         cannot detect it",
    );
    assert_ne!(
        rebuilt, face,
        "this face is not greedy-packed, so the reconstruction cannot be byte-identical; \
         if it is, the fixture stopped exercising the case",
    );

    // The consequence: the same page, a different file.
    let from_sfnt = render_with(Some(face.clone()));
    let from_woff2 = render_with(Some(container));
    assert!(
        !from_woff2
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "the face must still be used, not fallen back from; got {:?}",
        from_woff2
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );
    assert_ne!(
        from_woff2.bytes, from_sfnt.bytes,
        "a face whose source encoder was not greedy-packed reaches a *different* PDF — \
         the doc comment on `Engine::builder().with_font` must keep saying so",
    );
    // …and the same ink: the reconstruction of the re-packed face draws
    // exactly what the reconstruction of the pristine face draws,
    // because the two differ only in how their flags were packed.
    assert_eq!(
        from_woff2.bytes.len(),
        render_with(Some(encode_woff2(
            &hebrew_ttf(),
            Woff2Options::fully_transformed()
        )))
        .bytes
        .len(),
        "the page is the same size; only the subset tag moved",
    );
}
