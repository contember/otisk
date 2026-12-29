//! GH #63 — a font directory must not swallow the files it cannot use.
//!
//! `EngineBuilder::with_font_dir` walked the directory and dropped
//! anything it could not turn into a face on a bare `continue`. Three
//! `continue`s, three silences: a file it could not read, bytes it could
//! not parse, and a face whose `name` table declares no `FAMILY` record.
//!
//! Measured through the shipped CLI, a directory of four malformed WOFF2
//! files rendered with `exit=0`, an empty stderr and the bundled fallback
//! embedded — byte-size identical to rendering with an **empty**
//! directory. "I gave you the fonts" and "I gave you nothing" produced
//! the same artifact and the same silence, while the same bytes reached
//! through `@font-face` correctly raised `W0004`.
//!
//! What closes it, and what this file pins:
//!
//! * **Each skip is reported, by path and by reason.** One `W0035
//!   FontDirFileSkipped` per file, on every render the engine makes —
//!   the GH #29 bargain (`with_font` keeps the bytes and lets the render
//!   raise) applied to a builder method that likewise has nowhere to put
//!   a per-file error.
//! * **A directory in which nothing registered says so, once, for the
//!   directory.** Thirty `W0035`s state "none of them worked" only by
//!   arithmetic the reader has to do, so the whole-directory verdict
//!   gets its own code — `W0036 FontDirNoFamilies`, naming the
//!   directory, its candidate count and the first few refusals.
//!
//!   GH #63 shipped this as a hard `RenderError::Font` at the builder
//!   call, and **v2.3.0 downgraded it deliberately**: "promoting a
//!   silent fallback to a hard error" is the last trigger in
//!   `docs/versioning.md` §2 and its parenthetical example is this
//!   exact change, while §2.2 keeps majors to roughly yearly. The
//!   substance survives — the directory is not silent, every file names
//!   itself, the directory names itself, and `--strict` fails the build
//!   on either. The tests below assert the warning and the fallback
//!   render, which is a stronger claim than the `Err` was: it pins what
//!   the caller *gets*, not only what it is denied. Putting the error
//!   back is a major-release change.
//! * **A normal directory stays silent.** A `README.md` or a
//!   `.DS_Store` is not a candidate — the extension filter never offered
//!   it — so the fix does not turn every font folder into a warning
//!   storm.
//!
//! Out of scope, deliberately: a `font-family` naming a family nothing
//! ever registered is still silent. The issue calls it "arguably the
//! same issue" and flags it as a separate judgement, and it is one — a
//! stylesheet legitimately names fallback families it does not ship.
//! This file is the supply side only: a file the author handed the
//! engine and the engine could not use.

use otisk::{DiagCode, Engine, SkippedFontReason};

/// The bundled Hebrew face — a real, usable font, present in every
/// directory below so the "some registered" and "none registered" arms
/// are distinguishable.
fn good_ttf() -> Vec<u8> {
    otisk::text::HEBREW_FONT_BYTES.to_vec()
}

/// Bytes that sniff as WOFF 2.0 over a payload no decoder can read —
/// the same input `gh29_font_container.rs` uses for the `@font-face` and
/// `with_font` doors, so all three roads are tested against one file.
fn broken_woff2() -> Vec<u8> {
    otisk::text::test_woff::malformed_woff2_bytes(&good_ttf())
}

/// The bundled face with its `name` table emptied: `count = 0`, so the
/// face parses and validates but declares no `FAMILY` record for
/// `with_font_dir` to register it under.
///
/// Built by rewriting two bytes rather than committing a fixture — the
/// sfnt table directory's `name` record gives the table's offset, and
/// the `count` field is the second `u16` of the table itself. Nothing
/// moves, so every other table's offset stays valid.
fn ttf_without_family_name() -> Vec<u8> {
    let mut bytes = good_ttf();
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let mut name_offset = None;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &bytes[rec..rec + 4] == b"name" {
            name_offset = Some(u32::from_be_bytes([
                bytes[rec + 8],
                bytes[rec + 9],
                bytes[rec + 10],
                bytes[rec + 11],
            ]) as usize);
            break;
        }
    }
    let off = name_offset.expect("the bundled face has a name table");
    // name table: format (u16), count (u16), stringOffset (u16), …
    bytes[off + 2] = 0;
    bytes[off + 3] = 0;
    bytes
}

/// The bundled face with `OS/2.fsType` set to 2 (Restricted License
/// Embedding) — a perfectly well-formed font the engine is forbidden to
/// embed. Patched in place like `otisk-cli`'s own `seed_restricted_font`
/// so no fixture is committed.
fn restricted_ttf() -> Vec<u8> {
    let mut bytes = good_ttf();
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let mut patched = false;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &bytes[rec..rec + 4] == b"OS/2" {
            let off = u32::from_be_bytes([
                bytes[rec + 8],
                bytes[rec + 9],
                bytes[rec + 10],
                bytes[rec + 11],
            ]) as usize;
            // OS/2: version (u16), xAvgCharWidth (i16), usWeightClass
            // (u16), usWidthClass (u16), fsType (u16) — byte 8.
            bytes[off + 8] = 0x00;
            bytes[off + 9] = 0x02;
            patched = true;
            break;
        }
    }
    assert!(patched, "the bundled face must carry an OS/2 table");
    bytes
}

/// A fresh, uniquely named directory under the system temp dir. Removed
/// by the caller; a leaked one is harmless (unique per test + process).
fn scratch(name: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir =
        std::env::temp_dir().join(format!("otisk-gh63-{name}-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    dir
}

const HEB: &str = "\u{05e9}\u{05dc}\u{05d5}\u{05dd}";

fn document() -> String {
    format!(
        r##"<!doctype html><html><body>
      <div style="font-family:'Noto Sans Hebrew';font-size:40px">{HEB}</div>
    </body></html>"##
    )
}

/// Render from a builder that has already read a font directory.
fn render(builder: otisk::EngineBuilder) -> otisk::RenderResult {
    builder
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("a skipped font file is non-fatal — the render still succeeds")
}

/// Every `W0035` message the render produced.
fn skip_messages(result: &otisk::RenderResult) -> Vec<String> {
    messages_for(result, DiagCode::FontDirFileSkipped)
}

/// Every `W0036` message the render produced — the whole-directory
/// verdict, as opposed to the per-file skips above.
fn no_families_messages(result: &otisk::RenderResult) -> Vec<String> {
    messages_for(result, DiagCode::FontDirNoFamilies)
}

fn messages_for(result: &otisk::RenderResult, code: DiagCode) -> Vec<String> {
    result
        .diagnostics
        .iter()
        .filter(|d| d.code == code)
        .map(|d| d.message.clone())
        .collect()
}

/// The same document rendered by an engine that was given no font
/// directory at all — the "bundled fallback" baseline a directory the
/// engine could make nothing of must reproduce byte for byte.
fn fallback_render() -> otisk::RenderResult {
    Engine::builder()
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("the bare render succeeds")
}

/// Skip 1 of 3 — a candidate the engine cannot **read**.
///
/// Exercised with a *directory* named `unreadable.ttf`: it passes the
/// extension filter, `std::fs::read` refuses it, and it needs no
/// permission bit that a CI runner (or a root container) might not
/// honour.
#[test]
fn gh63_an_unreadable_file_is_named_on_the_render() {
    let dir = scratch("unreadable");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::create_dir_all(dir.join("unreadable.ttf")).expect("create the unreadable candidate");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let skipped = builder.skipped_font_files().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(skipped.len(), 1, "exactly one skip; got {skipped:?}");
    assert!(
        matches!(skipped[0].reason, SkippedFontReason::Unreadable(_)),
        "an unreadable candidate must be recorded as unreadable; got {:?}",
        skipped[0].reason,
    );
    let messages = skip_messages(&out);
    assert_eq!(
        messages.len(),
        1,
        "the skip must reach the render as exactly one W0035; got {messages:?}",
    );
    assert!(
        messages[0].contains("unreadable.ttf") && messages[0].contains("could not be read"),
        "the diagnostic must name the path AND the reason; got {messages:?}",
    );
}

/// Skip 2 of 3 — a candidate the engine cannot **parse**. The exact
/// input the issue was measured with: a malformed WOFF2, in a directory
/// that also holds a usable face.
#[test]
fn gh63_an_unparseable_file_is_named_on_the_render() {
    let dir = scratch("unparseable");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::write(dir.join("brand.woff2"), broken_woff2()).expect("write broken woff2");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let skipped = builder.skipped_font_files().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(skipped.len(), 1, "exactly one skip; got {skipped:?}");
    assert!(
        matches!(skipped[0].reason, SkippedFontReason::Unparseable(_)),
        "a malformed container must be recorded as unparseable; got {:?}",
        skipped[0].reason,
    );
    let messages = skip_messages(&out);
    assert_eq!(
        messages.len(),
        1,
        "the skip must reach the render as exactly one W0035; got {messages:?}",
    );
    assert!(
        messages[0].contains("brand.woff2") && messages[0].contains("not a font"),
        "the diagnostic must name the path AND the reason; got {messages:?}",
    );
}

/// Skip 3 of 3 — a face that parses but declares no `FAMILY` name, so
/// there is no name to register it under. The quietest of the three:
/// the bytes are a perfectly good font, and the *only* evidence it was
/// dropped used to be the missing family.
#[test]
fn gh63_a_face_with_no_family_name_is_named_on_the_render() {
    let dir = scratch("nofamily");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::write(dir.join("nameless.ttf"), ttf_without_family_name()).expect("write nameless");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let skipped = builder.skipped_font_files().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(
        skipped.len(),
        1,
        "the nameless face must be the only skip — if the good one also \
         skipped, the fixture is wrong; got {skipped:?}",
    );
    assert_eq!(
        skipped[0].reason,
        SkippedFontReason::NoFamilyName,
        "a face with an empty name table must be recorded as NoFamilyName",
    );
    let messages = skip_messages(&out);
    assert_eq!(
        messages.len(),
        1,
        "the skip must reach the render as exactly one W0035; got {messages:?}",
    );
    assert!(
        messages[0].contains("nameless.ttf") && messages[0].contains("FAMILY"),
        "the diagnostic must name the path AND the reason; got {messages:?}",
    );
}

/// The exception that keeps the "nothing registered" arm honest: a
/// restricted-embedding (`OS/2.fsType = 2`) face is a font the engine
/// understood and a licence it is respecting — not a broken file.
///
/// It is reported like any other skip, but a directory holding only such
/// faces still **reads**: refusing to build would take down a document
/// that reaches the same file through `@font-face` and gets its own
/// `E0005 FontFsTypeRestricted` there, which is the diagnostic that
/// actually describes the problem.
#[test]
fn gh63_a_restricted_face_is_reported_but_does_not_fail_the_directory() {
    let dir = scratch("restricted");
    std::fs::write(dir.join("brand.ttf"), restricted_ttf()).expect("write restricted ttf");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("a directory of restricted faces is a licence problem, not a broken directory");
    let skipped = builder.skipped_font_files().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(
        skipped,
        vec![otisk::SkippedFontFile {
            path: skipped[0].path.clone(),
            reason: SkippedFontReason::RestrictedEmbedding,
        }],
        "a restricted face must be recorded as restricted, not as unparseable",
    );
    let messages = skip_messages(&out);
    assert_eq!(messages.len(), 1, "one skip; got {messages:?}");
    assert!(
        messages[0].contains("brand.ttf") && messages[0].contains("fsType=2"),
        "the diagnostic must name the path AND the licence reason; got {messages:?}",
    );
    // …and specifically NOT the whole-directory verdict: `W0036` means
    // "the engine could make nothing of this", and a restricted face is
    // a font it understood perfectly and a licence it is honouring.
    assert!(
        no_families_messages(&out).is_empty(),
        "a restricted face must not make the directory count as provisioning nothing; got {:?}",
        no_families_messages(&out),
    );
}

/// The regression guard on the fix itself: a normal font directory is
/// full of things that are not fonts, and none of them may become noise.
///
/// The extension filter already excludes them — this pins that the fix
/// did not move the report to a place that sees them anyway.
#[test]
fn gh63_a_readme_beside_the_fonts_is_not_a_warning() {
    let dir = scratch("readme");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::write(dir.join("README.md"), b"# Brand fonts\n").expect("write readme");
    std::fs::write(dir.join(".DS_Store"), [0_u8; 64]).expect("write ds_store");
    std::fs::write(dir.join("OFL.txt"), b"SIL Open Font License\n").expect("write licence");
    std::fs::write(dir.join("fonts.css"), b"@font-face{}\n").expect("write css");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    let skipped = builder.skipped_font_files().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    assert!(
        skipped.is_empty(),
        "a non-font file was never a candidate and must not be recorded; got {skipped:?}",
    );
    assert!(
        skip_messages(&out).is_empty(),
        "a README beside the fonts must produce no diagnostic; got {:?}",
        skip_messages(&out),
    );
}

/// A directory of usable fonts stays **completely** silent — not just
/// free of `W0035`, but diagnostically identical to registering nothing
/// from a directory at all.
#[test]
fn gh63_a_clean_font_directory_is_silent() {
    let dir = scratch("clean");
    std::fs::write(dir.join("a.ttf"), good_ttf()).expect("write ttf");
    std::fs::write(
        dir.join("b.woff2"),
        otisk::text::test_woff2::encode_woff2(
            &good_ttf(),
            otisk::text::test_woff2::Woff2Options::fully_transformed(),
        ),
    )
    .expect("write woff2");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads");
    assert_eq!(
        builder.registered_fonts().len(),
        2,
        "both files must register — otherwise the silence proves nothing",
    );
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    let codes: Vec<DiagCode> = out.diagnostics.iter().map(|d| d.code).collect();
    assert!(
        !codes.contains(&DiagCode::FontDirFileSkipped),
        "a directory the engine read whole must raise no W0035; got {codes:?}",
    );
    let bare = Engine::builder()
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("renders");
    let bare_codes: Vec<DiagCode> = bare.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes, bare_codes,
        "reading a clean font directory must not change the diagnostic set at all",
    );
}

/// The issue's own measurement, inverted. A directory of four malformed
/// WOFF2 files rendered with `exit=0` and an empty stderr; it now
/// renders with `exit=0` and **five** diagnostics — one `W0035` per file
/// and one `W0036` for the directory.
///
/// Was `gh63_a_directory_where_nothing_registered_fails_at_the_call`,
/// which asserted `Err(RenderError::Font)` at the builder call. v2.3.0
/// re-pointed it rather than deleting it (see the module docs: the hard
/// error is a `docs/versioning.md` §2 trigger a minor cannot carry), and
/// what it asserts now is strictly more: not only that the engine
/// complains, but that the caller still gets a document and *which*
/// document — byte for byte the one the bundled faces produce. That
/// pins the second half of the bargain, which the `Err` could not: the
/// refused directory is a report, not an input, so it cannot move a
/// single byte of the PDF.
#[test]
fn gh63_a_directory_where_nothing_registered_warns_and_renders_in_the_fallback() {
    let dir = scratch("allbroken");
    for name in ["a.woff2", "b.woff2", "c.woff2", "d.woff2"] {
        std::fs::write(dir.join(name), broken_woff2()).expect("write broken woff2");
    }

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("a directory of unusable fonts is a warning, not a call-time failure");
    assert!(
        builder.registered_fonts().is_empty(),
        "nothing in the directory may register — otherwise the rest proves nothing",
    );
    let unusable = builder.font_dirs_without_families().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&dir).ok();

    // The builder-side report, for a host that never renders from this
    // builder (the server reads it at startup).
    assert_eq!(unusable.len(), 1, "one directory refused; got {unusable:?}");
    assert_eq!(unusable[0].candidates, 4, "four candidates were offered");
    assert!(
        unusable[0].detail.contains("a.woff2") && unusable[0].detail.contains("d.woff2"),
        "the report must name the refused files; got {}",
        unusable[0].detail,
    );
    assert!(
        unusable[0].detail.contains("not a font"),
        "the report must carry the reason, not just the paths; got {}",
        unusable[0].detail,
    );

    // The render-side report: four per-file skips AND one
    // whole-directory verdict, which is the distinction a build log
    // could not otherwise draw.
    assert_eq!(
        skip_messages(&out).len(),
        4,
        "every refused file still raises its own W0035",
    );
    let verdict = no_families_messages(&out);
    assert_eq!(
        verdict.len(),
        1,
        "the directory must raise exactly one W0036; got {verdict:?}",
    );
    assert!(
        verdict[0].contains("allbroken") && verdict[0].contains('4'),
        "the W0036 must name the directory and its candidate count; got {verdict:?}",
    );

    // …and the document itself is the bundled-fallback one, unchanged.
    assert_eq!(
        out.bytes,
        fallback_render().bytes,
        "a directory that provisioned nothing must leave the PDF byte-identical to \
         one rendered with no font directory at all",
    );
}

/// …and the boundary that keeps the arm above from breaking normal use:
/// a directory holding **no** candidate at all was never offered
/// anything, so it refuses nothing. This is the CLI's `--font-dir` /
/// `--asset-dir` pointed at a folder of images, which must keep working.
#[test]
fn gh63_a_directory_with_no_font_files_is_not_an_error() {
    let dir = scratch("nofonts");
    std::fs::write(dir.join("logo.png"), [0_u8; 16]).expect("write png");
    std::fs::write(dir.join("README.md"), b"assets\n").expect("write readme");

    let builder = Engine::builder()
        .with_font_dir(&dir)
        .expect("a directory with no font files is a no-op, not a failure");
    let empty = scratch("empty");
    let builder = builder
        .with_font_dir(&empty)
        .expect("an empty directory is a no-op, not a failure");
    let registered = builder.registered_fonts().len();
    let skipped = builder.skipped_font_files().len();
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&empty).ok();

    assert_eq!(registered, 0, "nothing to register");
    assert_eq!(skipped, 0, "nothing was refused, so nothing is reported");
}

/// The verdict is per **directory**, not per builder: a second
/// `with_font_dir` call for a directory of its own is judged on its own
/// contents, and a good first directory does not excuse a bad second
/// one.
///
/// Re-pointed from the `Err` this asserted through v2.2.0, for the
/// reason in the module docs. The per-directory claim is the same one.
#[test]
fn gh63_each_directory_is_judged_on_its_own_contents() {
    let good = scratch("two-good");
    std::fs::write(good.join("a.ttf"), good_ttf()).expect("write ttf");
    let bad = scratch("two-bad");
    std::fs::write(bad.join("b.woff2"), broken_woff2()).expect("write broken woff2");

    let builder = Engine::builder()
        .with_font_dir(&good)
        .expect("the good directory reads")
        .with_font_dir(&bad)
        .expect("the bad directory warns rather than failing the call");
    assert_eq!(
        builder.registered_fonts().len(),
        1,
        "the good directory's face must still be registered",
    );
    let unusable = builder.font_dirs_without_families().to_vec();
    let out = render(builder);
    std::fs::remove_dir_all(&good).ok();
    std::fs::remove_dir_all(&bad).ok();

    assert_eq!(
        unusable.len(),
        1,
        "exactly the second directory is refused; got {unusable:?}",
    );
    assert!(
        unusable[0].path.contains("two-bad") && unusable[0].detail.contains("b.woff2"),
        "the report must name the directory that failed and the file in it; got {unusable:?}",
    );
    let verdict = no_families_messages(&out);
    assert_eq!(verdict.len(), 1, "one W0036, not two; got {verdict:?}");
    assert!(
        verdict[0].contains("two-bad") && !verdict[0].contains("two-good"),
        "the W0036 must name the directory that failed, and only it; got {verdict:?}",
    );
}

/// The diagnostic is localised like every other: `--locale cs` must not
/// silently fall back to the English template.
#[test]
fn gh63_the_skip_is_localised() {
    let dir = scratch("locale");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::write(dir.join("brand.woff2"), broken_woff2()).expect("write broken woff2");

    let cs = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads")
        .with_locale("cs")
        .build()
        .expect("engine builds")
        .render(&document(), "")
        .expect("renders");
    std::fs::remove_dir_all(&dir).ok();

    let messages = skip_messages(&cs);
    assert_eq!(messages.len(), 1, "one skip; got {messages:?}");
    assert!(
        messages[0].contains("vynechán") && messages[0].contains("brand.woff2"),
        "the Czech bundle must carry the message and still name the path; got {messages:?}",
    );
}

/// The raster preview — the surface a design team actually looks at —
/// must tell the same story as the PDF. Issue 297's drift (a diagnostic
/// on the print path and none on the preview path) is exactly the shape
/// this fix must not reintroduce.
#[cfg(feature = "raster-preview")]
#[test]
fn gh63_the_preview_reports_the_same_skip() {
    let dir = scratch("preview");
    std::fs::write(dir.join("good.ttf"), good_ttf()).expect("write good ttf");
    std::fs::write(dir.join("brand.woff2"), broken_woff2()).expect("write broken woff2");

    let out = Engine::builder()
        .with_font_dir(&dir)
        .expect("font dir reads")
        .build()
        .expect("engine builds")
        .render_page_rgba_bounded_with_failure_diagnostics(&document(), "", 0, 1.0, u64::MAX)
        .expect("raster render");
    std::fs::remove_dir_all(&dir).ok();

    let messages: Vec<&str> = out
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontDirFileSkipped)
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        messages.len(),
        1,
        "the preview must raise the same single W0035 the PDF path does; got {messages:?}",
    );
    assert!(
        messages[0].contains("brand.woff2"),
        "the preview's diagnostic must name the path too; got {messages:?}",
    );
}
